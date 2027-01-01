//! What's said over [`crate::REMOTE_ALPN`].

use std::fmt;

use helm_core::swarm::WorkSnapshot;
use helm_core::{Item, ProjectId, SwarmId, ThreadEvent, ThreadId, ToolCall, TranscriptMeta};
use serde::{Deserialize, Serialize};

use crate::{
    Address, AgentChoice, Bytes, DiffSide, GitRoot, GitStatus, HarnessInfo, HostInfo, IssueDetail,
    IssueStep, Overview, RecordDetail, RecordInfo, Review, RulingInfo, SeatPick, Signed, Switch,
    ThreadInfo, ThreadState, WaitingItem,
};

/// The device's first message on a connection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    pub version: u32,
    /// Proves the device holds the key made while pairing.
    pub proof: Bytes,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HelloReply {
    Welcome {
        /// Proves the host holds that key too.
        proof: Bytes,
        host: HostInfo,
        /// Signatures on this connection cover this.
        nonce: Bytes,
        /// Where to find the host next time.
        address: Address,
    },
    /// The versions don't match: which one the host speaks.
    Version { version: u32 },
}

/// A request, with an id its answer carries.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClientFrame {
    pub id: u64,
    /// The same on every try of one request, so trying again after a lost
    /// connection never does it twice. For requests that change something.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub once: Option<String>,
    pub request: Request,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ServerFrame {
    pub id: u64,
    pub result: Result<Response, RemoteError>,
}

/// Where a device is in a thread's events: `index` events into `epoch`. A new
/// epoch starts when the host rebuilds the transcript.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cursor {
    pub epoch: u64,
    pub index: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Request {
    /// Follow everything the lists show: it arrives as a push, and so do
    /// the changes after it. (An answer could overtake a later push.)
    Overview,
    /// The agents that can start in a project, with their models.
    Harnesses {
        project: ProjectId,
    },
    /// Follow a thread: its transcript (or, with a cursor the host still
    /// has, only what's new) and then its events, as pushes.
    Subscribe {
        thread: ThreadId,
        #[serde(default)]
        cursor: Option<Cursor>,
        /// How many of the latest items to send.
        limit: u32,
    },
    Unsubscribe {
        thread: ThreadId,
    },
    /// A tool call in full; pushes cut long output.
    ToolCall {
        thread: ThreadId,
        id: String,
    },

    SendPrompt {
        thread: ThreadId,
        text: String,
    },
    /// Stops the thread's turn.
    Cancel {
        thread: ThreadId,
    },
    MarkRead {
        thread: ThreadId,
    },
    /// Turns a permission request down. Allowing one is an
    /// [`crate::Action`], and so needs a signature.
    RejectPermission {
        thread: ThreadId,
        generation: u64,
        request_id: u64,
        /// One of the request's own ways to say no.
        option_id: Option<String>,
    },
    /// Changes the model or how it thinks. Other settings need a signature.
    SetConfig {
        thread: ThreadId,
        option_id: String,
        value: String,
    },
    NewThread(NewThread),

    /// What a merge that waits for the human would bring in.
    MergeReview {
        swarm: SwarmId,
        handle: String,
    },
    /// One file of that, as it was in the review.
    MergeDiff {
        swarm: SwarmId,
        handle: String,
        work: WorkSnapshot,
        path: String,
    },
    DeclineMerge {
        swarm: SwarmId,
        handle: String,
    },
    /// Writes to an agent in a swarm, or to all of them.
    SwarmMessage {
        swarm: SwarmId,
        #[serde(default)]
        to: Option<String>,
        text: String,
    },
    /// Takes an agent's message off the waiting list.
    DismissMessage {
        swarm: SwarmId,
        seq: u64,
    },
    ResumeSwarm {
        swarm: SwarmId,
    },
    PauseSwarm {
        swarm: SwarmId,
    },

    GitStatus {
        root: GitRoot,
    },
    GitDiff {
        root: GitRoot,
        path: String,
        side: DiffSide,
    },
    /// Everything in a folder that isn't committed yet, staged or not.
    FolderReview {
        root: GitRoot,
    },
    /// One file of that, as it was in the review.
    FolderDiff {
        root: GitRoot,
        work: WorkSnapshot,
        path: String,
    },
    Stage {
        root: GitRoot,
        paths: Vec<String>,
    },
    Unstage {
        root: GitRoot,
        paths: Vec<String>,
    },

    /// Makes a project's board, if it has none yet; it's in the lists then.
    OpenBoard {
        project: ProjectId,
    },
    /// Everything about one issue.
    Issue {
        project: ProjectId,
        number: u32,
    },
    /// What merging a finished one would bring in.
    IssueReview {
        project: ProjectId,
        number: u32,
    },
    /// One file of that, as it was in the review.
    IssueDiff {
        project: ProjectId,
        number: u32,
        work: WorkSnapshot,
        path: String,
    },
    AddIssue(NewIssue),
    /// Changes what one asks for that hasn't started.
    EditIssue {
        project: ProjectId,
        number: u32,
        title: String,
        detail: String,
        /// As in [`NewIssue::agent`].
        #[serde(default)]
        agent: Option<AgentChoice>,
    },
    ChangeIssue {
        project: ProjectId,
        number: u32,
        step: IssueStep,
        /// What the human says with it.
        #[serde(default)]
        text: String,
    },
    AnswerQuestion {
        project: ProjectId,
        number: u32,
        question: u64,
        /// One of its options, by its place.
        #[serde(default)]
        choice: Option<u32>,
        /// What they say with that, or instead of it.
        #[serde(default)]
        text: String,
    },
    StartBoard {
        project: ProjectId,
    },
    PauseBoard {
        project: ProjectId,
    },
    /// Who works on a board, in order. A place that isn't named is gone.
    SetSeats {
        project: ProjectId,
        agents: Vec<SeatPick>,
    },
    /// Has agents ask again before they run a command. Allowing one needs a
    /// signature.
    RemoveCommand {
        project: ProjectId,
        command: String,
    },
    /// Switching the same thing on needs a signature.
    SwitchOff {
        what: Switch,
    },

    /// What Delegate decided lately, the latest first.
    Rulings,
    /// Changes one of those, unless that needs a signature.
    Overrule {
        ruling: u64,
        #[serde(default)]
        choice: Option<u32>,
        #[serde(default)]
        text: String,
    },
    /// What Delegate goes by: all of it, or what fits these words.
    Records {
        #[serde(default)]
        query: String,
    },
    Record {
        id: u32,
    },

    /// An [`crate::Action`] and the human's signatures.
    Signed(Signed),
}

