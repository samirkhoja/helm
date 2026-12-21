//! A scripted ACP v1 agent for tests and UI demos. See the crate docs for the
//! prompt keywords it understands.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use agent_client_protocol::v1::ConnectionTo;
use agent_client_protocol::v1::schema as acp;
use agent_client_protocol::{Agent, Client, Stdio};
use helm_testkit::mcp::StdioMcpClient;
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
                                .auth(auth),
                        )
                        .auth_methods(auth_methods)
                        .agent_info(acp::Implementation::new("fake-acp-agent", "0.0.0")),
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
                    let text = request
                        .prompt
                        .iter()
                        .filter_map(|block| match block {
                            acp::ContentBlock::Text(text) => Some(text.text.clone()),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    let links: Vec<String> = request
                        .prompt
                        .iter()
                        .filter_map(|block| match block {
                            acp::ContentBlock::ResourceLink(link) => {
                                Some(format!("{} <{}>", link.name, link.uri))
                            }
                            _ => None,
                        })
                        .collect();
                    let cancelled = cancelled.clone();
                    let connection = cx.clone();
                    cx.spawn(async move {
                        // Files the prompt links to, before the reply.
                        for link in &links {
                            say(&connection, &format!("Linked {link}\n"))?;
                        }
                        let stop = respond_to_prompt(&connection, &text, &cancelled).await?;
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
            say(connection, &format!("tick {index} "))?;
            sleep(50).await;
        }
        return Ok(acp::StopReason::EndTurn);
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
    update(
        connection,
        acp::SessionUpdate::Plan(acp::Plan::new(vec![
            acp::PlanEntry::new(
                "Understand the request",
                acp::PlanEntryPriority::High,
                acp::PlanEntryStatus::Completed,
            ),
            acp::PlanEntry::new(
                "Edit hello.txt",
                acp::PlanEntryPriority::Medium,
                acp::PlanEntryStatus::InProgress,
            ),
        ])),
    )?;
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
    let response = connection
        .send_request(acp::RequestPermissionRequest::new(
            SESSION_ID,
            acp::ToolCallUpdate::new(id.to_string(), fields),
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
            id.to_string(),
            acp::ToolCallUpdateFields::new().status(if allowed {
                acp::ToolCallStatus::Completed
            } else {
                acp::ToolCallStatus::Failed
            }),
        )),
    )?;
    Ok(allowed)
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
