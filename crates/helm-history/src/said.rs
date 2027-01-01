//! Finds what the human typed in what was sent for them.
//!
//! The apps wrap messages in blocks of their own: reminders, what's open in
//! the editor, a page's contents. None of that is the human talking.

use std::sync::LazyLock;

use regex::Regex;

/// Blocks an app adds, taken out with what's in them.
const ADDED: &[&str] = &[
    "system-reminder",
    "helm-context",
    "helm-reminder",
    "artifact-view-context",
    "artifact-content-authored-by-others",
    "environment_context",
    "user_instructions",
    "permissions instructions",
    "ide_opened_file",
    "ide_selection",
    "ide_diagnostics",
    "local-command-caveat",
    "local-command-stdout",
    "local-command-stderr",
    "command-name",
    "command-message",
    "task-notification",
    "bash-input",
    "bash-stdout",
    "bash-stderr",
    "turn_aborted",
    "user-prompt-submit-hook",
];

/// Messages that start like this were written by an app whole.
const WRITTEN_BY_APPS: &[&str] = &[
    "This session is being continued from a previous conversation",
    "[Request interrupted by user",
    "Caveat: The messages below",
    "Base directory for this skill:",
    "# AGENTS.md",
    "Stop hook feedback",
    "<user_shell_command>",
];

/// Said to keep an agent going. It decides nothing.
const GO_ON: &[&str] = &[
    "continue",
    "go on",
    "keep going",
    "go",
    "go ahead",
    "carry on",
    "proceed",
    "resume",
    "ok",
    "okay",
    "thanks",
    "thank you",
    "hi",
    "hello",
    "test",
    "try again",
    "retry",
];

/// Another agent's words, or Helm's: the whole session isn't the human's.
pub fn is_between_agents(text: &str) -> bool {
    static ISSUE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^Work on T\d+\b").expect("a valid pattern"));
    let text = text.trim_start();
    text.starts_with("<helm-messages>") || ISSUE.is_match(text)
}

/// What the human typed, or `None` when it was nothing that decides
/// anything.
pub fn typed(text: &str) -> Option<String> {
    let mut text = text.to_string();
    // Codex's editor plugins put what's open first and the message last.
    if let Some((_, request)) = text.split_once("## My request for Codex:") {
        text = request.to_string();
    }
    for name in ADDED {
        text = without_block(&text, name);
    }
    text = without_pastes(&text);
    // A command's own words went with its block; what it was given stays.
    let text = text
        .replace("<command-args>", "")
        .replace("</command-args>", "");
    let text = without_images(&text);
    let text = text.trim();
    if text.is_empty() || WRITTEN_BY_APPS.iter().any(|start| text.starts_with(start)) {
        return None;
    }
    // A slash command by itself.
    if text.starts_with('/') && !text.contains(char::is_whitespace) {
        return None;
    }
    let bare = text.trim_end_matches(['.', '!', ' ']).to_lowercase();
    if GO_ON.contains(&bare.as_str()) || bare.chars().all(|c| !c.is_alphanumeric()) {
        return None;
    }
    Some(text.to_string())
}

/// Takes out every `<name …>…</name>`. One that's never closed goes to the
/// end: better to lose a message than to take an app's words for theirs.
fn without_block(text: &str, name: &str) -> String {
    let open = format!("<{name}");
    let close = format!("</{name}>");
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find(&open) {
        let after = &rest[at + open.len()..];
        if !after.starts_with(['>', ' ', '\n']) {
            out.push_str(&rest[..at + open.len()]);
            rest = after;
            continue;
        }
        out.push_str(&rest[..at]);
        rest = match after.find(&close) {
            Some(end) => &after[end + close.len()..],
            None => "",
        };
    }
    out.push_str(rest);
    out
}

/// Pasted text is something they're pointing at, not what they think.
fn without_pastes(text: &str) -> String {
    const OPEN: &str = "<pasted_content";
    if !text.contains(OPEN) {
        return text.to_string();
    }
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find(OPEN) {
        out.push_str(&rest[..at]);
        out.push_str("[pasted text]");
        let after = &rest[at..];
        // Its closing tag carries the same id as its opening one.
        rest = match after.find("</pasted_content") {
            Some(end) => match after[end..].find('>') {
                Some(close) => &after[end + close + 1..],
                None => "",
            },
            None => "",
        };
    }
    out.push_str(rest);
    out
}

fn without_images(text: &str) -> String {
    static IMAGE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\[Image(?: #\d+|: [^\]]*)?\]").expect("a valid pattern"));
    IMAGE.replace_all(text, "").into_owned()
}
