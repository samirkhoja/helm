//! What the app draws, as plain values.

use helm_core::swarm::{
    HELM, HUMAN, SwarmKind, SwarmRole, SwarmState, WorkSnapshot, parse_delivery,
};
use helm_core::{
    Attachment, ConfigCategory, ConfigKind, ConfigOption, Item, NoticeSeverity, PermissionKind,
    PermissionOutcome, PlanEntry, PlanStatus, StopReason, ThreadStatus, ToolCall, ToolContent,
    ToolStatus, TurnOrigin, attachment_names, plan_outcome, plan_step,
};
use helm_remote::sync::{CUT_MARK, Replica, is_cut, own_input};
use helm_remote_proto as proto;
use helm_remote_proto::needs_signature;

use crate::board::{BoardRow, DelegateRow, IssueTone, board_row, delegate_row};
use crate::diff::{DiffLine, change_lines};
use crate::markdown::{Block, markdown};

#[derive(Clone, Debug, Default, PartialEq, uniffi::Record)]
pub struct Lists {
    pub projects: Vec<Project>,
    pub threads: Vec<ThreadRow>,
    pub swarms: Vec<SwarmRow>,
    pub waiting: Vec<Waiting>,
    pub boards: Vec<BoardRow>,
    /// `None` when Helm on the computer is too old to have boards.
    pub delegate: Option<DelegateRow>,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct Project {
    pub id: String,
    pub name: String,
    pub path: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum Status {
    /// Nothing runs, and nothing is wrong.
    Quiet,
    Working,
    NeedsYou,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct ThreadRow {
    pub id: String,
    pub project: String,
    pub title: String,
    pub harness: String,
    pub status: Status,
    /// The status in words, such as "Working".
    pub status_label: String,
    /// What it's doing right now, while it runs.
    pub doing: Option<String>,
    /// When the turn under way started, in ms since 1970.
    pub turn_since: Option<i64>,
    pub unread: bool,
    /// In ms since 1970.
    pub updated_at: i64,
    /// The swarm it's in, and its handle there.
    pub swarm: Option<String>,
    pub handle: Option<String>,
    /// The issue it's for, on its project's board.
    pub issue: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct SwarmRow {
    pub id: String,
    pub project: String,
    pub title: String,
    pub led: bool,
    pub running: bool,
    pub paused: bool,
    pub state_label: String,
    pub done: u32,
    pub total: u32,
    pub agents: Vec<SwarmAgent>,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct SwarmAgent {
    pub handle: String,
    pub role: String,
    pub lead: bool,
    pub thread: String,
    pub phase: String,
}

#[derive(Clone, Debug, PartialEq, uniffi::Enum)]
pub enum Waiting {
    Permission {
        ask: Ask,
    },
    SignIn {
        thread: String,
        title: String,
        harness: String,
    },
    PausedSwarm {
        swarm: String,
        title: String,
        reason: String,
    },
    Merge {
        swarm: String,
        title: String,
        handle: String,
        task: u32,
        task_title: String,
        into: String,
        thread: Option<String>,
        merging: bool,
    },
    Message {
        swarm: String,
        title: String,
        seq: u64,
        from: String,
        blocks: Vec<Block>,
        at: i64,
    },
    /// An issue on a board that can't go on: it asks something, is stuck, or
    /// is ready to merge.
    Issue {
        project: String,
        number: u32,
        title: String,
        line: String,
        tone: IssueTone,
    },
}

/// A permission request.
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct Ask {
    pub thread: String,
    pub thread_title: String,
    pub harness: String,
    pub generation: u64,
    pub request_id: u64,
    /// What the agent wants to do.
    pub title: String,
    pub options: Vec<AskOption>,
    pub call: Option<Tool>,
    /// Names the call as it's shown here. Allowing passes it back.
    pub digest: Option<String>,
    pub since: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct AskOption {
    pub id: String,
    pub name: String,
    /// It lets the agent go ahead, which takes Face ID.
    pub allows: bool,
    /// It answers more than this one request.
    pub always: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum ToolState {
    Waiting,
    Running,
    Done,
    Failed,
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct Tool {
    pub id: String,
    pub title: String,
    /// What sort of thing it does, such as "Run" or "Edit".
    pub kind: String,
    pub state: ToolState,
    /// The command it runs, when the title doesn't say.
    pub command: Option<String>,
    /// What else it was told to do, when nothing above or below says.
    pub input: Option<String>,
    pub parts: Vec<ToolPart>,
    /// Lines added and removed, over all its changes.
    pub added: u32,
    pub removed: u32,
    /// Some of it was too long to send; ask for the call to get it.
    pub cut: bool,
}

/// A tool call with nothing cut from it.
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct WholeTool {
    pub tool: Tool,
    /// The same as an [`Ask`]'s when it's still the call that was asked about.
    pub digest: String,
}

#[derive(Clone, Debug, PartialEq, uniffi::Enum)]
pub enum ToolPart {
    Text { blocks: Vec<Block> },
    Diff { path: String, lines: Vec<DiffLine> },
    Note { text: String },
}

#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct Entry {
    /// Its place in the thread, which stays the same while it's here.
    pub index: u32,
    pub body: EntryBody,
}

#[derive(Clone, Debug, PartialEq, uniffi::Enum)]
pub enum EntryBody {
    /// A message from the human, or one Helm sent for a swarm.
    Prompt {
        text: String,
        /// Who it's from when it wasn't typed on the computer.
        from: Option<String>,
        human: bool,
    },
    Reply {
        blocks: Vec<Block>,
    },
    Thought {
        text: String,
        done: bool,
    },
    Tool {
        tool: Tool,
    },
    /// A request that was answered.
    Answered {
        title: String,
        allowed: bool,
        answer: String,
    },
    /// One that still waits; the thread's [`Ask`]s say what for.
    Asking {
        title: String,
    },
    TurnEnd {
        /// Such as "Worked for 1m 20s", or how far its plan got.
        label: String,
        error: Option<String>,
        /// The plan it followed. Empty without one.
        plan: Vec<PlanStep>,
    },
    Notice {
        text: String,
        error: bool,
    },
}

#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct ThreadView {
    pub row: Option<ThreadRow>,
    /// The transcript is here.
    pub loaded: bool,
    pub asks: Vec<Ask>,
    /// What the agent follows in the turn under way.
    pub plan: Vec<PlanStep>,
    /// The step it's on, from 0; none once all are done.
    pub plan_step: Option<u32>,
    pub settings: Vec<Setting>,
    pub commands: Vec<Command>,
    pub queued: u32,
    /// When the turn under way started, in ms since 1970.
    pub turn_since: Option<i64>,
    pub installing: Option<String>,
    /// Earlier entries the computer has.
    pub earlier: u32,
    /// One past the last entry's index.
    pub end: u32,
    /// How full the agent's context is, from 0 to 1.
    pub context: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct PlanStep {
    pub text: String,
    pub done: bool,
    pub active: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct Command {
    pub name: String,
    pub description: String,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct Setting {
    pub id: String,
    pub name: String,
    /// The current choice, and its name.
    pub value: String,
    pub label: String,
    /// `true` and `false` for one that's on or off.
    pub choices: Vec<Choice>,
    /// Changing it takes Face ID.
    pub signed: bool,
    /// It's the model, or how the model thinks.
    pub model: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct Choice {
    pub value: String,
    pub name: String,
    pub description: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct Harness {
    pub id: String,
    pub name: String,
    pub is_default: bool,
    pub ready: bool,
    pub note: Option<String>,
    pub model: Option<String>,
    pub models: Vec<Model>,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct Model {
    pub value: String,
    pub name: String,
    pub description: Option<String>,
    pub reasoning: Vec<Choice>,
}

/// A folder's changes.
#[derive(Clone, Debug, Default, PartialEq, Eq, uniffi::Record)]
pub struct Changes {
    pub branch: Option<String>,
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    /// What pushing and committing are signed for.
    pub head: Option<String>,
    pub tree: Option<String>,
    pub staged: Vec<ChangedFile>,
    pub unstaged: Vec<ChangedFile>,
    pub omitted: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct ChangedFile {
    pub path: String,
    pub old_path: Option<String>,
    /// "M", "A", "D", "R", or "?" for one git doesn't know.
    pub letter: String,
    pub side: Side,
    pub conflicted: bool,
    pub added: Option<u64>,
    pub removed: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum Side {
    Staged,
    Unstaged,
    Untracked,
}

impl From<Side> for proto::DiffSide {
    fn from(side: Side) -> Self {
        match side {
            Side::Staged => proto::DiffSide::Staged,
            Side::Unstaged => proto::DiffSide::Unstaged,
            Side::Untracked => proto::DiffSide::Untracked,
        }
    }
}

pub(crate) fn lists(overview: &proto::Overview) -> Lists {
    let boards: Vec<BoardRow> = overview
        .boards
        .iter()
        .map(|board| board_row(board, &overview.threads))
        .collect();
    let issues = boards.iter().flat_map(|board| {
        let waiting = board.issues.iter().filter(|issue| issue.waits);
        waiting.map(|issue| Waiting::Issue {
            project: board.project.clone(),
            number: issue.number,
            title: issue.title.clone(),
            line: issue.line.clone(),
            tone: issue.tone,
        })
    });
    Lists {
        projects: overview
            .projects
            .iter()
            .map(|project| Project {
                id: project.id.to_string(),
                name: project.name.clone(),
                path: project.path.clone(),
            })
            .collect(),
        threads: overview.threads.iter().map(thread_row).collect(),
        swarms: overview.swarms.iter().map(swarm_row).collect(),
        waiting: overview.waiting.iter().map(waiting).chain(issues).collect(),
        boards: boards.clone(),
        delegate: overview.delegate.as_ref().map(delegate_row),
    }
}

fn thread_row(info: &proto::ThreadInfo) -> ThreadRow {
    ThreadRow {
        id: info.id.to_string(),
        project: info.project.to_string(),
        title: info.title.clone(),
        harness: info.harness_name.clone(),
        status: match info.status {
            ThreadStatus::Draft
            | ThreadStatus::Dormant
            | ThreadStatus::Idle
            | ThreadStatus::Exited => Status::Quiet,
            ThreadStatus::Starting | ThreadStatus::Running => Status::Working,
            ThreadStatus::NeedsApproval | ThreadStatus::NeedsSignIn => Status::NeedsYou,
            ThreadStatus::Failed => Status::Failed,
        },
        status_label: info.status.label().into(),
        doing: info.doing.clone(),
        turn_since: info.turn_since,
        unread: info.unread,
        updated_at: info.updated_at,
        swarm: info.swarm.as_ref().map(|seat| seat.swarm.to_string()),
        handle: info.swarm.as_ref().map(|seat| seat.handle.clone()),
        issue: info.issue,
    }
}

fn swarm_row(info: &proto::SwarmInfo) -> SwarmRow {
    SwarmRow {
        id: info.id.to_string(),
        project: info.project.to_string(),
        title: info.title.clone(),
        led: info.kind == SwarmKind::Orchestrated,
        running: info.state == SwarmState::Running,
        paused: info.state == SwarmState::Paused,
        state_label: info.state.label().into(),
        done: info.done,
        total: info.total,
        agents: info
            .agents
            .iter()
            .map(|agent| SwarmAgent {
                handle: agent.handle.clone(),
                role: agent.role.label().into(),
                lead: agent.role == SwarmRole::Lead,
                thread: agent.thread.to_string(),
                phase: agent.phase.label().into(),
            })
            .collect(),
    }
}

fn waiting(item: &proto::WaitingItem) -> Waiting {
    match item {
        proto::WaitingItem::Permission(info) => Waiting::Permission { ask: ask(info) },
        proto::WaitingItem::SignIn {
            thread,
            title,
            harness,
        } => Waiting::SignIn {
            thread: thread.to_string(),
            title: title.clone(),
            harness: harness.clone(),
        },
        proto::WaitingItem::PausedSwarm {
            swarm,
            title,
            reason,
        } => Waiting::PausedSwarm {
            swarm: swarm.to_string(),
            title: title.clone(),
            reason: reason.clone(),
        },
        proto::WaitingItem::Merge {
            swarm,
            title,
            handle,
            task,
            task_title,
            into,
            thread,
            merging,
        } => Waiting::Merge {
            swarm: swarm.to_string(),
            title: title.clone(),
            handle: handle.clone(),
            task: *task,
            task_title: task_title.clone(),
            into: into.clone(),
            thread: thread.map(|thread| thread.to_string()),
            merging: *merging,
        },
        proto::WaitingItem::Message {
            swarm,
            title,
            seq,
            from,
            text,
            at,
        } => Waiting::Message {
            swarm: swarm.to_string(),
            title: title.clone(),
            seq: *seq,
            from: from.clone(),
            blocks: markdown(text),
            at: *at,
        },
    }
}

pub(crate) fn ask(info: &proto::PermissionInfo) -> Ask {
    Ask {
        thread: info.thread.to_string(),
        thread_title: info.title.clone(),
        harness: info.harness.clone(),
        generation: info.generation,
        request_id: info.request.request_id,
        title: info.request.title.clone(),
        options: info
            .request
            .options
            .iter()
            .map(|option| AskOption {
                id: option.id.clone(),
                name: option.name.clone(),
                allows: option.kind.is_allow(),
                always: matches!(
                    option.kind,
                    PermissionKind::AllowAlways | PermissionKind::RejectAlways
                ),
            })
            .collect(),
        call: info.call.as_ref().map(tool),
        digest: info.digest.clone(),
        since: info.since,
    }
}

pub(crate) fn tool(call: &ToolCall) -> Tool {
    let mut parts = Vec::new();
    for content in &call.content {
        parts.push(match content {
            ToolContent::Text { text } => ToolPart::Text {
                blocks: markdown(text),
            },
            ToolContent::Diff {
                path,
                old_text,
                new_text,
            } => ToolPart::Diff {
                path: path.display().to_string(),
                lines: change_lines(old_text.as_deref().unwrap_or(""), new_text),
            },
            // The agent's own terminal, whose output Helm doesn't have.
            ToolContent::Terminal { .. } => continue,
            ToolContent::Other { summary } => ToolPart::Note {
                text: summary.clone(),
            },
        });
    }
    if parts.is_empty()
        && let Some(output) = call.raw_output.as_ref().and_then(|output| output.as_str())
        && !output.trim().is_empty()
    {
        parts.push(ToolPart::Note {
            text: output.into(),
        });
    }
    let mut cut = call.content.iter().any(|content| {
        matches!(content, ToolContent::Text { text } | ToolContent::Other { summary: text }
            if text.ends_with(CUT_MARK))
    });
    let (mut command, mut input) = (None, None);
    if let Some(mut own) = call
        .raw_input
        .as_ref()
        .and_then(|input| own_input(&call.title, &call.content, input))
    {
        cut |= is_cut(&own);
        if let Some(fields) = own.as_object_mut()
            && let Some(text) = fields.get("command").and_then(|command| command.as_str())
        {
            command = Some(text.to_string());
            fields.remove("command");
        }
        input = match own {
            serde_json::Value::String(text) => Some(text),
            serde_json::Value::Object(fields) if fields.is_empty() => None,
            other => serde_json::to_string_pretty(&other).ok(),
        };
    }
    if parts.is_empty() && command.is_none() && input.is_none() {
        // All that's left to say what it's about.
        let places: Vec<String> = call
            .locations
            .iter()
            .map(|location| location.path.display().to_string())
            .filter(|path| !call.title.contains(path))
            .collect();
        if !places.is_empty() {
            parts.push(ToolPart::Note {
                text: places.join("\n"),
            });
        }
    }
    let count = |kind| {
        parts
            .iter()
            .map(|part| match part {
                ToolPart::Diff { lines, .. } => {
                    lines.iter().filter(|line| line.kind == kind).count() as u32
                }
                _ => 0,
            })
            .sum()
    };
    Tool {
        id: call.id.clone(),
        title: call.title.clone(),
        kind: call.kind.label().into(),
        state: match call.status {
            ToolStatus::Pending => ToolState::Waiting,
            ToolStatus::InProgress => ToolState::Running,
            ToolStatus::Completed => ToolState::Done,
            ToolStatus::Failed => ToolState::Failed,
            ToolStatus::Cancelled => ToolState::Cancelled,
        },
        command,
        input,
        added: count(crate::LineKind::Added),
        removed: count(crate::LineKind::Removed),
        parts,
        cut,
    }
}

/// A thread's entries from `from` on, by the place they have on the
/// computer.
pub(crate) fn entries(replica: &Replica, from: u32) -> Vec<Entry> {
    let omitted = replica.omitted();
    let skip = from.saturating_sub(omitted) as usize;
    replica
        .transcript()
        .items()
        .iter()
        .enumerate()
        .skip(skip)
        .map(|(index, item)| Entry {
            index: omitted + index as u32,
            body: entry(item),
        })
        .collect()
}

/// Who sent the swarm messages an agent got, and what they say, without the
/// markup they're delivered in.
fn incoming(prompt: &str) -> (Option<String>, String) {
    let name = |from: &str| match from {
        HUMAN => "You".to_string(),
        HELM => "Helm".to_string(),
        handle => format!("@{handle}"),
    };
    let messages = match parse_delivery(prompt) {
        Some(messages) if !messages.is_empty() => messages,
        _ => return (Some("Swarm".into()), prompt.to_string()),
    };
    let first = &messages[0].from;
    if messages.iter().all(|message| &message.from == first) {
        let bodies: Vec<&str> = messages.iter().map(|message| &*message.body).collect();
        return (Some(name(first)), bodies.join("\n\n"));
    }
    let bodies: Vec<String> = messages
        .iter()
        .map(|message| format!("{}: {}", name(&message.from), message.body))
        .collect();
    (Some("Swarm".into()), bodies.join("\n\n"))
}

/// A message with the names of what was attached to it, which stays on the
/// computer.
fn with_attachments(text: &str, attachments: &[Attachment]) -> String {
    match attachment_names(attachments) {
        Some(names) if text.is_empty() => format!("Attached: {names}"),
        Some(names) => format!("{text}\n\nAttached: {names}"),
        None => text.to_string(),
    }
}

fn entry(item: &Item) -> EntryBody {
    match item {
        Item::User {
            text,
            origin,
            attachments,
            ..
        } => {
            let (from, text) = match origin {
                TurnOrigin::User => (None, with_attachments(text, attachments)),
                TurnOrigin::Remote { device } => {
                    (Some(device.clone()), with_attachments(text, attachments))
                }
                TurnOrigin::Messages => incoming(text),
                TurnOrigin::System => (Some("Helm".into()), text.clone()),
            };
            EntryBody::Prompt {
                text,
                from,
                human: origin.is_human(),
            }
        }
        Item::Agent { text, .. } => EntryBody::Reply {
            blocks: markdown(text),
        },
        Item::Thought { text, done, .. } => EntryBody::Thought {
            text: text.clone(),
            done: *done,
        },
        Item::Tool(call) => EntryBody::Tool { tool: tool(call) },
        Item::Permission { request, outcome } => match outcome {
            None => EntryBody::Asking {
                title: request.title.clone(),
            },
            Some(PermissionOutcome::Selected {
                option_id, kind, ..
            }) => EntryBody::Answered {
                title: request.title.clone(),
                allowed: kind.is_allow(),
                answer: request
                    .options
                    .iter()
                    .find(|option| &option.id == option_id)
                    .map_or_else(|| option_id.clone(), |option| option.name.clone()),
            },
            Some(PermissionOutcome::Cancelled) => EntryBody::Answered {
                title: request.title.clone(),
                allowed: false,
                answer: "Cancelled".into(),
            },
        },
        Item::TurnEnd {
            stop_reason,
            error,
            duration_ms,
            plan,
            ..
        } => EntryBody::TurnEnd {
            label: turn_label(stop_reason, *duration_ms, plan),
            error: error.clone(),
            plan: plan_steps(plan),
        },
        Item::Notice { severity, text } => EntryBody::Notice {
            text: text.clone(),
            error: *severity != NoticeSeverity::Info,
        },
    }
}

fn plan_steps(plan: &[PlanEntry]) -> Vec<PlanStep> {
    plan.iter()
        .map(|step| PlanStep {
            text: step.content.clone(),
            done: step.status == PlanStatus::Completed,
            active: step.status == PlanStatus::InProgress,
        })
        .collect()
}

fn turn_label(reason: &StopReason, duration_ms: Option<u64>, plan: &[PlanEntry]) -> String {
    let took = duration_ms.map(|ms| {
        let seconds = ms.div_ceil(1000).max(1);
        match seconds {
            0..=59 => format!("{seconds}s"),
            60..=3599 => format!("{}m {}s", seconds / 60, seconds % 60),
            _ => format!("{}h {}m", seconds / 3600, seconds % 3600 / 60),
        }
    });
    if let Some(outcome) = plan_outcome(plan, reason) {
        return match took {
            Some(took) => format!("{outcome} · {took}"),
            None => outcome,
        };
    }
    match (reason, took) {
        (StopReason::EndTurn, Some(took)) => format!("Worked for {took}"),
        (reason, Some(took)) => format!("{} · {took}", reason.label()),
        (reason, None) => reason.label().into(),
    }
}

/// The settings to show: the transcript's once it has them.
pub(crate) fn settings(options: &[ConfigOption]) -> Vec<Setting> {
    options
        .iter()
        .map(|option| Setting {
            id: option.id.clone(),
            name: option.name.clone(),
            value: match &option.kind {
                ConfigKind::Select { current, .. } => current.clone(),
                ConfigKind::Boolean { current } => current.to_string(),
            },
            label: option.current_label(),
            choices: match &option.kind {
                ConfigKind::Select { choices, .. } => choices
                    .iter()
                    .map(|choice| Choice {
                        value: choice.value.clone(),
                        name: choice.name.clone(),
                        description: choice.description.clone(),
                    })
                    .collect(),
                ConfigKind::Boolean { .. } => [("true", "On"), ("false", "Off")]
                    .map(|(value, name)| Choice {
                        value: value.into(),
                        name: name.into(),
                        description: None,
                    })
                    .into(),
            },
            signed: needs_signature(option),
            model: matches!(
                option.category,
                Some(
                    ConfigCategory::Model
                        | ConfigCategory::ModelConfig
                        | ConfigCategory::ThoughtLevel
                )
            ),
        })
        .collect()
}

pub(crate) fn thread_view(
    row: Option<&proto::ThreadInfo>,
    replica: &Replica,
    state: Option<&proto::ThreadState>,
) -> ThreadView {
    let transcript = replica.transcript();
    let options = if transcript.config.is_empty() {
        state.map_or(&[][..], |state| &state.config)
    } else {
        &transcript.config
    };
    ThreadView {
        row: state.map(|state| &state.info).or(row).map(thread_row),
        loaded: replica.cursor().is_some(),
        asks: state.map_or(Vec::new(), |state| {
            state.permissions.iter().map(ask).collect()
        }),
        plan: plan_steps(&transcript.plan),
        plan_step: plan_step(&transcript.plan).map(|at| at as u32),
        settings: settings(options),
        commands: transcript
            .commands
            .iter()
            .map(|command| Command {
                name: command.name.clone(),
                description: command.description.clone(),
            })
            .collect(),
        queued: state.map_or(0, |state| state.queued),
        turn_since: state.and_then(|state| state.info.turn_since),
        installing: state.and_then(|state| state.installing.clone()),
        earlier: replica.omitted(),
        end: replica.omitted() + transcript.len() as u32,
        context: transcript
            .usage
            .as_ref()
            .filter(|usage| usage.context_size > 0)
            .map(|usage| (usage.used_tokens as f64 / usage.context_size as f64).min(1.)),
    }
}

pub(crate) fn harness(info: proto::HarnessInfo) -> Harness {
    Harness {
        id: info.id,
        name: info.name,
        is_default: info.default,
        ready: info.ready,
        note: info.note,
        model: info.model,
        models: info
            .models
            .into_iter()
            .map(|model| Model {
                value: model.value,
                name: model.name,
                description: model.description,
                reasoning: model
                    .reasoning
                    .into_iter()
                    .map(|level| Choice {
                        value: level.value,
                        name: level.name,
                        description: None,
                    })
                    .collect(),
            })
            .collect(),
    }
}

/// What a merge would bring in, to look over before approving it.
#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct Review {
    pub files: Vec<ChangedFile>,
    /// More files change than these; this many aren't here.
    pub omitted: u32,
    pub work: Work,
}

/// Names exactly the changes in a [`Review`]. Approving passes it back.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct Work {
    pub base: String,
    pub tree: String,
}

impl From<Work> for WorkSnapshot {
    fn from(work: Work) -> Self {
        Self {
            base: work.base,
            tree: work.tree,
        }
    }
}

pub(crate) fn review(review: proto::Review) -> Review {
    let files = changes(proto::GitStatus {
        files: review.files,
        ..proto::GitStatus::default()
    });
    Review {
        files: files.staged,
        omitted: review.omitted,
        work: Work {
            base: review.work.base,
            tree: review.work.tree,
        },
    }
}

pub(crate) fn changes(status: proto::GitStatus) -> Changes {
    let (mut staged, mut unstaged) = (Vec::new(), Vec::new());
    for file in &status.files {
        let row = |letter: &str, side: Side, lines: Option<(u64, u64)>| ChangedFile {
            path: file.path.clone(),
            old_path: file.old_path.clone(),
            letter: letter.into(),
            side,
            conflicted: file.conflicted,
            added: lines.map(|(added, _)| added),
            removed: lines.map(|(_, removed)| removed),
        };
        if let Some(letter) = &file.staged {
            staged.push(row(letter, Side::Staged, file.staged_lines));
        }
        if file.untracked {
            unstaged.push(row("?", Side::Untracked, file.unstaged_lines));
        } else if let Some(letter) = &file.unstaged {
            unstaged.push(row(letter, Side::Unstaged, file.unstaged_lines));
        } else if file.conflicted {
            unstaged.push(row("U", Side::Unstaged, file.unstaged_lines));
        }
    }
    Changes {
        branch: status.branch,
        upstream: status.upstream,
        ahead: status.ahead,
        behind: status.behind,
        head: status.head,
        tree: status.tree,
        staged,
        unstaged,
        omitted: status.omitted,
    }
}

#[cfg(test)]
mod tests {
    use helm_core::ToolKind;
    use helm_remote_proto::{GitFile, GitStatus};

    use super::*;

    #[test]
    fn a_turn_says_how_it_ended() {
        let end = StopReason::EndTurn;
        assert_eq!(turn_label(&end, Some(4_200), &[]), "Worked for 5s");
        assert_eq!(turn_label(&end, Some(80_000), &[]), "Worked for 1m 20s");
        assert_eq!(turn_label(&end, Some(3_720_000), &[]), "Worked for 1h 2m");
        assert_eq!(turn_label(&end, None, &[]), "Done");
        assert_eq!(
            turn_label(&StopReason::Cancelled, Some(1_000), &[]),
            "Stopped · 1s"
        );
        let plan = [PlanEntry {
            content: "Do it".into(),
            status: PlanStatus::Completed,
            priority: "medium".into(),
        }];
        assert_eq!(turn_label(&end, Some(4_200), &plan), "Finished 1 step · 5s");
    }

    #[test]
    fn a_message_names_what_was_attached() {
        let said = |text: &str, names: &[&str]| {
            let body = entry(&Item::User {
                turn: 1,
                text: text.into(),
                origin: TurnOrigin::User,
                attachments: names
                    .iter()
                    .map(|name| Attachment {
                        name: name.to_string(),
                        path: format!("/work/{name}").into(),
                        size: 1,
                        image: None,
                    })
                    .collect(),
            });
            match body {
                EntryBody::Prompt { text, .. } => text,
                other => panic!("{other:?}"),
            }
        };
        assert_eq!(said("hi", &[]), "hi");
        assert_eq!(
            said("Compare", &["a.png", "b.pdf"]),
            "Compare\n\nAttached: a.png, b.pdf"
        );
        assert_eq!(said("", &["a.png"]), "Attached: a.png");
    }

    #[test]
    fn swarm_messages_come_without_their_markup() {
        let delivery = |messages: &[(&str, &str)]| {
            let messages: String = messages
                .iter()
                .map(|(from, body)| {
                    format!("<message from=\"{from}\" kind=\"message\">\n{body}\n</message>\n")
                })
                .collect();
            format!("<helm-messages>\n{messages}</helm-messages>\n\nAct on them.")
        };
        assert_eq!(
            incoming(&delivery(&[("bo", "Done."), ("bo", "Really.")])),
            (Some("@bo".into()), "Done.\n\nReally.".into())
        );
        assert_eq!(
            incoming(&delivery(&[("human", "Go on"), ("bo", "Done.")])),
            (Some("Swarm".into()), "You: Go on\n\n@bo: Done.".into())
        );
        assert_eq!(
            incoming("something else"),
            (Some("Swarm".into()), "something else".into())
        );
    }

    #[test]
    fn a_file_changed_twice_is_in_both_lists() {
        let changes = changes(GitStatus {
            files: vec![
                GitFile {
                    path: "both".into(),
                    staged: Some("M".into()),
                    unstaged: Some("M".into()),
                    staged_lines: Some((1, 2)),
                    ..GitFile::default()
                },
                GitFile {
                    path: "new".into(),
                    untracked: true,
                    ..GitFile::default()
                },
            ],
            ..GitStatus::default()
        });
        let paths = |files: &[ChangedFile]| -> Vec<(String, Side)> {
            files
                .iter()
                .map(|file| (file.path.clone(), file.side))
                .collect()
        };
        assert_eq!(paths(&changes.staged), [("both".into(), Side::Staged)]);
        assert_eq!(changes.staged[0].removed, Some(2));
        assert_eq!(
            paths(&changes.unstaged),
            [
                ("both".into(), Side::Unstaged),
                ("new".into(), Side::Untracked)
            ]
        );
    }

    #[test]
    fn a_tool_call_counts_its_lines_and_says_when_it_is_cut() {
        let call = ToolCall {
            id: "1".into(),
            title: "Run tests".into(),
            kind: ToolKind::Execute,
            content: vec![
                ToolContent::Diff {
                    path: "a".into(),
                    old_text: Some("x\n".into()),
                    new_text: "y\nz\n".into(),
                },
                ToolContent::Text {
                    text: format!("out{}", helm_remote::sync::CUT_MARK),
                },
            ],
            raw_input: Some(serde_json::json!({ "command": "cargo test" })),
            ..ToolCall::default()
        };
        let view = tool(&call);
        assert_eq!((view.added, view.removed, view.cut), (2, 1, true));
        assert_eq!(view.command.as_deref(), Some("cargo test"));
        assert_eq!(view.input, None);
    }

    #[test]
    fn a_tool_call_shows_the_input_nothing_else_says() {
        let input = |title: &str, input: serde_json::Value| {
            let view = tool(&ToolCall {
                title: title.into(),
                raw_input: Some(input),
                ..ToolCall::default()
            });
            (view.command, view.input, view.cut)
        };
        // A connected tool's arguments are only in its input.
        let (command, shown, cut) = input(
            "github: create_or_update_file",
            serde_json::json!({ "path": ".github/workflows/x.yml", "branch": "main" }),
        );
        assert_eq!((command, cut), (None, false));
        let shown = shown.unwrap();
        assert!(shown.contains("x.yml") && shown.contains("\"main\""));

        // A command is on its own, and what comes with it shows too.
        let (command, shown, _) = input(
            "List files",
            serde_json::json!({ "command": "ls; rm x", "sandbox": false }),
        );
        assert_eq!(command.as_deref(), Some("ls; rm x"));
        assert!(shown.unwrap().contains("\"sandbox\": false"));
        for title in ["ls", "`ls`"] {
            let shown = input(title, serde_json::json!({ "command": "ls" }));
            assert_eq!(shown, (None, None, false));
        }

        let long = format!("start{}", helm_remote::sync::CUT_MARK);
        let (_, shown, cut) = input("Send", serde_json::json!({ "body": long, "to": "x@y" }));
        assert!(cut && shown.unwrap().contains("x@y"));
        let (command, shown, cut) = input("Run", serde_json::json!({ "command": long }));
        assert_eq!((command, shown, cut), (Some(long), None, true));

        // With nothing else to go on, the files it's about.
        let view = tool(&ToolCall {
            title: "Delete".into(),
            locations: vec![helm_core::Location {
                path: "/work/a.rs".into(),
                line: None,
            }],
            ..ToolCall::default()
        });
        assert_eq!(
            view.parts,
            [ToolPart::Note {
                text: "/work/a.rs".into()
            }]
        );
    }
}
