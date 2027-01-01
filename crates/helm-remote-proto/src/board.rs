//! What a device sees of the projects' boards, and of Delegate: what it knows
//! of how the human decides, and what it decided for them.
//!
//! The lists hold a line for each issue. The rest of one is asked for when
//! it's opened, and again when its [`IssueInfo::version`] changed.

use helm_core::{ProjectId, ThreadId};
use serde::{Deserialize, Serialize};

use crate::AgentChoice;

/// A project's board.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoardInfo {
    pub project: ProjectId,
    /// Why nothing starts; `None` while it runs.
    pub paused: Option<String>,
    pub agents: Vec<SeatInfo>,
    /// Agents decide for themselves which commands are safe.
    pub auto: bool,
    /// Commands they may run without asking.
    pub commands: Vec<String>,
    /// Whether what they ask is decided for the human first. `None` while
    /// Delegate knows nothing to go by.
    pub delegating: Option<bool>,
    /// Those of a column in its order, one column after the other.
    pub issues: Vec<IssueInfo>,
    /// Merged issues that were left out.
    pub omitted: u32,
}

/// A place for an agent on a board, and who's in it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeatInfo {
    pub handle: String,
    pub harness: String,
    pub harness_name: String,
    pub model: Option<String>,
    pub reasoning: Option<String>,
    /// The issue it's on.
    pub issue: Option<u32>,
}

/// An agent for a place on a board.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeatPick {
    /// The place it had, as [`SeatInfo::handle`] says. `None` for a new one.
    #[serde(default)]
    pub handle: Option<String>,
    pub agent: AgentChoice,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IssueColumn {
    ToDo,
    InProgress,
    ToMerge,
    Done,
}

/// What an issue's line is about, for its color.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IssueTone {
    Quiet,
    Working,
    /// It waits for the human to answer or help.
    NeedsYou,
    /// Finished, for the human to look at and merge.
    ToMerge,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueInfo {
    pub number: u32,
    pub title: String,
    pub column: IssueColumn,
    pub tone: IssueTone,
    /// Where it stands, in a line. Empty when its column says it all.
    pub line: String,
    /// It can't go on without the human. An agent's request to run something
    /// is a [`crate::WaitingItem`] instead.
    pub waits: bool,
    /// The thread its agent works in, once it has started.
    pub thread: Option<ThreadId>,
    /// When it was merged, in ms since 1970.
    pub finished_at: Option<i64>,
    /// Another number once something in its [`IssueDetail`] changed.
    pub version: u64,
}

/// Something the human can do about an issue that takes no signature.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IssueStep {
    /// Sets it aside.
    Later,
    /// Puts it back in line.
    Ready,
    /// Puts it before the others.
    Next,
    /// Stops its agent, and sets it aside.
    Stop,
    /// Has a stuck one go on, with what the human says about it.
    GoOn,
    /// Sends finished work back, with what to change.
    SendBack,
    /// Takes it off the board.
    Cancel,
}

/// One issue in full.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueDetail {
    pub project: ProjectId,
    pub number: u32,
    /// As in its [`IssueInfo`] when this was put together.
    pub version: u64,
    pub title: String,
    /// What was asked for, in Markdown.
    pub detail: String,
    /// Who wrote it, when that's someone on GitHub.
    pub author: Option<String>,
    /// What was chosen for its agent to run on, and that in words. `None`
    /// when it's left to the board.
    #[serde(default)]
    pub agent: Option<AgentChoice>,
    #[serde(default)]
    pub runs_on: Option<String>,
    /// Where it stands, as a title.
    pub stands: String,
    pub tone: IssueTone,
    pub thread: Option<ThreadId>,
    /// What can be done about it now.
    pub steps: Vec<IssueStep>,
    /// It hasn't started, so what it asks for can be changed.
    pub can_edit: bool,
    /// It can be looked at and merged. False while it's being merged.
    pub can_merge: bool,
    pub questions: Vec<QuestionInfo>,
    /// Why it can't go on without the human.
    pub stuck: Option<String>,
    /// What its agent did, in Markdown, and how that was checked.
    pub summary: Option<String>,
    pub tested: Option<String>,
    /// What Delegate made of the finished work.
    pub looked: Option<LookedInfo>,
    /// How the last merge went, when it didn't.
    pub merge_error: Option<String>,
    /// The branch it goes into.
    pub into: Option<String>,
    /// What was decided for the human about it, the latest first.
    pub rulings: Vec<RulingInfo>,
    /// What happened so far, in order.
    pub history: Vec<HistoryLine>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LookedInfo {
    /// It found the work good; otherwise it left it to the human.
    pub good: bool,
    pub why: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryLine {
    pub at: i64,
    /// Who, or what happened, such as "Asked, and you answered".
    pub by: String,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OptionInfo {
    pub label: String,
    pub detail: String,
}

/// A question that's open.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionInfo {
    pub id: u64,
    pub text: String,
    pub options: Vec<OptionInfo>,
    /// Its agent says it would be hard to undo.
    pub hard_to_undo: bool,
    /// Delegate has it, and may answer first.
    pub being_decided: bool,
    /// Why Delegate left it to the human.
    pub left: Option<String>,
    /// The option the human would likely pick, by its place.
    pub likely: Option<u32>,
}

/// What a decision was about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RulingAbout {
    Question,
    Command,
    Review,
}