impl Request {
    /// What this changes on the computer, in a few words for its log, or
    /// `None` when it only looks. Never what a message says.
    pub fn describe(&self) -> Option<&'static str> {
        Some(match self {
            Request::Overview
            | Request::Harnesses { .. }
            | Request::Subscribe { .. }
            | Request::Unsubscribe { .. }
            | Request::ToolCall { .. }
            | Request::MarkRead { .. }
            | Request::MergeReview { .. }
            | Request::MergeDiff { .. }
            | Request::GitStatus { .. }
            | Request::GitDiff { .. }
            | Request::FolderReview { .. }
            | Request::FolderDiff { .. }
            | Request::OpenBoard { .. }
            | Request::Issue { .. }
            | Request::IssueReview { .. }
            | Request::IssueDiff { .. }
            | Request::Rulings
            | Request::Records { .. }
            | Request::Record { .. }
            // Described by the action it holds.
            | Request::Signed(_) => return None,
            Request::SendPrompt { .. } => "Send a message to a thread",
            Request::Cancel { .. } => "Stop a turn",
            Request::RejectPermission { .. } => "Turn down a permission request",
            Request::SetConfig { .. } => "Change a thread's model or reasoning",
            Request::NewThread(_) => "Start a thread",
            Request::DeclineMerge { .. } => "Decline a merge",
            Request::SwarmMessage { .. } => "Write to a swarm",
            Request::DismissMessage { .. } => "Dismiss a swarm's message",
            Request::ResumeSwarm { .. } => "Resume a swarm",
            Request::PauseSwarm { .. } => "Pause a swarm",
            Request::Stage { .. } => "Stage files",
            Request::Unstage { .. } => "Unstage files",
            Request::AddIssue(_) => "Add an issue",
            Request::EditIssue { .. } => "Change an issue",
            Request::ChangeIssue { step, .. } => match step {
                IssueStep::Later => "Set an issue aside",
                IssueStep::Ready => "Put an issue in line",
                IssueStep::Next => "Put an issue first",
                IssueStep::Stop => "Stop an issue's agent",
                IssueStep::GoOn => "Have a stuck issue go on",
                IssueStep::SendBack => "Send an issue's work back",
                IssueStep::Cancel => "Cancel an issue",
            },
            Request::AnswerQuestion { .. } => "Answer an issue's question",
            Request::StartBoard { .. } => "Start a board",
            Request::PauseBoard { .. } => "Pause a board",
            Request::SetSeats { .. } => "Choose a board's agents",
            Request::RemoveCommand { .. } => "Take back an allowed command",
            Request::SwitchOff { what } => match what {
                Switch::Auto { .. } => "Switch off Auto on a board",
                Switch::BoardDelegate { .. } => "Switch off Delegate on a board",
                Switch::Delegate => "Switch off Delegate",
            },
            Request::Overrule { .. } => "Overrule Delegate",
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewThread {
    pub project: ProjectId,
    pub harness: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub reasoning: Option<String>,
    /// The first message.
    pub text: String,
}

/// An issue for a project's board.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewIssue {
    pub project: ProjectId,
    pub title: String,
    #[serde(default)]
    pub detail: String,
    /// Set aside for now.
    #[serde(default)]
    pub later: bool,
    /// The issues to wait for.
    #[serde(default)]
    pub after: Vec<u32>,
    /// What its agent runs on. `None` leaves that to the board.
    #[serde(default)]
    pub agent: Option<AgentChoice>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Response {
    Done,
    Harnesses {
        harnesses: Vec<HarnessInfo>,
    },
    /// A thread that was just started, or the first agent of a swarm.
    Thread {
        thread: ThreadId,
    },
    ToolCall {
        call: ToolCall,
        /// See [`crate::PermissionInfo::digest`].
        digest: String,
    },
    Review {
        review: Review,
    },
    GitStatus {
        status: GitStatus,
    },
    /// A unified diff.
    Diff {
        patch: String,
    },
    /// Something to show, such as "Pushed main."
    Message {
        text: String,
    },
    Issue {
        issue: Box<IssueDetail>,
    },
    Rulings {
        rulings: Vec<RulingInfo>,
    },
    Records {
        records: Vec<RecordInfo>,
    },
    Record {
        record: Box<RecordDetail>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// What the request is about isn't there anymore.
    Gone,
    /// It changed since the phone showed it, or was answered already.
    Stale,
    /// The signatures are missing or wrong.
    Signature,
    /// Not something a phone may do.
    NotAllowed,
    /// The request makes no sense.
    Invalid,
    /// It was tried and didn't work.
    Failed,
}

/// Why a request wasn't done, in words the phone can show.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteError {
    pub code: ErrorCode,
    pub message: String,
}

impl RemoteError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn gone(what: &str) -> Self {
        Self::new(ErrorCode::Gone, format!("{what} isn't there anymore."))
    }

    pub fn failed(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Failed, message)
    }
}

impl fmt::Display for RemoteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for RemoteError {}

/// What the host sends without being asked.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Push {
    /// Projects, threads or swarms came or went.
    Overview { overview: Overview },
    /// These threads changed; the rest are as they were.
    Threads { threads: Vec<ThreadInfo> },
    /// What waits on the human now.
    Waiting { items: Vec<WaitingItem> },
    /// A thread's transcript, or one part of it. The parts come in order.
    Snapshot(Snapshot),
    /// What happened in a thread since `from`.
    Events {
        thread: ThreadId,
        from: Cursor,
        /// The index after these events. Runs of text are joined, so this
        /// can be more than `from` plus how many there are.
        next: u64,
        events: Vec<ThreadEvent>,
    },
    ThreadState {
        thread: ThreadId,
        state: ThreadState,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    pub thread: ThreadId,
    /// Where the events that follow carry on from.
    pub cursor: Cursor,
    /// This part, from 0, and how many there are.
    pub part: u32,
    pub parts: u32,
    /// How many earlier items were left out.
    pub omitted: u32,
    pub items: Vec<Item>,
    /// With the first part.
    pub meta: Option<TranscriptMeta>,
}

#[cfg(test)]
mod tests {
    use helm_core::Attachment;

