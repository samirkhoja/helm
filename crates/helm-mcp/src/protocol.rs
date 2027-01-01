//! The slice of MCP Helm serves: `initialize`, `ping`, `tools/list` and
//! `tools/call`, over newline-delimited JSON-RPC 2.0.

use serde_json::{Value, json};

use helm_core::swarm::ToolReply;
use helm_core::{arch, board, cto};

use crate::hub::Caller;

/// Protocol versions Helm speaks, newest first.
const VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];

const SWARM_INSTRUCTIONS: &str = "Helm's swarm tools. You are one agent in a swarm: use the task \
board (task_list, task_claim, task_complete) to coordinate, message_send to talk to other \
agents or the human, and swarm_info to see who is doing what.";

const ISSUE_INSTRUCTIONS: &str = "Helm's board. You work on one issue from it: issue_read shows \
it, issue_ask gets a decision that isn't yours to make, and issue_complete or issue_stuck ends \
your work.";

const CTO_INSTRUCTIONS: &str = "Helm's records of what one person has chosen before. cto_lookup \
searches them; the other tools are how your run ends.";

fn instructions(caller: &Caller) -> String {
    if caller.cto.is_some() {
        return CTO_INSTRUCTIONS.into();
    }
    let swarm = caller.member.is_some().then_some(SWARM_INSTRUCTIONS);
    let issue = caller.issue.is_some().then_some(ISSUE_INSTRUCTIONS);
    let arch = caller.arch.is_some().then_some(arch::INSTRUCTIONS);
    swarm
        .into_iter()
        .chain(issue)
        .chain(arch)
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// What to do with one incoming message.
pub enum Handling {
    /// Send this reply.
    Reply(Value),
    /// Run a tool off the reading thread, then reply.
    Call {
        id: Value,
        tool: String,
        arguments: Value,
    },
    /// A notification or a response: nothing to send.
    Nothing,
}

/// Decides how to answer one JSON-RPC message from `caller`.
pub fn handle(caller: &Caller, message: &Value) -> Handling {
    let Some(method) = message.get("method").and_then(Value::as_str) else {
        // A response to something we never send, or junk.
        return Handling::Nothing;
    };
    let Some(id) = message.get("id").cloned() else {
        // Notifications (`notifications/initialized`, cancellations…).
        return Handling::Nothing;
    };
    let params = message.get("params").cloned().unwrap_or(Value::Null);
    match method {
        "initialize" => {
            let asked = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let version = VERSIONS
                .iter()
                .find(|version| **version == asked)
                .copied()
                .unwrap_or(VERSIONS[0]);
            Handling::Reply(result(
                id,
                json!({
                    "protocolVersion": version,
                    "capabilities": { "tools": { "listChanged": false } },
                    "serverInfo": {
                        "name": crate::SERVER_NAME,
                        "title": "Helm",
                        "version": env!("CARGO_PKG_VERSION"),
                    },
                    "instructions": instructions(caller),
                }),
            ))
        }
        "ping" => Handling::Reply(result(id, json!({}))),
        "tools/list" => {
            let tools: Vec<Value> = caller
                .tools()
                .into_iter()
                .map(|tool| {
                    let mut entry = json!({
                        "name": tool.name,
                        "description": tool.description,
                        "inputSchema": tool.input_schema,
                    });
                    // So agents can look while they only plan.
                    if matches!(tool.name, arch::READ | board::READ | cto::LOOKUP) {
                        entry["annotations"] = json!({ "readOnlyHint": true });
                    }
                    entry
                })
                .collect();
            Handling::Reply(result(id, json!({ "tools": tools })))
        }
        "tools/call" => match params.get("name").and_then(Value::as_str) {
            Some(tool) if !caller.tools().iter().any(|def| def.name == tool) => {
                let reply = ToolReply::error(format!("There's no tool called {tool} for you."));
                Handling::Reply(tool_result(id, &reply))
            }
            Some(tool) => Handling::Call {
                id,
                tool: tool.to_string(),
                arguments: params.get("arguments").cloned().unwrap_or(json!({})),
            },
            None => Handling::Reply(error(id, -32602, "tools/call needs a tool name")),
        },
        // Capabilities Helm doesn't offer, answered politely for clients that
        // ask anyway.
        "resources/list" => Handling::Reply(result(id, json!({ "resources": [] }))),
        "resources/templates/list" => {
            Handling::Reply(result(id, json!({ "resourceTemplates": [] })))
        }
        "prompts/list" => Handling::Reply(result(id, json!({ "prompts": [] }))),
        other => Handling::Reply(error(id, -32601, &format!("Unknown method {other}"))),
    }
}

/// The `tools/call` result for a tool's reply.
pub fn tool_result(id: Value, reply: &ToolReply) -> Value {
    result(
        id,
        json!({
            "content": [{ "type": "text", "text": reply.text }],
            "isError": reply.is_error,
        }),
    )
}

pub fn parse_error() -> Value {
    error(Value::Null, -32700, "Parse error")
}

fn result(id: Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn error(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}
