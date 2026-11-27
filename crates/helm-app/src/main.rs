//! Helm: a native desktop app for agent threads and swarms.

// GPUI's derive macros expand to `gpui::…` paths; point them at the kit.
extern crate gpui_kit as gpui;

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
mod swarm_view;
mod swarms;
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
            gpui_kit::init(cx);
            theme::init(cx);
            app_state::init(cx);
            actions::init(cx);

            let bounds = Bounds::centered(None, size(px(1440.), px(920.)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(960.), px(620.))),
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
            cx.activate(true);
        });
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