    use super::*;
    use crate::Action;

    fn round_trip<T>(value: &T) -> String
    where
        T: Serialize + serde::de::DeserializeOwned + PartialEq + fmt::Debug,
    {
        let json = serde_json::to_string(value).unwrap();
        assert_eq!(&serde_json::from_str::<T>(&json).unwrap(), value, "{json}");
        json
    }

    #[test]
    fn requests_read_back() {
        let thread = ThreadId::new();
        let requests = [
            Request::Overview,
            Request::Subscribe {
                thread,
                cursor: Some(Cursor {
                    epoch: 1_765_000_000_000_000,
                    index: 12,
                }),
                limit: 200,
            },
            Request::NewThread(NewThread {
                project: ProjectId::new(),
                harness: "claude".into(),
                model: None,
                reasoning: Some("high".into()),
                text: "Fix the tests".into(),
            }),
            Request::GitDiff {
                root: GitRoot::Thread { id: thread },
                path: "src/a.rs".into(),
                side: DiffSide::Staged,
            },
            Request::MergeDiff {
                swarm: SwarmId::new(),
                handle: "bo".into(),
                work: WorkSnapshot {
                    base: "b".into(),
                    tree: "t".into(),
                },
                path: "src/a.rs".into(),
            },
            Request::AddIssue(NewIssue {
                project: ProjectId::new(),
                title: "Fix the footer".into(),
                detail: String::new(),
                later: true,
                after: vec![2],
                agent: Some(AgentChoice {
                    harness: "codex-acp".into(),
                    model: Some("m".into()),
                    reasoning: None,
                }),
            }),
            Request::ChangeIssue {
                project: ProjectId::new(),
                number: 4,
                step: IssueStep::SendBack,
                text: "Keep the old name".into(),
            },
            Request::SwitchOff {
                what: Switch::BoardDelegate {
                    project: ProjectId::new(),
                },
            },
            Request::Rulings,
            Request::Signed(Signed {
                action: serde_json::to_string(&Action::Commit {
                    root: GitRoot::Project {
                        id: ProjectId::new(),
                    },
                    message: "A \"quoted\" message".into(),
                    tree: "abc".into(),
                })
                .unwrap(),
                counter: 3,
                p256: vec![1, 2].into(),
                mldsa: vec![3, 4].into(),
            }),
        ];
        for (id, request) in requests.into_iter().enumerate() {
            round_trip(&ClientFrame {
                id: id as u64,
                once: (id % 2 == 0).then(|| "once".into()),
                request,
            });
        }
    }

