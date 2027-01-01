//! The boards and Delegate, as the app draws them, and what it can ask for.
//!
//! What lets agents go on without the human takes Face ID, as everywhere:
//! those calls say so.

use helm_remote_proto as proto;
use helm_remote_proto::{Action, Request, Response};

use crate::client::{AgentPick, HelmClient, id, unexpected};
use crate::diff::{DiffLine, patch_lines};
use crate::markdown::{Block, markdown};
use crate::pairing::ClientError;
use crate::view::{Review, Work, review};

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct BoardRow {
    pub project: String,
    pub running: bool,
    /// What goes on, or why nothing does.
    pub line: String,
    pub agents: Vec<Seat>,
    /// Agents decide for themselves which commands are safe.
    pub auto: bool,
    pub commands: Vec<String>,
    /// Whether what they ask is decided for the human first. `None` while
    /// there's nothing to go by.
    pub delegating: Option<bool>,
    pub issues: Vec<IssueRow>,
    /// Merged issues that aren't in the list.
    pub omitted: u32,
}

/// A place for an agent on a board.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct Seat {
    pub handle: String,
    pub harness: String,
    pub harness_name: String,
    pub model: Option<String>,
    pub reasoning: Option<String>,
    /// The issue it's on.
    pub issue: Option<u32>,
}

