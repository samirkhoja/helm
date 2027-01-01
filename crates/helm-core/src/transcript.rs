//! Folds [`ThreadEvent`]s into the ordered items a thread renders.

use std::collections::HashMap;
use std::ops::Range;

use serde::{Deserialize, Serialize};

use crate::{
    Attachment, ConfigCategory, ConfigKind, ConfigOption, NoticeSeverity, PermissionOutcome,
    PermissionRequest, PlanEntry, SlashCommand, StopReason, ThreadEvent, ToolCall, ToolKind,
    ToolStatus, TurnOrigin, TurnUsage, Usage,
};

/// One renderable entry in a thread.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Item {
    User {
        turn: u32,
        text: String,
        origin: TurnOrigin,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<Attachment>,
    },
    Agent {
        message_id: Option<String>,
        text: String,
    },
    /// A stretch of thinking, whole: an agent that numbers its steps of
    /// reasoning sends several messages in a row for one.
    Thought {
        message_id: Option<String>,
        text: String,
        /// The agent moved on: something came after it.
        done: bool,
    },
    Tool(ToolCall),
    Permission {
        request: PermissionRequest,
        outcome: Option<PermissionOutcome>,
    },
    TurnEnd {
        turn: u32,
        stop_reason: StopReason,
        error: Option<String>,
        duration_ms: Option<u64>,
        usage: Option<TurnUsage>,
        /// The plan it followed, as far as it got. Empty without one.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        plan: Vec<PlanEntry>,
    },
    Notice {
        severity: NoticeSeverity,
        text: String,
    },
}

/// What an applied event changed, so a view can update incrementally.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    /// Nothing visible changed.
    None,
    /// A new item was appended at `index`.
    Inserted { index: usize },
    /// The item at `index` changed in place.
    Updated { index: usize },
    /// Thread-level state (plan, commands, config, usage, title) changed.
    Meta,
}

#[derive(Clone, Debug, Default)]
pub struct Transcript {
    items: Vec<Item>,
    tool_index: HashMap<String, usize>,
    permission_index: HashMap<u64, usize>,
    pub plan: Vec<PlanEntry>,
    pub commands: Vec<SlashCommand>,
    pub config: Vec<ConfigOption>,
    pub usage: Option<Usage>,
    pub title: Option<String>,
    /// The turn that started and has not ended yet.
    open_turn: Option<u32>,
}

/// What a transcript holds besides its items, to rebuild it elsewhere (see
/// [`Transcript::from_parts`]).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TranscriptMeta {
    pub plan: Vec<PlanEntry>,
    pub commands: Vec<SlashCommand>,
    pub config: Vec<ConfigOption>,
    pub usage: Option<Usage>,
    pub title: Option<String>,
    pub open_turn: Option<u32>,
}

impl Transcript {
    pub fn new() -> Self {
        Self::default()
    }

    /// A transcript as it was elsewhere: some or all of its items, and the
    /// rest of its state. Later events apply to it as they did there.
    pub fn from_parts(items: Vec<Item>, meta: TranscriptMeta) -> Self {
        let mut tool_index = HashMap::new();
        let mut permission_index = HashMap::new();
        for (index, item) in items.iter().enumerate() {
            match item {
                Item::Tool(call) => {
                    tool_index.insert(call.id.clone(), index);
                }
                Item::Permission { request, .. } => {
                    permission_index.insert(request.request_id, index);
                }
                _ => {}
            }
        }
        Self {
            items,
            tool_index,
            permission_index,
            plan: meta.plan,
            commands: meta.commands,
            config: meta.config,
            usage: meta.usage,
            title: meta.title,
            open_turn: meta.open_turn,
        }
    }

    /// Everything but the items.
    pub fn meta(&self) -> TranscriptMeta {
        TranscriptMeta {
            plan: self.plan.clone(),
            commands: self.commands.clone(),
            config: self.config.clone(),
            usage: self.usage.clone(),
            title: self.title.clone(),
            open_turn: self.open_turn,
        }
    }