/// How the human can change a decision.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RulingChange {
    /// Another option, or their own words.
    Answer,
    /// Commands like it wait for them from now on.
    AskMe,
    /// Commands like it run without asking from now on. That takes a
    /// signature: see [`crate::Action::AllowRefused`].
    Allow,
    /// The work comes to them as it was.
    TakeAsItWas,
}

/// Something Delegate decided for the human, or left to them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RulingInfo {
    pub id: u64,
    pub at: i64,
    pub project: ProjectId,
    /// The project's name.
    pub place: String,
    pub issue: u32,
    pub issue_title: String,
    pub about: RulingAbout,
    /// The question, the command, or the issue's title.
    pub text: String,
    /// A question's options, and the one that was picked.
    pub options: Vec<OptionInfo>,
    pub picked: Option<u32>,
    /// What was decided, in a few words.
    pub outcome: String,
    /// What finished work was sent back with.
    pub points: Vec<String>,
    pub why: String,
    /// It was left to the human.
    pub passed: bool,
    /// It wasn't at work yet: the human decided with this beside them.
    pub only_suggested: bool,
    /// What the human wanted instead.
    pub changed_to: Option<String>,
    /// How it can still be changed.
    pub change: Option<RulingChange>,
    /// The records it goes by that are still there.
    pub records: Vec<RecordRef>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordRef {
    pub id: u32,
    pub title: String,
}

/// Delegate as a whole.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DelegateInfo {
    /// It decides; otherwise it only says what the human would likely pick.
    pub on: bool,
    /// How many records it has to go by. Without any it can't be switched on.
    pub records: u32,
    /// Records that don't go together, for the human to settle.
    pub conflicts: u32,
    /// What it's doing, when it's still learning or being tried.
    pub busy: Option<String>,
    /// How it did when it was tried on questions the human had answered.
    pub score: Option<ScoreInfo>,
    /// Another number once there's something new in [`RulingInfo`]s or
    /// [`RecordInfo`]s.
    pub version: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScoreInfo {
    /// It chose as they had, would have asked, or chose something else.
    pub agreed: u32,
    pub asked: u32,
    pub wrong: u32,
}

/// One thing it knows about how the human decides.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordInfo {
    pub id: u32,
    pub title: String,
    pub choice: String,
    pub why: String,
    /// How they like things done anywhere; otherwise what they chose once.
    pub principle: bool,
    /// The project it holds in, by name. `None` when it's all of them.
    pub place: Option<String>,
    pub at: i64,
    /// The human wrote or changed it.
    pub by_human: bool,
    /// How often they showed it.
    pub times: u32,
    /// It doesn't go with another one.
    pub conflicts: bool,
}

/// A record with where it comes from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordDetail {
    pub record: RecordInfo,
    /// Those it doesn't go with.
    pub conflicts: Vec<RecordInfo>,
    /// The latest of the moments it comes from.
    pub evidence: Vec<HistoryLine>,
}

/// What a switch is for. On, it lets agents go on without the human, and
/// takes a signature: see [`crate::Action::SwitchOn`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Switch {
    /// A board's agents decide which commands are safe.
    Auto { project: ProjectId },
    /// Delegate decides what they ask, on one board.
    BoardDelegate { project: ProjectId },
    /// Delegate decides, on every board that lets it.
    Delegate,
}

impl Switch {
    pub fn label(self) -> &'static str {
        match self {
            Switch::Auto { .. } => "Auto on a board",
            Switch::BoardDelegate { .. } => "Delegate on a board",
            Switch::Delegate => "Delegate",
        }
    }
}

/// What becomes of two records that don't go together.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Settled {
    Keep { keep: u32, drop: u32 },
    Both { one: u32, other: u32 },
}
