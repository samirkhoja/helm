//! Xcode's own tools for agents. Xcode 26.3 and later ship a tool server for
//! coding agents, reached through `xcrun mcpbridge`: building, testing, build
//! logs, SwiftUI previews and documentation, kept up to date by Apple. Helm
//! hands it to agents working in a folder that holds an Xcode project, a
//! workspace or a Swift package. Xcode asks the user to allow each agent the
//! first time one connects.

use std::path::Path;
use std::sync::OnceLock;

/// The command that runs Xcode's tool server.
pub const TOOLS_COMMAND: &str = crate::XCRUN;
pub const TOOLS_ARGS: &[&str] = &["mcpbridge"];

/// Folders not worth looking inside for a project.
const SKIP: &[&str] = &[
    "node_modules",
    "Pods",
    "DerivedData",
    "build",
    "target",
    "vendor",
];

static AVAILABLE: OnceLock<bool> = OnceLock::new();

/// Whether this Mac's Xcode has the tool server. Blocking the first time
/// (it asks `xcrun`), then remembered.
pub fn tools_available() -> bool {
    *AVAILABLE.get_or_init(|| crate::xcrun_finds("mcpbridge"))
}

/// [`tools_available`] without blocking: `None` until it has been checked.
pub fn tools_known() -> Option<bool> {
    AVAILABLE.get().copied()
}

/// Whether an agent working in `root` gets Xcode's tools: this Mac has
/// them and `root` holds an Xcode project. The tools act on the project
/// open in Xcode, normally the main checkout, so an agent in another git
/// worktree (a swarm worker's) doesn't get them. Blocking.
pub fn tools_for(root: &Path) -> bool {
    // The cheap, remembered check first.
    tools_available() && !is_linked_worktree(root) && is_xcode_project(root)
}

/// Whether `root` is a git worktree other than the main one (its `.git` is
/// a file pointing at the main repository).
fn is_linked_worktree(root: &Path) -> bool {
    root.join(".git").is_file()
}

/// Whether `root`, or a folder directly inside it, holds an Xcode project, a
/// workspace or a Swift package (an app often keeps its project in `ios/`).
pub fn is_xcode_project(root: &Path) -> bool {
    holds_project(root)
        || std::fs::read_dir(root).is_ok_and(|entries| {
            entries.flatten().take(500).any(|entry| {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                entry.file_type().is_ok_and(|kind| kind.is_dir())
                    && !name.starts_with('.')
                    && !SKIP.contains(&name.as_ref())
                    && !is_project_name(&name)
                    && holds_project(&entry.path())
            })
        })
}

fn holds_project(dir: &Path) -> bool {
    std::fs::read_dir(dir).is_ok_and(|entries| {
        entries
            .flatten()
            .any(|entry| is_project_name(&entry.file_name().to_string_lossy()))
    })
}

fn is_project_name(name: &str) -> bool {
    name.ends_with(".xcodeproj") || name.ends_with(".xcworkspace") || name == "Package.swift"
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(entries: &[&str]) -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        for entry in entries {
            let path = root.path().join(entry);
            if entry.ends_with('/') {
                std::fs::create_dir_all(&path).unwrap();
            } else {
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, "").unwrap();
            }
        }
        root
    }

    #[test]
    fn finds_projects_workspaces_and_packages_at_the_top() {
        assert!(is_xcode_project(folder(&["App.xcodeproj/"]).path()));
        assert!(is_xcode_project(folder(&["App.xcworkspace/"]).path()));
        assert!(is_xcode_project(folder(&["Package.swift"]).path()));
    }

    #[test]
    fn finds_a_project_one_folder_down() {
        assert!(is_xcode_project(
            folder(&["ios/App.xcodeproj/", "package.json"]).path()
        ));
    }

    #[test]
    fn leaves_out_other_worktrees() {
        let worktree = folder(&["App.xcodeproj/", ".git"]);
        assert!(!is_linked_worktree(folder(&[".git/"]).path()));
        assert!(is_linked_worktree(worktree.path()));
    }

    #[test]
    fn ignores_other_folders() {
        assert!(!is_xcode_project(
            folder(&["src/main.rs", "Cargo.toml"]).path()
        ));
        // Too deep, hidden, or a dependency: not this folder's project.
        assert!(!is_xcode_project(folder(&["a/b/App.xcodeproj/"]).path()));
        assert!(!is_xcode_project(folder(&[".build/App.xcodeproj/"]).path()));
        assert!(!is_xcode_project(
            folder(&["node_modules/x/Package.swift", "node_modules/Package.swift"]).path()
        ));
    }
}
