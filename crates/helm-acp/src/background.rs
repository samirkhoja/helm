//! What an agent leaves running, as it says over ACP.
//!
//! ACP v1 has nothing for this. The adapters for Claude Code and Codex agreed
//! on an extension, and send it only to a client that declares it. Agents that
//! don't know it ignore the declaration. (ACP v2 has background work of its
//! own.)

use std::path::PathBuf;

use agent_client_protocol::v1::ConnectionTo;
use agent_client_protocol::v1::schema as acp;
use agent_client_protocol::{Agent, Error, JsonRpcMessage, JsonRpcNotification, UntypedMessage};
use helm_core::background::{BackgroundEvent, BackgroundTask, TaskEnd, TaskKind};
use serde_json::{Value, json};

const UPDATE_METHOD: &str = "session/update";
const STOP_METHOD: &str = "_session/async_task/stop";

/// Codex's adapter sends what commands print to a client that says it adds
/// that up. Claude Code's has it in its tool calls, and takes it out of them
/// for such a client.
const OUTPUT_KEY: &str = "terminal_output_delta";

/// What Helm tells an agent it can take.
pub(crate) fn client_capabilities(command_output: bool) -> acp::ClientCapabilities {
    let mut meta = acp::Meta::new();
    meta.insert(
        "jetbrains".into(),
        json!({ "air": { "version": 1, "capabilities": ["asyncTasks"] } }),
    );
    if command_output {
        meta.insert(OUTPUT_KEY.into(), true.into());
    }
    acp::ClientCapabilities::new().meta(meta)
}

/// A `session/update`, with those that aren't part of ACP.
#[derive(Clone, Debug)]
pub(crate) enum Update {
    Session(Box<acp::SessionNotification>),
    Background(BackgroundEvent),
    /// Something newer, or broken.
    Unknown,
}

impl JsonRpcMessage for Update {
    fn matches_method(method: &str) -> bool {
        method == UPDATE_METHOD
    }

    fn method(&self) -> &str {
        UPDATE_METHOD
    }

    fn to_untyped_message(&self) -> Result<UntypedMessage, Error> {
        match self {
            Update::Session(notification) => notification.to_untyped_message(),
            // Helm only ever receives them.
            Update::Background(_) | Update::Unknown => Err(Error::method_not_found()),
        }
    }

    fn parse_message(method: &str, params: &Value) -> Result<Self, Error> {
        if let Some(event) = params.get("update").and_then(background_event) {
            return Ok(Update::Background(event));
        }
        Ok(
            match acp::SessionNotification::parse_message(method, params) {
                Ok(notification) => Update::Session(Box::new(notification)),
                Err(error) => {
                    tracing::debug!(%error, "skipped an update Helm can't read");
                    Update::Unknown
                }
            },
        )
    }
}

impl JsonRpcNotification for Update {}

/// What an update says about the agent's background tasks, if it's about one.
pub(crate) fn background_event(update: &Value) -> Option<BackgroundEvent> {
    let text = |key: &str| {
        let text = update.get(key)?.as_str()?.trim();
        (!text.is_empty()).then(|| text.to_string())
    };
    let output_file = || {
        let path = PathBuf::from(text("outputFilePath")?);
        path.is_absolute().then_some(path)
    };
    let kind = update.get("sessionUpdate")?.as_str()?;
    if !kind.starts_with("async_task_") {
        return None;
    }
    let id = text("asyncTaskId")?;
    match kind {
        "async_task_spawned" => {
            let (name, detail) = (text("name"), text("description"));
            Some(BackgroundEvent::Started(BackgroundTask {
                id,
                // Often the same twice.
                detail: detail.clone().filter(|_| name.is_some() && name != detail),
                name: name.or(detail).unwrap_or_else(|| "A task".into()),
                kind: match text("taskType").as_deref() {
                    Some("shell") => TaskKind::Command,
                    Some("monitor") => TaskKind::Monitor,
                    Some("workflow") => TaskKind::Workflow,
                    Some("turn") => TaskKind::Turn,
                    _ => TaskKind::Other,
                },
                tool_call: text("toolCallId"),
                output_file: output_file(),
                can_stop: update.get("canStop").and_then(Value::as_bool) == Some(true),
                ..BackgroundTask::default()
            }))
        }
        "async_task_progress" => Some(BackgroundEvent::Changed {
            id,
            detail: text("summary").or_else(|| text("description")),
            tool_call: text("toolCallId"),
            output_file: output_file(),
            paused: None,
        }),
        "async_task_state_update" => {
            let end = match text("state")?.as_str() {
                "completed" => TaskEnd::Completed,
                "failed" => TaskEnd::Failed,
                "stopped" => TaskEnd::Stopped,
                state => {
                    return Some(BackgroundEvent::Changed {
                        id,
                        detail: text("summary"),
                        tool_call: text("toolCallId"),
                        output_file: output_file(),
                        paused: Some(state == "paused"),
                    });
                }
            };
            Some(BackgroundEvent::Ended {
                id,
                end,
                summary: text("summary"),
            })
        }
        _ => None,
    }
}

