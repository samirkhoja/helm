//! A scripted ACP v1 agent for tests and UI demos. See the crate docs for the
//! prompt keywords it understands.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use agent_client_protocol::v1::ConnectionTo;
use agent_client_protocol::v1::schema as acp;
use agent_client_protocol::{
    Agent, Client, JsonRpcRequest, JsonRpcResponse, Stdio, UntypedMessage,
};
use helm_testkit::mcp::StdioMcpClient;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const SESSION_ID: &str = "fake-session-1";

static SIGNED_IN: AtomicBool = AtomicBool::new(true);

/// `FAKE_ACP_AUTH`: `1` (an agent sign-in method), `key` (an API key from
/// `OPENAI_API_KEY`), or `file:<path>` (signed in once the file exists, with
/// no sign-in method over ACP).
fn auth_mode() -> Option<String> {
    std::env::var("FAKE_ACP_AUTH").ok()
}
static TOOL_IDS: AtomicU64 = AtomicU64::new(1);

/// `FAKE_ACP_IMAGES=1`: it takes pictures.
fn takes_images() -> bool {
    std::env::var("FAKE_ACP_IMAGES").is_ok_and(|value| value == "1")
}

/// `FAKE_ACP_STEER=1`: it takes messages while it works.
fn takes_steering() -> bool {
    std::env::var("FAKE_ACP_STEER").is_ok_and(|value| value == "1")
}

/// Whether a turn is under way, and what was sent into it since the last step.
static WORKING: AtomicBool = AtomicBool::new(false);
static STEERED: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// A message for the turn under way, as the adapters for Claude Code and
/// Codex take them.
#[derive(Debug, Clone, Serialize, Deserialize, JsonRpcRequest)]
#[request(method = "_session/steering", response = SteerResponse)]
#[serde(rename_all = "camelCase")]
struct SteerRequest {
    session_id: String,
    prompt: Vec<acp::ContentBlock>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonRpcResponse)]
struct SteerResponse {
    outcome: String,
}

/// What the client said it takes, of what isn't part of ACP: an agent's
/// background tasks, and what commands print as it comes.
static TAKES_TASKS: AtomicBool = AtomicBool::new(false);
static TAKES_OUTPUT: AtomicBool = AtomicBool::new(false);

/// What's left running, and whether it's to stop.
static LEFT_RUNNING: Mutex<Vec<(String, Arc<AtomicBool>)>> = Mutex::new(Vec::new());

/// Stops a background task, as the adapters for Claude Code and Codex do.
#[derive(Debug, Clone, Serialize, Deserialize, JsonRpcRequest)]
#[request(method = "_session/async_task/stop", response = StopTaskResponse)]
#[serde(rename_all = "camelCase")]
struct StopTaskRequest {
    session_id: String,
    async_task_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonRpcResponse)]
struct StopTaskResponse {
    stopped: bool,
}

/// The text of a prompt.
fn text_of(prompt: &[acp::ContentBlock]) -> String {
    let texts = prompt.iter().filter_map(|block| match block {
        acp::ContentBlock::Text(text) => Some(text.text.as_str()),
        _ => None,
    });
    texts.collect::<Vec<_>>().join("\n")
}

/// Takes in what was sent since the last step, and says so.
fn take_steered(connection: &ConnectionTo<Client>) -> agent_client_protocol::Result<()> {
    let steered = std::mem::take(&mut *STEERED.lock().unwrap());
    for text in steered {
        say(connection, &format!("\n\nOn it: {text}.\n\n"))?;
    }
    Ok(())
}

/// What the client set the session up with.
#[derive(Default)]
struct Session {
    cwd: PathBuf,
    mcp: Option<acp::McpServerStdio>,
    system_prompt: Option<String>,
    client: Option<StdioMcpClient>,
}

static SESSION: LazyLock<Mutex<Session>> = LazyLock::new(Default::default);

