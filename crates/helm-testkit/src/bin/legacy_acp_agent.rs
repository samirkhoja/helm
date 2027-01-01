//! An agent that describes itself the old way, as Gemini CLI does: its modes
//! and models beside the session, and no settings. The library Helm uses no
//! longer has models there, so this one writes its JSON itself.
//!
//! It answers a prompt with the model and mode it's on.

use std::io::{BufRead as _, Write as _};

use serde_json::{Value, json};

fn main() {
    let (mut model, mut mode) = ("auto".to_string(), "default".to_string());
    for line in std::io::stdin().lock().lines().map_while(Result::ok) {
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let (Some(id), Some(method)) = (message.get("id"), message["method"].as_str()) else {
            continue;
        };
        let params = &message["params"];
        let text = |name: &str| params[name].as_str().unwrap_or_default().to_string();
        let result = match method {
            "initialize" => json!({
                "protocolVersion": 1,
                "agentCapabilities": { "loadSession": true },
                "authMethods": []
            }),
            "session/new" | "session/load" => json!({
                "sessionId": "legacy",
                "modes": {
                    "currentModeId": mode,
                    "availableModes": [
                        { "id": "default", "name": "Default", "description": "Prompts for approval" },
                        { "id": "autoEdit", "name": "Auto Edit" },
                        { "id": "yolo", "name": "YOLO" }
                    ]
                },
                "models": {
                    "currentModelId": model,
                    "availableModels": [
                        { "modelId": "auto", "name": "Auto", "description": "Picks one" },
                        { "modelId": "flash", "name": "Flash" }
                    ]
                }
            }),
            "session/set_model" => {
                model = text("modelId");
                json!({})
            }
            "session/set_mode" => {
                mode = text("modeId");
                json!({})
            }
            "session/prompt" => {
                say(&json!({
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": {
                        "sessionId": "legacy",
                        "update": {
                            "sessionUpdate": "agent_message_chunk",
                            "content": { "type": "text", "text": format!("{model} in {mode}") }
                        }
                    }
                }));
                json!({ "stopReason": "end_turn" })
            }
            _ => {
                let error = json!({ "code": -32601, "message": "Method not found" });
                say(&json!({ "jsonrpc": "2.0", "id": id, "error": error }));
                continue;
            }
        };
        say(&json!({ "jsonrpc": "2.0", "id": id, "result": result }));
    }
}

fn say(message: &Value) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{message}");
    let _ = out.flush();
}
