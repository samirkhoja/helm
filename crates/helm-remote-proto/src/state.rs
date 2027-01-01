//! What the host shows a device: its lists, what waits on the human, a
//! thread's state and a folder's changes.

use helm_core::swarm::{AgentPhase, SwarmKind, SwarmRole, SwarmState, WorkSnapshot};
use helm_core::{
    ConfigOption, PermissionRequest, ProjectId, SwarmId, ThreadId, ThreadStatus, ToolCall,
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Overview {
    pub projects: Vec<ProjectInfo>,
    /// In the order the sidebar shows them.
    pub threads: Vec<ThreadInfo>,
    pub swarms: Vec<SwarmInfo>,
    pub waiting: Vec<WaitingItem>,
    /// The boards that were looked at once. A host without boards sends none,
    /// and no [`crate::DelegateInfo`] either.
    pub boards: Vec<crate::BoardInfo>,
    pub delegate: Option<crate::DelegateInfo>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectInfo {
    pub id: ProjectId,
    pub name: String,
    /// Its folder, with the home folder as `~`. Only to show.
    pub path: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadInfo {
    pub id: ThreadId,
    pub project: ProjectId,
    pub title: String,
    /// Its agent's id and name.
    pub harness: String,
    pub harness_name: String,
    pub status: ThreadStatus,
    /// What it's doing right now, such as "Edit src/a.rs", while it runs.
    #[serde(default)]
    pub doing: Option<String>,
    /// When the turn under way started, in ms since 1970.
    #[serde(default)]
    pub turn_since: Option<i64>,
    /// It finished work the human hasn't looked at.
    pub unread: bool,
    /// When something last happened in it, in ms since 1970.
    pub updated_at: i64,
    /// Which agent of which swarm it is.
    pub swarm: Option<SwarmSeat>,
    /// The issue it's for, on its project's board.
    #[serde(default)]
    pub issue: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwarmSeat {
    pub swarm: SwarmId,
    pub handle: String,
    pub role: SwarmRole,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwarmInfo {
    pub id: SwarmId,
    pub project: ProjectId,
    pub title: String,
    pub kind: SwarmKind,
    pub state: SwarmState,
    /// Tasks done, and tasks in all.
    pub done: u32,
    pub total: u32,
    pub agents: Vec<SwarmAgentInfo>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwarmAgentInfo {
    pub handle: String,
    pub role: SwarmRole,
    pub thread: ThreadId,
    pub phase: AgentPhase,
}

/// Something only the human can move along.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WaitingItem {
    Permission(Box<PermissionInfo>),
    /// The agent needs a sign-in, which happens on the computer.
    SignIn {
        thread: ThreadId,
        title: String,
        harness: String,
    },
    PausedSwarm {
        swarm: SwarmId,
        title: String,
        reason: String,
    },
    Merge {
        swarm: SwarmId,
        /// The swarm's title.
        title: String,
        handle: String,
        task: u32,
        task_title: String,
        /// The branch it goes into.
        into: String,
        /// The worker's thread, whose changes can be reviewed.
        thread: Option<ThreadId>,
        /// It's merging now.
        merging: bool,
    },
    /// An agent in a swarm wrote to the human.
    Message {
        swarm: SwarmId,
        /// The swarm's title.
        title: String,
        seq: u64,
        from: String,
        text: String,
        at: i64,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PermissionInfo {
    pub thread: ThreadId,
    pub title: String,
    pub harness: String,
    /// Which run of the agent asked: request ids start over with each.
    pub generation: u64,
    pub request: PermissionRequest,
    /// The tool call it's for: its input, and any change it makes to a file.
    /// Long parts are cut and say so.
    pub call: Option<ToolCall>,
    /// A hash of that call before anything was cut. Allowing the request
    /// names it, so what runs is what the human was asked about.
    pub digest: Option<String>,
    /// When it asked, in ms since 1970.
    pub since: i64,
}

/// A thread's state besides its transcript.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ThreadState {
    pub info: ThreadInfo,
    /// Permission requests waiting in it, oldest first.
    pub permissions: Vec<PermissionInfo>,
    /// The agent's settings, when the transcript doesn't have them yet.
    pub config: Vec<ConfigOption>,
    /// Prompts waiting for a turn.
    pub queued: u32,
    /// The agent being downloaded before this can start.
    pub installing: Option<String>,
}

/// An agent that can start.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessInfo {
    pub id: String,
    pub name: String,
    /// New threads start with it unless told otherwise.
    pub default: bool,
    /// Why it can't start yet, or what happens first.
    pub note: Option<String>,
    pub ready: bool,
    pub models: Vec<ModelInfo>,
    /// The model it starts on.
    pub model: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelInfo {
    pub value: String,
    pub name: String,
    pub description: Option<String>,
    pub reasoning: Vec<Choice>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Choice {
    pub value: String,
    pub name: String,
}

/// A swarm to start.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewSwarm {
    pub project: ProjectId,
    pub kind: SwarmKind,
    pub goal: String,
    /// The lead (orchestrated), or each peer.
    pub agents: Vec<AgentChoice>,
    /// What workers run on; without it, the lead picks.
    #[serde(default)]
    pub workers: Option<AgentChoice>,
    pub max_workers: u32,
    /// Ask before each merge, rather than letting the lead merge.
    pub ask_before_merge: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentChoice {
    pub harness: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub reasoning: Option<String>,
}

/// A folder whose changes to look at. Never a path: the host knows which
/// folder each of its projects and threads works in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum GitRoot {
    Project { id: ProjectId },
    Thread { id: ThreadId },
}

/// What merging a worker's branch, or committing a folder's changes, would
/// bring in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Review {
    /// A signed approval names this, so it brings in what the human reviewed
    /// or nothing.
    pub work: WorkSnapshot,
    /// The files that change, as staged changes.
    pub files: Vec<GitFile>,
    /// There were too many files to send; this many are missing.
    pub omitted: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffSide {
    Staged,
    Unstaged,
    Untracked,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GitStatus {
    /// `None` when not on a branch.
    pub branch: Option<String>,
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    /// The commit checked out.
    pub head: Option<String>,
    /// What a commit would record now. A signed commit names it, so it
    /// commits what the human reviewed or nothing.
    pub tree: Option<String>,
    pub files: Vec<GitFile>,
    /// There were too many files to send; this many are missing.
    pub omitted: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GitFile {
    pub path: String,
    /// The old path of a rename.
    pub old_path: Option<String>,
    /// The staged change as git's letter for it, such as "M".
    pub staged: Option<String>,
    pub unstaged: Option<String>,
    pub untracked: bool,
    pub conflicted: bool,
    /// Lines added and removed; none for binary files.
    pub staged_lines: Option<(u64, u64)>,
    pub unstaged_lines: Option<(u64, u64)>,
}