/// What a call that's under way has printed since its last update.
pub(crate) fn command_output(update: &acp::SessionUpdate) -> Option<BackgroundEvent> {
    let acp::SessionUpdate::ToolCallUpdate(update) = update else {
        return None;
    };
    let text = update.meta.as_ref()?.get(OUTPUT_KEY)?.get("data")?;
    Some(BackgroundEvent::Output {
        tool_call: update.tool_call_id.0.to_string(),
        text: text.as_str().filter(|text| !text.is_empty())?.to_string(),
    })
}

/// Asks the agent to stop a task. Says so when it didn't: one that it stops is
/// reported like any that ends.
pub(crate) async fn stop_task(
    connection: &ConnectionTo<Agent>,
    session_id: &acp::SessionId,
    id: String,
) -> Option<BackgroundEvent> {
    let params = json!({ "sessionId": session_id, "asyncTaskId": id });
    let answer = match UntypedMessage::new(STOP_METHOD, params) {
        Ok(request) => connection.send_request(request).block_task().await,
        Err(error) => Err(error),
    };
    let stopped = match answer {
        Ok(answer) => answer.get("stopped").and_then(Value::as_bool) == Some(true),
        Err(error) => {
            tracing::info!(%error, "the agent couldn't stop a background task");
            false
        }
    };
    (!stopped).then_some(BackgroundEvent::NotStopped { id })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(update: Value) -> Update {
        let params = json!({ "sessionId": "s", "update": update });
        Update::parse_message(UPDATE_METHOD, &params).unwrap()
    }

    fn event(update: Value) -> BackgroundEvent {
        match parse(update) {
            Update::Background(event) => event,
            other => panic!("{other:?}"),
        }
    }

    /// As Claude Code's adapter 0.119.2 sent it, for `run_in_background`.
    #[test]
    fn reads_what_claude_code_says() {
        let BackgroundEvent::Started(task) = event(json!({
            "sessionUpdate": "async_task_spawned", "asyncTaskId": "bov382kjk",
            "name": "Run the dev server", "taskType": "shell",
            "description": "Run the dev server", "showInTranscript": false,
            "canStop": true, "toolCallId": "toolu_01"
        })) else {
            panic!("it started");
        };
        assert_eq!(task.name, "Run the dev server");
        assert_eq!((task.kind, task.detail), (TaskKind::Command, None));
        assert_eq!(task.tool_call.as_deref(), Some("toolu_01"));
        assert!(task.can_stop && task.output_file.is_none());

        let BackgroundEvent::Changed {
            id,
            output_file,
            paused,
            ..
        } = event(json!({
            "sessionUpdate": "async_task_progress", "asyncTaskId": "bov382kjk",
            "outputFilePath": "/private/tmp/claude-501/tasks/bov382kjk.output"
        }))
        else {
            panic!("it changed");
        };
        assert_eq!((id.as_str(), paused), ("bov382kjk", None));
        assert!(output_file.unwrap().ends_with("bov382kjk.output"));

        assert_eq!(
            event(json!({
                "sessionUpdate": "async_task_state_update",
                "asyncTaskId": "bov382kjk", "state": "completed"
            })),
            BackgroundEvent::Ended {
                id: "bov382kjk".into(),
                end: TaskEnd::Completed,
                summary: None
            }
        );
        let BackgroundEvent::Started(turn) = event(json!({
            "sessionUpdate": "async_task_spawned", "asyncTaskId": "autonomous-turn-1",
            "name": "Claude is working", "taskType": "turn",
            "description": "Background command \"Run the dev server\" completed (exit code 0)",
            "showInTranscript": false, "canStop": true
        })) else {
            panic!("it started");
        };
        assert_eq!(turn.kind, TaskKind::Turn);
        assert!(turn.detail.unwrap().starts_with("Background command"));
    }

    /// As Codex's adapter 2.17.0 sent it. A command's task has its call's id.
    #[test]
    fn reads_what_codex_says() {
        let BackgroundEvent::Started(task) = event(json!({
            "sessionUpdate": "async_task_spawned", "asyncTaskId": "exec-3e05",
            "name": "npm run dev", "taskType": "shell", "showInTranscript": false,
            "canStop": true, "toolCallId": "exec-3e05"
        })) else {
            panic!("it started");
        };
        assert_eq!(
            (task.id, task.tool_call),
            ("exec-3e05".into(), Some("exec-3e05".into()))
        );

        let Update::Session(notification) = parse(json!({
            "sessionUpdate": "tool_call_update", "toolCallId": "exec-3e05",
            "_meta": { "terminal_output_delta": { "data": "tick 2\n", "terminal_id": "exec-3e05" } }
        })) else {
            panic!("it's ACP's own");
        };
        assert_eq!(
            command_output(&notification.update),
            Some(BackgroundEvent::Output {
                tool_call: "exec-3e05".into(),
                text: "tick 2\n".into()
            })
        );
    }

    #[test]
    fn what_isnt_about_a_task_is_left_alone() {
        let said = json!({
            "sessionUpdate": "agent_message_chunk",
            "content": { "type": "text", "text": "hi" }
        });
        let Update::Session(said) = parse(said) else {
            panic!("it's ACP's own");
        };
        assert!(command_output(&said.update).is_none());
        // Neither breaks the connection.
        for odd in [
            json!({ "sessionUpdate": "something_new" }),
            json!({ "sessionUpdate": "async_task_spawned", "name": "no id" }),
            json!({ "sessionUpdate": "async_task_vanished", "asyncTaskId": "x" }),
            json!("nothing"),
        ] {
            assert!(matches!(parse(odd), Update::Unknown));
        }
        // Only a whole path says where a file is.
        let relative = event(json!({
            "sessionUpdate": "async_task_spawned", "asyncTaskId": "x",
            "outputFilePath": "../x.output", "taskType": "dream"
        }));
        let BackgroundEvent::Started(task) = relative else {
            panic!("it started");
        };
        assert_eq!((task.output_file, task.kind), (None, TaskKind::Other));
        assert_eq!(task.name, "A task");
    }

    #[test]
    fn a_paused_task_still_runs() {
        for (state, paused) in [("paused", true), ("running", false)] {
            let changed = event(json!({
                "sessionUpdate": "async_task_state_update", "asyncTaskId": "x", "state": state
            }));
            assert!(
                matches!(changed, BackgroundEvent::Changed { paused: Some(is), .. } if is == paused)
            );
        }
    }

    #[test]
    fn says_what_helm_takes() {
        let declared = |output| serde_json::to_value(client_capabilities(output)).unwrap();
        let capabilities = &declared(false)["_meta"]["jetbrains"]["air"];
        assert_eq!(
            *capabilities,
            json!({ "version": 1, "capabilities": ["asyncTasks"] })
        );
        assert!(declared(false)["_meta"].get(OUTPUT_KEY).is_none());
        assert_eq!(declared(true)["_meta"][OUTPUT_KEY], true);
    }
}