    #[test]
    fn answers_and_pushes_read_back() {
        let thread = ThreadId::new();
        round_trip(&ServerFrame {
            id: 1,
            result: Ok(Response::Done),
        });
        round_trip(&ServerFrame {
            id: 2,
            result: Err(RemoteError::gone("That thread")),
        });
        round_trip(&Push::Events {
            thread,
            from: Cursor { epoch: 1, index: 2 },
            next: 5,
            events: vec![ThreadEvent::AgentMessageChunk {
                message_id: None,
                text: "hi".into(),
            }],
        });
        round_trip(&Push::Snapshot(Snapshot {
            thread,
            cursor: Cursor { epoch: 1, index: 2 },
            part: 0,
            parts: 1,
            omitted: 0,
            items: vec![Item::User {
                turn: 1,
                text: "hi".into(),
                origin: helm_core::TurnOrigin::Remote {
                    device: "iPhone".into(),
                },
                attachments: vec![Attachment {
                    name: "notes.pdf".into(),
                    path: "/work/notes.pdf".into(),
                    size: 9,
                    image: None,
                }],
            }],
            meta: Some(TranscriptMeta::default()),
        }));
        round_trip(&HelloReply::Welcome {
            proof: vec![1].into(),
            host: HostInfo {
                name: "Studio".into(),
                helm_version: "0.2.3".into(),
            },
            nonce: vec![2].into(),
            address: Address::default(),
        });
    }

    #[test]
    fn lists_from_a_host_without_boards_still_read() {
        let old = r#"{"projects":[],"threads":[],"swarms":[],"waiting":[]}"#;
        let overview: Overview = serde_json::from_str(old).unwrap();
        assert!(overview.boards.is_empty() && overview.delegate.is_none());
        // And a phone that knows none reads past them.
        #[derive(Deserialize)]
        struct Older {
            threads: Vec<ThreadInfo>,
        }
        let now = serde_json::to_string(&Overview {
            delegate: Some(crate::DelegateInfo {
                on: true,
                records: 3,
                conflicts: 0,
                busy: None,
                score: None,
                version: u64::MAX,
            }),
            ..Overview::default()
        })
        .unwrap();
        let older: Older = serde_json::from_str(&now).unwrap();
        assert!(older.threads.is_empty());
        assert_eq!(
            serde_json::from_str::<Overview>(&now)
                .unwrap()
                .delegate
                .unwrap()
                .version,
            u64::MAX
        );
    }

    #[test]
    fn proofs_and_signatures_stay_out_of_logs() {
        let hello = Hello {
            version: 1,
            proof: vec![0xab; 32].into(),
        };
        assert_eq!(
            format!("{hello:?}"),
            "Hello { version: 1, proof: <32 bytes> }"
        );
    }
}