    pub fn items(&self) -> &[Item] {
        &self.items
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn item(&self, index: usize) -> Option<&Item> {
        self.items.get(index)
    }

    /// Permission requests that still wait for an answer.
    pub fn pending_permissions(&self) -> impl Iterator<Item = &PermissionRequest> {
        self.items.iter().filter_map(|item| match item {
            Item::Permission {
                request,
                outcome: None,
            } => Some(request),
            _ => None,
        })
    }

    /// The turn that started and has not ended, if any.
    pub fn open_turn(&self) -> Option<u32> {
        self.open_turn
    }

    /// Tokens used across every turn that reported them.
    pub fn token_totals(&self) -> Option<TurnUsage> {
        let mut total: Option<TurnUsage> = None;
        for item in &self.items {
            if let Item::TurnEnd {
                usage: Some(usage), ..
            } = item
            {
                total.get_or_insert_with(TurnUsage::default).add(usage);
            }
        }
        total
    }

    /// The tool call with this id, if the agent has reported it.
    pub fn tool_call(&self, id: &str) -> Option<&ToolCall> {
        match self.items.get(*self.tool_index.get(id)?)? {
            Item::Tool(call) => Some(call),
            _ => None,
        }
    }

    /// The first user prompt, used to title untitled threads.
    pub fn first_prompt(&self) -> Option<&str> {
        self.items.iter().find_map(|item| match item {
            Item::User { text, .. } => Some(text.as_str()),
            _ => None,
        })
    }

    /// The messages the agent got in `turn`, in order: those that started it,
    /// and any sent while it ran. For each, its text, who sent it, and what
    /// was attached.
    pub fn prompts(&self, turn: u32) -> impl Iterator<Item = (&str, &TurnOrigin, &[Attachment])> {
        self.items.iter().filter_map(move |item| match item {
            Item::User {
                turn: prompt_turn,
                text,
                origin,
                attachments,
            } if *prompt_turn == turn => Some((text.as_str(), origin, attachments.as_slice())),
            _ => None,
        })
    }

    /// Where the latest turn starts among the first `end` items: at the first
    /// of its messages, as more can be sent while it runs.
    pub fn last_turn_start(&self, end: usize) -> Option<usize> {
        let mut start = None;
        let mut latest = None;
        for (index, item) in self.items[..end].iter().enumerate().rev() {
            match item {
                Item::User { turn, .. } if latest.is_none_or(|latest| latest == *turn) => {
                    latest = Some(*turn);
                    start = Some(index);
                }
                Item::User { .. } => break,
                // An earlier turn's.
                Item::TurnEnd { .. } if start.is_some() => break,
                _ => {}
            }
        }
        start
    }

    /// Whether the latest turn changed files with the agent's editing tools.
    /// What a command it ran may have changed isn't known.
    pub fn last_turn_edited_files(&self) -> bool {
        let start = self.last_turn_start(self.items.len()).unwrap_or(0);
        self.items[start..].iter().any(|item| {
            matches!(item, Item::Tool(call)
                if call.status == ToolStatus::Completed
                    && matches!(call.kind, ToolKind::Edit | ToolKind::Delete | ToolKind::Move))
        })
    }

    /// The plan of the turn under way, else the last one there was.
    pub fn latest_plan(&self) -> &[PlanEntry] {
        if !self.plan.is_empty() {
            return &self.plan;
        }
        self.items
            .iter()
            .rev()
            .find_map(|item| match item {
                Item::TurnEnd { plan, .. } if !plan.is_empty() => Some(plan.as_slice()),
                _ => None,
            })
            .unwrap_or_default()
    }

    /// The text of the last agent reply, if any.
    pub fn last_agent_text(&self) -> Option<&str> {
        self.items.iter().rev().find_map(|item| match item {
            Item::Agent { text, .. } => Some(text.as_str()),
            _ => None,
        })
    }

    pub fn apply(&mut self, event: &ThreadEvent) -> Change {
        match event {
            ThreadEvent::UserPrompt {
                turn,
                text,
                origin,
                attachments,
            } => {
                // Each turn has its own plan, which a message sent while it
                // runs doesn't end.
                if self.open_turn.replace(*turn) != Some(*turn) {
                    self.plan.clear();
                }
                self.push(Item::User {
                    turn: *turn,
                    text: text.clone(),
                    origin: origin.clone(),
                    attachments: attachments.clone(),
                })
            }
            ThreadEvent::UserMessageChunk { text } => {
                if let Some(Item::User { text: existing, .. }) = self.items.last_mut() {
                    existing.push_str(text);
                    return self.updated_last();
                }
                self.push(Item::User {
                    turn: 0,
                    text: text.clone(),
                    origin: TurnOrigin::User,
                    attachments: Vec::new(),
                })
            }
            ThreadEvent::AgentMessageChunk { message_id, text } => {
                if let Some(index) = self.reply_to_continue(message_id, text) {
                    if let Some(Item::Agent { text: existing, .. }) = self.items.get_mut(index) {
                        existing.push_str(text);
                    }
                    return Change::Updated { index };
                }
                self.push(Item::Agent {
                    message_id: message_id.clone(),
                    text: text.clone(),
                })
            }
            ThreadEvent::ThoughtChunk { message_id, text } => {
                if let Some(Item::Thought {
                    message_id: last_id,
                    text: existing,
                    ..
                }) = self.items.last_mut()
                {
                    // The next step of the same thinking: a new paragraph.
                    if !same_message(last_id, message_id) {
                        existing.push_str("\n\n");
                        last_id.clone_from(message_id);
                    }
                    existing.push_str(text);
                    return self.updated_last();
                }
                self.push(Item::Thought {
                    message_id: message_id.clone(),
                    text: text.clone(),
                    done: false,
                })
            }
            ThreadEvent::ToolCall(call) => {
                if let Some(&index) = self.tool_index.get(&call.id) {
                    self.items[index] = Item::Tool(call.clone());
                    return Change::Updated { index };
                }
                let change = self.push(Item::Tool(call.clone()));
                self.tool_index
                    .insert(call.id.clone(), self.items.len() - 1);
                change
            }
            ThreadEvent::ToolCallUpdate(patch) => {
                if let Some(&index) = self.tool_index.get(&patch.id) {
                    if let Item::Tool(call) = &mut self.items[index] {
                        call.apply(patch);
                    }
                    return Change::Updated { index };
                }
                let change = self.push(Item::Tool(ToolCall::from_patch(patch)));
                self.tool_index
                    .insert(patch.id.clone(), self.items.len() - 1);
                change
            }
            ThreadEvent::PermissionRequested(request) => {
                let change = self.push(Item::Permission {
                    request: request.clone(),
                    outcome: None,
                });
                self.permission_index
                    .insert(request.request_id, self.items.len() - 1);
                change
            }
            ThreadEvent::PermissionResolved {
                request_id,
                outcome,
            } => match self.permission_index.get(request_id) {
                Some(&index) => {
                    if let Item::Permission {
                        outcome: existing, ..
                    } = &mut self.items[index]
                    {
                        *existing = Some(outcome.clone());
                    }
                    Change::Updated { index }
                }
                None => Change::None,
            },
            ThreadEvent::TurnEnded {
                turn,
                stop_reason,
                error,
            } => {
                self.open_turn = None;
                self.cancel_open_permissions();
                if *stop_reason == StopReason::Cancelled {
                    self.cancel_running_tools();
                }
                let plan = std::mem::take(&mut self.plan);
                self.push(Item::TurnEnd {
                    turn: *turn,
                    stop_reason: stop_reason.clone(),
                    error: error.clone(),
                    duration_ms: None,
                    usage: None,
                    plan,
                })
            }
            ThreadEvent::TurnStats {
                turn,
                duration_ms,
                usage,
            } => {
                let found = self
                    .items
                    .iter()
                    .rposition(|item| matches!(item, Item::TurnEnd { turn: t, .. } if t == turn));
                match found {
                    Some(index) => {
                        if let Item::TurnEnd {
                            duration_ms: d,
                            usage: u,
                            ..
                        } = &mut self.items[index]
                        {
                            if duration_ms.is_some() {
                                *d = *duration_ms;
                            }
                            if usage.is_some() {
                                *u = *usage;
                            }
                        }
                        Change::Updated { index }
                    }
                    None => Change::None,
                }
            }
            ThreadEvent::Notice { severity, text } => self.push(Item::Notice {
                severity: *severity,
                text: text.clone(),
            }),
            ThreadEvent::Plan { entries } => {
                self.plan = entries.clone();
                Change::Meta
            }
            ThreadEvent::AvailableCommands { commands } => {
                self.commands = commands.clone();
                Change::Meta
            }
            ThreadEvent::ConfigOptions { options } => {
                self.config = options.clone();
                Change::Meta
            }
            ThreadEvent::ConfigValueChanged { option_id, value } => {
                // An agent that switches modes itself (leaving Plan mode, say)
                // reports it as a legacy mode change, even when its mode is
                // one of its settings.
                let legacy = option_id == crate::LEGACY_MODE_OPTION_ID
                    && !self.config.iter().any(|option| &option.id == option_id);
                for option in &mut self.config {
                    let matches = &option.id == option_id
                        || (legacy && option.category == Some(ConfigCategory::Mode));
                    if matches && let ConfigKind::Select { current, .. } = &mut option.kind {
                        *current = value.clone();
                    }
                }
                Change::Meta
            }
            ThreadEvent::Usage(usage) => {
                self.usage = Some(usage.clone());
                Change::Meta
            }
            ThreadEvent::SessionInfo { title } => {
                if title.is_some() {
                    self.title = title.clone();
                }
                Change::Meta
            }
        }
    }

    /// Every group of steps (see [`Self::tool_group`]), in order.
    pub fn tool_groups(&self) -> Vec<Range<usize>> {
        let mut groups = Vec::new();
        let mut index = 0;
        while index < self.items.len() {
            match self.tool_group(index) {
                Some(group) => {
                    index = group.end;
                    groups.push(group);
                }
                None => index += 1,
            }
        }
        groups
    }

    /// The run of steps `index` is in, when they show as one group: tool
    /// calls that look around (read, search, run commands…) and the thinking
    /// before, between and after them. It takes two calls, or a call with
    /// thinking on both sides. Calls that change files stand alone, with
    /// their diffs, and so does what the agent is thinking now.
    pub fn tool_group(&self, index: usize) -> Option<Range<usize>> {
        let grouped = |index: usize| match self.items.get(index) {
            Some(Item::Tool(call)) => groups_with_others(call),
            Some(Item::Thought { done, .. }) => *done,
            _ => false,
        };
        if !grouped(index) {
            return None;
        }
        let mut start = index;
        while start > 0 && grouped(start - 1) {
            start -= 1;
        }
        let mut end = index + 1;
        while grouped(end) {
            end += 1;
        }
        // Thoughts are never next to each other, so any three steps have a
        // call among them, and two steps may be a thought and a call.
        let calls = self.items[start..end]
            .iter()
            .filter(|item| matches!(item, Item::Tool(_)))
            .count();
        (calls >= 2 || end - start >= 3).then_some(start..end)
    }

    /// What the agent is doing, going by its own output since it last said
    /// something to the human: the heading of what it's thinking about, or
    /// the kind of tool it's using now.
    pub fn doing(&self) -> Option<Doing> {
        let mut using = None;
        for item in self.items.iter().rev() {
            match item {
                Item::Thought { text, .. } => {
                    if let Some(heading) = thought_heading(text) {
                        return Some(Doing::Thinking(heading));
                    }
                }
                Item::Tool(call) => {
                    if using.is_none() && !call.status.is_final() {
                        using = Some(Doing::Using(call.kind));
                    }
                }
                Item::Permission { .. } | Item::Notice { .. } => {}
                Item::Agent { .. } | Item::User { .. } | Item::TurnEnd { .. } => break,
            }
        }
        using
    }

    /// The reply a message chunk carries on, if any: the last item when
    /// it's that reply. Agents can also keep streaming a reply while tool
    /// calls (their subagents', say), permission requests and messages the
    /// human sends meanwhile arrive; past those, it's the same reply when the
    /// ids match or, without ids, when it stopped mid-sentence.
    fn reply_to_continue(&self, message_id: &Option<String>, text: &str) -> Option<usize> {
        let mut passed = false;
        for (index, item) in self.items.iter().enumerate().rev() {
            match item {
                Item::Agent {
                    message_id: last_id,
                    text: last,
                } => {
                    let same = match (passed, last_id, message_id) {
                        (false, _, _) => same_message(last_id, message_id),
                        (true, Some(a), Some(b)) => a == b,
                        (true, None, None) => continues_sentence(last, text),
                        (true, _, _) => false,
                    };
                    return same.then_some(index);
                }
                Item::Tool(_) | Item::Permission { .. } => passed = true,
                // Sent while the agent was writing, which goes on.
                Item::User { turn, .. } if Some(*turn) == self.open_turn => passed = true,
                _ => return None,
            }
        }
        None
    }

    /// Adds an item. Whatever it is, the agent is done with the thought
    /// before it.
    fn push(&mut self, item: Item) -> Change {
        if let Some(Item::Thought { done, .. }) = self.items.last_mut() {
            *done = true;
        }
        self.items.push(item);
        Change::Inserted {
            index: self.items.len() - 1,
        }
    }

    fn updated_last(&self) -> Change {
        Change::Updated {
            index: self.items.len() - 1,
        }
    }

    fn cancel_open_permissions(&mut self) {
        for item in &mut self.items {
            if let Item::Permission { outcome, .. } = item
                && outcome.is_none()
            {
                *outcome = Some(PermissionOutcome::Cancelled);
            }
        }
    }

    fn cancel_running_tools(&mut self) {
        for item in &mut self.items {
            if let Item::Tool(call) = item
                && !call.status.is_final()
            {
                call.status = ToolStatus::Cancelled;
            }
        }
    }
}

/// What an agent is doing, for a line that says so.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Doing {
    /// In the agent's own words.
    Thinking(String),
    Using(ToolKind),
}

