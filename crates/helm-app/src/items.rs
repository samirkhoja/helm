//! Small, stateless renderers shared by the thread view and the sidebar.

use std::path::Path;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;
use helm_core::{ToolKind, ToolStatus};
use similar::{ChangeTag, TextDiff};

use crate::theme::palette;
use crate::thread::ThreadStatus;

pub fn tool_icon(kind: ToolKind) -> IconName {
    match kind {
        ToolKind::Read => IconName::FileText,
        ToolKind::Edit => IconName::FilePen,
        ToolKind::Delete => IconName::CircleX,
        ToolKind::Move => IconName::Move,
        ToolKind::Search => IconName::TextSearch,
        ToolKind::Execute => IconName::Terminal,
        ToolKind::Think => IconName::Brain,
        ToolKind::Fetch => IconName::Globe,
        ToolKind::SwitchMode => IconName::ArrowRightLeft,
        ToolKind::Other => IconName::Wrench,
    }
}

pub fn tool_status_chip(status: ToolStatus) -> impl IntoElement {
    let (label, color) = match status {
        ToolStatus::Pending => ("Pending", palette::subtle()),
        ToolStatus::InProgress => ("Running", palette::running()),
        ToolStatus::Completed => ("Done", palette::success()),
        ToolStatus::Failed => ("Failed", palette::danger()),
        ToolStatus::Cancelled => ("Cancelled", palette::subtle()),
    };
    div().text_xs().text_color(color).child(label)
}

/// How a thread's state reads in lists: an icon, a word and a color, so no
/// state is told apart by color alone.
pub struct StatusLook {
    pub word: &'static str,
    pub color: Hsla,
    pub spinner: bool,
    pub icon: IconName,
}

/// The look for states worth calling out; `None` for quiet ones (new, idle and read).
pub fn thread_status_look(status: &ThreadStatus, unread: bool) -> Option<StatusLook> {
    let look = |word, color, spinner, icon| {
        Some(StatusLook {
            word,
            color,
            spinner,
            icon,
        })
    };
    match status {
        ThreadStatus::Starting => {
            look("Starting", palette::running(), true, IconName::LoaderCircle)
        }
        ThreadStatus::Running => look("Running", palette::running(), true, IconName::LoaderCircle),
        ThreadStatus::NeedsApproval => look(
            "Needs approval",
            palette::attention(),
            false,
            IconName::ShieldAlert,
        ),
        ThreadStatus::Failed => look("Failed", palette::danger(), false, IconName::CircleX),
        ThreadStatus::NeedsSignIn => look(
            "Sign-in required",
            palette::attention(),
            false,
            IconName::CircleUser,
        ),
        ThreadStatus::Idle | ThreadStatus::Exited | ThreadStatus::Dormant if unread => {
            look("Done", palette::success(), false, IconName::CircleCheck)
        }
        _ => None,
    }
}

/// A fixed-width slot holding the state's icon, so titles line up.
pub fn status_icon(look: Option<&StatusLook>) -> AnyElement {
    let slot = div().w(px(16.)).flex_shrink_0().flex().justify_center();
    match look {
        Some(look) if look.spinner => slot
            .child(Spinner::new().with_size(px(16.)).color(look.color))
            .into_any_element(),
        Some(look) => slot
            .child(
                Icon::new(look.icon)
                    .with_size(px(16.))
                    .text_color(look.color),
            )
            .into_any_element(),
        None => slot.into_any_element(),
    }
}

pub fn icon(name: IconName) -> Icon {
    Icon::new(name).with_size(px(16.))
}

pub fn relative_time(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    match seconds {
        0..=44 => "now".into(),
        45..=3599 => format!("{}m", (seconds + 30) / 60),
        3600..=86_399 => format!("{}h", seconds / 3600),
        _ => format!("{}d", seconds / 86_400),
    }
}

/// Token counts the way people read them: 950, 1.2k, 38k, 1.2M.
pub fn compact_tokens(count: u64) -> String {
    match count {
        0..=999 => count.to_string(),
        1_000..=9_999 => format!("{:.1}k", count as f64 / 1_000.0),
        10_000..=999_999 => format!("{}k", (count + 500) / 1_000),
        _ => format!("{:.1}M", count as f64 / 1_000_000.0),
    }
}

