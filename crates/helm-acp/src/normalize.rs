//! ACP v1 wire types → Helm's normalized [`ThreadEvent`]s.
//!
//! Unknown or unsupported updates are dropped with a trace log rather than
//! failing the session: agents add new update kinds faster than clients.

use agent_client_protocol::schema::MaybeUndefined;
use agent_client_protocol::v1::schema as acp;
use helm_core::{
    ConfigCategory, ConfigChoice, ConfigKind, ConfigOption, LEGACY_MODE_OPTION_ID, Location,
    NoticeSeverity, PermissionChoice, PermissionKind, PlanEntry, PlanStatus, SlashCommand,
    StopReason, ThreadEvent, ToolCall, ToolCallPatch, ToolContent, ToolKind, ToolStatus, TurnUsage,
    Usage,
};

/// Translates one `session/update` payload.
pub fn normalize_update(update: acp::SessionUpdate) -> Vec<ThreadEvent> {
    use acp::SessionUpdate as U;
    match update {
        U::UserMessageChunk(chunk) => vec![ThreadEvent::UserMessageChunk {
            text: content_text(&chunk.content),
        }],
        U::AgentMessageChunk(chunk) => vec![ThreadEvent::AgentMessageChunk {
            message_id: chunk.message_id.map(|id| id.0.to_string()),
            text: content_text(&chunk.content),
        }],
        U::AgentThoughtChunk(chunk) => vec![ThreadEvent::ThoughtChunk {
            message_id: chunk.message_id.map(|id| id.0.to_string()),
            text: content_text(&chunk.content),
        }],
        U::ToolCall(call) => vec![ThreadEvent::ToolCall(tool_call(call))],
        U::ToolCallUpdate(update) => vec![ThreadEvent::ToolCallUpdate(tool_patch(update))],
        U::Plan(plan) => vec![ThreadEvent::Plan {
            entries: plan.entries.into_iter().map(plan_entry).collect(),
        }],
        U::AvailableCommandsUpdate(update) => vec![ThreadEvent::AvailableCommands {
            commands: update
                .available_commands
                .into_iter()
                .map(|command| SlashCommand {
                    input_hint: command.input.map(|input| match input {
                        acp::AvailableCommandInput::Unstructured(input) => input.hint,
                        _ => String::new(),
                    }),
                    name: command.name,
                    description: command.description,
                })
                .collect(),
        }],
        U::CurrentModeUpdate(update) => vec![ThreadEvent::ConfigValueChanged {
            option_id: LEGACY_MODE_OPTION_ID.into(),
            value: update.current_mode_id.0.to_string(),
        }],
        U::ConfigOptionUpdate(update) => vec![ThreadEvent::ConfigOptions {
            options: config_options(update.config_options),
        }],
        U::SessionInfoUpdate(update) => match update.title {
            MaybeUndefined::Value(title) => vec![ThreadEvent::SessionInfo { title: Some(title) }],
            _ => Vec::new(),
        },
        U::UsageUpdate(update) => vec![ThreadEvent::Usage(Usage {
            used_tokens: update.used,
            context_size: update.size,
            cost: update.cost.map(|cost| (cost.amount, cost.currency)),
        })],
        U::Notice(notice) => {
            let mut text = notice.title;
            if let Some(description) = notice.description {
                text.push_str("\n\n");
                text.push_str(&description);
            }
            vec![ThreadEvent::Notice {
                severity: match notice.severity {
                    acp::NoticeSeverity::Warning => NoticeSeverity::Warning,
                    acp::NoticeSeverity::Error => NoticeSeverity::Error,
                    _ => NoticeSeverity::Info,
                },
                text,
            }]
        }
        other => {
            tracing::trace!(?other, "ignoring unsupported session update");
            Vec::new()
        }
    }
}

/// Renders a content block as Markdown-ish text.
pub(crate) fn content_text(block: &acp::ContentBlock) -> String {
    match block {
        acp::ContentBlock::Text(text) => text.text.clone(),
        acp::ContentBlock::ResourceLink(link) => {
            let label = link.title.clone().unwrap_or_else(|| link.name.clone());
            format!("[{label}]({})", link.uri)
        }
        acp::ContentBlock::Image(_) => "*[image]*".into(),
        acp::ContentBlock::Audio(_) => "*[audio]*".into(),
        acp::ContentBlock::Resource(resource) => match &resource.resource {
            acp::EmbeddedResourceResource::TextResourceContents(text) => {
                format!("```\n{}\n```", text.text)
            }
            _ => "*[resource]*".into(),
        },
        _ => String::new(),
    }
}

