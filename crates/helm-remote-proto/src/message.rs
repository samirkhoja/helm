//! What's said over [`crate::REMOTE_ALPN`].

use std::fmt;

use helm_core::swarm::WorkSnapshot;
use helm_core::{Item, ProjectId, SwarmId, ThreadEvent, ThreadId, ToolCall, TranscriptMeta};
use serde::{Deserialize, Serialize};

use crate::{
    Address, Bytes, DiffSide, GitRoot, GitStatus, HarnessInfo, HostInfo, Overview, Review, Signed,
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
