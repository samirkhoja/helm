//! Folds [`ThreadEvent`]s into the ordered items a thread renders.

use std::collections::HashMap;

use crate::{
    ConfigKind, ConfigOption, NoticeSeverity, PermissionOutcome, PermissionRequest, PlanEntry,
    SlashCommand, StopReason, ThreadEvent, ToolCall, ToolStatus, TurnOrigin, TurnUsage, Usage,
};

/// One renderable entry in a thread.
#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    User {
        turn: u32,
        text: String,
        origin: TurnOrigin,
    },
    Agent {
        message_id: Option<String>,
        text: String,
    },
    Thought {
        message_id: Option<String>,
        text: String,
        /// The agent moved on (reply, tool call, or end of turn).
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

impl Transcript {
    pub fn new() -> Self {
        Self::default()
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

    /// The prompt that started `turn`, and who sent it.
    pub fn prompt(&self, turn: u32) -> Option<(&str, TurnOrigin)> {
        self.items.iter().rev().find_map(|item| match item {
            Item::User {
                turn: prompt_turn,
                text,
                origin,
            } if *prompt_turn == turn => Some((text.as_str(), *origin)),
            _ => None,
        })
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
            ThreadEvent::UserPrompt { turn, text, origin } => {
                self.open_turn = Some(*turn);
                self.close_thoughts();
                self.push(Item::User {
                    turn: *turn,
                    text: text.clone(),
                    origin: *origin,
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
                })
            }
            ThreadEvent::AgentMessageChunk { message_id, text } => {
                if let Some(Item::Agent {
                    message_id: last_id,
                    text: existing,
                }) = self.items.last_mut()
                    && same_message(last_id, message_id)
                {
                    existing.push_str(text);
                    return self.updated_last();
                }
                self.close_thoughts();
                self.push(Item::Agent {
                    message_id: message_id.clone(),
                    text: text.clone(),
                })
            }
            ThreadEvent::ThoughtChunk { message_id, text } => {
                if let Some(Item::Thought {
                    message_id: last_id,
                    text: existing,
                    done: false,
                }) = self.items.last_mut()
                    && same_message(last_id, message_id)
                {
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
                self.close_thoughts();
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
                self.close_thoughts();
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
                self.close_thoughts();
                self.cancel_open_permissions();
                if *stop_reason == StopReason::Cancelled {
                    self.cancel_running_tools();
                }
                self.push(Item::TurnEnd {
                    turn: *turn,
                    stop_reason: stop_reason.clone(),
                    error: error.clone(),
                    duration_ms: None,
                    usage: None,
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
                for option in &mut self.config {
                    if &option.id == option_id
                        && let ConfigKind::Select { current, .. } = &mut option.kind
                    {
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

    fn push(&mut self, item: Item) -> Change {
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

    /// Marks trailing open thoughts as done. Thoughts are only ever open at
    /// the tail, so this stops at the first non-thought item.
    fn close_thoughts(&mut self) {
        for item in self.items.iter_mut().rev() {
            match item {
                Item::Thought { done, .. } if !*done => *done = true,
                Item::Thought { .. } => {}
                _ => break,
            }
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
    use crate::{PermissionChoice, PermissionKind, ToolCallPatch, ToolContent, ToolKind};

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

    #[test]
    fn tool_calls_upsert_and_split_messages() {
        let mut t = Transcript::new();
        t.apply(&agent("before"));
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
        assert_eq!(t.apply(&agent("after")), Change::Inserted { index: 2 });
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
}