fn tool_kind(kind: acp::ToolKind) -> ToolKind {
    match kind {
        acp::ToolKind::Read => ToolKind::Read,
        acp::ToolKind::Edit => ToolKind::Edit,
        acp::ToolKind::Delete => ToolKind::Delete,
        acp::ToolKind::Move => ToolKind::Move,
        acp::ToolKind::Search => ToolKind::Search,
        acp::ToolKind::Execute => ToolKind::Execute,
        acp::ToolKind::Think => ToolKind::Think,
        acp::ToolKind::Fetch => ToolKind::Fetch,
        acp::ToolKind::SwitchMode => ToolKind::SwitchMode,
        _ => ToolKind::Other,
    }
}

fn tool_status(status: acp::ToolCallStatus) -> ToolStatus {
    match status {
        acp::ToolCallStatus::Pending => ToolStatus::Pending,
        acp::ToolCallStatus::InProgress => ToolStatus::InProgress,
        acp::ToolCallStatus::Completed => ToolStatus::Completed,
        acp::ToolCallStatus::Failed => ToolStatus::Failed,
        _ => ToolStatus::InProgress,
    }
}

fn tool_content(content: acp::ToolCallContent) -> ToolContent {
    match content {
        acp::ToolCallContent::Content(content) => ToolContent::Text {
            text: content_text(&content.content),
        },
        acp::ToolCallContent::Diff(diff) => ToolContent::Diff {
            path: diff.path,
            old_text: diff.old_text,
            new_text: diff.new_text,
        },
        acp::ToolCallContent::Terminal(terminal) => ToolContent::Terminal {
            terminal_id: terminal.terminal_id.0.to_string(),
        },
        other => ToolContent::Other {
            summary: format!("{other:?}"),
        },
    }
}

fn location(location: acp::ToolCallLocation) -> Location {
    Location {
        path: location.path,
        line: location.line,
    }
}

fn tool_call(call: acp::ToolCall) -> ToolCall {
    ToolCall {
        id: call.tool_call_id.0.to_string(),
        title: call.title,
        kind: tool_kind(call.kind),
        status: tool_status(call.status),
        content: call.content.into_iter().map(tool_content).collect(),
        locations: call.locations.into_iter().map(location).collect(),
        raw_input: call.raw_input,
        raw_output: call.raw_output,
    }
}

pub(crate) fn tool_patch(update: acp::ToolCallUpdate) -> ToolCallPatch {
    let fields = update.fields;
    ToolCallPatch {
        id: update.tool_call_id.0.to_string(),
        title: fields.title,
        kind: fields.kind.map(tool_kind),
        status: fields.status.map(tool_status),
        content: fields
            .content
            .map(|content| content.into_iter().map(tool_content).collect()),
        locations: fields
            .locations
            .map(|locations| locations.into_iter().map(location).collect()),
        raw_input: fields.raw_input,
        raw_output: fields.raw_output,
    }
}

fn plan_entry(entry: acp::PlanEntry) -> PlanEntry {
    PlanEntry {
        content: entry.content,
        status: match entry.status {
            acp::PlanEntryStatus::InProgress => PlanStatus::InProgress,
            acp::PlanEntryStatus::Completed => PlanStatus::Completed,
            _ => PlanStatus::Pending,
        },
        priority: match entry.priority {
            acp::PlanEntryPriority::High => "high",
            acp::PlanEntryPriority::Low => "low",
            _ => "medium",
        }
        .into(),
    }
}

pub(crate) fn config_options(options: Vec<acp::SessionConfigOption>) -> Vec<ConfigOption> {
    options.into_iter().filter_map(config_option).collect()
}

