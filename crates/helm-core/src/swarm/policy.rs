//! The permission policy for swarm agents.
//!
//! A swarm can have many agents asking at once, so Helm answers the routine
//! requests itself and asks the human only about the rest:
//!
//! | Request | Decision |
//! |---|---|
//! | read, search, think, fetch | allow |
//! | edit, delete, move inside the agent's own folder | allow |
//! | edit, delete, move anywhere else, or with no location | ask |
//! | run a command | ask |
//! | Helm's own tools | allow |
//! | anything else | ask |
//!
//! Solo threads don't use the policy: every request goes to the human, except
//! for the architecture tools ([`is_arch_tool`]), which only write Helm's own
//! files.

use std::path::{Component, Path, PathBuf};

use crate::ToolKind;

use super::tools::TOOL_NAMES;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PolicyDecision {
    Allow,
    Ask,
}

pub struct PolicyInput<'a> {
    pub kind: ToolKind,
    /// The tool call's title, which names MCP tools.
    pub title: &'a str,
    /// Paths the tool call touches, absolute or relative to `worktree`.
    pub locations: &'a [PathBuf],
    /// The folder the agent works in.
    pub worktree: &'a Path,
}

pub fn decide(input: &PolicyInput<'_>) -> PolicyDecision {
    match input.kind {
        ToolKind::Read | ToolKind::Search | ToolKind::Think | ToolKind::Fetch => {
            PolicyDecision::Allow
        }
        ToolKind::Edit | ToolKind::Delete | ToolKind::Move => {
            let inside = !input.locations.is_empty()
                && input
                    .locations
                    .iter()
                    .all(|path| is_within(input.worktree, path));
            if inside {
                PolicyDecision::Allow
            } else {
                PolicyDecision::Ask
            }
        }
        ToolKind::Execute | ToolKind::SwitchMode => PolicyDecision::Ask,
        ToolKind::Other if is_helm_tool(input.title) => PolicyDecision::Allow,
        ToolKind::Other => PolicyDecision::Ask,
    }
}

/// Whether a tool call's title names one of Helm's own tools.
pub fn is_helm_tool(title: &str) -> bool {
    names_tool(title, TOOL_NAMES)
        || is_arch_tool(title)
        || names_tool(title, crate::board::TOOL_NAMES)
}

/// Whether a tool call's title names one of the architecture tools.
pub fn is_arch_tool(title: &str) -> bool {
    names_tool(title, crate::arch::TOOL_NAMES)
}

/// Whether a title is a tool's name and nothing else. A command that only
/// mentions one isn't.
pub(crate) fn is_bare_name(title: &str) -> bool {
    let title = title.trim();
    title
        .strip_prefix("helm: ")
        .unwrap_or(title)
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '/' | '-'))
}

/// Whether a title names one of `tools`: `helm` as the server name, then a
/// separator, then the tool's exact name, as harnesses show them
/// (`mcp__helm__task_list`, `helm.task_list`, `helm/task_list`,
/// `helm: task_list`). Another server whose name merely contains "helm", or a
/// tool whose name starts like Helm's, doesn't count.
pub(crate) fn names_tool(title: &str, tools: &[&str]) -> bool {
    const SEPARATORS: &[&str] = &["__", "::", ": ", " - ", ".", "/", ":", " "];
    let lower = title.to_ascii_lowercase();
    lower.match_indices("helm").any(|(at, _)| {
        // "helm" must be a whole name: not "overhelm" or "helmet".
        let before = lower[..at].chars().next_back();
        if before.is_some_and(|c| c.is_ascii_alphanumeric() || c == '-') {
            return false;
        }
        let rest = &lower[at + "helm".len()..];
        SEPARATORS.iter().any(|separator| {
            let Some(after) = rest.strip_prefix(separator) else {
                return false;
            };
            tools.iter().any(|name| {
                after.strip_prefix(name).is_some_and(|tail| {
                    !tail
                        .chars()
                        .next()
                        .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
                })
            })
        })
    })
}

/// Whether `path` stays inside `root` once `.` and `..` are resolved, without
/// touching the file system (paths may not exist yet).
pub fn is_within(root: &Path, path: &Path) -> bool {
    let root = normalize(root);
    let path = if path.is_absolute() {
        normalize(path)
    } else {
        normalize(&root.join(path))
    };
    path.starts_with(&root)
}

fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}
