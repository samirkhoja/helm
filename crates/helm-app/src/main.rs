//! Helm: a native desktop app for agent threads and swarms.

// GPUI's derive macros expand to `gpui::…` paths; point them at the kit.
extern crate gpui_kit as gpui;

mod about;
mod actions;
mod app_state;
mod assets;
mod changes;
mod command_palette;
#[cfg(feature = "dev-tools")]
mod dev;
mod files;
mod harness_settings;
mod items;
mod login_terminal;
mod notify;
mod secrets;
mod simulator;
mod swarm_view;
mod swarms;
mod terminal;
mod theme;
mod thread;
mod thread_view;
mod workspace;

use gpui_kit::component::TitleBar;
use gpui_kit::*;

use crate::workspace::Workspace;

fn main() {
    // `helm mcp-bridge` is run by agents' harnesses as Helm's MCP server: a
    // plain pipe to the running app. It must not start the UI.
    if std::env::args().nth(1).as_deref() == Some("mcp-bridge") {
        std::process::exit(helm_mcp::bridge::run());
    }
    init_logging();

    gpui_kit::application()
        .with_assets(assets::AppAssets)
        .run(|cx| {
            #[cfg(target_os = "macos")]
            name_app();
            gpui_kit::init(cx);
            theme::init(cx);
            app_state::init(cx);
            actions::init(cx);
            terminal::init(cx);
            simulator::init(cx);

            // A dev run can start out of sight, as if the human had switched away.
            #[cfg(feature = "dev-tools")]
            let in_front = !dev::starts_hidden();
            #[cfg(not(feature = "dev-tools"))]
            let in_front = true;
            let bounds = Bounds::centered(None, size(px(1440.), px(920.)), cx);
            let options = WindowOptions {
                show: in_front,
                focus: in_front,
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(960.), px(620.))),
                // The toolbar is 44 px tall: centre the traffic lights in it.
                titlebar: Some(TitlebarOptions {
                    traffic_light_position: Some(point(px(16.), px(15.))),
                    ..TitleBar::title_bar_options()
                }),
                ..TitleBar::window_options()
            };
            let (window, workspace) = gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| Workspace::new(window, cx))
            })
            .expect("failed to open the Helm window");
            #[cfg(feature = "dev-tools")]
            dev::install(window, workspace, cx);
            #[cfg(not(feature = "dev-tools"))]
            let _ = (window, workspace);
            if in_front {
                cx.activate(true);
            }
        });
}

/// Run outside an app bundle (`cargo run`), macOS shows the app under its
/// executable's name, "helm", in the menu bar, the Dock and ⌘Tab. That name
/// is LaunchServices' display name for the running app; once the app has
/// checked in, it's set to "Helm". These calls aren't public API (Chromium
/// names its helper processes the same way); if they're missing, the name
/// stays as it was. A packaged Helm.app gets its name from its Info.plist,
/// so this does nothing there.
#[cfg(target_os = "macos")]
fn name_app() {
    use std::ffi::c_void;

    use objc2_foundation::{NSBundle, NSString};

    if NSBundle::mainBundle().bundleIdentifier().is_some() {
        return;
    }

    type CurrentAsn = unsafe extern "C" fn() -> *const c_void;
    type SetItem = unsafe extern "C" fn(
        i32,
        *const c_void,
        *const c_void,
        *const c_void,
        *mut *const c_void,
    ) -> i32;
    /// `kLSDefaultSessionID`.
    const DEFAULT_SESSION: i32 = -2;

    // SAFETY: the symbols are looked up by name and only called when present,
    // with the signatures LaunchServices has had since macOS 10.6; the name is
    // a live NSString, toll-free bridged to CFString.
    unsafe {
        let services = libc::dlopen(
            c"/System/Library/Frameworks/CoreServices.framework/CoreServices".as_ptr(),
            libc::RTLD_LAZY,
        );
        if services.is_null() {
            return;
        }
        let current = libc::dlsym(services, c"_LSGetCurrentApplicationASN".as_ptr());
        let set = libc::dlsym(services, c"_LSSetApplicationInformationItem".as_ptr());
        let key = libc::dlsym(services, c"_kLSDisplayNameKey".as_ptr()) as *const *const c_void;
        if current.is_null() || set.is_null() || key.is_null() || (*key).is_null() {
            return;
        }
        let current: CurrentAsn = std::mem::transmute(current);
        let set: SetItem = std::mem::transmute(set);
        let asn = current();
        if asn.is_null() {
            return;
        }
        let name = NSString::from_str("Helm");
        let name: *const NSString = &*name;
        set(
            DEFAULT_SESSION,
            asn,
            *key,
            name.cast(),
            std::ptr::null_mut(),
        );
    }
}

fn init_logging() {
    use tracing_subscriber::EnvFilter;
    let filter = EnvFilter::try_from_env("HELM_LOG")
        .unwrap_or_else(|_| EnvFilter::new("warn,helm_app=info,helm_acp=info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .try_init();
}
