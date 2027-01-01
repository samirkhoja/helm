//! What needs the human's signature, not only a paired phone.
//!
//! Anything that lets an agent past an approval, changes history or shares
//! it carries two signatures made in the phone's Secure Enclave, P-256 and
//! ML-DSA-65, each behind Face ID. Someone who copied the phone's network
//! key could read and chat, but not do these.

use helm_core::swarm::WorkSnapshot;
use helm_core::{ConfigCategory, ConfigOption, ProjectId, SwarmId, ThreadId};
use serde::{Deserialize, Serialize};

use crate::{Bytes, GitRoot, NewSwarm, Settled, Switch};

/// What a signature covers starts with this, so one made for Helm can't pass
/// for anything else.
const SIGNING_DOMAIN: &[u8] = b"helm remote action v1";

/// Something only the human may do, as the phone showed it to them. The
/// host refuses it when what it's about has changed since.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Action {
    /// Lets an agent do what it asked for.
    AllowPermission {
        thread: ThreadId,
        /// Which run of the agent asked (see
        /// [`crate::PermissionInfo::generation`]).
        generation: u64,
        request_id: u64,
        option_id: String,
        /// What the agent asked for, as the human read it.
        title: String,
        /// The tool call it's for, as it was then (see
        /// [`crate::PermissionInfo::digest`]).
        #[serde(default)]
        call: Option<String>,
    },
    /// Changes a setting that can lift approvals, such as the agent's mode.
    SetConfig {
        thread: ThreadId,
        option_id: String,
        value: String,
    },
    /// Merges a worker's changes, if they're still those the human reviewed.
    ApproveMerge {
        swarm: SwarmId,
        handle: String,
        task: u32,
        /// Where they start and what they come to (see [`crate::Review`]).
        work: WorkSnapshot,
    },
    /// Commits what's staged.
    Commit {
        root: GitRoot,
        message: String,
        /// The staged tree the human reviewed (see [`crate::GitStatus::tree`]).
        tree: String,
    },
    /// Commits everything in a folder, if it's still what the human reviewed.
    CommitAll {
        root: GitRoot,
        message: String,
        /// See [`crate::Review::work`].
        work: WorkSnapshot,
    },
    /// Pushes the current branch.
    Push {
        root: GitRoot,
        branch: String,
        /// The commit it's at.
        head: String,
    },
    StartSwarm {
        plan: NewSwarm,
    },
    /// Merges a finished issue, if its work is still what the human reviewed.
    MergeIssue {
        project: ProjectId,
        number: u32,
        /// As in [`Action::ApproveMerge`].
        work: WorkSnapshot,
    },
    /// Lets agents go on without the human in more cases.
    SwitchOn {
        what: Switch,
    },
    /// Lets a board's agents run commands that start like this.
    AllowCommand {
        project: ProjectId,
        command: String,
    },
    /// The same, for a command that Delegate turned down.
    AllowRefused {
        ruling: u64,
        /// The command, as the human read it.
        command: String,
    },
    /// Changes what Delegate goes by when it decides.
    EditRecord {
        id: u32,
        title: String,
        choice: String,
        why: String,
    },
    RemoveRecord {
        id: u32,
        title: String,
    },
    SettleRecords {
        how: Settled,
    },
}

impl Action {
    /// What this does, in a few words: for the Face ID prompt and the
    /// host's log. It never holds a message or a goal, which may be long.
    pub fn describe(&self) -> String {
        match self {
            Action::AllowPermission { title, .. } => {
                format!("Allow: {}", one_line(title, 120))
            }
            Action::SetConfig {
                option_id, value, ..
            } => format!("Set {} to {}", one_line(option_id, 40), one_line(value, 60)),
            Action::ApproveMerge { handle, task, .. } => {
                format!("Merge @{}'s T{task}", one_line(handle, 40))
            }
            Action::Commit { .. } => "Commit the staged changes".into(),
            Action::CommitAll { .. } => "Commit all changes".into(),
            Action::Push { branch, .. } => format!("Push {}", one_line(branch, 80)),
            Action::StartSwarm { .. } => "Start a swarm".into(),
            Action::MergeIssue { number, .. } => format!("Merge T{number}"),
            Action::SwitchOn { what } => format!("Switch on {}", what.label()),
            Action::AllowCommand { command, .. } | Action::AllowRefused { command, .. } => {
                format!("Always allow: {}", one_line(command, 120))
            }
            Action::EditRecord { title, .. } => {
                format!("Change what Delegate knows: {}", one_line(title, 80))
            }
            Action::RemoveRecord { title, .. } => {
                format!("Have Delegate forget: {}", one_line(title, 80))
            }
            Action::SettleRecords { .. } => "Settle what Delegate knows".into(),
        }
    }