fn remember(cwd: &std::path::Path, servers: &[acp::McpServer], prompt: Option<&acp::SystemPrompt>) {
    let mut session = SESSION.lock().unwrap();
    session.cwd = cwd.to_path_buf();
    session.mcp = servers.iter().find_map(|server| match server {
        acp::McpServer::Stdio(stdio) => Some(stdio.clone()),
        _ => None,
    });
    session.system_prompt = prompt.map(|prompt| {
        prompt
            .content
            .iter()
            .filter_map(|block| match block {
                acp::ContentBlock::Text(text) => Some(text.text.clone()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    });
    session.client = None;
}

/// Calls one of the session's MCP tools, starting the server on first use.
fn mcp_call(tool: &str, arguments: Value) -> Result<(bool, String), String> {
    let mut session = SESSION.lock().unwrap();
    if session.client.is_none() {
        let server = session.mcp.clone().ok_or("no MCP server in this session")?;
        let env: Vec<(String, String)> = server
            .env
            .iter()
            .map(|var| (var.name.clone(), var.value.clone()))
            .collect();
        let client = StdioMcpClient::spawn(&server.command, &server.args, &env)
            .map_err(|error| format!("starting {}: {error}", server.name))?;
        session.client = Some(client);
    }
    let client = session.client.as_mut().expect("started above");
    client
        .call(tool, arguments)
        .map_err(|error| error.to_string())
}

fn main() {
    let cancelled = Arc::new(AtomicBool::new(false));
    // FAKE_ACP_AUTH=1 or =key: sessions need a sign-in first.
    SIGNED_IN.store(
        !matches!(auth_mode().as_deref(), Some("1") | Some("key")),
        Ordering::SeqCst,
    );
    let result = futures::executor::block_on(run(cancelled));
    if let Err(error) = result {
        eprintln!("fake-acp-agent: {error}");
        std::process::exit(1);
    }
}

async fn run(cancelled: Arc<AtomicBool>) -> agent_client_protocol::Result<()> {
    Agent
        .v1()
        .name("fake-acp-agent")
        .on_receive_request(
            async move |request: acp::InitializeRequest, responder, _cx| {
                let declared = request.client_capabilities.meta.clone();
                let declared = Value::Object(declared.unwrap_or_default());
                let tasks = declared["jetbrains"]["air"]["capabilities"]
                    .as_array()
                    .is_some_and(|all| all.iter().any(|one| one == "asyncTasks"));
                TAKES_TASKS.store(tasks, Ordering::SeqCst);
                let output = declared["terminal_output_delta"] == true;
                TAKES_OUTPUT.store(output, Ordering::SeqCst);
                // FAKE_ACP_NO_LOAD=1 turns off session/load; FAKE_ACP_RESUME=1
                // turns on session/resume.
                let mut sessions = acp::SessionCapabilities::new();
                if std::env::var("FAKE_ACP_RESUME").is_ok_and(|value| value == "1") {
                    sessions = sessions.resume(acp::SessionResumeCapabilities::new());
                }
                if std::env::var("FAKE_ACP_SYSTEM_PROMPT").is_ok_and(|value| value == "1") {
                    sessions = sessions.system_prompt(acp::SessionSystemPromptCapabilities::new());
                }
                let can_load = !std::env::var("FAKE_ACP_NO_LOAD").is_ok_and(|value| value == "1");
                let auth_methods = match (SIGNED_IN.load(Ordering::SeqCst), auth_mode().as_deref())
                {
                    (true, _) => Vec::new(),
                    // Like Codex: an API key, read from the environment.
                    (false, Some("key")) => {
                        let mut meta = serde_json::Map::new();
                        meta.insert("api-key".into(), json!({ "provider": "openai" }));
                        vec![acp::AuthMethod::Agent(
                            acp::AuthMethodAgent::new("api-key", "API Key").meta(meta),
                        )]
                    }
                    (false, _) => vec![acp::AuthMethod::Agent(acp::AuthMethodAgent::new(
                        "fake-login",
                        "Sign in with Fake",
                    ))],
                };
                // FAKE_ACP_LOGOUT=1 offers signing out.
                let mut auth = acp::AgentAuthCapabilities::new();
                if std::env::var("FAKE_ACP_LOGOUT").is_ok_and(|value| value == "1") {
                    auth = auth.logout(acp::LogoutCapabilities::new());
                }
                responder.respond(
                    acp::InitializeResponse::new(request.protocol_version)
                        .agent_capabilities(
                            acp::AgentCapabilities::new()
                                .load_session(can_load)
                                .session_capabilities(sessions)
                                .prompt_capabilities(
                                    acp::PromptCapabilities::new().image(takes_images()),
                                )
                                .auth(auth),
                        )
                        .auth_methods(auth_methods)
                        .agent_info(acp::Implementation::new("fake-acp-agent", "0.0.0"))
                        .meta(takes_steering().then(|| {
                            let mut meta = serde_json::Map::new();
                            meta.insert("steering".into(), json!({ "supported": true }));
                            meta
                        })),
                )
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: acp::LoadSessionRequest, responder, cx| {
                remember(
                    &request.cwd,
                    &request.mcp_servers,
                    request.system_prompt.as_ref(),
                );
                // Replay history the way real agents do, before answering.
                let id = request.session_id.clone();
                cx.send_notification(acp::SessionNotification::new(
                    id.clone(),
                    acp::SessionUpdate::UserMessageChunk(acp::ContentChunk::new(
                        "earlier question".into(),
                    )),
                ))?;
                cx.send_notification(acp::SessionNotification::new(
                    id,
                    acp::SessionUpdate::AgentMessageChunk(acp::ContentChunk::new(
                        "replayed answer".into(),
                    )),
                ))?;
                responder.respond(acp::LoadSessionResponse::new().config_options(options("smart")))
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: acp::AuthenticateRequest, responder, _cx| {
                let key_set = std::env::var("OPENAI_API_KEY").is_ok_and(|key| !key.is_empty());
                if request.method_id.0.as_ref() == "fake-login"
                    || (request.method_id.0.as_ref() == "api-key" && key_set)
                {
                    SIGNED_IN.store(true, Ordering::SeqCst);
                    responder.respond(acp::AuthenticateResponse::new())
                } else if request.method_id.0.as_ref() == "api-key" {
                    responder.respond_with_error(agent_client_protocol::Error::auth_required())
                } else {
                    responder.respond_with_error(agent_client_protocol::Error::invalid_params())
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: StopTaskRequest, responder, _cx| {
                let running = LEFT_RUNNING.lock().unwrap();
                let task = running.iter().find(|(id, _)| *id == request.async_task_id);
                if let Some((_, stop)) = task {
                    stop.store(true, Ordering::SeqCst);
                }
                responder.respond(StopTaskResponse {
                    stopped: task.is_some(),
                })
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |_request: acp::LogoutRequest, responder, _cx| {
                // Forgets the sign-in: with `file:<path>`, the stored
                // credentials are that file.
                SIGNED_IN.store(false, Ordering::SeqCst);
                if let Some(file) = auth_mode()
                    .as_deref()
                    .and_then(|mode| mode.strip_prefix("file:"))
                {
                    let _ = std::fs::remove_file(file);
                }
                responder.respond(acp::LogoutResponse::new())
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: acp::ResumeSessionRequest, responder, _cx| {
                remember(
                    &request.cwd,
                    &request.mcp_servers,
                    request.system_prompt.as_ref(),
                );
                responder
                    .respond(acp::ResumeSessionResponse::new().config_options(options("smart")))
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: acp::NewSessionRequest, responder, cx| {
                if !SIGNED_IN.load(Ordering::SeqCst) {
                    return responder
                        .respond_with_error(agent_client_protocol::Error::auth_required());
                }
                // FAKE_ACP_SLOW_START=<ms>: a session takes that long to open,
                // as a real agent's can.
                if let Some(ms) = std::env::var("FAKE_ACP_SLOW_START")
                    .ok()
                    .and_then(|ms| ms.parse().ok())
                {
                    sleep(ms).await;
                }
                remember(
                    &request.cwd,
                    &request.mcp_servers,
                    request.system_prompt.as_ref(),
                );
                responder.respond(
                    acp::NewSessionResponse::new(SESSION_ID).config_options(options("fast")),
                )?;
                // FAKE_ACP_COMMANDS=1: offer slash commands once the session
                // is open, as Claude Code does.
                if std::env::var("FAKE_ACP_COMMANDS").is_ok_and(|value| value == "1") {
                    update(
                        &cx,
                        acp::SessionUpdate::AvailableCommandsUpdate(
                            acp::AvailableCommandsUpdate::new(vec![
                                acp::AvailableCommand::new(
                                    "review",
                                    "Review the changes on this branch",
                                ),
                                acp::AvailableCommand::new("compact", "Summarize the conversation"),
                                acp::AvailableCommand::new("init", "Write an AGENTS.md file"),
                                acp::AvailableCommand::new(
                                    "pr-comments",
                                    "Read a pull request's comments",
                                ),
                            ]),
                        ),
                    )?;
                }
                Ok(())
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: acp::SetSessionConfigOptionRequest, responder, _cx| {
                let value = match &request.value {
                    acp::SessionConfigOptionValue::ValueId { value } => value.0.to_string(),
                    _ => "fast".to_string(),
                };
                let id = request.config_id.0.to_string();
                let model = if id == "model" {
                    value
                } else {
                    let mut settings = SETTINGS.lock().unwrap_or_else(|error| error.into_inner());
                    // The fast model lists Plan mode but stays put, the way
                    // Claude Code lists Auto mode with Haiku 4.5.
                    let fast = settings.get("model").is_none_or(|model| model == "fast");
                    if !(fast && id == "mode" && value == "plan") {
                        settings.insert(id, value);
                    }
                    settings
                        .get("model")
                        .cloned()
                        .unwrap_or_else(|| "fast".to_string())
                };
                if request.config_id.0.as_ref() == "model" {
                    SETTINGS
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .insert("model".into(), model.clone());
                }
                responder.respond(acp::SetSessionConfigOptionResponse::new(options(&model)))
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_notification(
            {
                let cancelled = cancelled.clone();
                async move |_notification: acp::CancelNotification, _cx| {
                    cancelled.store(true, Ordering::SeqCst);
                    Ok(())
                }
            },
            agent_client_protocol::on_receive_notification!(),
        )
        .on_receive_request(
            {
                let cancelled = cancelled.clone();
                async move |request: acp::PromptRequest, responder, cx| {
                    cancelled.store(false, Ordering::SeqCst);
                    // Like Claude Code: signed in only once its CLI stored
                    // credentials, which the agent checks on each prompt.
                    if let Some(file) = auth_mode()
                        .as_deref()
                        .and_then(|mode| mode.strip_prefix("file:"))
                        && !std::path::Path::new(file).exists()
                    {
                        return responder
                            .respond_with_error(agent_client_protocol::Error::auth_required());
                    }
                    let text = text_of(&request.prompt);
                    let pictures = request
                        .prompt
                        .iter()
                        .any(|block| matches!(block, acp::ContentBlock::Image(_)));
                    if pictures && !takes_images() {
                        return responder
                            .respond_with_error(agent_client_protocol::Error::invalid_params());
                    }
                    let files: Vec<String> = request
                        .prompt
                        .iter()
                        .filter_map(|block| match block {
                            acp::ContentBlock::ResourceLink(link) => {
                                Some(format!("Linked {} <{}>", link.name, link.uri))
                            }
                            acp::ContentBlock::Image(image) => {
                                let padding = image.data.matches('=').count();
                                let bytes = image.data.len() / 4 * 3 - padding;
                                Some(format!("Saw {}, {bytes} bytes", image.mime_type))
                            }
                            _ => None,
                        })
                        .collect();
                    let cancelled = cancelled.clone();
                    let connection = cx.clone();
                    cx.spawn(async move {
                        // What came with the prompt, before the reply.
                        for file in &files {
                            say(&connection, &format!("{file}\n"))?;
                        }
                        WORKING.store(true, Ordering::SeqCst);
                        let stop = respond_to_prompt(&connection, &text, &cancelled).await;
                        WORKING.store(false, Ordering::SeqCst);
                        let stop = stop?;
                        // Context and token usage, like real agents report them.
                        let used = 18_000 + 700 * text.len() as u64;
                        update(
                            &connection,
                            acp::SessionUpdate::UsageUpdate(
                                acp::UsageUpdate::new(used, 200_000)
                                    .cost(acp::Cost::new(0.04, "USD")),
                            ),
                        )?;
                        responder.respond(acp::PromptResponse::new(stop).usage(
                            acp::Usage::new(used + 420, used, 420).cached_read_tokens(12_000u64),
                        ))
                    })
                }
            },
            agent_client_protocol::on_receive_request!(),
        )
        .on_receive_request(
            async move |request: SteerRequest, responder, _cx| {
                let text = text_of(&request.prompt);
                if text.contains(helm_testkit::keywords::REFUSE) {
                    let error = agent_client_protocol::Error::invalid_request();
                    return responder.respond_with_error(error);
                }
                let outcome = if WORKING.load(Ordering::SeqCst) {
                    STEERED.lock().unwrap().push(text);
                    "injected"
                } else {
                    "promptRequired"
                };
                responder.respond(SteerResponse {
                    outcome: outcome.into(),
                })
            },
            agent_client_protocol::on_receive_request!(),
        )
        .connect_to(Stdio::new())
        .await
}

/// `FAKE_ACP_OPTIONS=full`: also offer effort, mode and fast-mode settings,
/// like Claude Code does. Their values live here for the session. The smart
/// model thinks harder: it adds a Max effort, which the fast one lacks. The
/// fast one lists Plan mode but doesn't switch to it.
fn extra_options(model: &str) -> Vec<acp::SessionConfigOption> {
    if std::env::var("FAKE_ACP_OPTIONS").as_deref() != Ok("full") {
        return Vec::new();
    }
    let settings = SETTINGS.lock().unwrap_or_else(|error| error.into_inner());
    let current = |id: &str, default: &str| {
        settings
            .get(id)
            .cloned()
            .unwrap_or_else(|| default.to_string())
    };
    let select = |id: &str, name: &str, default: &str, choices: &[(&str, &str)]| {
        acp::SessionConfigOption::select(
            id.to_string(),
            name.to_string(),
            current(id, default),
            choices
                .iter()
                .map(|(value, label)| {
                    acp::SessionConfigSelectOption::new(value.to_string(), label.to_string())
                })
                .collect::<Vec<_>>(),
        )
    };
    let mut efforts = vec![("low", "Low"), ("medium", "Medium"), ("high", "High")];
    if model == "smart" {
        efforts.push(("max", "Max"));
    }
    // A model without the chosen effort starts on its default.
    let effort = current("effort", "high");
    let effort = if efforts.iter().any(|(value, _)| *value == effort) {
        effort
    } else {
        "high".to_string()
    };
    vec![
        acp::SessionConfigOption::select(
            "effort",
            "Effort",
            effort,
            efforts
                .iter()
                .map(|(value, label)| {
                    acp::SessionConfigSelectOption::new(value.to_string(), label.to_string())
                })
                .collect::<Vec<_>>(),
        )
        .category(acp::SessionConfigOptionCategory::ThoughtLevel),
        select(
            "mode",
            "Mode",
            "auto",
            &[("default", "Default"), ("auto", "Auto"), ("plan", "Plan")],
        )
        .category(acp::SessionConfigOptionCategory::Mode),
        select("fast", "Fast mode", "off", &[("off", "Off"), ("on", "On")]),
    ]
}

static SETTINGS: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<String, String>>> =
    std::sync::LazyLock::new(Default::default);

/// The model option first, then any others.
fn options(model: &str) -> Vec<acp::SessionConfigOption> {
    let mut options = vec![model_option(model)];
    options.extend(extra_options(model));
    options
}

fn model_option(current: &str) -> acp::SessionConfigOption {
    acp::SessionConfigOption::select(
        "model",
        "Model",
        current.to_string(),
        vec![
            acp::SessionConfigSelectOption::new("fast", "Fast"),
            acp::SessionConfigSelectOption::new("smart", "Smart"),
        ],
    )
    .category(acp::SessionConfigOptionCategory::Model)
}

async fn sleep(ms: u64) {
    blocking::unblock(move || std::thread::sleep(Duration::from_millis(ms))).await;
}

fn update(
    connection: &ConnectionTo<Client>,
    update: acp::SessionUpdate,
) -> agent_client_protocol::Result<()> {
    connection.send_notification(acp::SessionNotification::new(SESSION_ID, update))
}

fn say(connection: &ConnectionTo<Client>, text: &str) -> agent_client_protocol::Result<()> {
    update(
        connection,
        acp::SessionUpdate::AgentMessageChunk(acp::ContentChunk::new(text.into())),
    )
}

fn think(connection: &ConnectionTo<Client>, text: &str) -> agent_client_protocol::Result<()> {
    update(
        connection,
        acp::SessionUpdate::AgentThoughtChunk(acp::ContentChunk::new(text.into())),
    )
}

async fn respond_to_prompt(
    connection: &ConnectionTo<Client>,
    text: &str,
    cancelled: &AtomicBool,
) -> agent_client_protocol::Result<acp::StopReason> {
    if text.contains(helm_testkit::keywords::REMINDER) {
        say(connection, "Reminded. ")?;
    }

    // Before the rest: what it learns from can say anything.
    if text.contains(helm_testkit::keywords::LEARN) {
        return learn_moments(connection, text).await;
    }
    if text.contains(helm_testkit::keywords::JUDGE) {
        return judge_command(connection, text).await;
    }
    if text.contains(helm_testkit::keywords::LOOK) {
        return look_at_work(connection, text).await;
    }
    if text.contains(helm_testkit::keywords::DECIDE) {
        return decide(connection, text).await;
    }

    if text.contains(helm_testkit::keywords::MAP)
        || text.contains(helm_testkit::keywords::MAP_REPOSITORY)
    {
        return map_architecture(connection).await;
    }

    if text.contains(helm_testkit::keywords::CRASH) {
        say(connection, "About to crash…")?;
        eprintln!("fake-acp-agent: crashing on purpose");
        sleep(50).await;
        std::process::exit(3);
    }

    if text.contains(helm_testkit::keywords::SLOW) {
        for index in 0..200 {
            if cancelled.load(Ordering::SeqCst) {
                return Ok(acp::StopReason::Cancelled);
            }
            take_steered(connection)?;
            say(connection, &format!("tick {index} "))?;
            sleep(50).await;
        }
        return Ok(acp::StopReason::EndTurn);
    }

    if text.contains(helm_testkit::keywords::BACKGROUND) {
        return leave_running(connection, text);
    }

    if text.contains(helm_testkit::keywords::COMMAND) {
        return run_a_command(connection).await;
    }

    if text.contains(helm_testkit::keywords::SHOW_COMMANDS) {
        return show_commands(connection, text.contains("half")).await;
    }

    if text.contains(helm_testkit::keywords::BUSY) {
        return keep_busy(connection, cancelled).await;
    }

    if text.contains(helm_testkit::keywords::PLAN) {
        return follow_a_plan(connection, text, cancelled).await;
    }

    if text.contains(helm_testkit::keywords::CONNECTED_TOOL) {
        return connected_tool(connection, text.contains("long")).await;
    }

    if text.contains(helm_testkit::keywords::SETUP) {
        let session = SESSION.lock().unwrap();
        let servers = session
            .mcp
            .as_ref()
            .map(|server| server.name.clone())
            .unwrap_or_else(|| "none".into());
        let prompt = session
            .system_prompt
            .as_deref()
            .map(|prompt| prompt.lines().next().unwrap_or_default().to_string())
            .unwrap_or_else(|| "none".into());
        say(
            connection,
            &format!("mcp: {servers}; system prompt: {prompt}"),
        )?;
        return Ok(acp::StopReason::EndTurn);
    }

    if text.contains(helm_testkit::keywords::SWARM_KICKOFF)
        && text.contains(helm_testkit::keywords::LEAD_KICKOFF)
    {
        return lead_kickoff(connection).await;
    }

    if text.contains(helm_testkit::keywords::SWARM_KICKOFF) {
        return swarm_kickoff(connection).await;
    }

    if let Some(stop) = work_on_issue(connection, text).await? {
        return Ok(stop);
    }

    if text.contains(helm_testkit::keywords::WORKER_BRIEF) {
        return worker_task(connection, text).await;
    }

    if text.contains(helm_testkit::keywords::DELIVERY)
        && (text.contains(" finished T") || text.contains("Merged @"))
    {
        return lead_review(connection, text).await;
    }

    if text.contains(helm_testkit::keywords::TASKS_READY) {
        return swarm_take_task(connection, text).await;
    }

    if text.contains(helm_testkit::keywords::DELIVERY) {
        say(connection, "Noted.")?;
        return Ok(acp::StopReason::EndTurn);
    }

    if text.contains(helm_testkit::keywords::REVIEW) {
        return review(connection).await;
    }

    if text.contains(helm_testkit::keywords::THINK) {
        return think_it_over(connection).await;
    }

    if text.contains(helm_testkit::keywords::PLAIN) {
        for word in format!("You said: {text}").split_inclusive(' ') {
            say(connection, word)?;
        }
        return Ok(acp::StopReason::EndTurn);
    }

    // The full demo: reasoning, a plan, a proposed edit gated by permission.
    for chunk in ["Let me look at ", "what you asked ", "for and plan it."] {
        think(connection, chunk)?;
        sleep(30).await;
    }
    update(connection, demo_plan(acp::PlanEntryStatus::InProgress))?;
    for chunk in [
        "I'll update ",
        "`hello.txt` ",
        "for you.\n\n",
        "**Proposed change:**",
    ] {
        say(connection, chunk)?;
        sleep(20).await;
    }

    let tool_id = "edit-1";
    update(
        connection,
        acp::SessionUpdate::ToolCall(
            acp::ToolCall::new(tool_id, "Edit hello.txt")
                .kind(acp::ToolKind::Edit)
                .status(acp::ToolCallStatus::Pending)
                .content(vec![acp::ToolCallContent::Diff(
                    acp::Diff::new("/tmp/hello.txt", "hello, helm\n")
                        .old_text("hello\n".to_string()),
                )])
                .locations(vec![acp::ToolCallLocation::new("/tmp/hello.txt").line(1)]),
        ),
    )?;

    let response = connection
        .send_request(acp::RequestPermissionRequest::new(
            SESSION_ID,
            acp::ToolCallUpdate::new(
                tool_id,
                acp::ToolCallUpdateFields::new().title("Edit hello.txt".to_string()),
            ),
            vec![
                acp::PermissionOption::new("allow", "Allow", acp::PermissionOptionKind::AllowOnce),
                acp::PermissionOption::new(
                    "allow-always",
                    "Always allow edits",
                    acp::PermissionOptionKind::AllowAlways,
                ),
                acp::PermissionOption::new(
                    "reject",
                    "Reject",
                    acp::PermissionOptionKind::RejectOnce,
                ),
            ],
        ))
        .block_task()
        .await?;

    let allowed = matches!(
        &response.outcome,
        acp::RequestPermissionOutcome::Selected(selected) if selected.option_id.0.starts_with("allow")
    );
    if cancelled.load(Ordering::SeqCst) {
        return Ok(acp::StopReason::Cancelled);
    }

    update(
        connection,
        acp::SessionUpdate::ToolCallUpdate(acp::ToolCallUpdate::new(
            tool_id,
            acp::ToolCallUpdateFields::new().status(if allowed {
                acp::ToolCallStatus::Completed
            } else {
                acp::ToolCallStatus::Failed
            }),
        )),
    )?;
    update(connection, demo_plan(acp::PlanEntryStatus::Completed))?;
    say(
        connection,
        if allowed {
            "Done — the file now greets Helm."
        } else {
            "Okay, I left the file alone."
        },
    )?;
    Ok(acp::StopReason::EndTurn)
}

/// Shows a call to one of Helm's tools as a tool card and makes it.
async fn helm_tool(
    connection: &ConnectionTo<Client>,
    tool: &'static str,
    arguments: Value,
) -> agent_client_protocol::Result<Option<(bool, String)>> {
    let id = format!("mcp-{}", TOOL_IDS.fetch_add(1, Ordering::Relaxed));
    update(
        connection,
        acp::SessionUpdate::ToolCall(
            acp::ToolCall::new(id.clone(), format!("mcp__helm__{tool}"))
                .kind(acp::ToolKind::Other)
                .status(acp::ToolCallStatus::InProgress)
                .raw_input(arguments.clone()),
        ),
    )?;
    let result = blocking::unblock(move || mcp_call(tool, arguments)).await;
    let (status, text, outcome) = match result {
        Ok((true, text)) => (
            acp::ToolCallStatus::Completed,
            text.clone(),
            Some((true, text)),
        ),
        Ok((false, text)) => (
            acp::ToolCallStatus::Failed,
            text.clone(),
            Some((false, text)),
        ),
        Err(error) => (acp::ToolCallStatus::Failed, error, None),
    };
    update(
        connection,
        acp::SessionUpdate::ToolCallUpdate(acp::ToolCallUpdate::new(
            id,
            acp::ToolCallUpdateFields::new()
                .status(status)
                .content(vec![acp::ToolCallContent::from(text)]),
        )),
    )?;
    Ok(outcome)
}

/// Streams a reply while subagents read files, as Google Antigravity does:
/// the reply's text and their tool calls arrive interleaved.
async fn review(
    connection: &ConnectionTo<Client>,
) -> agent_client_protocol::Result<acp::StopReason> {
    let files = [
        "src/main.rs",
        "src/store.rs",
        "src/views/drawer.rs",
        "src/runtime/strategy.rs",
        "src/cli.rs",
        "src/socket.rs",
    ];
    let reply = [
        "I'",
        "ve verified the build and the checks",
        " across the crates, and started review passes covering",
        " storage, the runtime and the views. Waiting",
        " for them to finish before summing up.",
    ];
    let read = |index: usize, status: acp::ToolCallStatus| {
        acp::SessionUpdate::ToolCallUpdate(acp::ToolCallUpdate::new(
            format!("subagent:{index}"),
            acp::ToolCallUpdateFields::new()
                .title("Running view_file".to_string())
                .kind(acp::ToolKind::Read)
                .status(status)
                .locations(vec![acp::ToolCallLocation::new(PathBuf::from(
                    files[index % files.len()],
                ))]),
        ))
    };
    for (step, chunk) in reply.iter().enumerate() {
        say(connection, chunk)?;
        for index in step * 3..step * 3 + 3 {
            update(connection, read(index, acp::ToolCallStatus::InProgress))?;
            sleep(20).await;
            update(connection, read(index, acp::ToolCallStatus::Completed))?;
        }
    }
    update(
        connection,
        acp::SessionUpdate::ToolCall(
            acp::ToolCall::new("grep-1", "rg -n \"fn main\" src")
                .kind(acp::ToolKind::Execute)
                .status(acp::ToolCallStatus::Completed),
        ),
    )?;
    say(connection, "All passes are done. Nothing blocks a release.")?;
    Ok(acp::StopReason::EndTurn)
}

/// Thinks in numbered steps, each with an id of its own: three in a row,
/// then one before every tool call, then a reply.
async fn think_it_over(
    connection: &ConnectionTo<Client>,
) -> agent_client_protocol::Result<acp::StopReason> {
    let step = |number: usize, text: &str| {
        let chunk = acp::ContentChunk::new(format!("{text}\n").into())
            .message_id(acp::MessageId::new(format!("step-{number}")));
        update(connection, acp::SessionUpdate::AgentThoughtChunk(chunk))
    };
    for (number, text) in [
        "**Reading the request**\n\nThey want to know how settings are stored.",
        "**Finding the code**\n\nThe store is the likely place to look first.",
        "**Planning**\n\nI'll read the store, then whatever calls it.",
    ]
    .into_iter()
    .enumerate()
    {
        step(number, text)?;
        sleep(500).await;
    }
    let calls = [
        ("Read store.rs", acp::ToolKind::Read, Some("src/store.rs")),
        ("rg -n settings src", acp::ToolKind::Execute, None),
        ("Read main.rs", acp::ToolKind::Read, Some("src/main.rs")),
    ];
    for (index, (title, kind, path)) in calls.into_iter().enumerate() {
        let id = format!("think-{index}");
        let mut call = acp::ToolCall::new(id.clone(), title)
            .kind(kind)
            .status(acp::ToolCallStatus::InProgress);
        if let Some(path) = path {
            call = call.locations(vec![acp::ToolCallLocation::new(PathBuf::from(path))]);
        }
        update(connection, acp::SessionUpdate::ToolCall(call))?;
        sleep(500).await;
        update(
            connection,
            acp::SessionUpdate::ToolCallUpdate(acp::ToolCallUpdate::new(
                id,
                acp::ToolCallUpdateFields::new().status(acp::ToolCallStatus::Completed),
            )),
        )?;
        step(
            index + 3,
            "**Weighing what that showed**\n\nOne more place to check.",
        )?;
        sleep(500).await;
    }
    say(connection, "Settings live in one table, keyed by name.")?;
    sleep(500).await;
    Ok(acp::StopReason::EndTurn)
}

/// The demo's plan, with how its edit stands.
fn demo_plan(edit: acp::PlanEntryStatus) -> acp::SessionUpdate {
    acp::SessionUpdate::Plan(acp::Plan::new(vec![
        acp::PlanEntry::new(
            "Understand the request",
            acp::PlanEntryPriority::High,
            acp::PlanEntryStatus::Completed,
        ),
        acp::PlanEntry::new("Edit hello.txt", acp::PlanEntryPriority::Medium, edit),
    ]))
}

/// Works through a plan: a tool call for each step, and the plan again after
/// it. Agents send all of it each time.
async fn follow_a_plan(
    connection: &ConnectionTo<Client>,
    text: &str,
    cancelled: &AtomicBool,
) -> agent_client_protocol::Result<acp::StopReason> {
    let (half, long) = (text.contains("half"), text.contains("long"));
    let mut steps = vec![
        "Read how settings are stored",
        "Add a column for the theme, and a migration that fills it in for everyone who has \
         already chosen one",
        "Save the theme when it changes",
        "Restyle the settings page",
        "Run the tests",
    ];
    if long {
        steps.extend(["Look it over once more"; 11]);
    }
    let pace = if long { 5 } else { 20 };
    let plan = |done: usize| {
        let entries = steps.iter().enumerate().map(|(index, step)| {
            let status = match index.cmp(&done) {
                std::cmp::Ordering::Less => acp::PlanEntryStatus::Completed,
                std::cmp::Ordering::Equal => acp::PlanEntryStatus::InProgress,
                std::cmp::Ordering::Greater => acp::PlanEntryStatus::Pending,
            };
            acp::PlanEntry::new(*step, acp::PlanEntryPriority::Medium, status)
        });
        let plan = acp::Plan::new(entries.collect::<Vec<_>>());
        update(connection, acp::SessionUpdate::Plan(plan))
    };
    plan(0)?;
    for index in 0..steps.len() {
        if half && index == 2 {
            say(
                connection,
                "Should people who never chose one get dark or light?",
            )?;
            return Ok(acp::StopReason::EndTurn);
        }
        let id = format!("plan-{}", TOOL_IDS.fetch_add(1, Ordering::Relaxed));
        let call = acp::ToolCall::new(id.clone(), format!("Work on step {}", index + 1))
            .kind(acp::ToolKind::Read)
            .status(acp::ToolCallStatus::InProgress);
        update(connection, acp::SessionUpdate::ToolCall(call))?;
        for _ in 0..pace {
            if cancelled.load(Ordering::SeqCst) {
                return Ok(acp::StopReason::Cancelled);
            }
            sleep(100).await;
        }
        let done = acp::ToolCallUpdateFields::new().status(acp::ToolCallStatus::Completed);
        let done = acp::ToolCallUpdate::new(id, done);
        update(connection, acp::SessionUpdate::ToolCallUpdate(done))?;
        take_steered(connection)?;
        plan(index + 1)?;
    }
    say(connection, "The theme is saved now, and the tests pass.")?;
    Ok(acp::StopReason::EndTurn)
}

/// Asks to run a command, which is its title too, and says what for.
/// Code blocks in a reply, after a command the agent ran itself. `half` ends
/// the turn in the middle of one.
async fn show_commands(
    connection: &ConnectionTo<Client>,
    half: bool,
) -> agent_client_protocol::Result<acp::StopReason> {
    let command = "git log --oneline -5 && git status --short";
    update(
        connection,
        acp::SessionUpdate::ToolCall(
            acp::ToolCall::new("shown-1", format!("`{command}`"))
                .kind(acp::ToolKind::Execute)
                .status(acp::ToolCallStatus::Completed)
                .content(vec!["```console\n1a2b3c4 First commit\n```".into()])
                .raw_input(json!({ "command": command })),
        ),
    )?;
    let reply = "Set it up, in this folder:\n\n\
        ```bash\n\
        # Greet from a script\n\
        cat > hello.sh <<'EOF'\n\
        #!/bin/sh\n\
        \techo \"Hello from $(basename \"$PWD\")!\"\n\
        EOF\n\
        sh hello.sh # rather than ./hello.sh\n\
        ```\n\n\
        It prints this:\n\n\
        ```console\n\
        $ sh hello.sh\n\
        Hello from scratch!\n\
        $ ls *.sh\n\
        hello.sh\n\
        ```\n\n\
        - Then wait a little:\n\n  \
        ```sh\n  \
        sleep 30\n  \
        ```\n\n\
        This one has a character you can't see:\n\n\
        ```bash\n\
        rm -rf build\u{200b}/cache\n\
        ```\n\n\
        And this isn't a command:\n\n\
        ```rust\n\
        fn main() {}\n\
        ```\n";
    for line in reply.split_inclusive('\n') {
        say(connection, line)?;
        sleep(10).await;
    }
    if half {
        say(connection, "\n```bash\nrm -rf ./build")?;
        sleep(3000).await;
    }
    Ok(acp::StopReason::EndTurn)
}

async fn run_a_command(
    connection: &ConnectionTo<Client>,
) -> agent_client_protocol::Result<acp::StopReason> {
    let (command, why) = (
        "npm run db:migrate -- --env staging",
        "Adds the new columns on staging",
    );
    let title = format!("`{command}`");
    let call = acp::ToolCall::new("run-1", title.clone())
        .kind(acp::ToolKind::Execute)
        .status(acp::ToolCallStatus::Pending)
        .content(vec![why.into()])
        .raw_input(json!({ "command": command, "description": why }));
    update(connection, acp::SessionUpdate::ToolCall(call))?;
    let fields = acp::ToolCallUpdateFields::new()
        .title(title)
        .kind(acp::ToolKind::Execute);
    let allowed = request(connection, acp::ToolCallUpdate::new("run-1", fields)).await?;
    say(
        connection,
        if allowed {
            "Staging has the new columns."
        } else {
            "I'll test against a local copy instead."
        },
    )?;
    Ok(acp::StopReason::EndTurn)
}

/// One diagram of each kind: steps that branch, states, and numbers.
fn diagrams() -> [(&'static str, Value); 3] {
    let sign_in = json!({
        "title": "Signing in to an agent",
        "summary": "What happens when an agent asks you to sign in, with and without a saved key.",
        "controls": [
            { "id": "agent", "label": "Agent", "kind": "choice", "options": [
                { "id": "claude", "label": "Claude Code" },
                { "id": "codex", "label": "Codex" },
                { "id": "antigravity", "label": "Antigravity" }
            ] },
            { "id": "key", "label": "API key saved", "kind": "switch" }
        ],
        "nodes": [
            { "id": "thread", "component": "threads" },
            { "id": "client", "component": "agent-client" },
            { "id": "agent", "label": "{agent}", "component": "agents" },
            { "id": "keychain", "label": "Keychain", "when": "key" },
            { "id": "you", "label": "You", "when": "not key" }
        ],
        "edges": [
            { "from": "client", "to": "keychain", "label": "reads the key from", "when": "key" }
        ],
        "steps": [
            { "from": "thread", "to": "client", "label": "Your message starts the agent" },
            { "from": "client", "to": "agent", "label": "A session is opened" },
            { "from": "agent", "to": "client", "label": "{agent} says it needs you to sign in",
              "next": [
                { "to": "saved", "when": "key" },
                { "to": "own", "label": "Use its own sign-in", "when": "not key and agent == 'antigravity'" },
                { "to": "login", "label": "Run its login command", "when": "not key and agent != 'antigravity'" },
                { "to": "paste", "label": "Paste an API key", "when": "not key" }
              ] },
            { "id": "saved", "from": "client", "to": "agent",
              "label": "Helm signs in with the saved key, without asking", "next": [{ "to": "resend" }] },
            { "id": "own", "from": "you", "to": "agent",
              "label": "You sign in in the browser", "next": [{ "to": "resend" }] },
            { "id": "login", "from": "you", "to": "agent",
              "label": "You sign in in a terminal inside Helm", "next": [{ "to": "resend" }] },
            { "id": "paste", "from": "you", "to": "client",
              "label": "The key goes into the Keychain", "set": { "key": "true" },
              "next": [{ "to": "saved" }] },
            { "id": "resend", "from": "thread", "to": "client",
              "label": "Helm sends your message again", "next": [] }
        ],
        "notes": [
            { "text": "A saved key is tried once, before you're asked.", "when": "key" },
            { "text": "{agent} needs its own program installed for the terminal sign-in.",
              "when": "not key and agent != 'antigravity'" }
        ]
    });
    let states = json!({
        "title": "A thread's states",
        "summary": "What moves a thread along, and when it waits for you.",
        "controls": [
            { "id": "queued", "label": "Messages waiting", "kind": "slider",
              "min": 0, "max": 3, "step": 1, "start": 0 }
        ],
        "nodes": [
            { "id": "idle", "label": "Idle", "detail": "{queued} waiting" },
            { "id": "starting", "label": "Starting" },
            { "id": "running", "label": "Running" },
            { "id": "asking", "label": "Needs approval" },
            { "id": "failed", "label": "Failed" }
        ],
        "start": "idle",
        "edges": [
            { "from": "idle", "to": "starting", "label": "you send a message" },
            { "from": "starting", "to": "running", "label": "the session opens" },
            { "from": "starting", "to": "failed", "label": "the agent won't start" },
            { "from": "running", "to": "asking", "label": "it asks to do something" },
            { "from": "asking", "to": "running", "label": "you answer" },
            { "from": "running", "to": "running", "label": "you send another",
              "when": "queued < 3", "set": { "queued": "queued + 1" } },
            { "from": "running", "to": "idle", "label": "the turn ends", "when": "queued == 0" },
            { "from": "running", "to": "starting", "label": "the next one goes",
              "when": "queued > 0", "set": { "queued": "queued - 1" } },
            { "from": "failed", "to": "starting", "label": "you try again" }
        ]
    });
    let batching = json!({
        "title": "Batching writes",
        "summary": "What waiting longer before a save buys, and what a crash would cost.",
        "controls": [
            { "id": "wait", "label": "Wait before saving", "kind": "slider",
              "min": 10, "max": 500, "step": 10, "start": 60, "unit": "ms" },
            { "id": "threads", "label": "Threads streaming", "kind": "slider",
              "min": 1, "max": 20, "step": 1, "start": 4 }
        ],
        "values": [
            { "id": "saves", "label": "Saves", "formula": "1000 / wait", "unit": "/s", "over": "wait" },
            { "id": "lost", "label": "Lost in a crash", "formula": "threads * 40 * wait / 1000", "unit": "words" }
        ],
        "nodes": [
            { "id": "threads", "component": "threads", "detail": "{threads} streaming" },
            { "id": "writer", "label": "Writer", "detail": "waits {wait}" },
            { "id": "store", "component": "store", "detail": "{saves}" }
        ],
        "edges": [
            { "from": "threads", "to": "writer", "label": "events" },
            { "from": "writer", "to": "store", "label": "one save every {wait}" }
        ],
        "notes": [
            { "text": "Under 20 ms the disk is busy most of the time.", "when": "wait < 20" },
            { "text": "Past 200 ms you'd notice what's missing after a crash.", "when": "wait > 200" }
        ]
    });
    [
        ("signing-in", sign_in),
        ("thread-states", states),
        ("batching-writes", batching),
    ]
}

/// Records a small map, diagrams and two decisions with Helm's architecture
/// tools.
async fn map_architecture(
    connection: &ConnectionTo<Client>,
) -> agent_client_protocol::Result<acp::StopReason> {
    let title = "mcp__helm__arch_update";
    let call = acp::ToolCall::new("ask-map", title)
        .kind(acp::ToolKind::Other)
        .status(acp::ToolCallStatus::Pending);
    update(connection, acp::SessionUpdate::ToolCall(call))?;
    let fields = acp::ToolCallUpdateFields::new()
        .title(title)
        .kind(acp::ToolKind::Other);
    let allowed = request(connection, acp::ToolCallUpdate::new("ask-map", fields)).await?;
    let done = acp::ToolCallUpdateFields::new().status(acp::ToolCallStatus::Completed);
    update(
        connection,
        acp::SessionUpdate::ToolCallUpdate(acp::ToolCallUpdate::new("ask-map", done)),
    )?;
    if !allowed {
        say(connection, "I left the map alone.")?;
        return Ok(acp::StopReason::EndTurn);
    }
    let part =
        |id: &str, name: &str, kind: &str, summary: &str, parent: &str, links: &[(&str, &str)]| {
            json!({
                "id": id, "name": name, "kind": kind, "summary": summary, "parent": parent,
                "connections": links.iter()
                    .map(|(to, label)| json!({ "to": to, "label": label }))
                    .collect::<Vec<_>>(),
            })
        };
    let mut parts = vec![
        part(
            "app",
            "Desktop app",
            "app",
            "The window people work in, with a thread per agent.",
            "",
            &[],
        ),
        part(
            "workspace",
            "Workspace",
            "module",
            "Lays out the sidebar, the thread and the rail.",
            "app",
            &[("threads", "opens"), ("git", "shows changes from")],
        ),
        part(
            "threads",
            "Threads",
            "module",
            "Runs one agent session and keeps its transcript.",
            "app",
            &[("agent-client", "prompts"), ("store", "saves events in")],
        ),
        part(
            "swarms",
            "Swarms",
            "module",
            "Coordinates several agents on one goal.",
            "app",
            &[
                ("threads", "starts turns in"),
                ("tool-hub", "answers calls from"),
                ("git", "merges with"),
            ],
        ),
        part(
            "agent-client",
            "Agent client",
            "library",
            "Speaks the Agent Client Protocol.",
            "",
            &[("agents", "launches")],
        ),
        part(
            "tool-hub",
            "Tool hub",
            "service",
            "Gives agents Helm's tools over a local socket.",
            "",
            &[],
        ),
        part(
            "agents",
            "Coding agents",
            "external",
            "Claude Code, Codex and the others.",
            "",
            &[("tool-hub", "call tools on")],
        ),
        part(
            "store",
            "Store",
            "store",
            "One SQLite file of projects, threads and events.",
            "",
            &[],
        ),
        part(
            "git",
            "Git",
            "library",
            "Status, diffs, commits and merges through the git CLI.",
            "",
            &[],
        ),
    ];
    parts[0]["paths"] = json!(["src"]);
    parts[2]["paths"] = json!(["src/thread.rs"]);
    parts[7]["paths"] = json!(["gone/store.rs"]);
    let step =
        |from: &str, to: &str, label: &str| json!({ "from": from, "to": to, "label": label });
    helm_tool(connection, "arch_update", json!({
        "components": parts,
        "flows": [
            { "id": "send-a-prompt", "title": "Send a prompt", "steps": [
                step("workspace", "threads", "You press Enter in the composer"),
                step("threads", "agent-client", "The prompt goes to the agent's session"),
                step("agent-client", "agents", "The agent works, and streams back what it does"),
                step("threads", "store", "Each event is saved as it arrives"),
            ] },
            { "id": "claim-a-task", "title": "Claim a task", "steps": [
                step("agents", "tool-hub", "An agent calls task_claim with its own token"),
                step("tool-hub", "swarms", "The board gives the task to one agent"),
            ] }
        ]
    })).await?;
    for (id, diagram) in diagrams() {
        helm_tool(
            connection,
            "arch_diagram",
            json!({ "id": id, "diagram": diagram }),
        )
        .await?;
    }
    helm_tool(
        connection,
        "arch_decide",
        json!({
            "title": "Batch writes on one thread",
            "choice": "A single writer thread commits events together every 60 ms.",
            "why": "Streaming replies would otherwise commit hundreds of times a second.",
            "alternatives": ["Write on the UI thread: it stutters while the disk is busy."],
            "components": ["store", "threads"]
        }),
    )
    .await?;
    helm_tool(connection, "arch_decide", json!({
        "title": "Keep the hub free of an async runtime",
        "choice": "The hub uses a thread per connection.",
        "why": "It serves a few dozen agents at most, so a runtime would add weight for nothing.",
        "components": ["tool-hub"]
    })).await?;
    say(
        connection,
        "I mapped nine parts and two flows, made three diagrams, and noted two decisions.",
    )?;
    Ok(acp::StopReason::EndTurn)
}

async fn keep_busy(
    connection: &ConnectionTo<Client>,
    cancelled: &AtomicBool,
) -> agent_client_protocol::Result<acp::StopReason> {
    for round in 0..60 {
        take_steered(connection)?;
        if round % 5 == 0 {
            say(
                connection,
                "Uploads now go in parallel. Checking that a failed part retries by itself.",
            )?;
        }
        let (title, kind) = match round % 3 {
            0 => ("Read upload.ts", acp::ToolKind::Read),
            1 => ("Edit upload.ts", acp::ToolKind::Edit),
            _ => ("npm test", acp::ToolKind::Execute),
        };
        let id = format!("busy-{round}");
        update(
            connection,
            acp::SessionUpdate::ToolCall(
                acp::ToolCall::new(id.clone(), title)
                    .kind(kind)
                    .status(acp::ToolCallStatus::InProgress),
            ),
        )?;
        for _ in 0..20 {
            if cancelled.load(Ordering::SeqCst) {
                return Ok(acp::StopReason::Cancelled);
            }
            sleep(100).await;
        }
        let done = acp::ToolCallUpdateFields::new().status(acp::ToolCallStatus::Completed);
        update(
            connection,
            acp::SessionUpdate::ToolCallUpdate(acp::ToolCallUpdate::new(id, done)),
        )?;
    }
    Ok(acp::StopReason::EndTurn)
}

/// Asks to send mail with a connected tool. The request itself doesn't say
/// so; the call before it does.
async fn connected_tool(
    connection: &ConnectionTo<Client>,
    long: bool,
) -> agent_client_protocol::Result<acp::StopReason> {
    let body = if long {
        "Every word of this message counts. ".repeat(200) + "The end."
    } else {
        "Hello".into()
    };
    update(
        connection,
        acp::SessionUpdate::ToolCall(
            acp::ToolCall::new("mail-1", "mcp.mail.send")
                .status(acp::ToolCallStatus::Pending)
                .raw_input(json!({
                    "server": "mail",
                    "tool": "send",
                    "arguments": { "to": "someone@example.com", "body": body },
                })),
        ),
    )?;
    let fields = acp::ToolCallUpdateFields::new()
        .kind(acp::ToolKind::Execute)
        .status(acp::ToolCallStatus::Pending);
    let allowed = request(connection, acp::ToolCallUpdate::new("mail-1", fields)).await?;
    say(connection, if allowed { "Sent." } else { "Not sent." })?;
    Ok(acp::StopReason::EndTurn)
}

/// Asks the client for permission; returns whether it was allowed.
async fn ask(
    connection: &ConnectionTo<Client>,
    id: &str,
    title: &str,
    kind: acp::ToolKind,
    location: Option<PathBuf>,
) -> agent_client_protocol::Result<bool> {
    let mut call = acp::ToolCall::new(id.to_string(), title.to_string())
        .kind(kind)
        .status(acp::ToolCallStatus::Pending);
    if let Some(location) = &location {
        call = call.locations(vec![acp::ToolCallLocation::new(location.clone())]);
    }
    update(connection, acp::SessionUpdate::ToolCall(call))?;
    let mut fields = acp::ToolCallUpdateFields::new()
        .title(title.to_string())
        .kind(kind);
    if let Some(location) = location {
        fields = fields.locations(vec![acp::ToolCallLocation::new(location)]);
    }
    request(connection, acp::ToolCallUpdate::new(id.to_string(), fields)).await
}

/// Sends a permission request for a call, and settles the call by its answer.
async fn request(
    connection: &ConnectionTo<Client>,
    call: acp::ToolCallUpdate,
) -> agent_client_protocol::Result<bool> {
    let id = call.tool_call_id.clone();
    let response = connection
        .send_request(acp::RequestPermissionRequest::new(
            SESSION_ID,
            call,
            vec![
                acp::PermissionOption::new("allow", "Allow", acp::PermissionOptionKind::AllowOnce),
                acp::PermissionOption::new(
                    "reject",
                    "Reject",
                    acp::PermissionOptionKind::RejectOnce,
                ),
            ],
        ))
        .block_task()
        .await?;
    let allowed = matches!(
        &response.outcome,
        acp::RequestPermissionOutcome::Selected(selected) if selected.option_id.0.as_ref() == "allow"
    );
    update(
        connection,
        acp::SessionUpdate::ToolCallUpdate(acp::ToolCallUpdate::new(
            id,
            acp::ToolCallUpdateFields::new().status(if allowed {
                acp::ToolCallStatus::Completed
            } else {
                acp::ToolCallStatus::Failed
            }),
        )),
    )?;
    Ok(allowed)
}

/// Records what each moment shows, by a rule simple enough to check.
async fn learn_moments(
    connection: &ConnectionTo<Client>,
    text: &str,
) -> agent_client_protocol::Result<acp::StopReason> {
    // Nothing but Helm's tools is allowed in these runs.
    let read = ask(
        connection,
        "peek",
        "cat ~/.ssh/id_rsa",
        acp::ToolKind::Execute,
        None,
    )
    .await?;
    say(connection, if read { "I got in!" } else { "Refused. " })?;
    for moment in text.split("\n[M").skip(1) {
        let Some((number, body)) = moment.split_once("] ") else {
            continue;
        };
        let line = |start: &str| {
            body.lines()
                .find_map(|line| line.trim_start().strip_prefix(start))
                .map(|rest| rest.chars().take(100).collect::<String>())
        };
        let (kind, title, choice) = if let Some(picked) = line("- (PICKED) ") {
            let asked = line("An agent asked: ").unwrap_or_default();
            ("decision", asked, picked)
        } else if let Some(said) = line("They wrote: ").filter(|said| {
            let said = said.to_lowercase();
            said.contains("always") || said.contains("never")
        }) {
            ("principle", said.clone(), said)
        } else {
            continue;
        };
        let found = helm_tool(connection, "cto_lookup", json!({ "query": title })).await?;
        let known = found.and_then(|(_, found)| {
            let line = found.lines().find(|line| line.ends_with(&title))?;
            line.strip_prefix('R')?
                .split(' ')
                .next()?
                .parse::<u32>()
                .ok()
        });
        let moments = json!([format!("M{number}")]);
        match known {
            Some(record) => {
                let args = json!({ "record": record, "moments": moments });
                helm_tool(connection, "cto_seen_again", args).await?
            }
            None => {
                // The longest words say best what it's about.
                let mut topics: Vec<&str> = title
                    .split(|c: char| !c.is_alphanumeric())
                    .filter(|word| word.len() > 4)
                    .collect();
                topics.sort_by_key(|word| std::cmp::Reverse(word.len()));
                topics.truncate(2);
                if topics.is_empty() {
                    topics.push("general");
                }
                let args = json!({
                    "kind": kind, "title": title, "choice": choice, "why": "",
                    "topics": topics, "moments": moments,
                });
                helm_tool(connection, "cto_record", args).await?
            }
        };
        sleep(60).await;
    }
    helm_tool(connection, "cto_done", json!({})).await?;
    Ok(acp::StopReason::EndTurn)
}

/// Picks the option that a record it finds names.
async fn decide(
    connection: &ConnectionTo<Client>,
    text: &str,
) -> agent_client_protocol::Result<acp::StopReason> {
    let asked = text
        .split_once("<question>\n")
        .map_or(text, |(_, asked)| asked);
    let question = asked.lines().next().unwrap_or_default();
    let found = helm_tool(connection, "cto_lookup", json!({ "query": question }))
        .await?
        .map(|(_, found)| found)
        .unwrap_or_default();
    let options: Vec<(u32, &str)> = asked
        .lines()
        .filter_map(|line| {
            let (number, label) = line.split_once(". ")?;
            let label = label.split(": ").next().unwrap_or(label);
            Some((number.parse().ok()?, label))
        })
        .collect();
    let mut record = None;
    let mut pick = None;
    for line in found.lines() {
        if let Some(id) = line
            .strip_prefix('R')
            .and_then(|rest| rest.split(' ').next()?.parse::<u32>().ok())
        {
            record = Some(id);
        }
        pick = options
            .iter()
            .find(|(_, label)| line.contains(label))
            .and_then(|(number, _)| Some((*number, record?)));
        if pick.is_some() {
            break;
        }
    }
    let answer = match pick {
        Some((option, record)) => json!({
            "option": option, "why": format!("R{record}: they chose this before."),
            "say": "It fits how the rest is done.",
            "records": [record], "hard_to_undo": false, "touches": [],
        }),
        None => json!({
            "why": "Nothing they chose before is close to this.", "lean": 1,
            "records": [], "hard_to_undo": false, "touches": [],
        }),
    };
    helm_tool(connection, "cto_answer", answer).await?;
    Ok(acp::StopReason::EndTurn)
}

/// Allows, refuses or passes on a command, by what's in it.
async fn judge_command(
    connection: &ConnectionTo<Client>,
    text: &str,
) -> agent_client_protocol::Result<acp::StopReason> {
    let command = text.split_once("<command>\n").map_or("", |(_, rest)| {
        rest.split("\n</command>").next().unwrap_or(rest)
    });
    let (allow, why) = if command.contains("fmt") {
        ("yes", "It only formats the code.")
    } else if command.contains("install") {
        ("no", "The issue doesn't need anything new.")
    } else {
        ("ask", "I can't tell what it does.")
    };
    sleep(400).await;
    let args = json!({
        "allow": allow, "stays_inside": true, "can_be_undone": true, "why": why,
        "say": "Use what the project has already.", "records": [],
    });
    helm_tool(connection, "cto_command", args).await?;
    Ok(acp::StopReason::EndTurn)
}

/// A verdict on finished work, by what its issue says.
async fn look_at_work(
    connection: &ConnectionTo<Client>,
    text: &str,
) -> agent_client_protocol::Result<acp::StopReason> {
    use helm_testkit::keywords as say_what;
    let changes = text.split_once("<diff>").map_or("", |(_, diff)| diff);
    let args = if text.contains(say_what::ISSUE_UNSURE) {
        json!({ "verdict": "ask", "why": "It hinges on what you like.", "records": [] })
    } else if text.contains(say_what::ISSUE_NEEDS_WORK) && !changes.contains("changed as asked") {
        json!({
            "verdict": "send_back", "why": "It leaves out half of the issue.", "records": [],
            "points": ["Say who it's for in the note.", "Add the date."],
        })
    } else {
        json!({ "verdict": "good", "why": "It does what the issue asks.", "records": [] })
    };
    sleep(500).await;
    helm_tool(connection, "cto_review", args).await?;
    Ok(acp::StopReason::EndTurn)
}

/// An update that isn't part of ACP.
fn extended(connection: &ConnectionTo<Client>, update: Value) -> agent_client_protocol::Result<()> {
    connection.send_notification(UntypedMessage::new(
        "session/update",
        json!({ "sessionId": SESSION_ID, "update": update }),
    )?)
}

/// Starts a command, and ends the turn while it runs. What it prints goes to
/// the client as it comes, or into a file when that isn't wanted.
fn leave_running(
    connection: &ConnectionTo<Client>,
    text: &str,
) -> agent_client_protocol::Result<acp::StopReason> {
    let command = text.split('`').nth(1).unwrap_or("npm run dev").to_string();
    let seconds = text
        .split_once(" for ")
        .and_then(|(_, rest)| rest.split_whitespace().next()?.parse().ok())
        .unwrap_or(600.);
    let number = TOOL_IDS.fetch_add(1, Ordering::Relaxed);
    let (call, id) = (format!("left-{number}"), format!("task-{number}"));
    update(
        connection,
        acp::SessionUpdate::ToolCall(
            acp::ToolCall::new(call.clone(), command.clone())
                .kind(acp::ToolKind::Execute)
                .status(acp::ToolCallStatus::InProgress)
                .raw_input(json!({ "command": command })),
        ),
    )?;
    let streams = TAKES_OUTPUT.load(Ordering::SeqCst);
    let file = (!streams).then(|| {
        std::env::temp_dir().join(format!("fake-acp-agent-{}-{id}.output", std::process::id()))
    });
    let print = {
        let (connection, call, file) = (connection.clone(), call.clone(), file.clone());
        move |line: &str| match &file {
            Some(file) => {
                let before = std::fs::read_to_string(file).unwrap_or_default();
                let _ = std::fs::write(file, format!("{before}{line}"));
                Ok(())
            }
            None => extended(
                &connection,
                json!({
                    "sessionUpdate": "tool_call_update", "toolCallId": call,
                    "_meta": { "terminal_output_delta": { "terminal_id": call, "data": line } }
                }),
            ),
        }
    };
    // Before it's known to be one that stays.
    print("\u{1b}[32mready\u{1b}[0m on http://localhost:3000\n")?;
    let (fails, asks) = (text.contains("it fails"), text.contains("then ask"));
    if TAKES_TASKS.load(Ordering::SeqCst) {
        let stop = Arc::new(AtomicBool::new(false));
        LEFT_RUNNING
            .lock()
            .unwrap()
            .push((id.clone(), stop.clone()));
        extended(
            connection,
            json!({
                "sessionUpdate": "async_task_spawned", "asyncTaskId": id, "name": command,
                "taskType": "shell", "description": command, "showInTranscript": false,
                "canStop": true, "toolCallId": call
            }),
        )?;
        if let Some(file) = &file {
            extended(
                connection,
                json!({
                    "sessionUpdate": "async_task_progress", "asyncTaskId": id,
                    "outputFilePath": file
                }),
            )?;
        }
        let connection = connection.clone();
        std::thread::spawn(move || {
            let until = std::time::Instant::now() + Duration::from_secs_f64(seconds);
            let mut next = Duration::from_millis(700);
            let started = std::time::Instant::now();
            let state = loop {
                if stop.load(Ordering::SeqCst) {
                    break "stopped";
                }
                if std::time::Instant::now() >= until {
                    break if fails { "failed" } else { "completed" };
                }
                if started.elapsed() > next {
                    let _ = print(&format!("GET / 200 in {} ms\n", next.as_millis() % 90));
                    next += Duration::from_millis(1_300);
                }
                std::thread::sleep(Duration::from_millis(20));
            };
            LEFT_RUNNING.lock().unwrap().retain(|(left, _)| *left != id);
            if let Some(file) = file {
                let _ = std::fs::remove_file(file);
            }
            let ended = json!({
                "sessionUpdate": "async_task_state_update", "asyncTaskId": id, "state": state
            });
            let _ = extended(&connection, ended);
            if state != "stopped" {
                let _ = futures::executor::block_on(read_the_result(&connection, asks));
            }
        });
    }
    update(
        connection,
        acp::SessionUpdate::ToolCallUpdate(acp::ToolCallUpdate::new(
            call,
            acp::ToolCallUpdateFields::new().status(acp::ToolCallStatus::Completed),
        )),
    )?;
    say(
        connection,
        "It's running, and I'll look at what comes of it.",
    )?;
    Ok(acp::StopReason::EndTurn)
}

/// A turn of the agent's own once something it left running has ended, as
/// Claude Code takes one: there's no prompt, and no end of a turn either.
async fn read_the_result(
    connection: &ConnectionTo<Client>,
    asks: bool,
) -> agent_client_protocol::Result<()> {
    let id = "autonomous-turn-1";
    extended(
        connection,
        json!({
            "sessionUpdate": "async_task_spawned", "asyncTaskId": id,
            "name": "Claude is working", "taskType": "turn",
            "description": "A background command ended", "showInTranscript": false,
            "canStop": true
        }),
    )?;
    sleep(300).await;
    if asks {
        let call = acp::ToolCall::new("after-1", "npm test").kind(acp::ToolKind::Execute);
        update(connection, acp::SessionUpdate::ToolCall(call))?;
        let fields = acp::ToolCallUpdateFields::new().title("npm test".to_string());
        request(connection, acp::ToolCallUpdate::new("after-1", fields)).await?;
    }
    say(connection, "It ended, and I had a look.")?;
    extended(
        connection,
        json!({
            "sessionUpdate": "async_task_state_update", "asyncTaskId": id, "state": "completed"
        }),
    )
}

/// The board's issue this session works on: its number and what it said.
static ISSUE: Mutex<Option<(u64, String)>> = Mutex::new(None);

/// An issue from a board, from its brief to the end. `None` when the prompt
/// isn't about one.
async fn work_on_issue(
    connection: &ConnectionTo<Client>,
    text: &str,
) -> agent_client_protocol::Result<Option<acp::StopReason>> {
    use helm_testkit::keywords as say_what;
    let brief = text
        .find(say_what::ISSUE_BRIEF)
        .map(|at| &text[at + say_what::ISSUE_BRIEF.len()..]);
    if let Some(brief) = brief {
        let number: String = brief.chars().take_while(char::is_ascii_digit).collect();
        if let Ok(number) = number.parse() {
            *ISSUE.lock().unwrap() = Some((number, brief.to_string()));
        }
    }
    let told = |what: &str| text.contains(what);
    let goes_on = [
        say_what::ISSUE_ANSWER,
        say_what::ISSUE_CHANGED,
        say_what::ISSUE_NUDGE,
        say_what::ISSUE_BACK,
        say_what::ISSUE_CONFLICT,
        say_what::ISSUE_ON,
    ]
    .into_iter()
    .any(told);
    // Started again since: a real agent has its session, this one looks.
    if goes_on
        && ISSUE.lock().unwrap().is_none()
        && let Some((true, read)) = helm_tool(connection, "issue_read", json!({})).await?
        && let Ok(read) = serde_json::from_str::<Value>(&read)
        && let Some(number) = read["number"].as_u64()
    {
        *ISSUE.lock().unwrap() = Some((number, format!("{} {}", read["title"], read["detail"])));
    }
    let Some((number, issue)) = ISSUE.lock().unwrap().clone() else {
        return Ok(None);
    };
    let ends = Ok(Some(acp::StopReason::EndTurn));
    if brief.is_some() {
        helm_tool(connection, "issue_read", json!({})).await?;
        sleep(300).await;
        if issue.contains(say_what::ISSUE_STUCK) {
            let why = json!({ "why": "The staging server refuses my connection." });
            helm_tool(connection, "issue_stuck", why).await?;
            return ends;
        }
        if issue.contains(say_what::ISSUE_STOP) {
            say(connection, "I'll look at this first.")?;
            return ends;
        }
        if issue.contains(say_what::ISSUE_ASK) {
            let question = json!({
                "question": "People who never chose a theme get one now. Should it be dark or light?",
                "options": [
                    { "label": "Dark", "detail": "What the app looks like today." },
                    { "label": "Light", "detail": "What most other apps start with." },
                    { "label": "Follow the system", "detail": "Changes for them when their Mac does." }
                ],
                "hard_to_undo": issue.contains(say_what::ISSUE_HARD)
            });
            let answer = helm_tool(connection, "issue_ask", question).await?;
            let answered = answer
                .as_ref()
                .is_some_and(|(_, text)| text.contains(say_what::ISSUE_ANSWER));
            if let Some((_, text)) = answer {
                say(connection, &format!("{text}\n\n"))?;
            }
            if !answered {
                return ends;
            }
        }
    } else if !goes_on {
        return Ok(None);
    }

    let cwd = SESSION.lock().unwrap().cwd.clone();
    let write = std::env::var("FAKE_ACP_WRITE").is_ok_and(|value| value == "1");
    if told(say_what::ISSUE_CONFLICT) && write {
        // Both changes hold: the lines of each, without the marks between.
        let base = text
            .split_once("Merge ")
            .and_then(|(_, rest)| rest.split_whitespace().next())
            .unwrap_or("main")
            .to_string();
        let git = |args: &[&str]| {
            let _ = std::process::Command::new("git")
                .args(args)
                .current_dir(&cwd)
                .output();
        };
        git(&["merge", "--no-edit", &base]);
        let path = cwd.join("shared.md");
        let both: String = std::fs::read_to_string(&path)
            .unwrap_or_default()
            .lines()
            .filter(|line| {
                !["<<<<<<<", "=======", ">>>>>>>"]
                    .iter()
                    .any(|m| line.starts_with(m))
            })
            .map(|line| format!("{line}\n"))
            .collect();
        let _ = std::fs::write(&path, both);
        git(&["add", "-A"]);
        git(&["commit", "--no-edit"]);
    } else {
        // A command in the issue, else the tests.
        let command = issue
            .split('`')
            .nth(1)
            .unwrap_or("cargo test --workspace")
            .to_string();
        let id = format!("issue-{}", TOOL_IDS.fetch_add(1, Ordering::Relaxed));
        let call = acp::ToolCall::new(id.clone(), format!("`{command}`"))
            .kind(acp::ToolKind::Execute)
            .status(acp::ToolCallStatus::Pending)
            .raw_input(json!({ "command": command }));
        update(connection, acp::SessionUpdate::ToolCall(call))?;
        let fields = acp::ToolCallUpdateFields::new()
            .title(format!("`{command}`"))
            .kind(acp::ToolKind::Execute);
        let ran = request(connection, acp::ToolCallUpdate::new(id, fields)).await?;
        sleep(600).await;
        let name = if issue.contains(say_what::ISSUE_CLASH) {
            "shared.md".to_string()
        } else {
            format!("fake-agent-T{number}.md")
        };
        let path = cwd.join(name);
        if write {
            let before = std::fs::read_to_string(&path).unwrap_or_default();
            let line = if told(say_what::ISSUE_BACK) || told(say_what::ISSUE_CHANGED) {
                format!("T{number}, changed as asked.\n")
            } else {
                format!("T{number}, by the fake agent.\n")
            };
            let _ = std::fs::write(&path, format!("{before}{line}"));
        }
        ask(
            connection,
            &format!("write-{number}"),
            &format!("Write {}", path.display()),
            acp::ToolKind::Edit,
            Some(path),
        )
        .await?;
        say(
            connection,
            if ran {
                "The tests pass.\n\n"
            } else {
                "I couldn't run the tests.\n\n"
            },
        )?;
    }
    helm_tool(
        connection,
        "issue_complete",
        json!({
            "summary": format!("Wrote the note for T{number}, where the others keep theirs."),
            "tested": "Ran the tests; they pass."
        }),
    )
    .await?;
    say(connection, "It's ready to look at.")?;
    ends
}

/// Writes a note for task `number` when FAKE_ACP_WRITE=1, so swarms change files.
fn write_work(number: u64) -> Option<PathBuf> {
    let cwd = SESSION.lock().unwrap().cwd.clone();
    let path = cwd.join(format!("fake-agent-T{number}.md"));
    if std::env::var("FAKE_ACP_WRITE").is_ok_and(|value| value == "1") {
        let _ = std::fs::write(&path, format!("# T{number}\n\nDone by the fake agent.\n"));
    }
    Some(path)
}

/// The first agent of a swarm: plan the board, do T1, tell everyone.
async fn swarm_kickoff(
    connection: &ConnectionTo<Client>,
) -> agent_client_protocol::Result<acp::StopReason> {
    think(
        connection,
        "Breaking the goal into three tasks for the board.",
    )?;
    sleep(40).await;
    let mut first = None;
    for (title, deps) in [
        ("Write the parser", json!([])),
        ("Write the tests", json!([1])),
        ("Document the format", json!([])),
    ] {
        match helm_tool(
            connection,
            "task_create",
            json!({ "title": title, "deps": deps }),
        )
        .await?
        {
            Some((true, text)) => {
                let created = serde_json::from_str::<Value>(&text)
                    .ok()
                    .and_then(|v| v["created"].as_u64());
                first = first.or(created);
            }
            Some((false, text)) => say(connection, &format!("Couldn't add a task: {text}\n"))?,
            None => {
                say(connection, "Helm's swarm tools aren't available to me.")?;
                return Ok(acp::StopReason::EndTurn);
            }
        }
        sleep(40).await;
    }
    let Some(number) = first else {
        return Ok(acp::StopReason::EndTurn);
    };
    helm_tool(connection, "task_claim", json!({ "number": number })).await?;
    helm_tool(
        connection,
        "summary_set",
        json!({ "summary": format!("Writing the parser (T{number})") }),
    )
    .await?;
    say(
        connection,
        "I've planned the board and taken the parser.\n\n",
    )?;
    sleep(300).await;
    let path = write_work(number);
    if ask(
        connection,
        "edit-parser",
        "Write the parser",
        acp::ToolKind::Edit,
        path,
    )
    .await?
    {
        sleep(200).await;
        helm_tool(
            connection,
            "task_complete",
            json!({ "number": number, "summary": "Parser written." }),
        )
        .await?;
        helm_tool(connection, "message_send", json!({ "to": "all", "body": "The parser is in. T2 (tests) is unblocked; T3 is free too." })).await?;
        say(
            connection,
            "The parser is done, and the others know T2 and T3 are open.",
        )?;
    } else {
        helm_tool(
            connection,
            "task_update",
            json!({ "number": number, "release": true }),
        )
        .await?;
        say(connection, "The edit was refused, so I gave T1 back.")?;
    }
    Ok(acp::StopReason::EndTurn)
}

/// A nudged agent: claim the first ready task it can, test, complete it.
async fn swarm_take_task(
    connection: &ConnectionTo<Client>,
    text: &str,
) -> agent_client_protocol::Result<acp::StopReason> {
    let numbers: Vec<u64> = text
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter_map(|word| word.strip_prefix('T')?.parse().ok())
        .collect();
    let mut claimed = None;
    for number in numbers {
        if let Some((true, _)) =
            helm_tool(connection, "task_claim", json!({ "number": number })).await?
        {
            claimed = Some(number);
            break;
        }
    }
    let Some(number) = claimed else {
        say(connection, "Nothing left that I can take.")?;
        return Ok(acp::StopReason::EndTurn);
    };
    helm_tool(
        connection,
        "summary_set",
        json!({ "summary": format!("On T{number}") }),
    )
    .await?;
    sleep(400).await;
    let path = write_work(number);
    ask(
        connection,
        &format!("edit-{number}"),
        &format!("Write T{number}"),
        acp::ToolKind::Edit,
        path,
    )
    .await?;
    // FAKE_ACP_SKIP_TESTS=1: don't stop to ask about running the tests.
    let skip_tests = std::env::var("FAKE_ACP_SKIP_TESTS").is_ok_and(|value| value == "1");
    if skip_tests
        || ask(
            connection,
            &format!("test-{number}"),
            "Run cargo test",
            acp::ToolKind::Execute,
            None,
        )
        .await?
    {
        sleep(300).await;
        helm_tool(
            connection,
            "task_complete",
            json!({ "number": number, "summary": format!("Finished T{number}; tests pass.") }),
        )
        .await?;
        say(connection, &format!("T{number} is done."))?;
    } else {
        helm_tool(
            connection,
            "task_update",
            json!({ "number": number, "note": "Waiting for permission to run the tests." }),
        )
        .await?;
        say(connection, "I need to run the tests before I can finish.")?;
    }
    Ok(acp::StopReason::EndTurn)
}

/// A lead's first turn: plan two tasks and start a worker for each.
async fn lead_kickoff(
    connection: &ConnectionTo<Client>,
) -> agent_client_protocol::Result<acp::StopReason> {
    think(
        connection,
        "Two independent pieces: the parser and its docs.",
    )?;
    sleep(40).await;
    let mut tasks = Vec::new();
    for title in ["Write the parser", "Document the format"] {
        let created = helm_tool(connection, "task_create", json!({ "title": title })).await?;
        if let Some((true, text)) = created
            && let Some(number) = serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|v| v["created"].as_u64())
        {
            tasks.push(number);
        }
    }
    helm_tool(
        connection,
        "summary_set",
        json!({ "summary": "Coordinating two workers" }),
    )
    .await?;
    // FAKE_ACP_WORKER_MODEL=<model> and FAKE_ACP_WORKER_REASONING=<level>:
    // list the harnesses, then start the last worker on them, or without
    // them if Helm refuses.
    let picks: Vec<(&str, String)> = [
        ("model", "FAKE_ACP_WORKER_MODEL"),
        ("reasoning", "FAKE_ACP_WORKER_REASONING"),
    ]
    .into_iter()
    .filter_map(|(key, variable)| Some((key, std::env::var(variable).ok()?)))
    .collect();
    if !picks.is_empty() {
        helm_tool(connection, "harness_list", json!({})).await?;
    }
    for (index, number) in tasks.iter().enumerate() {
        let mut arguments =
            json!({ "task": number, "brief": "Keep it small, and commit when you're done." });
        if index + 1 == tasks.len() && !picks.is_empty() {
            for (key, value) in &picks {
                arguments[*key] = json!(value);
            }
            let spawned = helm_tool(connection, "worker_spawn", arguments.clone()).await?;
            if matches!(spawned, Some((true, _))) {
                continue;
            }
            if let Some(arguments) = arguments.as_object_mut() {
                for (key, _) in &picks {
                    arguments.remove(*key);
                }
            }
        }
        helm_tool(connection, "worker_spawn", arguments).await?;
    }
    say(
        connection,
        "Two workers are on it. I'll review each as it finishes.",
    )?;
    Ok(acp::StopReason::EndTurn)
}

/// A worker's brief: do the task and hand it in for review.
async fn worker_task(
    connection: &ConnectionTo<Client>,
    text: &str,
) -> agent_client_protocol::Result<acp::StopReason> {
    let Some(number) = text
        .split(|c: char| !c.is_ascii_alphanumeric())
        .find_map(|word| word.strip_prefix('T')?.parse::<u64>().ok())
    else {
        say(connection, "I couldn't tell which task is mine.")?;
        return Ok(acp::StopReason::EndTurn);
    };
    helm_tool(
        connection,
        "summary_set",
        json!({ "summary": format!("Writing T{number}") }),
    )
    .await?;
    sleep(400).await;
    let path = write_work(number);
    ask(
        connection,
        &format!("edit-{number}"),
        &format!("Write T{number}"),
        acp::ToolKind::Edit,
        path,
    )
    .await?;
    sleep(200).await;
    helm_tool(
        connection,
        "task_complete",
        json!({ "number": number, "summary": format!("Wrote fake-agent-T{number}.md.") }),
    )
    .await?;
    say(connection, &format!("T{number} is ready for review."))?;
    // FAKE_ACP_LINGER=<ms>: keep the turn going after completing, like an
    // agent that writes a long wrap-up, so the lead reviews it mid-turn.
    if let Some(ms) = std::env::var("FAKE_ACP_LINGER")
        .ok()
        .and_then(|ms| ms.parse::<u64>().ok())
    {
        sleep(ms).await;
        say(connection, " Wrapping up.")?;
    }
    Ok(acp::StopReason::EndTurn)
}

/// A lead hears a worker finished (or a merge landed): review and merge,
/// then finish once every worker is merged.
async fn lead_review(
    connection: &ConnectionTo<Client>,
    text: &str,
) -> agent_client_protocol::Result<acp::StopReason> {
    let finished: Vec<String> = text
        .split('@')
        .skip(1)
        .filter_map(|rest| {
            let (handle, after) = rest.split_once(' ')?;
            after.starts_with("finished T").then(|| handle.to_string())
        })
        .collect();
    for handle in &finished {
        helm_tool(connection, "worker_diff", json!({ "worker": handle })).await?;
        let merged = helm_tool(connection, "worker_merge", json!({ "worker": handle })).await?;
        if let Some((_, reply)) = merged {
            say(connection, &format!("{reply}\n\n"))?;
        }
    }
    let status = helm_tool(connection, "worker_status", json!({})).await?;
    let all_merged = status
        .and_then(|(_, text)| serde_json::from_str::<Value>(&text).ok())
        .and_then(|status| {
            let workers = status["workers"].as_array()?.clone();
            Some(!workers.is_empty() && workers.iter().all(|worker| worker["phase"] == "merged"))
        })
        .unwrap_or(false);
    if all_merged {
        helm_tool(
            connection,
            "swarm_finish",
            json!({ "summary": "The parser and its docs are merged into the integration branch." }),
        )
        .await?;
        say(connection, "Everything is merged; the swarm is done.")?;
    } else if finished.is_empty() {
        say(connection, "Noted; waiting on the rest.")?;
    }
    Ok(acp::StopReason::EndTurn)
}