fn config_option(option: acp::SessionConfigOption) -> Option<ConfigOption> {
    let kind = match option.kind {
        acp::SessionConfigKind::Select(select) => {
            let choices = match select.options {
                acp::SessionConfigSelectOptions::Ungrouped(options) => options
                    .into_iter()
                    .map(|choice| ConfigChoice {
                        value: choice.value.0.to_string(),
                        name: choice.name,
                        description: choice.description,
                        group: None,
                    })
                    .collect(),
                acp::SessionConfigSelectOptions::Grouped(groups) => groups
                    .into_iter()
                    .flat_map(|group| {
                        let group_name = group.name;
                        group.options.into_iter().map(move |choice| ConfigChoice {
                            value: choice.value.0.to_string(),
                            name: choice.name,
                            description: choice.description,
                            group: Some(group_name.clone()),
                        })
                    })
                    .collect(),
                _ => Vec::new(),
            };
            ConfigKind::Select {
                current: select.current_value.0.to_string(),
                choices,
            }
        }
        acp::SessionConfigKind::Boolean(boolean) => ConfigKind::Boolean {
            current: boolean.current_value,
        },
        _ => return None,
    };
    Some(ConfigOption {
        id: option.id.0.to_string(),
        name: option.name,
        description: option.description,
        category: option.category.map(|category| match category {
            acp::SessionConfigOptionCategory::Mode => ConfigCategory::Mode,
            acp::SessionConfigOptionCategory::Model => ConfigCategory::Model,
            acp::SessionConfigOptionCategory::ModelConfig => ConfigCategory::ModelConfig,
            acp::SessionConfigOptionCategory::ThoughtLevel => ConfigCategory::ThoughtLevel,
            acp::SessionConfigOptionCategory::Other(other) => ConfigCategory::Other(other),
            other => ConfigCategory::Other(format!("{other:?}")),
        }),
        kind,
    })
}

/// Folds legacy session modes into a select option so the UI has one picker path.
pub(crate) fn legacy_modes(modes: acp::SessionModeState) -> ConfigOption {
    ConfigOption {
        id: LEGACY_MODE_OPTION_ID.into(),
        name: "Mode".into(),
        description: None,
        category: Some(ConfigCategory::Mode),
        kind: ConfigKind::Select {
            current: modes.current_mode_id.0.to_string(),
            choices: modes
                .available_modes
                .into_iter()
                .map(|mode| ConfigChoice {
                    value: mode.id.0.to_string(),
                    name: mode.name,
                    description: mode.description,
                    group: None,
                })
                .collect(),
        },
    }
}

pub(crate) fn permission_kind(kind: acp::PermissionOptionKind) -> PermissionKind {
    match kind {
        acp::PermissionOptionKind::AllowOnce => PermissionKind::AllowOnce,
        acp::PermissionOptionKind::AllowAlways => PermissionKind::AllowAlways,
        acp::PermissionOptionKind::RejectAlways => PermissionKind::RejectAlways,
        _ => PermissionKind::RejectOnce,
    }
}

pub(crate) fn permission_choices(options: &[acp::PermissionOption]) -> Vec<PermissionChoice> {
    options
        .iter()
        .map(|option| PermissionChoice {
            id: option.option_id.0.to_string(),
            name: option.name.clone(),
            kind: permission_kind(option.kind),
        })
        .collect()
}

pub(crate) fn turn_usage(usage: &acp::Usage) -> TurnUsage {
    TurnUsage {
        input_tokens: usage.input_tokens,
        output_tokens: usage.output_tokens,
        thought_tokens: usage.thought_tokens,
        cached_read_tokens: usage.cached_read_tokens,
        cached_write_tokens: usage.cached_write_tokens,
        total_tokens: usage.total_tokens,
    }
}

