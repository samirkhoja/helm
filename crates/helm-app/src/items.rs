//! Small, stateless renderers shared by the thread view and the sidebar.

use std::path::Path;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;
use helm_core::background::Background;
use helm_core::{ToolKind, ToolStatus};
use similar::{ChangeTag, TextDiff};

use crate::theme::palette;
use crate::thread::ThreadStatus;

pub fn tool_icon(kind: ToolKind) -> IconName {
    match kind {
        ToolKind::Read => IconName::FileText,
        ToolKind::Edit => IconName::FilePenLine,
        ToolKind::Delete => IconName::Trash,
        ToolKind::Move => IconName::ArrowRightLeft,
        ToolKind::Search => IconName::Search,
        ToolKind::Execute => IconName::SquareTerminal,
        ToolKind::Think => IconName::Brain,
        ToolKind::Fetch => IconName::Globe,
        ToolKind::SwitchMode => IconName::ArrowRightLeft,
        ToolKind::Other => IconName::Wrench,
    }
}

/// What a group of tool calls did, in a few words, such as "Read 12
/// files, ran 2 commands": one phrase per kind of work, in the order each
/// first came up.
pub fn tool_group_summary(kinds: impl IntoIterator<Item = ToolKind>) -> String {
    let mut counts: Vec<(&'static str, &'static str, &'static str, usize)> = Vec::new();
    for kind in kinds {
        let (verb, one, many) = match kind {
            ToolKind::Read => ("read", "file", "files"),
            ToolKind::Search => ("ran", "search", "searches"),
            ToolKind::Execute => ("ran", "command", "commands"),
            ToolKind::Fetch => ("fetched", "page", "pages"),
            ToolKind::Edit | ToolKind::Delete | ToolKind::Move => ("changed", "file", "files"),
            ToolKind::Think | ToolKind::SwitchMode | ToolKind::Other => ("used", "tool", "tools"),
        };
        match counts
            .iter_mut()
            .find(|(done, _, noun, _)| (*done, *noun) == (verb, many))
        {
            Some((.., count)) => *count += 1,
            None => counts.push((verb, one, many, 1)),
        }
    }
    let summary = counts
        .iter()
        .map(|(verb, one, many, count)| {
            format!("{verb} {count} {}", if *count == 1 { one } else { many })
        })
        .collect::<Vec<_>>()
        .join(", ");
    let mut chars = summary.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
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

/// The look of a quiet thread whose agent left something running, and what
/// that is. `None` when it didn't.
pub fn background_look(background: &Background) -> Option<(StatusLook, String)> {
    let look = |word| StatusLook {
        word,
        color: palette::running(),
        spinner: true,
        icon: IconName::LoaderCircle,
    };
    if let Some(turn) = background.own_turn() {
        let why = turn.detail.clone().unwrap_or_else(|| turn.name.clone());
        return Some((look("Running"), why));
    }
    let what = match background.running().count() {
        0 => return None,
        1 => background.running().next()?.name.clone(),
        several => format!("{several} tasks"),
    };
    Some((look("In the background"), what))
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

/// An agent's tile: one or two letters on a tint of its colour. Letters,
/// not vendor logos, so every agent from the registry gets one.
pub fn agent_mark(harness_id: &str, name: &str) -> (SharedString, Hsla) {
    let known = match harness_id {
        "claude-acp" => Some(("C", palette::accent())),
        "codex-acp" => Some(("Cx", palette::sand())),
        "gemini" => Some(("G", palette::running())),
        "github-copilot-cli" => Some(("Co", palette::review())),
        "opencode" => Some(("O", palette::success())),
        "goose" => Some(("Gs", palette::attention())),
        "cursor" => Some(("Cu", palette::muted())),
        "antigravity-acp" => Some(("Ag", palette::wheat())),
        "kiro" => Some(("K", palette::review())),
        _ => None,
    };
    match known {
        Some((letters, color)) => (letters.into(), color),
        None => {
            let letter = name
                .chars()
                .find(|c| c.is_alphanumeric())
                .map(|c| c.to_uppercase().to_string())
                .unwrap_or_else(|| "?".into());
            (letter.into(), palette::muted())
        }
    }
}

/// A dot on an agent tile's corner: blue while running, amber when it
/// needs you, clay when unread, red when it failed. Always paired with a
/// word somewhere in the row.
pub fn status_dot(status: &ThreadStatus, unread: bool) -> Option<Hsla> {
    match status {
        ThreadStatus::Starting | ThreadStatus::Running => Some(palette::running()),
        ThreadStatus::NeedsApproval | ThreadStatus::NeedsSignIn => Some(palette::attention()),
        ThreadStatus::Failed => Some(palette::danger()),
        _ if unread => Some(palette::accent()),
        _ => None,
    }
}

/// The agent tile, `size` px square, with an optional status dot whose
/// ring matches `ring` (the background it sits on).
pub fn agent_tile(
    harness_id: &str,
    name: &str,
    size: f32,
    dot: Option<Hsla>,
    ring: Hsla,
) -> AnyElement {
    let (letters, color) = agent_mark(harness_id, name);
    let font = if letters.len() > 1 {
        size * 0.48
    } else {
        size * 0.54
    };
    let dot_size = if size >= 20. { 8. } else { 7. };
    div()
        .relative()
        .flex_shrink_0()
        .size(px(size))
        .rounded(px(size * 0.3))
        .bg(color.opacity(0.16))
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(font))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(color)
        .child(letters)
        .when_some(dot, |tile, dot| {
            tile.child(
                div()
                    .absolute()
                    .right(px(-3.))
                    .bottom(px(-3.))
                    .size(px(dot_size + 4.))
                    .rounded_full()
                    .bg(ring)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(div().size(px(dot_size)).rounded_full().bg(dot)),
            )
        })
        .into_any_element()
}

/// A swarm's tile: the group icon on a soft tint of the accent.
pub fn swarm_tile(size: f32) -> AnyElement {
    div()
        .flex_shrink_0()
        .size(px(size))
        .rounded(px(size * 0.3))
        .bg(palette::accent().opacity(0.10))
        .flex()
        .items_center()
        .justify_center()
        .child(
            Icon::new(IconName::UsersRound)
                .with_size(px(size * 0.7))
                .text_color(palette::accent()),
        )
        .into_any_element()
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

/// What the agent is doing, in a few words.
pub fn doing_label(doing: Option<helm_core::Doing>) -> String {
    use helm_core::Doing;
    match doing {
        Some(Doing::Thinking(words)) => words,
        Some(Doing::Using(kind)) => match kind {
            ToolKind::Read => "Reading files",
            ToolKind::Search => "Searching",
            ToolKind::Execute => "Running a command",
            ToolKind::Fetch => "Reading a web page",
            ToolKind::Edit | ToolKind::Delete | ToolKind::Move => "Changing files",
            ToolKind::Think | ToolKind::SwitchMode => "Working",
            ToolKind::Other => "Using a tool",
        }
        .into(),
        None => "Working".into(),
    }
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

/// `path` as text, with the home folder as `~`.
pub fn home_path(path: &Path) -> String {
    match dirs::home_dir().and_then(|home| Some(path.strip_prefix(home).ok()?.to_path_buf())) {
        Some(rest) if rest.as_os_str().is_empty() => "~".into(),
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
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

/// An agent's name for pickers, saying when it isn't ready to run.
pub fn harness_label(harness: &helm_harness::Harness, cx: &App) -> String {
    use helm_harness::Availability;
    match crate::app_state::AppState::global(cx).availability(&harness.id) {
        None | Some(Availability::Ready) => harness.name.clone(),
        Some(Availability::Installable { .. }) => {
            format!("{} (downloads on first use)", harness.name)
        }
        Some(Availability::Missing { .. }) => format!("{} (not installed)", harness.name),
    }
}

/// A masked field for pasting an API key.
pub fn api_key_input(window: &mut Window, cx: &mut App) -> Entity<InputState> {
    cx.new(|cx| {
        InputState::new(window, cx)
            .masked(true)
            .placeholder("Paste the API key")
    })
}

/// The frame drawn around a text field that has none of its own.
pub fn framed_field(input: &Entity<InputState>) -> Div {
    div()
        .flex_1()
        .px_2()
        .py_1()
        .rounded_md()
        .border_1()
        .border_color(palette::hairline())
        .bg(palette::base())
        .child(Input::new(input).appearance(false))
}

/// A rail panel's scrolling area. Panels scroll themselves, so the rail can
/// keep them (see `Entity::cached`) while the rest of the window redraws,
/// and a scroll redraws only the panel.
pub fn rail_scroll(id: &'static str, content: impl IntoElement) -> Stateful<Div> {
    div()
        .id(id)
        .size_full()
        .overflow_y_scroll()
        .p_3()
        .child(content)
}

#[cfg(test)]
mod tests {
    // Not `super::*`: the GPUI glob import brings its own `test` macro.
    use super::{compact_tokens, duration_label, relative_time, tool_group_summary, usage_label};
    use helm_core::ToolKind;
    use std::time::Duration;

    #[test]
    fn a_quiet_thread_says_what_was_left_running() {
        use helm_core::background::{Background, BackgroundEvent, BackgroundTask, TaskKind};
        let mut background = Background::default();
        let mut start = |id: &str, kind| {
            let task = BackgroundTask {
                id: id.into(),
                name: format!("npm run {id}"),
                kind,
                ..BackgroundTask::default()
            };
            background.apply(BackgroundEvent::Started(task), 0);
            let look = super::background_look(&background);
            look.map(|(look, what)| (look.word, what))
        };
        let dev = start("dev", TaskKind::Command);
        assert_eq!(dev, Some(("In the background", "npm run dev".into())));
        let both = start("build", TaskKind::Command);
        assert_eq!(both, Some(("In the background", "2 tasks".into())));
        // At work itself, that says more.
        let turn = start("turn", TaskKind::Turn);
        assert_eq!(turn, Some(("Running", "npm run turn".into())));
        assert!(super::background_look(&Background::default()).is_none());
    }

    #[test]
    fn tool_groups_say_what_they_did() {
        use ToolKind::*;
        assert_eq!(tool_group_summary([Read, Read]), "Read 2 files");
        assert_eq!(
            tool_group_summary([Read, Execute, Read, Search, Execute, Other]),
            "Read 2 files, ran 2 commands, ran 1 search, used 1 tool"
        );
        assert_eq!(
            tool_group_summary([Fetch, Think]),
            "Fetched 1 page, used 1 tool"
        );
    }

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