    /// The thread it's about, if it's about one.
    pub fn thread(&self) -> Option<ThreadId> {
        match self {
            Action::AllowPermission { thread, .. }
            | Action::SetConfig { thread, .. }
            | Action::Commit {
                root: GitRoot::Thread { id: thread },
                ..
            }
            | Action::Push {
                root: GitRoot::Thread { id: thread },
                ..
            } => Some(*thread),
            _ => None,
        }
    }

    /// The project it's about, when it names one.
    pub fn project(&self) -> Option<ProjectId> {
        match self {
            Action::StartSwarm { plan } => Some(plan.project),
            Action::MergeIssue { project, .. }
            | Action::AllowCommand { project, .. }
            | Action::SwitchOn {
                what: Switch::Auto { project } | Switch::BoardDelegate { project },
            } => Some(*project),
            Action::Commit {
                root: GitRoot::Project { id },
                ..
            }
            | Action::Push {
                root: GitRoot::Project { id },
                ..
            } => Some(*id),
            _ => None,
        }
    }
}

fn one_line(text: &str, limit: usize) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= limit {
        return line;
    }
    let cut: String = line.chars().take(limit).collect();
    format!("{cut}…")
}

/// Whether changing this setting needs a signature. Only the model and how
/// it thinks don't: a mode can let an agent work without asking, and so
/// could a setting Helm doesn't know.
pub fn needs_signature(option: &ConfigOption) -> bool {
    !matches!(
        option.category,
        Some(ConfigCategory::Model | ConfigCategory::ModelConfig | ConfigCategory::ThoughtLevel)
    )
}

/// An [`Action`] with the human's signatures.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Signed {
    /// The action as JSON. The signatures cover these exact bytes.
    pub action: String,
    /// Goes up with each signed action on a connection, so none runs twice.
    pub counter: u64,
    /// P-256 with SHA-256, DER encoded.
    pub p256: Bytes,
    /// ML-DSA-65.
    pub mldsa: Bytes,
}

/// The bytes both signatures cover: which phone tells which computer to do
/// what, on which connection (`nonce` is new for each), and in what order.
pub fn signing_bytes(
    host: &[u8; 32],
    device: &[u8; 32],
    nonce: &[u8],
    counter: u64,
    action: &str,
) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(SIGNING_DOMAIN.len() + 96 + nonce.len() + action.len());
    for part in [SIGNING_DOMAIN, host, device, nonce, action.as_bytes()] {
        bytes.extend((part.len() as u64).to_be_bytes());
        bytes.extend(part);
    }
    bytes.extend(counter.to_be_bytes());
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_part_changes_what_is_signed() {
        let (host, device) = ([1; 32], [2; 32]);
        let base = signing_bytes(&host, &device, b"nonce", 1, "{}");
        for other in [
            signing_bytes(&device, &host, b"nonce", 1, "{}"),
            signing_bytes(&host, &device, b"other", 1, "{}"),
            signing_bytes(&host, &device, b"nonce", 2, "{}"),
            signing_bytes(&host, &device, b"nonce", 1, "{ }"),
            // Moving a byte from one part to the next isn't the same.
            signing_bytes(&host, &device, b"nonce{", 1, "}"),
        ] {
            assert_ne!(base, other);
        }
    }

    #[test]
    fn only_the_model_and_its_thinking_change_without_a_signature() {
        let option = |category| ConfigOption {
            id: "x".into(),
            name: "X".into(),
            description: None,
            category,
            kind: helm_core::ConfigKind::Boolean { current: false },
        };
        for free in [
            ConfigCategory::Model,
            ConfigCategory::ModelConfig,
            ConfigCategory::ThoughtLevel,
        ] {
            assert!(!needs_signature(&option(Some(free))));
        }
        assert!(needs_signature(&option(Some(ConfigCategory::Mode))));
        assert!(needs_signature(&option(Some(ConfigCategory::Other(
            "approvals".into()
        )))));
        assert!(needs_signature(&option(None)));
    }

    #[test]
    fn descriptions_are_one_short_line() {
        let action = Action::AllowPermission {
            thread: ThreadId::new(),
            generation: 1,
            request_id: 1,
            option_id: "allow".into(),
            title: format!("Run\n  {}", "x".repeat(400)),
            call: None,
        };
        let text = action.describe();
        assert!(text.starts_with("Allow: Run xxx") && text.ends_with('…'));
        assert!(!text.contains('\n') && text.chars().count() < 140);
    }
}