pub(crate) fn stop_reason(reason: acp::StopReason) -> StopReason {
    match reason {
        acp::StopReason::EndTurn => StopReason::EndTurn,
        acp::StopReason::MaxTokens => StopReason::MaxTokens,
        acp::StopReason::MaxTurnRequests => StopReason::MaxTurnRequests,
        acp::StopReason::Refusal => StopReason::Refusal,
        acp::StopReason::Cancelled => StopReason::Cancelled,
        other => StopReason::Other(format!("{other:?}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn update(json: serde_json::Value) -> Vec<ThreadEvent> {
        let update: acp::SessionUpdate = serde_json::from_value(json).expect("valid update");
        normalize_update(update)
    }

    #[test]
    fn agent_and_thought_chunks() {
        let events = update(serde_json::json!({
            "sessionUpdate": "agent_message_chunk",
            "content": {"type": "text", "text": "Hello"}
        }));
        assert_eq!(
            events,
            vec![ThreadEvent::AgentMessageChunk {
                message_id: None,
                text: "Hello".into()
            }]
        );
        let events = update(serde_json::json!({
            "sessionUpdate": "agent_thought_chunk",
            "content": {"type": "text", "text": "Hmm"}
        }));
        assert!(matches!(&events[0], ThreadEvent::ThoughtChunk { text, .. } if text == "Hmm"));
    }

    #[test]
    fn tool_call_with_diff() {
        let events = update(serde_json::json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "call_1",
            "title": "Edit src/main.rs",
            "kind": "edit",
            "status": "pending",
            "content": [{
                "type": "diff",
                "path": "/repo/src/main.rs",
                "oldText": "fn main() {}",
                "newText": "fn main() { println!(\"hi\"); }"
            }],
            "locations": [{"path": "/repo/src/main.rs", "line": 1}]
        }));
        let ThreadEvent::ToolCall(call) = &events[0] else {
            panic!("expected tool call, got {events:?}");
        };
        assert_eq!(call.id, "call_1");
        assert_eq!(call.kind, ToolKind::Edit);
        assert_eq!(call.status, ToolStatus::Pending);
        assert!(matches!(
            &call.content[0],
            ToolContent::Diff {
                old_text: Some(_),
                ..
            }
        ));
        assert_eq!(call.locations[0].line, Some(1));
    }

    #[test]
    fn tool_call_update_is_partial() {
        let events = update(serde_json::json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "call_1",
            "status": "completed"
        }));
        let ThreadEvent::ToolCallUpdate(patch) = &events[0] else {
            panic!("expected patch");
        };
        assert_eq!(patch.status, Some(ToolStatus::Completed));
        assert_eq!(patch.title, None);
        assert_eq!(patch.content, None);
    }

    #[test]
    fn plan_and_commands() {
        let events = update(serde_json::json!({
            "sessionUpdate": "plan",
            "entries": [
                {"content": "Read code", "priority": "high", "status": "completed"},
                {"content": "Write fix", "priority": "medium", "status": "in_progress"}
            ]
        }));
        let ThreadEvent::Plan { entries } = &events[0] else {
            panic!()
        };
        assert_eq!(entries[1].status, PlanStatus::InProgress);

        let events = update(serde_json::json!({
            "sessionUpdate": "available_commands_update",
            "availableCommands": [
                {"name": "review", "description": "Review changes", "input": {"hint": "focus"}}
            ]
        }));
        let ThreadEvent::AvailableCommands { commands } = &events[0] else {
            panic!()
        };
        assert_eq!(commands[0].input_hint.as_deref(), Some("focus"));
    }

    #[test]
    fn config_options_flatten_groups() {
        let events = update(serde_json::json!({
            "sessionUpdate": "config_option_update",
            "configOptions": [{
                "id": "model",
                "name": "Model",
                "category": "model",
                "type": "select",
                "currentValue": "sonnet",
                "options": [
                    {"group": "anthropic", "name": "Anthropic", "options": [
                        {"value": "sonnet", "name": "Sonnet"},
                        {"value": "opus", "name": "Opus"}
                    ]}
                ]
            }]
        }));
        let ThreadEvent::ConfigOptions { options } = &events[0] else {
            panic!("{events:?}")
        };
        assert_eq!(options[0].category, Some(ConfigCategory::Model));
        assert_eq!(options[0].current_label(), "Sonnet");
        let ConfigKind::Select { choices, .. } = &options[0].kind else {
            panic!()
        };
        assert_eq!(choices.len(), 2);
        assert_eq!(choices[1].group.as_deref(), Some("Anthropic"));
    }

    #[test]
    fn unknown_updates_are_ignored() {
        let parsed: Result<acp::SessionUpdate, _> = serde_json::from_value(serde_json::json!({
            "sessionUpdate": "something_new",
            "foo": 1
        }));
        // Either the schema rejects it (the connection drops the notification)
        // or it maps to a variant we ignore; both are fine as long as we never panic.
        if let Ok(update) = parsed {
            let _ = normalize_update(update);
        }
    }
}