/// An agent for one: the place it had, or a new one.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct SeatForm {
    pub handle: Option<String>,
    pub agent: AgentPick,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum IssueColumn {
    ToDo,
    InProgress,
    ToMerge,
    Done,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum IssueTone {
    Quiet,
    Working,
    NeedsYou,
    ToMerge,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct IssueRow {
    pub number: u32,
    pub title: String,
    pub column: IssueColumn,
    pub tone: IssueTone,
    /// Where it stands; empty when its column says it all.
    pub line: String,
    /// It can't go on without the human.
    pub waits: bool,
    pub thread: Option<String>,
    /// When it was merged, in ms since 1970.
    pub finished_at: Option<i64>,
    /// Another number once there's something new in its [`IssueView`].
    pub version: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum IssueStep {
    Later,
    Ready,
    Next,
    Stop,
    GoOn,
    SendBack,
    Cancel,
}

/// One issue in full.
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct IssueView {
    pub project: String,
    pub number: u32,
    pub version: u64,
    pub title: String,
    /// What was asked for, to read and to change.
    pub detail: Vec<Block>,
    pub detail_text: String,
    /// Who wrote it, when that's someone on GitHub.
    pub author: Option<String>,
    /// What was chosen for its agent to run on, to change and to read. `None`
    /// when it's left to the board.
    pub agent: Option<AgentPick>,
    pub runs_on: Option<String>,
    pub stands: String,
    pub tone: IssueTone,
    pub thread: Option<String>,
    pub steps: Vec<IssueStep>,
    pub can_edit: bool,
    pub can_merge: bool,
    pub questions: Vec<Question>,
    pub stuck: Option<String>,
    pub summary: Vec<Block>,
    pub tested: Vec<Block>,
    pub looked: Option<Looked>,
    pub merge_error: Option<String>,
    /// The branch it goes into.
    pub into: Option<String>,
    pub rulings: Vec<Ruling>,
    pub history: Vec<Happened>,
}

/// What Delegate made of finished work.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct Looked {
    pub good: bool,
    pub why: String,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct Happened {
    pub at: i64,
    pub by: String,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct Offer {
    pub label: String,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct Question {
    pub id: u64,
    pub text: String,
    pub options: Vec<Offer>,
    pub hard_to_undo: bool,
    /// Delegate has it, and may answer first.
    pub being_decided: bool,
    /// Why it was left to the human.
    pub left: Option<String>,
    /// The option they'd likely pick, by its place.
    pub likely: Option<u32>,
}

/// An issue to add.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct IssueForm {
    pub project: String,
    pub title: String,
    pub detail: String,
    pub later: bool,
    /// What its agent runs on. `None` leaves that to the board.
    pub agent: Option<AgentPick>,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct DelegateRow {
    pub on: bool,
    pub records: u32,
    pub conflicts: u32,
    /// What it's doing, while it still learns or is tried.
    pub busy: Option<String>,
    pub score: Option<Score>,
    /// Another number once there's something new in what it decided or knows.
    pub version: u64,
}

/// How it did on questions the human had answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Record)]
pub struct Score {
    pub agreed: u32,
    pub asked: u32,
    pub wrong: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum RulingAbout {
    Question,
    Command,
    Review,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum RulingChange {
    Answer,
    AskMe,
    /// Takes Face ID.
    Allow,
    TakeAsItWas,
}

/// Something that was decided for the human, or left to them.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct Ruling {
    pub id: u64,
    pub at: i64,
    pub project: String,
    pub place: String,
    pub issue: u32,
    pub issue_title: String,
    pub about: RulingAbout,
    pub text: String,
    pub options: Vec<Offer>,
    pub picked: Option<u32>,
    pub outcome: String,
    pub points: Vec<String>,
    pub why: String,
    pub passed: bool,
    pub only_suggested: bool,
    pub changed_to: Option<String>,
    pub change: Option<RulingChange>,
    pub records: Vec<RecordName>,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct RecordName {
    pub id: u32,
    pub title: String,
}

/// One thing Delegate knows about how the human decides.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct KnownRecord {
    pub id: u32,
    pub title: String,
    pub choice: String,
    pub why: String,
    pub principle: bool,
    /// The project it holds in; all of them without one.
    pub place: Option<String>,
    pub at: i64,
    pub by_human: bool,
    pub times: u32,
    pub conflicts: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct RecordView {
    pub record: KnownRecord,
    /// Those it doesn't go with.
    pub conflicts: Vec<KnownRecord>,
    /// The moments it comes from.
    pub evidence: Vec<Happened>,
}

/// Something that lets agents go on without the human.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum Switch {
    Auto { project: String },
    BoardDelegate { project: String },
    Delegate,
}

impl Switch {
    fn sent(&self) -> Result<proto::Switch, ClientError> {
        Ok(match self {
            Switch::Auto { project } => proto::Switch::Auto {
                project: id(project)?,
            },
            Switch::BoardDelegate { project } => proto::Switch::BoardDelegate {
                project: id(project)?,
            },
            Switch::Delegate => proto::Switch::Delegate,
        })
    }
}

pub(crate) fn board_row(info: &proto::BoardInfo, threads: &[proto::ThreadInfo]) -> BoardRow {
    let working = info
        .agents
        .iter()
        .filter(|seat| seat.issue.is_some())
        .count();
    let count = |count: usize| match count {
        1 => "1 agent".to_string(),
        count => format!("{count} agents"),
    };
    let waiting = info.agents.len() - working;
    BoardRow {
        project: info.project.to_string(),
        running: info.paused.is_none(),
        line: match &info.paused {
            Some(why) => why.clone(),
            None if working == 0 => format!("{} waiting for an issue", count(waiting)),
            None if waiting == 0 => format!("{} working", count(working)),
            None => format!("{} working, {waiting} waiting", count(working)),
        },
        agents: info
            .agents
            .iter()
            .map(|seat| Seat {
                handle: seat.handle.clone(),
                harness: seat.harness.clone(),
                harness_name: seat.harness_name.clone(),
                model: seat.model.clone(),
                reasoning: seat.reasoning.clone(),
                issue: seat.issue,
            })
            .collect(),
        auto: info.auto,
        commands: info.commands.clone(),
        delegating: info.delegating,
        issues: info
            .issues
            .iter()
            .map(|issue| issue_row(issue, threads))
            .collect(),
        omitted: info.omitted,
    }
}

fn issue_row(info: &proto::IssueInfo, threads: &[proto::ThreadInfo]) -> IssueRow {
    // What its agent is doing comes with the threads.
    let doing = info
        .thread
        .filter(|_| info.tone == proto::IssueTone::Working)
        .and_then(|thread| threads.iter().find(|info| info.id == thread))
        .and_then(|thread| thread.doing.clone());
    IssueRow {
        number: info.number,
        title: info.title.clone(),
        column: match info.column {
            proto::IssueColumn::ToDo => IssueColumn::ToDo,
            proto::IssueColumn::InProgress => IssueColumn::InProgress,
            proto::IssueColumn::ToMerge => IssueColumn::ToMerge,
            proto::IssueColumn::Done => IssueColumn::Done,
        },
        tone: tone(info.tone),
        line: doing.unwrap_or_else(|| info.line.clone()),
        waits: info.waits,
        thread: info.thread.map(|thread| thread.to_string()),
        finished_at: info.finished_at,
        version: info.version,
    }
}

fn tone(tone: proto::IssueTone) -> IssueTone {
    match tone {
        proto::IssueTone::Quiet => IssueTone::Quiet,
        proto::IssueTone::Working => IssueTone::Working,
        proto::IssueTone::NeedsYou => IssueTone::NeedsYou,
        proto::IssueTone::ToMerge => IssueTone::ToMerge,
    }
}

pub(crate) fn delegate_row(info: &proto::DelegateInfo) -> DelegateRow {
    DelegateRow {
        on: info.on,
        records: info.records,
        conflicts: info.conflicts,
        busy: info.busy.clone(),
        score: info.score.map(|score| Score {
            agreed: score.agreed,
            asked: score.asked,
            wrong: score.wrong,
        }),
        version: info.version,
    }
}

fn offers(options: Vec<proto::OptionInfo>) -> Vec<Offer> {
    options
        .into_iter()
        .map(|option| Offer {
            label: option.label,
            detail: option.detail,
        })
        .collect()
}

fn happened(lines: Vec<proto::HistoryLine>) -> Vec<Happened> {
    lines
        .into_iter()
        .map(|line| Happened {
            at: line.at,
            by: line.by,
            text: line.text,
        })
        .collect()
}

fn issue_view(info: proto::IssueDetail) -> IssueView {
    let blocks = |text: Option<String>| text.map(|text| markdown(&text)).unwrap_or_default();
    IssueView {
        project: info.project.to_string(),
        number: info.number,
        version: info.version,
        title: info.title,
        detail: markdown(&info.detail),
        detail_text: info.detail,
        author: info.author,
        agent: info.agent.map(AgentPick::from),
        runs_on: info.runs_on,
        stands: info.stands,
        tone: tone(info.tone),
        thread: info.thread.map(|thread| thread.to_string()),
        steps: info
            .steps
            .into_iter()
            .map(|step| match step {
                proto::IssueStep::Later => IssueStep::Later,
                proto::IssueStep::Ready => IssueStep::Ready,
                proto::IssueStep::Next => IssueStep::Next,
                proto::IssueStep::Stop => IssueStep::Stop,
                proto::IssueStep::GoOn => IssueStep::GoOn,
                proto::IssueStep::SendBack => IssueStep::SendBack,
                proto::IssueStep::Cancel => IssueStep::Cancel,
            })
            .collect(),
        can_edit: info.can_edit,
        can_merge: info.can_merge,
        questions: info
            .questions
            .into_iter()
            .map(|question| Question {
                id: question.id,
                text: question.text,
                options: offers(question.options),
                hard_to_undo: question.hard_to_undo,
                being_decided: question.being_decided,
                left: question.left,
                likely: question.likely,
            })
            .collect(),
        stuck: info.stuck,
        summary: blocks(info.summary),
        tested: blocks(info.tested),
        looked: info.looked.map(|looked| Looked {
            good: looked.good,
            why: looked.why,
        }),
        merge_error: info.merge_error,
        into: info.into,
        rulings: info.rulings.into_iter().map(ruling).collect(),
        history: happened(info.history),
    }
}

fn ruling(info: proto::RulingInfo) -> Ruling {
    Ruling {
        id: info.id,
        at: info.at,
        project: info.project.to_string(),
        place: info.place,
        issue: info.issue,
        issue_title: info.issue_title,
        about: match info.about {
            proto::RulingAbout::Question => RulingAbout::Question,
            proto::RulingAbout::Command => RulingAbout::Command,
            proto::RulingAbout::Review => RulingAbout::Review,
        },
        text: info.text,
        options: offers(info.options),
        picked: info.picked,
        outcome: info.outcome,
        points: info.points,
        why: info.why,
        passed: info.passed,
        only_suggested: info.only_suggested,
        changed_to: info.changed_to,
        change: info.change.map(|change| match change {
            proto::RulingChange::Answer => RulingChange::Answer,
            proto::RulingChange::AskMe => RulingChange::AskMe,
            proto::RulingChange::Allow => RulingChange::Allow,
            proto::RulingChange::TakeAsItWas => RulingChange::TakeAsItWas,
        }),
        records: info
            .records
            .into_iter()
            .map(|record| RecordName {
                id: record.id,
                title: record.title,
            })
            .collect(),
    }
}

fn known_record(info: proto::RecordInfo) -> KnownRecord {
    KnownRecord {
        id: info.id,
        title: info.title,
        choice: info.choice,
        why: info.why,
        principle: info.principle,
        place: info.place,
        at: info.at,
        by_human: info.by_human,
        times: info.times,
        conflicts: info.conflicts,
    }
}

#[uniffi::export]
impl HelmClient {
    // A board

    /// Makes a project's board, if it has none yet.
    pub async fn open_board(&self, project: String) -> Result<(), ClientError> {
        let project = id(&project)?;
        self.done(Request::OpenBoard { project }).await
    }

    /// Everything about one issue.
    pub async fn issue(&self, project: String, number: u32) -> Result<IssueView, ClientError> {
        let project = id(&project)?;
        match self.ask(Request::Issue { project, number }).await? {
            Response::Issue { issue } => Ok(issue_view(*issue)),
            _ => Err(unexpected()),
        }
    }

    /// What merging a finished one would bring in now.
    pub async fn issue_review(&self, project: String, number: u32) -> Result<Review, ClientError> {
        let project = id(&project)?;
        match self.ask(Request::IssueReview { project, number }).await? {
            Response::Review { review: found } => Ok(review(found)),
            _ => Err(unexpected()),
        }
    }

    /// One file of that.
    pub async fn issue_diff(
        &self,
        project: String,
        number: u32,
        work: Work,
        path: String,
    ) -> Result<Vec<DiffLine>, ClientError> {
        let request = Request::IssueDiff {
            project: id(&project)?,
            number,
            work: work.into(),
            path,
        };
        match self.ask(request).await? {
            Response::Diff { patch } => Ok(patch_lines(&patch)),
            _ => Err(unexpected()),
        }
    }

    /// Merges what was reviewed, or nothing if that changed: takes Face ID.
    pub async fn merge_issue(
        &self,
        project: String,
        number: u32,
        work: Work,
    ) -> Result<(), ClientError> {
        let action = Action::MergeIssue {
            project: id(&project)?,
            number,
            work: work.into(),
        };
        self.act(action).await.map(drop)
    }

    pub async fn add_issue(&self, form: IssueForm) -> Result<(), ClientError> {
        self.done(Request::AddIssue(proto::NewIssue {
            project: id(&form.project)?,
            title: form.title,
            detail: form.detail,
            later: form.later,
            after: Vec::new(),
            agent: form.agent.map(Into::into),
        }))
        .await
    }

    pub async fn edit_issue(
        &self,
        project: String,
        number: u32,
        title: String,
        detail: String,
        agent: Option<AgentPick>,
    ) -> Result<(), ClientError> {
        self.done(Request::EditIssue {
            project: id(&project)?,
            number,
            title,
            detail,
            agent: agent.map(Into::into),
        })
        .await
    }

    /// Does one of the things an issue offers, with what the human says.
    pub async fn change_issue(
        &self,
        project: String,
        number: u32,
        step: IssueStep,
        text: String,
    ) -> Result<(), ClientError> {
        self.done(Request::ChangeIssue {
            project: id(&project)?,
            number,
            step: match step {
                IssueStep::Later => proto::IssueStep::Later,
                IssueStep::Ready => proto::IssueStep::Ready,
                IssueStep::Next => proto::IssueStep::Next,
                IssueStep::Stop => proto::IssueStep::Stop,
                IssueStep::GoOn => proto::IssueStep::GoOn,
                IssueStep::SendBack => proto::IssueStep::SendBack,
                IssueStep::Cancel => proto::IssueStep::Cancel,
            },
            text,
        })
        .await
    }

    /// Picks an option, or says something instead, or both.
    pub async fn answer_question(
        &self,
        project: String,
        number: u32,
        question: u64,
        choice: Option<u32>,
        text: String,
    ) -> Result<(), ClientError> {
        self.done(Request::AnswerQuestion {
            project: id(&project)?,
            number,
            question,
            choice,
            text,
        })
        .await
    }

    pub async fn start_board(&self, project: String) -> Result<(), ClientError> {
        let project = id(&project)?;
        self.done(Request::StartBoard { project }).await
    }

    pub async fn pause_board(&self, project: String) -> Result<(), ClientError> {
        let project = id(&project)?;
        self.done(Request::PauseBoard { project }).await
    }

    /// Who works on a board. A place that isn't named is gone.
    pub async fn set_seats(
        &self,
        project: String,
        seats: Vec<SeatForm>,
    ) -> Result<(), ClientError> {
        self.done(Request::SetSeats {
            project: id(&project)?,
            agents: seats
                .into_iter()
                .map(|seat| proto::SeatPick {
                    handle: seat.handle,
                    agent: seat.agent.into(),
                })
                .collect(),
        })
        .await
    }

    /// Lets a board's agents run what starts like this: takes Face ID.
    pub async fn allow_command(&self, project: String, command: String) -> Result<(), ClientError> {
        let project = id(&project)?;
        let action = Action::AllowCommand { project, command };
        self.act(action).await.map(drop)
    }

    pub async fn remove_command(
        &self,
        project: String,
        command: String,
    ) -> Result<(), ClientError> {
        let project = id(&project)?;
        self.done(Request::RemoveCommand { project, command }).await
    }

    /// Switches something on, which takes Face ID, or off, which doesn't.
    pub async fn switch(&self, what: Switch, on: bool) -> Result<(), ClientError> {
        let what = what.sent()?;
        if on {
            self.act(Action::SwitchOn { what }).await.map(drop)
        } else {
            self.done(Request::SwitchOff { what }).await
        }
    }

    // Delegate

    /// What it decided lately, the latest first.
    pub async fn rulings(&self) -> Result<Vec<Ruling>, ClientError> {
        match self.ask(Request::Rulings).await? {
            Response::Rulings { rulings } => Ok(rulings.into_iter().map(ruling).collect()),
            _ => Err(unexpected()),
        }
    }

    /// Changes one of those, which takes Face ID when it allows something.
    /// Returns what came of it, when that isn't plain.
    pub async fn overrule(
        &self,
        ruling: Ruling,
        choice: Option<u32>,
        text: String,
    ) -> Result<Option<String>, ClientError> {
        let answer = if ruling.change == Some(RulingChange::Allow) {
            self.act(Action::AllowRefused {
                ruling: ruling.id,
                command: ruling.text,
            })
            .await?
        } else {
            self.ask(Request::Overrule {
                ruling: ruling.id,
                choice,
                text,
            })
            .await?
        };
        match answer {
            Response::Done => Ok(None),
            Response::Message { text } => Ok(Some(text)),
            _ => Err(unexpected()),
        }
    }

    /// What it goes by: all of it, or what fits these words.
    pub async fn records(&self, query: String) -> Result<Vec<KnownRecord>, ClientError> {
        match self.ask(Request::Records { query }).await? {
            Response::Records { records } => Ok(records.into_iter().map(known_record).collect()),
            _ => Err(unexpected()),
        }
    }

    pub async fn record(&self, id: u32) -> Result<RecordView, ClientError> {
        match self.ask(Request::Record { id }).await? {
            Response::Record { record } => Ok(RecordView {
                record: known_record(record.record),
                conflicts: record.conflicts.into_iter().map(known_record).collect(),
                evidence: happened(record.evidence),
            }),
            _ => Err(unexpected()),
        }
    }

    /// Changes what it goes by: takes Face ID.
    pub async fn edit_record(
        &self,
        id: u32,
        title: String,
        choice: String,
        why: String,
    ) -> Result<(), ClientError> {
        let action = Action::EditRecord {
            id,
            title,
            choice,
            why,
        };
        self.act(action).await.map(drop)
    }

    /// Takes a record away, for good: takes Face ID.
    pub async fn remove_record(&self, id: u32, title: String) -> Result<(), ClientError> {
        self.act(Action::RemoveRecord { id, title }).await.map(drop)
    }

    /// One of two that don't go together holds: takes Face ID.
    pub async fn settle_records(&self, keep: u32, drop: u32) -> Result<(), ClientError> {
        let how = proto::Settled::Keep { keep, drop };
        self.act(Action::SettleRecords { how }).await.map(|_| ())
    }

    /// Both hold after all: takes Face ID.
    pub async fn keep_both_records(&self, one: u32, other: u32) -> Result<(), ClientError> {
        let how = proto::Settled::Both { one, other };
        self.act(Action::SettleRecords { how }).await.map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use helm_core::{ProjectId, ThreadId, ThreadStatus};
    use helm_remote_proto as proto;

    use super::{IssueTone, board_row};
    use crate::view::{Waiting, lists};

    fn issue(number: u32, tone: proto::IssueTone, line: &str, waits: bool) -> proto::IssueInfo {
        proto::IssueInfo {
            number,
            title: format!("Issue {number}"),
            column: proto::IssueColumn::InProgress,
            tone,
            line: line.into(),
            waits,
            thread: None,
            finished_at: None,
            version: 1,
        }
    }

    fn board(paused: Option<&str>, on: &[Option<u32>]) -> proto::BoardInfo {
        proto::BoardInfo {
            project: ProjectId::new(),
            paused: paused.map(str::to_string),
            agents: on
                .iter()
                .map(|issue| proto::SeatInfo {
                    handle: "ada".into(),
                    harness: "claude".into(),
                    harness_name: "Claude".into(),
                    model: None,
                    reasoning: None,
                    issue: *issue,
                })
                .collect(),
            auto: false,
            commands: Vec::new(),
            delegating: None,
            issues: Vec::new(),
            omitted: 0,
        }
    }

    #[test]
    fn a_board_says_what_goes_on() {
        let line = |paused, on: &[Option<u32>]| board_row(&board(paused, on), &[]).line;
        assert_eq!(line(Some("Not started yet."), &[None]), "Not started yet.");
        assert_eq!(line(None, &[None, None]), "2 agents waiting for an issue");
        assert_eq!(line(None, &[Some(1)]), "1 agent working");
        assert_eq!(line(None, &[Some(1), None]), "1 agent working, 1 waiting");
    }

    #[test]
    fn an_issue_says_what_its_agent_is_doing_and_waits_with_the_rest() {
        let mut board = board(None, &[Some(1)]);
        let thread = ThreadId::new();
        let mut working = issue(1, proto::IssueTone::Working, "Working", false);
        working.thread = Some(thread);
        let asks = issue(2, proto::IssueTone::NeedsYou, "Asks: Which?", true);
        board.issues = vec![working, asks];
        let lists = lists(&proto::Overview {
            threads: vec![proto::ThreadInfo {
                id: thread,
                project: board.project,
                title: "T1".into(),
                harness: "claude".into(),
                harness_name: "Claude".into(),
                status: ThreadStatus::Running,
                doing: Some("Running npm test".into()),
                turn_since: None,
                unread: false,
                updated_at: 0,
                swarm: None,
                issue: Some(1),
            }],
            boards: vec![board],
            ..proto::Overview::default()
        });
        assert_eq!(lists.boards[0].issues[0].line, "Running npm test");
        assert_eq!(lists.threads[0].issue, Some(1));
        let [
            Waiting::Issue {
                number: 2,
                tone,
                line,
                ..
            },
        ] = &lists.waiting[..]
        else {
            panic!("{:?}", lists.waiting);
        };
        assert_eq!(
            (*tone, line.as_str()),
            (IssueTone::NeedsYou, "Asks: Which?")
        );
    }
}