/// "18k in · 420 out · 12k cached" for one turn or a whole thread.
pub fn usage_label(usage: &helm_core::TurnUsage) -> String {
    let mut parts = vec![
        format!("{} in", compact_tokens(usage.input_tokens)),
        format!("{} out", compact_tokens(usage.output_tokens)),
    ];
    if let Some(thought) = usage.thought_tokens.filter(|tokens| *tokens > 0) {
        parts.push(format!("{} thinking", compact_tokens(thought)));
    }
    if let Some(cached) = usage.cached_read_tokens.filter(|tokens| *tokens > 0) {
        parts.push(format!("{} cached", compact_tokens(cached)));
    }
    parts.join(" · ")
}

pub fn duration_label(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    if seconds == 0 {
        "<1s".into()
    } else if seconds < 60 {
        format!("{seconds}s")
    } else {
        format!("{}m {}s", seconds / 60, seconds % 60)
    }
}

/// Shows `path` relative to `root` when possible.
pub fn display_path(path: &Path, root: &Path) -> String {
    path.strip_prefix(root)
        .map(|relative| relative.display().to_string())
        .unwrap_or_else(|_| path.display().to_string())
}

pub fn mono_block(text: impl Into<SharedString>, cx: &App) -> Div {
    use gpui_kit::component::ActiveTheme as _;
    div()
        .w_full()
        .px_3()
        .py_2()
        .rounded_md()
        .bg(palette::panel())
        .border_1()
        .border_color(palette::hairline())
        .font_family(cx.theme().mono_font_family.clone())
        .text_xs()
        .text_color(palette::muted())
        .child(text.into())
}

const MAX_DIFF_LINES: usize = 400;

/// A unified diff between `old` and `new`, with three lines of context.
pub fn diff_block(path: &str, old: Option<&str>, new: &str, cx: &App) -> impl IntoElement {
    use gpui_kit::component::ActiveTheme as _;
    let old = old.unwrap_or("");
    let diff = TextDiff::from_lines(old, new);
    let mut added = 0usize;
    let mut removed = 0usize;
    let mut rows: Vec<AnyElement> = Vec::new();
    let mut truncated = false;

    for (group_index, group) in diff.grouped_ops(3).iter().enumerate() {
        if group_index > 0 {
            rows.push(
                div()
                    .px_3()
                    .text_color(palette::subtle())
                    .child("⋯")
                    .into_any_element(),
            );
        }
        for op in group {
            for change in diff.iter_changes(op) {
                let (sign, bg, fg) = match change.tag() {
                    ChangeTag::Insert => {
                        added += 1;
                        ("+", palette::diff_added_bg(), palette::success())
                    }
                    ChangeTag::Delete => {
                        removed += 1;
                        ("-", palette::diff_removed_bg(), palette::danger())
                    }
                    ChangeTag::Equal => (" ", transparent_black(), palette::muted()),
                };
                if rows.len() >= MAX_DIFF_LINES {
                    truncated = true;
                    continue;
                }
                let line = change.to_string_lossy();
                let line = line.trim_end_matches(['\n', '\r']).to_string();
                rows.push(
                    h_flex()
                        .w_full()
                        .px_3()
                        .bg(bg)
                        .text_color(fg)
                        .child(div().w(px(14.)).flex_shrink_0().child(sign))
                        .child(div().whitespace_nowrap().child(line))
                        .into_any_element(),
                );
            }
        }
    }

    v_flex()
        .w_full()
        .rounded_md()
        .overflow_hidden()
        .border_1()
        .border_color(palette::hairline())
        .bg(palette::panel())
        .child(
            h_flex()
                .px_3()
                .py_1()
                .gap_2()
                .border_b_1()
                .border_color(palette::hairline())
                .text_xs()
                .child(div().text_color(palette::text()).child(path.to_string()))
                .child(
                    div()
                        .text_color(palette::success())
                        .child(format!("+{added}")),
                )
                .child(
                    div()
                        .text_color(palette::danger())
                        .child(format!("-{removed}")),
                ),
        )
        .child(
            v_flex()
                .id(SharedString::from(format!("diff-{path}")))
                .w_full()
                .py_1()
                .overflow_x_scroll()
                .font_family(cx.theme().mono_font_family.clone())
                .text_xs()
                .children(rows)
                .when(truncated, |el| {
                    el.child(
                        div()
                            .px_3()
                            .text_color(palette::subtle())
                            .child("Diff truncated"),
                    )
                }),
        )
}