/// The longest sentence that does as a heading, in characters.
const MAX_HEADING: usize = 80;

/// What a thought is about, in a few words of its own: its last heading, as
/// some agents write them (`**Planning the fix**`), or else how its last
/// paragraph begins, if that's a short sentence. Nothing that's still being
/// written counts.
fn thought_heading(text: &str) -> Option<String> {
    let heading = text.lines().rev().find_map(|line| {
        let heading = line.trim().strip_prefix("**")?.strip_suffix("**")?.trim();
        (!heading.is_empty() && !heading.contains("**")).then_some(heading)
    });
    let words = match heading {
        Some(heading) => heading,
        None => text
            .rsplit("\n\n")
            .map(str::trim)
            .find(|paragraph| !paragraph.is_empty())
            .and_then(|paragraph| {
                let line = paragraph.lines().next()?;
                let end = line
                    .char_indices()
                    .find(|(at, c)| {
                        let rest = &line[at + c.len_utf8()..];
                        matches!(c, '.' | '!' | '?')
                            && (rest.is_empty() || rest.starts_with(char::is_whitespace))
                    })
                    .map(|(at, _)| at)?;
                Some(line[..end].trim_start_matches(['#', '-', '*', ' ']))
            })?,
    };
    let words = words.replace('`', "");
    let length = words.chars().count();
    (2..=MAX_HEADING).contains(&length).then_some(words)
}

