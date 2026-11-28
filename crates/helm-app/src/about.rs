//! The About Helm window: what Helm is, and which version is running.

use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::actions::{CloseThread, Dismiss};
use crate::theme::palette;

const ICON: &[u8] = include_bytes!("../resources/appicon.png");
const REPOSITORY: &str = "https://github.com/samirkhoja/helm";
const DESCRIPTION: &str = "A native app for working with coding agents in chat threads, \
                           and for running them as swarms.";

/// The About window while it's open, so asking again brings it forward.
struct AboutWindow(AnyWindowHandle);

impl Global for AboutWindow {}

/// Opens the About window, or brings it forward if it's open.
pub fn open(cx: &mut App) {
    if let Some(AboutWindow(handle)) = cx.try_global::<AboutWindow>()
        && handle
            .update(cx, |_, window, _| window.activate_window())
            .is_ok()
    {
        return;
    }
    let bounds = Bounds::centered(None, size(px(360.), px(420.)), cx);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: Some(TitlebarOptions {
            title: Some("About Helm".into()),
            appears_transparent: true,
            traffic_light_position: Some(point(px(12.), px(12.))),
        }),
        is_resizable: false,
        is_minimizable: false,
        ..Default::default()
    };
    match gpui_kit::open_window(options, cx, |window, cx| {
        cx.new(|cx| About::new(window, cx))
    }) {
        Ok((handle, _)) => cx.set_global(AboutWindow(handle)),
        Err(error) => tracing::warn!(%error, "couldn't open the About window"),
    }
}

/// The About window, if it's open (development builds only).
#[cfg(feature = "dev-tools")]
pub fn window(cx: &App) -> Option<AnyWindowHandle> {
    cx.try_global::<AboutWindow>().map(|about| about.0)
}

/// "Helm 0.2.1 (macOS, Apple silicon)": what a bug report needs.
fn version_line() -> String {
    let os = match std::env::consts::OS {
        "macos" => "macOS",
        "linux" => "Linux",
        "windows" => "Windows",
        other => other,
    };
    let arch = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => "Apple silicon",
        ("macos", "x86_64") => "Intel",
        (_, arch) => arch,
    };
    format!("Helm {} ({os}, {arch})", env!("CARGO_PKG_VERSION"))
}

pub struct About {
    icon: Arc<Image>,
    focus: FocusHandle,
    copied: bool,
}

impl About {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        Self {
            icon: Arc::new(Image::from_bytes(ImageFormat::Png, ICON.to_vec())),
            focus,
            copied: false,
        }
    }
}

impl Render for About {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .key_context("About")
            .track_focus(&self.focus)
            // ⌘W and Escape close it, as in other About windows.
            .on_action(|_: &CloseThread, window, _| window.remove_window())
            .on_action(|_: &Dismiss, window, _| window.remove_window())
            .size_full()
            .items_center()
            .justify_center()
            .gap_4()
            .px_8()
            .pt_6()
            .bg(palette::base())
            .child(img(self.icon.clone()).size(px(120.)))
            .child(
                v_flex()
                    .items_center()
                    .gap_1()
                    .child(
                        div()
                            .text_xl()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette::text())
                            .child("Helm"),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(palette::muted())
                            .child(format!("Version {}", env!("CARGO_PKG_VERSION"))),
                    ),
            )
            .child(
                div()
                    .text_sm()
                    .text_center()
                    .text_color(palette::muted())
                    .child(DESCRIPTION),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("about-repository")
                            .label("GitHub")
                            .icon(Icon::new(IconName::Github))
                            .outline()
                            .small()
                            .on_click(|_, _, cx| cx.open_url(REPOSITORY)),
                    )
                    .child(
                        Button::new("about-copy")
                            .label(if self.copied {
                                "Copied"
                            } else {
                                "Copy version"
                            })
                            .icon(Icon::new(if self.copied {
                                IconName::Check
                            } else {
                                IconName::Copy
                            }))
                            .ghost()
                            .small()
                            .tooltip("For a bug report")
                            .on_click(cx.listener(|about, _: &ClickEvent, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(version_line()));
                                about.copied = true;
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(palette::subtle())
                    .child("Licensed under the Apache License 2.0."),
            )
    }
}