const MAX_PATCH_LINES: usize = 600;

/// A unified diff as git prints it: hunks with added and removed lines.
pub fn patch_block(patch: &str, cx: &App) -> impl IntoElement + use<> {
    use gpui_kit::component::ActiveTheme as _;
    let mut rows: Vec<AnyElement> = Vec::new();
    let mut truncated = false;
    for line in patch.lines() {
        let skip = line.starts_with("diff --git")
            || line.starts_with("index ")
            || line.starts_with("--- ")
            || line.starts_with("+++ ")
            || line.starts_with("new file mode")
            || line.starts_with("deleted file mode")
            || line.starts_with("similarity index")
            || line.starts_with("rename from")
            || line.starts_with("rename to");
        if skip {
            continue;
        }
        if rows.len() >= MAX_PATCH_LINES {
            truncated = true;
            break;
        }
        let (bg, fg) = if line.starts_with("@@") {
            (transparent_black(), palette::running())
        } else if line.starts_with('+') {
            (palette::diff_added_bg(), palette::success())
        } else if line.starts_with('-') {
            (palette::diff_removed_bg(), palette::danger())
        } else {
            (transparent_black(), palette::muted())
        };
        rows.push(
            div()
                .w_full()
                .px_2()
                .bg(bg)
                .text_color(fg)
                .whitespace_nowrap()
                .child(line.to_string())
                .into_any_element(),
        );
    }
    if rows.is_empty() {
        rows.push(
            div()
                .px_2()
                .text_color(palette::subtle())
                .child("No textual changes (binary file or mode change).")
                .into_any_element(),
        );
    }
    v_flex()
        .id(SharedString::from(format!("patch-{}", patch.len())))
        .w_full()
        .py_1()
        .rounded_md()
        .border_1()
        .border_color(palette::hairline())
        .bg(palette::panel())
        .overflow_x_scroll()
        .font_family(cx.theme().mono_font_family.clone())
        .text_xs()
        .children(rows)
        .when(truncated, |block| {
            block.child(
                div()
                    .px_2()
                    .text_color(palette::subtle())
                    .child("Diff truncated"),
            )
        })
}

#[cfg(test)]
mod tests {
    // Not `super::*`: the GPUI glob import brings its own `test` macro.
    use super::{compact_tokens, duration_label, relative_time, usage_label};
    use std::time::Duration;

    #[test]
    fn relative_times() {
        assert_eq!(relative_time(Duration::from_secs(5)), "now");
        assert_eq!(relative_time(Duration::from_secs(120)), "2m");
        assert_eq!(relative_time(Duration::from_secs(7200)), "2h");
        assert_eq!(relative_time(Duration::from_secs(200_000)), "2d");
    }

    #[test]
    fn token_counts() {
        assert_eq!(compact_tokens(950), "950");
        assert_eq!(compact_tokens(1_240), "1.2k");
        assert_eq!(compact_tokens(38_400), "38k");
        assert_eq!(compact_tokens(1_250_000), "1.2M");
        let usage = helm_core::TurnUsage {
            input_tokens: 18_000,
            output_tokens: 420,
            cached_read_tokens: Some(12_000),
            ..Default::default()
        };
        assert_eq!(usage_label(&usage), "18k in · 420 out · 12k cached");
    }

    #[test]
    fn durations() {
        assert_eq!(duration_label(Duration::from_millis(300)), "<1s");
        assert_eq!(duration_label(Duration::from_secs(12)), "12s");
        assert_eq!(duration_label(Duration::from_secs(75)), "1m 15s");
    }
}