/// Whether a tool call joins the calls around it in one group: everything
/// but changes to files, which keep their diffs in view.
fn groups_with_others(call: &ToolCall) -> bool {
    !matches!(
        call.kind,
        ToolKind::Edit | ToolKind::Delete | ToolKind::Move
    ) && !call
        .content
        .iter()
        .any(|content| matches!(content, crate::ToolContent::Diff { .. }))
}

/// Whether `next` carries on a reply that so far reads `text`: it stopped
/// mid-sentence, and `next` doesn't start a new sentence glued onto it.
fn continues_sentence(text: &str, next: &str) -> bool {
    let trimmed = text.trim_end();
    if text.ends_with('\n') || trimmed.ends_with("```") {
        return false;
    }
    match trimmed.chars().last() {
        None | Some('.' | '!' | '?' | ':' | '…') => return false,
        Some(_) => {}
    }
    // Chunks carry the space before a word, so a capital straight after the
    // last word starts a new reply ("Checking the tests" then "All pass"),
    // as does a new line.
    let glued = !text.ends_with(char::is_whitespace);
    match next.chars().next() {
        None | Some('\n') => false,
        Some(first) => !(glued && first.is_uppercase()),
    }
}

/// Chunks belong to the same message when the ids match, or when the agent
/// does not send ids at all.
fn same_message(last: &Option<String>, next: &Option<String>) -> bool {
    match (last, next) {
        (Some(a), Some(b)) => a == b,
        (_, None) => true,
        (None, Some(_)) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        AttachedImage, PermissionChoice, PermissionKind, PlanStatus, ToolCallPatch, ToolContent,
        ToolKind,
    };

    fn agent(text: &str) -> ThreadEvent {
        ThreadEvent::AgentMessageChunk {
            message_id: None,
            text: text.into(),
        }
    }

    fn thought(text: &str) -> ThreadEvent {
        ThreadEvent::ThoughtChunk {
            message_id: None,
            text: text.into(),
        }
    }

    fn prompt(turn: u32, text: &str) -> ThreadEvent {
        ThreadEvent::UserPrompt {
            turn,
            text: text.into(),
            origin: TurnOrigin::User,
            attachments: Vec::new(),
        }
    }

    #[test]
    fn streaming_chunks_merge_into_one_item() {
        let mut t = Transcript::new();
        assert_eq!(t.apply(&prompt(1, "hi")), Change::Inserted { index: 0 });
        assert_eq!(t.apply(&agent("Hel")), Change::Inserted { index: 1 });
        assert_eq!(t.apply(&agent("lo")), Change::Updated { index: 1 });
        assert_eq!(
            t.item(1),
            Some(&Item::Agent {
                message_id: None,
                text: "Hello".into()
            })
        );
    }

    #[test]
    fn a_plan_stays_with_its_turn() {
        let entry = |status| PlanEntry {
            content: "Do it".into(),
            status,
            priority: "medium".into(),
        };
        let plan = |status| ThreadEvent::Plan {
            entries: vec![entry(status)],
        };
        let end = |turn| ThreadEvent::TurnEnded {
            turn,
            stop_reason: StopReason::EndTurn,
            error: None,
        };
        let mut t = Transcript::new();
        t.apply(&prompt(1, "go"));
        t.apply(&plan(PlanStatus::InProgress));
        assert_eq!(t.plan.len(), 1);
        t.apply(&plan(PlanStatus::Completed));
        t.apply(&end(1));
        assert!(t.plan.is_empty(), "it isn't the next turn's");
        let Some(Item::TurnEnd { plan: kept, .. }) = t.item(1) else {
            panic!("{:?}", t.items());
        };
        assert_eq!(kept, &[entry(PlanStatus::Completed)]);

        // A turn without one, and one that came between turns.
        t.apply(&plan(PlanStatus::Pending));
        t.apply(&prompt(2, "thanks"));
        t.apply(&end(2));
        assert!(matches!(t.item(3), Some(Item::TurnEnd { plan, .. }) if plan.is_empty()));
        assert_eq!(t.latest_plan(), [entry(PlanStatus::Completed)]);

        // What was saved or sent before turns kept their plans still reads.
        let old = r#"{"type":"turn_end","turn":1,"stop_reason":"end_turn","error":null,
            "duration_ms":5,"usage":null}"#;
        let old: Item = serde_json::from_str(old).unwrap();
        assert!(matches!(&old, Item::TurnEnd { plan, .. } if plan.is_empty()));
        assert!(!serde_json::to_string(&old).unwrap().contains("plan"));
    }

    #[test]
    fn only_the_latest_turns_finished_edits_count() {
        let tool = |id: &str, kind, status| {
            ThreadEvent::ToolCall(ToolCall {
                id: id.into(),
                kind,
                status,
                ..Default::default()
            })
        };
        let mut t = Transcript::new();
        assert!(!t.last_turn_edited_files());
        t.apply(&prompt(1, "look"));
        t.apply(&tool("a", ToolKind::Read, ToolStatus::Completed));
        t.apply(&tool("b", ToolKind::Edit, ToolStatus::Failed));
        assert!(!t.last_turn_edited_files());
        t.apply(&tool("c", ToolKind::Edit, ToolStatus::Completed));
        assert!(t.last_turn_edited_files());
        t.apply(&prompt(1, "and the tests"));
        assert!(t.last_turn_edited_files(), "still the same turn");
        t.apply(&prompt(2, "thanks"));
        assert!(!t.last_turn_edited_files());
        t.apply(&prompt(2, "that's all"));
        assert!(!t.last_turn_edited_files());
    }

    #[test]
    fn a_message_sent_while_the_agent_works_joins_its_turn() {
        let chunk = |id: Option<&str>, text: &str| ThreadEvent::AgentMessageChunk {
            message_id: id.map(str::to_string),
            text: text.into(),
        };
        let texts = |t: &Transcript| -> Vec<String> {
            let items = t.items().iter();
            items
                .map(|item| match item {
                    Item::User { text, .. } => format!("> {text}"),
                    Item::Agent { text, .. } => text.clone(),
                    other => format!("{other:?}"),
                })
                .collect()
        };
        for id in [Some("m1"), None] {
            let mut t = Transcript::new();
            t.apply(&prompt(1, "fix it"));
            t.apply(&ThreadEvent::Plan {
                entries: vec![PlanEntry {
                    content: "Fix".into(),
                    status: PlanStatus::InProgress,
                    priority: Default::default(),
                }],
            });
            t.apply(&chunk(id, "I'll look at "));
            t.apply(&prompt(1, "in the header"));
            assert_eq!(t.plan.len(), 1, "its plan goes on");
            assert_eq!(t.open_turn(), Some(1));
            // The rest of what it was writing isn't cut off by the message.
            t.apply(&chunk(id, "the price."));
            t.apply(&chunk(id.map(|_| "m2"), "The header it is."));
            assert_eq!(
                texts(&t),
                [
                    "> fix it",
                    "I'll look at the price.",
                    "> in the header",
                    "The header it is."
                ],
                "{id:?}"
            );
            let sent: Vec<&str> = t.prompts(1).map(|(text, _, _)| text).collect();
            assert_eq!(sent, ["fix it", "in the header"]);
            assert_eq!(t.last_turn_start(t.len()), Some(0));

            t.apply(&ThreadEvent::TurnEnded {
                turn: 1,
                stop_reason: StopReason::EndTurn,
                error: None,
            });
            t.apply(&prompt(2, "thanks"));
            assert!(t.plan.is_empty());
            assert_eq!(t.last_turn_start(t.len()), Some(5));
            assert_eq!(t.last_turn_start(5), Some(0));
        }
    }

    #[test]
    fn a_transcript_rebuilt_from_its_parts_carries_on_the_same() {
        let started = [
            prompt(1, "go"),
            thought("hm"),
            read("a"),
            permission(7),
            agent("Reading the "),
        ];
        let next = [
            agent("file"),
            ThreadEvent::ToolCallUpdate(ToolCallPatch {
                id: "a".into(),
                status: Some(ToolStatus::Completed),
                ..Default::default()
            }),
            ThreadEvent::PermissionResolved {
                request_id: 7,
                outcome: PermissionOutcome::Cancelled,
            },
            ThreadEvent::TurnEnded {
                turn: 1,
                stop_reason: StopReason::EndTurn,
                error: None,
            },
        ];
        let mut here = Transcript::new();
        for event in &started {
            here.apply(event);
        }
        // Over the wire and back.
        let items = serde_json::to_string(here.items()).unwrap();
        let meta = serde_json::to_string(&here.meta()).unwrap();
        let mut there = Transcript::from_parts(
            serde_json::from_str(&items).unwrap(),
            serde_json::from_str(&meta).unwrap(),
        );
        assert_eq!(there.open_turn(), Some(1));
        for event in &next {
            assert_eq!(here.apply(event), there.apply(event));
        }
        assert_eq!(here.items(), there.items());
        assert_eq!(here.meta(), there.meta());
    }

    #[test]
    fn new_message_id_starts_new_item() {
        let mut t = Transcript::new();
        t.apply(&ThreadEvent::AgentMessageChunk {
            message_id: Some("a".into()),
            text: "one".into(),
        });
        let change = t.apply(&ThreadEvent::AgentMessageChunk {
            message_id: Some("b".into()),
            text: "two".into(),
        });
        assert_eq!(change, Change::Inserted { index: 1 });
    }

    #[test]
    fn thoughts_close_when_reply_starts() {
        let mut t = Transcript::new();
        t.apply(&thought("let me "));
        t.apply(&thought("think"));
        t.apply(&agent("answer"));
        assert_eq!(
            t.item(0),
            Some(&Item::Thought {
                message_id: None,
                text: "let me think".into(),
                done: true
            })
        );
        // A new thought after a reply is a new item.
        assert_eq!(t.apply(&thought("more")), Change::Inserted { index: 2 });
    }

    fn thought_step(id: &str, text: &str) -> ThreadEvent {
        ThreadEvent::ThoughtChunk {
            message_id: Some(id.into()),
            text: text.into(),
        }
    }

    #[test]
    fn a_thoughts_heading_is_what_it_is_about() {
        let about = |text: &str| thought_heading(text);
        let is = |words: &str| Some(words.to_string());
        assert_eq!(about("**Planning**\n\nI'll read it.\n"), is("Planning"));
        assert_eq!(
            about("**One**\n\nA.\n\n**Fixing `a.rs`**\n\nStill wri"),
            is("Fixing a.rs")
        );
        // Without one, a short first sentence of the last paragraph.
        assert_eq!(
            about("First. More.\n\nThe store comes next. It has"),
            is("The store comes next")
        );
        assert_eq!(
            about("Look in src/main.rs next."),
            is("Look in src/main.rs next")
        );
        // Not while it's being written, and not a whole paragraph.
        assert_eq!(about("**Planni"), None);
        assert_eq!(about("The store com"), None);
        let long = format!("{}.", "long ".repeat(30));
        assert_eq!(about(&long), None);
        assert_eq!(about(""), None);
    }

    #[test]
    fn says_what_the_agent_is_doing() {
        let mut t = Transcript::new();
        t.apply(&prompt(1, "go"));
        assert_eq!(t.doing(), None);
        let call = |id: &str, status| {
            ThreadEvent::ToolCall(ToolCall {
                id: id.into(),
                kind: ToolKind::Read,
                status,
                ..Default::default()
            })
        };
        t.apply(&call("a", ToolStatus::InProgress));
        assert_eq!(t.doing(), Some(Doing::Using(ToolKind::Read)));
        // Done with that, it may be thinking: nothing says so.
        t.apply(&call("a", ToolStatus::Completed));
        assert_eq!(t.doing(), None);
        // Its own words say more than the tool it uses for them.
        let thought = |text: &str| ThreadEvent::ThoughtChunk {
            message_id: None,
            text: text.into(),
        };
        t.apply(&thought("**Checking the store**\n\nIt"));
        t.apply(&call("b", ToolStatus::InProgress));
        let checking = Doing::Thinking("Checking the store".into());
        assert_eq!(t.doing(), Some(checking));
        // What it says to the human is on the screen already.
        t.apply(&ThreadEvent::AgentMessageChunk {
            message_id: None,
            text: "Found it.".into(),
        });
        assert_eq!(t.doing(), None);
    }

    #[test]
    fn thinking_in_numbered_steps_is_one_thought() {
        // Antigravity numbers each step of its reasoning, with usage
        // reports in between.
        let mut t = Transcript::new();
        t.apply(&prompt(1, "go"));
        t.apply(&thought_step("45", "First "));
        t.apply(&thought_step("45", "this.\n"));
        t.apply(&ThreadEvent::Usage(Usage::default()));
        assert_eq!(
            t.apply(&thought_step("47", "Then that.")),
            Change::Updated { index: 1 }
        );
        t.apply(&thought_step("47", " And more."));
        assert_eq!(
            t.item(1),
            Some(&Item::Thought {
                message_id: Some("47".into()),
                text: "First this.\n\n\nThen that. And more.".into(),
                done: false
            })
        );
        assert_eq!(t.len(), 2);
    }

    #[test]
    fn a_thought_ends_with_whatever_comes_next() {
        for next in [
            permission(1),
            read("a"),
            agent("ok"),
            ThreadEvent::Notice {
                severity: NoticeSeverity::Info,
                text: "note".into(),
            },
        ] {
            let mut t = Transcript::new();
            t.apply(&thought("hmm"));
            t.apply(&next);
            assert!(
                matches!(t.item(0), Some(Item::Thought { done: true, .. })),
                "{next:?}"
            );
        }
    }

    #[test]
    fn thinking_between_tool_calls_joins_their_group() {
        let mut t = Transcript::new();
        t.apply(&prompt(1, "go"));
        t.apply(&thought("where to look"));
        assert_eq!(t.tool_group(1), None, "thinking now");
        t.apply(&read("a"));
        assert_eq!(t.tool_group(1), None, "one thought, one call");
        // What it's thinking now stays out until it's done.
        t.apply(&thought("hmm"));
        assert_eq!(t.tool_groups(), vec![]);
        t.apply(&read("b"));
        assert_eq!(t.tool_groups(), vec![1..5]);
        t.apply(&thought("that's it"));
        assert_eq!(t.tool_groups(), vec![1..5]);
        t.apply(&agent("Found it."));
        assert_eq!(t.tool_groups(), vec![1..6]);
        // A call with thinking on both sides is a group too, and thinking
        // with no calls isn't.
        t.apply(&thought("one more"));
        t.apply(&read("c"));
        t.apply(&thought("right"));
        t.apply(&agent("Also this."));
        assert_eq!(t.tool_groups(), vec![1..6, 7..10]);
        t.apply(&thought("done?"));
        t.apply(&agent("Yes."));
        assert_eq!(t.tool_group(11), None);
    }

    #[test]
    fn tool_calls_upsert_and_split_messages() {
        let mut t = Transcript::new();
        t.apply(&agent("Let me read it."));
        t.apply(&ThreadEvent::ToolCall(ToolCall {
            id: "t1".into(),
            title: "Read file".into(),
            kind: ToolKind::Read,
            ..Default::default()
        }));
        let change = t.apply(&ThreadEvent::ToolCallUpdate(ToolCallPatch {
            id: "t1".into(),
            status: Some(ToolStatus::Completed),
            content: Some(vec![ToolContent::Text { text: "ok".into() }]),
            ..Default::default()
        }));
        assert_eq!(change, Change::Updated { index: 1 });
        match t.item(1) {
            Some(Item::Tool(call)) => {
                assert_eq!(call.title, "Read file");
                assert_eq!(call.status, ToolStatus::Completed);
                assert_eq!(call.content.len(), 1);
            }
            other => panic!("unexpected {other:?}"),
        }
        // Text after a tool call is a new agent message.
        assert_eq!(
            t.apply(&agent("It has one line.")),
            Change::Inserted { index: 2 }
        );
    }

    #[test]
    fn turn_stats_fill_in_the_turn_footer() {
        let mut t = Transcript::new();
        t.apply(&prompt(1, "a"));
        t.apply(&ThreadEvent::TurnEnded {
            turn: 1,
            stop_reason: StopReason::EndTurn,
            error: None,
        });
        let usage = TurnUsage {
            input_tokens: 1200,
            output_tokens: 300,
            total_tokens: 1500,
            ..Default::default()
        };
        assert_eq!(
            t.apply(&ThreadEvent::TurnStats {
                turn: 1,
                duration_ms: None,
                usage: Some(usage),
            }),
            Change::Updated { index: 1 }
        );
        t.apply(&ThreadEvent::TurnStats {
            turn: 1,
            duration_ms: Some(4200),
            usage: None,
        });
        assert!(matches!(
            t.item(1),
            Some(Item::TurnEnd {
                duration_ms: Some(4200),
                usage: Some(_),
                ..
            })
        ));
        // Stats for a turn that never ended change nothing.
        assert_eq!(
            t.apply(&ThreadEvent::TurnStats {
                turn: 9,
                duration_ms: Some(1),
                usage: None,
            }),
            Change::None
        );
        t.apply(&prompt(2, "b"));
        t.apply(&ThreadEvent::TurnEnded {
            turn: 2,
            stop_reason: StopReason::EndTurn,
            error: None,
        });
        t.apply(&ThreadEvent::TurnStats {
            turn: 2,
            duration_ms: None,
            usage: Some(usage),
        });
        assert_eq!(t.token_totals().unwrap().input_tokens, 2400);
    }

    #[test]
    fn tracks_the_open_turn() {
        let mut t = Transcript::new();
        assert_eq!(t.open_turn(), None);
        t.apply(&prompt(3, "go"));
        assert_eq!(t.open_turn(), Some(3));
        t.apply(&ThreadEvent::TurnEnded {
            turn: 3,
            stop_reason: StopReason::EndTurn,
            error: None,
        });
        assert_eq!(t.open_turn(), None);
    }

    #[test]
    fn tool_calls_are_found_by_id() {
        let mut t = Transcript::new();
        t.apply(&agent("before"));
        t.apply(&ThreadEvent::ToolCall(ToolCall {
            id: "t1".into(),
            title: "Edit".into(),
            kind: ToolKind::Edit,
            ..Default::default()
        }));
        assert_eq!(
            t.tool_call("t1").map(|call| call.kind),
            Some(ToolKind::Edit)
        );
        assert!(t.tool_call("missing").is_none());
    }

    #[test]
    fn update_for_unknown_tool_creates_it() {
        let mut t = Transcript::new();
        let change = t.apply(&ThreadEvent::ToolCallUpdate(ToolCallPatch {
            id: "x".into(),
            title: Some("Edit main.rs".into()),
            kind: Some(ToolKind::Edit),
            ..Default::default()
        }));
        assert_eq!(change, Change::Inserted { index: 0 });
    }

    fn permission(id: u64) -> ThreadEvent {
        ThreadEvent::PermissionRequested(PermissionRequest {
            request_id: id,
            tool_call_id: Some("t1".into()),
            title: "Run tests".into(),
            tool_kind: ToolKind::Execute,
            options: vec![PermissionChoice {
                id: "allow".into(),
                name: "Allow".into(),
                kind: PermissionKind::AllowOnce,
            }],
        })
    }

    #[test]
    fn permission_resolution_updates_card() {
        let mut t = Transcript::new();
        t.apply(&permission(7));
        assert_eq!(t.pending_permissions().count(), 1);
        let change = t.apply(&ThreadEvent::PermissionResolved {
            request_id: 7,
            outcome: PermissionOutcome::Selected {
                option_id: "allow".into(),
                kind: PermissionKind::AllowOnce,
                automatic: false,
            },
        });
        assert_eq!(change, Change::Updated { index: 0 });
        assert_eq!(t.pending_permissions().count(), 0);
    }

    #[test]
    fn cancelled_turn_cancels_open_work() {
        let mut t = Transcript::new();
        t.apply(&ThreadEvent::ToolCall(ToolCall {
            id: "t1".into(),
            title: "Run".into(),
            status: ToolStatus::InProgress,
            ..Default::default()
        }));
        t.apply(&permission(1));
        t.apply(&thought("hmm"));
        t.apply(&ThreadEvent::TurnEnded {
            turn: 1,
            stop_reason: StopReason::Cancelled,
            error: None,
        });
        assert_eq!(t.pending_permissions().count(), 0);
        assert!(matches!(
            t.item(0),
            Some(Item::Tool(ToolCall {
                status: ToolStatus::Cancelled,
                ..
            }))
        ));
        assert!(matches!(t.item(2), Some(Item::Thought { done: true, .. })));
    }

    fn read(id: &str) -> ThreadEvent {
        ThreadEvent::ToolCall(ToolCall {
            id: id.into(),
            title: "Running view_file".into(),
            kind: ToolKind::Read,
            status: ToolStatus::InProgress,
            ..Default::default()
        })
    }

    #[test]
    fn a_reply_streams_on_past_its_subagents_tool_calls() {
        // Antigravity streams its reply while its subagents read files.
        let mut t = Transcript::new();
        t.apply(&prompt(1, "review it"));
        t.apply(&agent("I'"));
        t.apply(&read("p:1"));
        t.apply(&read("p:2"));
        assert_eq!(
            t.apply(&agent("ve verified the build")),
            Change::Updated { index: 1 }
        );
        t.apply(&read("p:3"));
        t.apply(&permission(7));
        assert_eq!(
            t.apply(&agent(" and the tests.")),
            Change::Updated { index: 1 }
        );
        assert_eq!(
            t.last_agent_text(),
            Some("I've verified the build and the tests.")
        );
        assert_eq!(t.len(), 6);
    }

    #[test]
    fn a_reply_after_tool_calls_starts_anew() {
        let mut t = Transcript::new();
        // A finished sentence, or one that ended without punctuation and a
        // new one glued on.
        for (turn, (before, after)) in [
            ("Let me read the config.", "It sets"),
            ("Let me look at these:", "the first"),
            ("Running the tests", "All pass."),
            ("Done\n", "next"),
            ("Checking the tests", "\n\nThey pass."),
        ]
        .into_iter()
        .enumerate()
        {
            t.apply(&prompt(turn as u32 + 1, "check"));
            let index = t.len();
            t.apply(&agent(before));
            t.apply(&read(&format!("read-{index}")));
            assert_eq!(
                t.apply(&agent(after)),
                Change::Inserted { index: index + 2 }
            );
        }
        // A thought in between is a new step too.
        t.apply(&prompt(9, "again"));
        t.apply(&agent("Reading"));
        t.apply(&thought("hmm"));
        assert!(matches!(t.apply(&agent(" more")), Change::Inserted { .. }));
        // Ids decide when the agent sends them.
        let id = |text: &str, id: &str| ThreadEvent::AgentMessageChunk {
            message_id: Some(id.into()),
            text: text.into(),
        };
        t.apply(&id("Checking the", "a"));
        t.apply(&read("x"));
        assert!(matches!(
            t.apply(&id(" tests", "b")),
            Change::Inserted { .. }
        ));
        let index = t.len() - 1;
        t.apply(&read("y"));
        assert_eq!(t.apply(&id(" and lints", "b")), Change::Updated { index });
    }

    #[test]
    fn tool_calls_that_look_around_group_together() {
        let mut t = Transcript::new();
        t.apply(&prompt(1, "go"));
        t.apply(&read("a"));
        assert_eq!(t.tool_group(1), None, "one call stands alone");
        t.apply(&read("b"));
        t.apply(&ThreadEvent::ToolCall(ToolCall {
            id: "c".into(),
            title: "rg -n foo".into(),
            kind: ToolKind::Execute,
            ..Default::default()
        }));
        assert_eq!(t.tool_group(1), Some(1..4));
        assert_eq!(t.tool_group(3), Some(1..4));
        // An edit stands alone and ends the group.
        t.apply(&ThreadEvent::ToolCall(ToolCall {
            id: "d".into(),
            title: "Edit".into(),
            kind: ToolKind::Edit,
            ..Default::default()
        }));
        assert_eq!(t.tool_group(4), None);
        t.apply(&read("e"));
        t.apply(&agent("Found it."));
        t.apply(&read("f"));
        assert_eq!(t.tool_group(5), None);
        assert_eq!(t.tool_group(0), None);
        // A call that turns out to change a file leaves its group, diff and
        // all, and the calls around it regroup.
        t.apply(&read("g"));
        t.apply(&read("h"));
        t.apply(&read("i"));
        assert_eq!(t.tool_groups(), vec![1..4, 7..11]);
        t.apply(&ThreadEvent::ToolCallUpdate(ToolCallPatch {
            id: "g".into(),
            content: Some(vec![ToolContent::Diff {
                path: "a.txt".into(),
                old_text: None,
                new_text: "hi".into(),
            }]),
            ..Default::default()
        }));
        assert_eq!(t.tool_group(8), None);
        assert_eq!(t.tool_groups(), vec![1..4, 9..11]);
    }

    #[test]
    fn events_round_trip_through_json() {
        let events = vec![
            prompt(1, "hi"),
            agent("hello"),
            permission(3),
            ThreadEvent::TurnEnded {
                turn: 1,
                stop_reason: StopReason::EndTurn,
                error: None,
            },
        ];
        let json = serde_json::to_string(&events).unwrap();
        let back: Vec<ThreadEvent> = serde_json::from_str(&json).unwrap();
        assert_eq!(events, back);
    }

    #[test]
    fn attachments_stay_with_their_message() {
        let picture = Attachment {
            name: "shot.png".into(),
            path: "/work/shot.png".into(),
            size: 9,
            image: Some(AttachedImage {
                path: "/helm/1.png".into(),
                mime_type: "image/png".into(),
                width: 4,
                height: 3,
                thumbnail: "/helm/1-small.png".into(),
            }),
        };
        let sent = ThreadEvent::UserPrompt {
            turn: 1,
            text: String::new(),
            origin: TurnOrigin::User,
            attachments: vec![picture.clone()],
        };
        let json = serde_json::to_string(&sent).unwrap();
        assert_eq!(serde_json::from_str::<ThreadEvent>(&json).unwrap(), sent);
        let mut t = Transcript::new();
        t.apply(&sent);
        assert_eq!(
            t.prompts(1).next(),
            Some(("", &TurnOrigin::User, &[picture][..])),
            "to send again after signing in"
        );

        // Saved by a Helm that had none, or sent to a phone that doesn't
        // know them: a message without any looks as it always did.
        let old = r#"{"type":"user_prompt","turn":1,"text":"hi","origin":"user"}"#;
        assert_eq!(
            serde_json::from_str::<ThreadEvent>(old).unwrap(),
            prompt(1, "hi")
        );
        assert_eq!(serde_json::to_string(&prompt(1, "hi")).unwrap(), old);
    }

    #[test]
    fn a_mode_the_agent_switches_to_itself_shows() {
        let mode = ConfigOption {
            id: "mode".into(),
            name: "Mode".into(),
            description: None,
            category: Some(ConfigCategory::Mode),
            kind: ConfigKind::Select {
                current: "plan".into(),
                choices: ["default", "plan"]
                    .into_iter()
                    .map(|value| crate::ConfigChoice {
                        value: value.into(),
                        name: value.into(),
                        description: None,
                        group: None,
                    })
                    .collect(),
            },
        };
        let mut t = Transcript::new();
        t.apply(&ThreadEvent::ConfigOptions {
            options: vec![mode],
        });
        // Leaving Plan mode, reported the legacy way.
        t.apply(&ThreadEvent::ConfigValueChanged {
            option_id: crate::LEGACY_MODE_OPTION_ID.into(),
            value: "default".into(),
        });
        assert_eq!(t.config[0].current_value(), Some("default"));
    }
}
