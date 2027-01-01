//! The per-agent connection actor.

use std::collections::VecDeque;
use std::fmt;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::v1::ConnectionTo;
use agent_client_protocol::v1::schema as acp;
use agent_client_protocol::{Agent, ByteStreams, Client, UntypedMessage};
use async_channel::{Receiver, Sender};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use blocking::Unblock;
use futures::stream::FuturesUnordered;
use futures::{FutureExt as _, StreamExt as _};
use helm_core::background::BackgroundEvent;
use helm_core::{
    ConfigCategory, ConfigOption, LEGACY_MODE_OPTION_ID, LEGACY_MODEL_OPTION_ID, NoticeSeverity,
    PermissionRequest, StopReason, ThreadEvent,
};

use crate::background::{Update, client_capabilities, command_output, stop_task};
use crate::normalize::{
    LegacyModels, config_options, legacy_models, legacy_modes, normalize_update,
    permission_choices, stop_reason, tool_patch, turn_usage, with_legacy,
};

use crate::process::{AgentLaunch, AgentProcess};

/// Commands the app sends to a running agent.
#[derive(Clone, Debug)]
pub enum AgentCommand {
    /// Start a turn with one or more messages. Prompts sent while a turn runs
    /// are queued until it ends.
    Prompt { turn: u32, messages: Vec<Message> },
    /// Give the agent more messages in the turn under way, which it reads at
    /// its next step. Only for an agent that [takes them](AgentInfo::can_steer);
    /// `ids` come back in [`AgentOutput::Steered`], which says how it went.
    Steer {
        ids: Vec<u64>,
        messages: Vec<Message>,
    },
    /// Cancel the running turn, if any.
    Cancel,
    /// Change a configuration option (model, mode, …). Applied between turns,
    /// once checked against what the session offers then: a value it doesn't
    /// offer isn't sent, and the thread gets a note instead. `shown` is the
    /// option as the user saw it, if Helm showed it: it finds a renamed option
    /// and names the choice in that note.
    SetConfig {
        option_id: String,
        value: String,
        shown: Option<ConfigOption>,
    },
    /// Stop something the agent left running, whether or not it's on a turn.
    /// It's reported in [`AgentOutput::Background`].
    StopTask { id: String },
    /// Sign in with one of the methods from [`AgentOutput::NeedsAuth`].
    Authenticate { method_id: String },
    /// Close the session and stop the agent process.
    Shutdown,
}

/// A message for the agent: its text, and the files that go with it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Message {
    pub text: String,
    pub files: Vec<FileLink>,
}

/// How messages sent into a turn went.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Steered {
    /// The agent has them, in the turn under way.
    Joined,
    /// There was no turn to join: it had just ended. They weren't taken.
    NoTurn,
    /// It didn't take them, and why.
    Refused(String),
}

/// A file sent with a prompt, as an ACP `resource_link` the agent can read.
/// Every agent takes those.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileLink {
    /// Where the file is: absolute.
    pub path: PathBuf,
    /// Its size in bytes, when known.
    pub size: Option<u64>,
    /// For a picture: what an agent that takes images gets to see, ahead of
    /// the link that says where it is.
    pub image: Option<ImageFile>,
}

/// A picture as an agent gets it, as ACP `image` content.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageFile {
    pub path: PathBuf,
    /// Such as `image/png`.
    pub mime_type: String,
}

impl FileLink {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            size: None,
            image: None,
        }
    }

    /// The `file://` URI for the path, or `None` when it isn't absolute.
    pub fn uri(&self) -> Option<String> {
        file_uri(&self.path)
    }

    fn name(&self) -> String {
        self.path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.path.display().to_string())
    }
}

fn file_uri(path: &Path) -> Option<String> {
    url::Url::from_file_path(path).ok().map(String::from)
}

/// The content of a prompt with several messages, each as
/// [`prompt_blocks`] has it. Blocking.
fn message_blocks(
    messages: Vec<Message>,
    takes_images: bool,
) -> (Vec<acp::ContentBlock>, Vec<String>) {
    let mut blocks = Vec::new();
    let mut unread = Vec::new();
    for Message { text, files } in messages {
        let (its_blocks, its_unread) = prompt_blocks(text, &files, takes_images);
        blocks.extend(its_blocks);
        unread.extend(its_unread);
    }
    (blocks, unread)
}

/// The content of a prompt: the text, if any, then a link to each file,
/// with the picture itself before its link for an agent that takes images.
/// Also says which pictures couldn't be read. Blocking.
fn prompt_blocks(
    text: String,
    files: &[FileLink],
    takes_images: bool,
) -> (Vec<acp::ContentBlock>, Vec<String>) {
    let mut blocks = Vec::new();
    let mut unread = Vec::new();
    // Models refuse an empty text.
    if !text.is_empty() || files.is_empty() {
        blocks.push(acp::ContentBlock::Text(acp::TextContent::new(text)));
    }
    for file in files {
        let uri = file.uri();
        if takes_images && let Some(image) = &file.image {
            match std::fs::read(&image.path) {
                Ok(bytes) => blocks.push(acp::ContentBlock::Image(
                    acp::ImageContent::new(BASE64.encode(bytes), image.mime_type.clone())
                        .uri(uri.clone()),
                )),
                Err(error) => unread.push(format!(
                    "Helm couldn't read “{}” ({error}), so the agent got only a link to it.",
                    file.name()
                )),
            }
        }
        if let Some(uri) = uri {
            let size = file.size.and_then(|size| i64::try_from(size).ok());
            blocks.push(acp::ContentBlock::ResourceLink(
                acp::ResourceLink::new(file.name(), uri).size(size),
            ));
        }
    }
    (blocks, unread)
}

#[derive(Clone, Debug, Default)]
pub struct AgentInfo {
    pub name: Option<String>,
    pub version: Option<String>,
    pub load_session: bool,
    /// The ways to sign in it offers.
    pub auth_methods: Vec<AuthChoice>,
    /// It can sign the user out ([`sign_out`]).
    pub can_sign_out: bool,
    /// It takes pictures in a prompt. One that doesn't gets a link to each.
    pub takes_images: bool,
    /// It takes messages while it works ([`AgentCommand::Steer`]).
    pub can_steer: bool,
}

#[derive(Clone, Debug)]
pub struct SessionReady {
    pub session_id: String,
    pub agent: AgentInfo,
    pub config: Vec<ConfigOption>,
    /// Whether the agent took [`SessionSetup::system_prompt`]. When it
    /// didn't, the caller should put the text ahead of its first prompt.
    pub system_prompt_applied: bool,
    /// How the session was opened. When a resume was asked for but this is
    /// [`SessionOrigin::New`], the agent does not remember earlier turns.
    pub origin: SessionOrigin,
}

/// How an agent session was opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionOrigin {
    /// A fresh session.
    New,
    /// An earlier session continued with `session/resume`.
    Resumed,
    /// An earlier session reloaded with `session/load` (its replay is hidden).
    Loaded,
}

/// A permission request waiting for a decision. Dropping it without answering
/// tells the agent the request was cancelled.
pub struct PendingPermission {
    pub request: PermissionRequest,
    reply: Option<Box<dyn FnOnce(Option<String>) + Send>>,
}

impl PendingPermission {
    /// A request whose answer goes to `reply`, once.
    pub fn new(
        request: PermissionRequest,
        reply: impl FnOnce(Option<String>) + Send + 'static,
    ) -> Self {
        Self {
            request,
            reply: Some(Box::new(reply)),
        }
    }

    /// Answers with the chosen option, or `None` to cancel.
    pub fn respond(mut self, option_id: Option<String>) {
        if let Some(reply) = self.reply.take() {
            reply(option_id);
        }
    }
}

impl Drop for PendingPermission {
    fn drop(&mut self) {
        if let Some(reply) = self.reply.take() {
            reply(None);
        }
    }
}

impl fmt::Debug for PendingPermission {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingPermission")
            .field("request", &self.request)
            .finish_non_exhaustive()
    }
}

/// Everything an agent connection reports back, in order.
#[derive(Debug)]
pub enum AgentOutput {
    /// `initialize` and `session/new` succeeded.
    Ready(SessionReady),
    /// Normalized session events.
    Events(Vec<ThreadEvent>),
    /// What the agent left running, from one that says: at any time.
    Background(BackgroundEvent),
    /// The agent asks for permission; answer through [`PendingPermission::respond`].
    Permission(PendingPermission),
    /// The agent needs the user to sign in. Answer with
    /// [`AgentCommand::Authenticate`]; the session starts once it succeeds.
    NeedsAuth {
        methods: Vec<AuthChoice>,
        /// Why the previous attempt failed, if one was made.
        error: Option<String>,
    },
    /// A mid-session [`AgentCommand::Authenticate`] succeeded.
    SignedIn,
    /// How an [`AgentCommand::Steer`] went. Always before the end of the turn
    /// it was for.
    Steered { ids: Vec<u64>, outcome: Steered },
    /// The connection failed (startup error, authentication required, protocol error).
    Failed {
        message: String,
        stderr_tail: String,
    },
    /// The agent process exited after a clean shutdown or on its own.
    Exited {
        code: Option<i32>,
        stderr_tail: String,
    },
}

/// A way to sign in that the agent offers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthChoice {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    /// The agent wants its own program run interactively, in a terminal,
    /// with `terminal_args` added and `terminal_env` set.
    pub in_terminal: bool,
    pub terminal_args: Vec<String>,
    pub terminal_env: Vec<(String, String)>,
    /// For an agent method that reads an API key from the environment, the
    /// key's provider (`_meta["api-key"].provider`, such as `openai`).
    pub api_key_provider: Option<String>,
}

impl AuthChoice {
    /// The environment variable an API-key method reads its key from.
    pub fn api_key_variable(&self) -> Option<String> {
        self.api_key_provider.as_deref().map(provider_variable)
    }
}

/// The environment variable for a key from `provider`, as agents name it in
/// ACP (`_meta["api-key"].provider`).
pub fn provider_variable(provider: &str) -> String {
    match provider.to_ascii_lowercase().as_str() {
        "openai" => "OPENAI_API_KEY".into(),
        "anthropic" => "ANTHROPIC_API_KEY".into(),
        "google" | "gemini" => "GEMINI_API_KEY".into(),
        other => format!(
            "{}_API_KEY",
            other
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() {
                    c.to_ascii_uppercase()
                } else {
                    '_'
                })
                .collect::<String>()
        ),
    }
}

fn auth_choices(methods: &[acp::AuthMethod]) -> Vec<AuthChoice> {
    methods
        .iter()
        .map(|method| {
            let (terminal_args, terminal_env, api_key_provider) = match method {
                acp::AuthMethod::Terminal(terminal) => {
                    let mut env: Vec<(String, String)> = terminal
                        .env
                        .iter()
                        .map(|(key, value)| (key.clone(), value.clone()))
                        .collect();
                    env.sort();
                    (terminal.args.clone(), env, None)
                }
                acp::AuthMethod::Agent(agent) => {
                    let provider = agent
                        .meta
                        .as_ref()
                        .and_then(|meta| meta.get("api-key"))
                        .and_then(|key| key.get("provider"))
                        .and_then(|provider| provider.as_str())
                        .map(str::to_string);
                    (Vec::new(), Vec::new(), provider)
                }
                #[allow(unreachable_patterns)]
                _ => (Vec::new(), Vec::new(), None),
            };
            AuthChoice {
                id: method.id().0.to_string(),
                name: method.name().to_string(),
                description: method.description().map(str::to_string),
                in_terminal: matches!(method, acp::AuthMethod::Terminal(_)),
                terminal_args,
                terminal_env,
                api_key_provider,
            }
        })
        .collect()
}

/// An MCP server the agent should start for the session (stdio transport).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpServerSpec {
    pub name: String,
    pub command: PathBuf,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

/// What Helm adds to every session it opens for a thread.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionSetup {
    pub mcp_servers: Vec<McpServerSpec>,
    /// Instructions appended to the agent's own, where it supports that.
    pub system_prompt: Option<String>,
    /// Environment variables that hold API keys the user saved for this
    /// agent. When opening a session needs sign-in, the connection signs in
    /// with the method that reads one of them before asking the user.
    pub api_keys: Vec<String>,
    /// Have what commands print sent as it comes, to show it for those left
    /// running. Only for Codex: Claude Code's adapter would leave it out of its
    /// tool calls then, and has a file for each instead.
    pub command_output: bool,
}

impl SessionSetup {
    fn servers(&self) -> Vec<acp::McpServer> {
        self.mcp_servers
            .iter()
            .map(|server| {
                acp::McpServer::Stdio(
                    acp::McpServerStdio::new(server.name.clone(), server.command.clone())
                        .args(server.args.clone())
                        .env(
                            server
                                .env
                                .iter()
                                .map(|(name, value)| acp::EnvVariable::new(name, value))
                                .collect(),
                        ),
                )
            })
            .collect()
    }

    fn prompt(&self) -> Option<acp::SystemPrompt> {
        self.system_prompt
            .as_ref()
            .filter(|text| !text.trim().is_empty())
            .map(|text| {
                acp::SystemPrompt::new(vec![acp::ContentBlock::Text(acp::TextContent::new(
                    text.clone(),
                ))])
            })
    }
}

/// A cheap, cloneable handle for sending commands to an agent.
#[derive(Clone, Debug)]
pub struct AgentHandle {
    commands: Sender<AgentCommand>,
    pid: u32,
}

impl AgentHandle {
    /// A handle to the process `pid`, and the commands sent with it: the end
    /// a connection reads.
    pub fn channel(pid: u32) -> (Self, Receiver<AgentCommand>) {
        let (commands, sent) = async_channel::unbounded();
        (Self { commands, pid }, sent)
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Returns `false` once the connection has ended.
    pub fn send(&self, command: AgentCommand) -> bool {
        self.commands.try_send(command).is_ok()
    }

    pub fn prompt(&self, turn: u32, text: impl Into<String>) -> bool {
        self.prompt_with_files(turn, text, Vec::new())
    }

    /// Sends `text` with `files` (see [`FileLink`]).
    pub fn prompt_with_files(
        &self,
        turn: u32,
        text: impl Into<String>,
        files: Vec<FileLink>,
    ) -> bool {
        let text = text.into();
        self.prompt_with_messages(turn, vec![Message { text, files }])
    }

    /// Starts a turn with several messages at once.
    pub fn prompt_with_messages(&self, turn: u32, messages: Vec<Message>) -> bool {
        self.send(AgentCommand::Prompt { turn, messages })
    }

    /// Sends messages into the turn under way (see [`AgentCommand::Steer`]).
    pub fn steer(&self, ids: Vec<u64>, messages: Vec<Message>) -> bool {
        self.send(AgentCommand::Steer { ids, messages })
    }

    pub fn cancel(&self) -> bool {
        self.send(AgentCommand::Cancel)
    }

    pub fn shutdown(&self) -> bool {
        self.send(AgentCommand::Shutdown)
    }
}

const CLIENT_NAME: &str = "helm";
const CLIENT_VERSION: &str = env!("CARGO_PKG_VERSION");

fn initialize_request(command_output: bool) -> acp::InitializeRequest {
    acp::InitializeRequest::new(ProtocolVersion::V1)
        .client_info(acp::Implementation::new(CLIENT_NAME, CLIENT_VERSION))
        .client_capabilities(client_capabilities(command_output))
}

/// How a [`sign_out`] went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignOut {
    /// The agent signed out: its next session asks the user to sign in.
    Done,
    /// The agent doesn't offer signing out over ACP.
    Unsupported,
}

/// Signs the user out of the agent `launch` starts: starts it, asks it to
/// log out (ACP `logout`) when it offers that, and stops it. The caller
/// drives the future; dropping it stops the agent.
pub fn sign_out(
    launch: AgentLaunch,
) -> std::io::Result<impl Future<Output = Result<SignOut, String>> + Send + 'static> {
    let (process, pipes) = AgentProcess::spawn(&launch)?;
    Ok(async move {
        let transport = ByteStreams::new(Unblock::new(pipes.stdin), Unblock::new(pipes.stdout));
        let result = Client
            .v1()
            .name(CLIENT_NAME)
            .connect_with(transport, async |connection: ConnectionTo<Agent>| {
                let init = connection
                    .send_request(initialize_request(false))
                    .block_task()
                    .await?;
                if init.agent_capabilities.auth.logout.is_none() {
                    return Ok(SignOut::Unsupported);
                }
                connection
                    .send_request(acp::LogoutRequest::new())
                    .block_task()
                    .await?;
                Ok(SignOut::Done)
            })
            .await;
        process.terminate();
        let _ = process.wait().await;
        result.map_err(|error| error.to_string())
    })
}

/// Spawns the agent and returns its handle, its output stream, and the future
/// that drives the connection. The caller must poll the future (typically on a
/// background executor) until it completes; it resolves after the agent exits.
///
/// With `resume`, Helm tries to continue that agent session: `session/resume`
/// when the agent supports it, else `session/load` (hiding the history it
/// replays), else a new session. Every session gets `setup`'s MCP servers.
pub fn start(
    launch: AgentLaunch,
    resume: Option<String>,
    setup: SessionSetup,
) -> std::io::Result<(
    AgentHandle,
    Receiver<AgentOutput>,
    impl Future<Output = ()> + Send + 'static,
)> {
    let (process, pipes) = AgentProcess::spawn(&launch)?;
    let (handle, command_rx) = AgentHandle::channel(launch_pid(&process));
    let (output_tx, output_rx) = async_channel::unbounded();
    let cwd = launch.cwd.clone();
    let shared = Shared::default();

    let driver = async move {
        let transport = ByteStreams::new(Unblock::new(pipes.stdin), Unblock::new(pipes.stdout));
        let permission_ids = Arc::new(AtomicU64::new(1));

        let result = Client
            .v1()
            .name(CLIENT_NAME)
            .on_receive_notification(
                {
                    let output = output_tx.clone();
                    let shared = shared.clone();
                    async move |update: Update, _cx| {
                        let notification = match update {
                            Update::Session(notification) => notification,
                            // Also as a session is loaded: it's what runs now,
                            // not history.
                            Update::Background(event) => {
                                let _ = output.try_send(AgentOutput::Background(event));
                                return Ok(());
                            }
                            Update::Unknown => return Ok(()),
                        };
                        if shared.replaying.load(Ordering::SeqCst) {
                            return Ok(());
                        }
                        if let Some(printed) = command_output(&notification.update) {
                            let _ = output.try_send(AgentOutput::Background(printed));
                        }
                        let mut events = normalize_update(notification.update);
                        for event in &mut events {
                            if let ThreadEvent::ConfigOptions { options } = event {
                                let now = shared.offered.get();
                                *options = with_legacy(std::mem::take(options), &now);
                            }
                        }
                        shared.offered.follow(&events);
                        if !events.is_empty() {
                            let _ = output.try_send(AgentOutput::Events(events));
                        }
                        Ok(())
                    }
                },
                agent_client_protocol::on_receive_notification!(),
            )
            .on_receive_request(
                {
                    let output = output_tx.clone();
                    let permission_ids = permission_ids.clone();
                    async move |request: acp::RequestPermissionRequest, responder, _cx| {
                        let request_id = permission_ids.fetch_add(1, Ordering::Relaxed);
                        let patch = tool_patch(request.tool_call.clone());
                        let permission = PermissionRequest {
                            request_id,
                            tool_call_id: Some(patch.id.clone()),
                            // Without one, it's named after the tool call.
                            title: patch.title.clone().unwrap_or_default(),
                            tool_kind: patch.kind.unwrap_or_default(),
                            options: permission_choices(&request.options),
                        };
                        // Surface (or refresh) the tool call the request is about.
                        let _ = output.try_send(AgentOutput::Events(vec![
                            ThreadEvent::ToolCallUpdate(patch),
                        ]));
                        let reply: Box<dyn FnOnce(Option<String>) + Send> =
                            Box::new(move |choice: Option<String>| {
                                let outcome = match choice {
                                    Some(option_id) => acp::RequestPermissionOutcome::Selected(
                                        acp::SelectedPermissionOutcome::new(option_id),
                                    ),
                                    None => acp::RequestPermissionOutcome::Cancelled,
                                };
                                if let Err(error) =
                                    responder.respond(acp::RequestPermissionResponse::new(outcome))
                                {
                                    tracing::warn!(%error, "failed to answer permission request");
                                }
                            });
                        let pending = PendingPermission {
                            request: permission,
                            reply: Some(reply),
                        };
                        if let Err(error) = output.try_send(AgentOutput::Permission(pending)) {
                            // Nobody is listening; the PendingPermission's Drop cancels it.
                            drop(error);
                        }
                        Ok(())
                    }
                },
                agent_client_protocol::on_receive_request!(),
            )
            .connect_with(transport, {
                let output = output_tx.clone();
                move |connection: ConnectionTo<Agent>| {
                    run_session(connection, cwd, resume, setup, shared, command_rx, output)
                }
            })
            .await;

        process.terminate();
        let status = process.wait().await;
        let stderr_tail = process.stderr_tail(40);
        let message = match result {
            Ok(()) => AgentOutput::Exited {
                code: status.and_then(|status| status.code()),
                stderr_tail,
            },
            Err(error) => AgentOutput::Failed {
                message: error.to_string(),
                stderr_tail,
            },
        };
        let _ = output_tx.send(message).await;
    };

    Ok((handle, output_rx, driver))
}

fn launch_pid(process: &AgentProcess) -> u32 {
    process.pid()
}

async fn run_session(
    connection: ConnectionTo<Agent>,
    cwd: PathBuf,
    resume: Option<String>,
    setup: SessionSetup,
    shared: Shared,
    commands: Receiver<AgentCommand>,
    output: Sender<AgentOutput>,
) -> Result<(), agent_client_protocol::Error> {
    let init = connection
        .send_request(initialize_request(setup.command_output))
        .block_task()
        .await?;

    let agent = AgentInfo {
        name: init
            .agent_info
            .as_ref()
            .map(|info| info.title.clone().unwrap_or_else(|| info.name.clone())),
        version: init.agent_info.as_ref().map(|info| info.version.clone()),
        load_session: init.agent_capabilities.load_session,
        auth_methods: auth_choices(&init.auth_methods),
        can_sign_out: init.agent_capabilities.auth.logout.is_some(),
        takes_images: init.agent_capabilities.prompt_capabilities.image,
        can_steer: can_steer(init.meta.as_ref()),
    };
    let takes_images = agent.takes_images;

    let can_resume = init
        .agent_capabilities
        .session_capabilities
        .resume
        .is_some();
    let system_prompt = init
        .agent_capabilities
        .session_capabilities
        .system_prompt
        .is_some()
        .then(|| setup.prompt())
        .flatten();
    let system_prompt_applied = system_prompt.is_some();
    let servers = setup.servers();
    let methods = agent.auth_methods.clone();
    // A saved API key is tried once, the first time a session needs sign-in.
    let mut key_method = methods
        .iter()
        .find(|method| {
            method
                .api_key_variable()
                .is_some_and(|variable| setup.api_keys.contains(&variable))
        })
        .map(|method| method.id.clone());
    let mut deferred: std::collections::VecDeque<AgentCommand> = Default::default();
    let (session_id, offered_options, modes, models, origin) = loop {
        let opened = match resume.clone() {
            Some(id) => {
                reopen_session(
                    &connection,
                    &cwd,
                    id,
                    Reopen {
                        can_resume,
                        can_load: agent.load_session,
                        servers: &servers,
                        system_prompt: &system_prompt,
                    },
                    &shared.replaying,
                )
                .await
            }
            None => None,
        };
        if let Some(opened) = opened {
            break opened;
        }
        let request = acp::NewSessionRequest::new(cwd.clone())
            .mcp_servers(servers.clone())
            .system_prompt(system_prompt.clone());
        let session: Result<(acp::NewSessionResponse, _), _> =
            open_session(&connection, "session/new", &request).await;
        match session {
            Ok((session, models)) => {
                break (
                    session.session_id,
                    session.config_options,
                    session.modes,
                    models,
                    SessionOrigin::New,
                );
            }
            // Sign-in needed: report it even when the agent offers no way to
            // sign in over ACP (the client may run its login command), and
            // wait. The client restarts the agent once the user signed in
            // outside the session.
            Err(error) if error.code == acp::ErrorCode::AuthRequired => {
                let error = match key_method.take() {
                    Some(method_id) => match connection
                        .send_request(acp::AuthenticateRequest::new(method_id))
                        .block_task()
                        .await
                    {
                        Ok(_) => continue,
                        Err(error) => Some(error.message),
                    },
                    None => None,
                };
                let _ = output.try_send(AgentOutput::NeedsAuth {
                    methods: methods.clone(),
                    error,
                });
                if !wait_for_sign_in(&connection, &commands, &output, &methods, &mut deferred)
                    .await?
                {
                    return Ok(());
                }
            }
            Err(error) => {
                let mut message = format!("Could not start a session: {}", error.message);
                if error.code == acp::ErrorCode::AuthRequired || !agent.auth_methods.is_empty() {
                    message.push_str(&format!(
                        "\nThe agent may need you to sign in ({}).",
                        agent
                            .auth_methods
                            .iter()
                            .map(|method| method.name.as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    ));
                }
                let _ = output.try_send(AgentOutput::Failed {
                    message,
                    stderr_tail: String::new(),
                });
                return Ok(());
            }
        }
    };

    let mut config = offered_options.map(config_options).unwrap_or_default();
    if let Some(modes) = modes
        && !config
            .iter()
            .any(|option| option.category == Some(ConfigCategory::Mode))
    {
        config.push(legacy_modes(modes));
    }
    if let Some(models) = models.and_then(legacy_models)
        && helm_core::model_setting(&config).is_none()
    {
        config.push(models);
    }
    shared.offered.set(config.clone());
    let _ = output.try_send(AgentOutput::Ready(SessionReady {
        session_id: session_id.0.to_string(),
        agent,
        config,
        origin,
        system_prompt_applied,
    }));

    loop {
        let command = match deferred.pop_front() {
            Some(command) => command,
            None => futures::select! {
                command = commands.recv().fuse() => match command {
                    Ok(command) => command,
                    Err(_) => return Ok(()),
                },
                // The agent went away (crash or exit): end the session so the
                // driver can reap the process and report the exit.
                _ = connection.incoming_closed().fuse() => return Ok(()),
            },
        };
        match command {
            AgentCommand::Prompt { turn, messages } => {
                let blocks = read_messages(messages, takes_images, &output).await;
                let request = acp::PromptRequest::new(session_id.clone(), blocks);
                let prompt = connection.send_request(request).block_task().fuse();
                futures::pin_mut!(prompt);
                let mut steers = FuturesUnordered::new();
                let mut unanswered: Vec<Vec<u64>> = Vec::new();
                // Settings changed meanwhile, one after the other: what one
                // offers can depend on the one before. They don't wait for the
                // turn: it may be waiting itself, for an approval that another
                // mode is meant to save.
                let mut changes = VecDeque::new();
                let mut changing = FuturesUnordered::new();
                let mut stopping = FuturesUnordered::new();
                let change = |(option_id, value, shown): (String, String, Option<ConfigOption>)| {
                    let (connection, session_id) = (&connection, &session_id);
                    let offered = &shared.offered;
                    async move {
                        let shown = shown.as_ref();
                        set_config(connection, session_id, offered, &option_id, &value, shown).await
                    }
                };
                let answered = |unanswered: &mut Vec<Vec<u64>>, ids: Vec<u64>, outcome| {
                    unanswered.retain(|other| *other != ids);
                    let _ = output.try_send(AgentOutput::Steered { ids, outcome });
                };
                let result = loop {
                    futures::select! {
                        result = prompt => break result,
                        (ids, outcome) = steers.select_next_some() => {
                            answered(&mut unanswered, ids, outcome);
                        }
                        events = changing.select_next_some() => {
                            let _ = output.try_send(AgentOutput::Events(events));
                            changing.extend(changes.pop_front().map(&change));
                        }
                        unstopped = stopping.select_next_some() => {
                            if let Some(event) = unstopped {
                                let _ = output.try_send(AgentOutput::Background(event));
                            }
                        }
                        command = commands.recv().fuse() => match command {
                            Ok(AgentCommand::Cancel) => {
                                connection.send_notification(
                                    acp::CancelNotification::new(session_id.clone()),
                                )?;
                            }
                            Ok(AgentCommand::Steer { ids, messages }) => {
                                unanswered.push(ids.clone());
                                let (connection, session_id) = (&connection, &session_id);
                                let output = &output;
                                steers.push(async move {
                                    let blocks =
                                        read_messages(messages, takes_images, output).await;
                                    (ids, steer(connection, session_id, blocks).await)
                                });
                            }
                            Ok(AgentCommand::SetConfig { option_id, value, shown }) => {
                                changes.push_back((option_id, value, shown));
                                if changing.is_empty() {
                                    changing.extend(changes.pop_front().map(&change));
                                }
                            }
                            Ok(AgentCommand::StopTask { id }) => {
                                stopping.push(stop_task(&connection, &session_id, id));
                            }
                            Ok(AgentCommand::Shutdown) | Err(_) => return Ok(()),
                            Ok(other) => deferred.push_back(other),
                        },
                    }
                };
                // Whether a message made it into the turn is told before the
                // turn's end, so that it goes with the next one if it didn't.
                if !steers.is_empty() {
                    let late = blocking::unblock(|| std::thread::sleep(STEER_GRACE)).fuse();
                    futures::pin_mut!(late);
                    while !steers.is_empty() {
                        futures::select! {
                            (ids, outcome) = steers.select_next_some() => {
                                answered(&mut unanswered, ids, outcome);
                            }
                            _ = late => break,
                        }
                    }
                }
                for ids in std::mem::take(&mut unanswered) {
                    answered(&mut unanswered, ids, Steered::NoTurn);
                }
                let usage = result
                    .as_ref()
                    .ok()
                    .and_then(|response| response.usage.as_ref())
                    .map(turn_usage);
                let event = match result {
                    Ok(response) => ThreadEvent::TurnEnded {
                        turn,
                        stop_reason: stop_reason(response.stop_reason),
                        error: None,
                    },
                    Err(error) if error.code == acp::ErrorCode::AuthRequired => {
                        ThreadEvent::TurnEnded {
                            turn,
                            stop_reason: StopReason::AuthRequired,
                            error: None,
                        }
                    }
                    Err(error) => ThreadEvent::TurnEnded {
                        turn,
                        stop_reason: StopReason::Error,
                        error: Some(error.message.clone()),
                    },
                };
                let signed_out = matches!(
                    event,
                    ThreadEvent::TurnEnded {
                        stop_reason: StopReason::AuthRequired,
                        ..
                    }
                );
                let mut events = vec![event];
                if let Some(usage) = usage {
                    events.push(ThreadEvent::TurnStats {
                        turn,
                        duration_ms: None,
                        usage: Some(usage),
                    });
                }
                let _ = output.try_send(AgentOutput::Events(events));
                if signed_out {
                    let _ = output.try_send(AgentOutput::NeedsAuth {
                        methods: methods.clone(),
                        error: None,
                    });
                }
                // Settings the agent hasn't answered about go first of what
                // comes next.
                while !changing.is_empty() {
                    futures::select! {
                        events = changing.select_next_some() => {
                            let _ = output.try_send(AgentOutput::Events(events));
                            changing.extend(changes.pop_front().map(&change));
                        }
                        _ = connection.incoming_closed().fuse() => return Ok(()),
                    }
                }
            }
            AgentCommand::Cancel => {}
            AgentCommand::StopTask { id } => {
                if let Some(event) = stop_task(&connection, &session_id, id).await {
                    let _ = output.try_send(AgentOutput::Background(event));
                }
            }
            // The turn it was for has ended.
            AgentCommand::Steer { ids, .. } => {
                let outcome = Steered::NoTurn;
                let _ = output.try_send(AgentOutput::Steered { ids, outcome });
            }
            AgentCommand::Authenticate { method_id } => {
                match connection
                    .send_request(acp::AuthenticateRequest::new(method_id))
                    .block_task()
                    .await
                {
                    Ok(_) => {
                        let _ = output.try_send(AgentOutput::SignedIn);
                    }
                    Err(error) => {
                        let _ = output.try_send(AgentOutput::NeedsAuth {
                            methods: methods.clone(),
                            error: Some(error.message),
                        });
                    }
                }
            }
            AgentCommand::SetConfig {
                option_id,
                value,
                shown,
            } => {
                let events = set_config(
                    &connection,
                    &session_id,
                    &shared.offered,
                    &option_id,
                    &value,
                    shown.as_ref(),
                )
                .await;
                let _ = output.try_send(AgentOutput::Events(events));
            }
            AgentCommand::Shutdown => return Ok(()),
        }
    }
}

/// The messages as a prompt's content. What couldn't be read is said in the
/// thread.
async fn read_messages(
    messages: Vec<Message>,
    takes_images: bool,
    output: &Sender<AgentOutput>,
) -> Vec<acp::ContentBlock> {
    let (blocks, unread) = blocking::unblock(move || message_blocks(messages, takes_images)).await;
    if !unread.is_empty() {
        let notes = unread.into_iter().map(|text| ThreadEvent::Notice {
            severity: NoticeSeverity::Warning,
            text,
        });
        let _ = output.try_send(AgentOutput::Events(notes.collect()));
    }
    blocks
}

/// The request that sends messages into a running turn. It isn't part of ACP
/// itself: the adapters for Claude Code and Codex agreed on it, and an agent
/// that has it says so in `initialize` (`_meta.steering.supported`).
const STEER_METHOD: &str = "_session/steering";

/// How long after a turn ends Helm waits to hear whether a message sent into
/// it was taken. Agents answer at once.
const STEER_GRACE: Duration = Duration::from_secs(2);

fn can_steer(meta: Option<&acp::Meta>) -> bool {
    meta.and_then(|meta| meta.get("steering"))
        .and_then(|steering| steering.get("supported"))
        .and_then(|supported| supported.as_bool())
        .unwrap_or(false)
}

async fn steer(
    connection: &ConnectionTo<Agent>,
    session_id: &acp::SessionId,
    prompt: Vec<acp::ContentBlock>,
) -> Steered {
    let request = UntypedMessage::new(
        STEER_METHOD,
        serde_json::json!({
            "sessionId": session_id,
            "prompt": prompt,
            // With no turn to join, Helm starts one itself, to follow it.
            "_meta": { "steering": { "idleBehavior": "promptRequired" } },
        }),
    );
    let answer = match request {
        Ok(request) => connection.send_request(request).block_task().await,
        Err(error) => Err(error),
    };
    match answer {
        Ok(answer) => match answer.get("outcome").and_then(|outcome| outcome.as_str()) {
            Some("injected" | "startedNewTurn") => Steered::Joined,
            Some("promptRequired") => Steered::NoTurn,
            _ => Steered::Refused(String::new()),
        },
        Err(error) => Steered::Refused(error.message),
    }
}

/// Chooses `value` for `option_id`, if the session offers it, and says how
/// that went: the agent's settings as they are now, and a note when the
/// choice wasn't made.
async fn set_config(
    connection: &ConnectionTo<Agent>,
    session_id: &acp::SessionId,
    offered: &Offered,
    option_id: &str,
    value: &str,
    shown: Option<&ConfigOption>,
) -> Vec<ThreadEvent> {
    let warning = |text: String| ThreadEvent::Notice {
        severity: NoticeSeverity::Warning,
        text,
    };
    let now = offered.get();
    let option_id = match helm_core::check_choice(&now, option_id, value, shown) {
        Ok(option) => option.id.clone(),
        Err(note) => {
            tracing::info!(option_id, value, "the agent doesn't offer that; not sent");
            // Puts back what the agent has, in place of the choice shown.
            let mut events = Vec::new();
            if !now.is_empty() {
                events.push(ThreadEvent::ConfigOptions { options: now });
            }
            events.push(warning(note));
            return events;
        }
    };
    if option_id == LEGACY_MODE_OPTION_ID {
        return match connection
            .send_request(acp::SetSessionModeRequest::new(
                session_id.clone(),
                value.to_string(),
            ))
            .block_task()
            .await
        {
            Ok(_) => {
                let event = ThreadEvent::ConfigValueChanged {
                    option_id,
                    value: value.to_string(),
                };
                offered.follow(std::slice::from_ref(&event));
                vec![event]
            }
            Err(error) => vec![warning(format!(
                "Could not change the mode: {}",
                error.message
            ))],
        };
    }
    if option_id == LEGACY_MODEL_OPTION_ID {
        let chosen = serde_json::json!({ "sessionId": session_id, "modelId": value });
        let answer = match UntypedMessage::new("session/set_model", chosen) {
            Ok(request) => connection.send_request(request).block_task().await,
            Err(error) => Err(error),
        };
        return match answer {
            Ok(_) => {
                let event = ThreadEvent::ConfigValueChanged {
                    option_id,
                    value: value.to_string(),
                };
                offered.follow(std::slice::from_ref(&event));
                vec![event]
            }
            Err(error) => vec![warning(format!(
                "Could not change the model: {}",
                error.message
            ))],
        };
    }
    match connection
        .send_request(acp::SetSessionConfigOptionRequest::new(
            session_id.clone(),
            option_id.clone(),
            value,
        ))
        .block_task()
        .await
    {
        Ok(response) => {
            let options = with_legacy(config_options(response.config_options), &now);
            let ignored = helm_core::check_applied(&options, &option_id, value, shown);
            offered.set(options.clone());
            let mut events = vec![ThreadEvent::ConfigOptions { options }];
            events.extend(ignored.map(warning));
            events
        }
        Err(error) => {
            let name = now
                .iter()
                .find(|option| option.id == option_id)
                .map_or(option_id.as_str(), |option| option.name.as_str());
            vec![warning(format!(
                "Could not change {name}: {}",
                error.message
            ))]
        }
    }
}

/// What a connection's notification handler and its command loop share.
#[derive(Clone, Default)]
struct Shared {
    /// Set while `session/load` replays history Helm already has.
    replaying: Arc<AtomicBool>,
    /// What the session offers now: choices are checked against it.
    offered: Offered,
}

/// What an agent's session offers as settings now, as it last said.
#[derive(Clone, Default)]
struct Offered(Arc<std::sync::Mutex<Vec<ConfigOption>>>);

impl Offered {
    fn get(&self) -> Vec<ConfigOption> {
        self.0
            .lock()
            .map(|options| options.clone())
            .unwrap_or_default()
    }

    fn set(&self, options: Vec<ConfigOption>) {
        if let Ok(mut now) = self.0.lock() {
            *now = options;
        }
    }

    /// Keeps up with the agent's own changes to its settings.
    fn follow(&self, events: &[ThreadEvent]) {
        let Ok(mut now) = self.0.lock() else {
            return;
        };
        let mut transcript = helm_core::Transcript::new();
        let mut changed = false;
        for event in events {
            if matches!(
                event,
                ThreadEvent::ConfigOptions { .. } | ThreadEvent::ConfigValueChanged { .. }
            ) {
                if !changed {
                    transcript.config = std::mem::take(&mut *now);
                    changed = true;
                }
                transcript.apply(event);
            }
        }
        if changed {
            *now = transcript.config;
        }
    }
}

type OpenedSession = (
    acp::SessionId,
    Option<Vec<acp::SessionConfigOption>>,
    Option<acp::SessionModeState>,
    Option<LegacyModels>,
    SessionOrigin,
);

/// Sends one of the requests that open a session. The protocol no longer has
/// the models that some agents still list beside it, so they're read here.
async fn open_session<R: serde::de::DeserializeOwned>(
    connection: &ConnectionTo<Agent>,
    method: &'static str,
    request: &impl serde::Serialize,
) -> Result<(R, Option<LegacyModels>), agent_client_protocol::Error> {
    let request = UntypedMessage::new(method, request)?;
    let answer = connection.send_request(request).block_task().await?;
    let models = answer
        .get("models")
        .and_then(|models| serde_json::from_value(models.clone()).ok());
    let session = serde_json::from_value(answer)
        .map_err(|error| agent_client_protocol::Error::internal_error().data(error.to_string()))?;
    Ok((session, models))
}

struct Reopen<'a> {
    can_resume: bool,
    can_load: bool,
    servers: &'a [acp::McpServer],
    system_prompt: &'a Option<acp::SystemPrompt>,
}

/// Continues an earlier session, or returns `None` so a new one is created.
async fn reopen_session(
    connection: &ConnectionTo<Agent>,
    cwd: &std::path::Path,
    id: String,
    reopen: Reopen<'_>,
    replaying: &AtomicBool,
) -> Option<OpenedSession> {
    if reopen.can_resume {
        let request = acp::ResumeSessionRequest::new(id.clone(), cwd.to_path_buf())
            .mcp_servers(reopen.servers.to_vec())
            .system_prompt(reopen.system_prompt.clone());
        let resumed: Result<(acp::ResumeSessionResponse, _), _> =
            open_session(connection, "session/resume", &request).await;
        match resumed {
            Ok((resumed, models)) => {
                return Some((
                    acp::SessionId::new(id),
                    resumed.config_options,
                    resumed.modes,
                    models,
                    SessionOrigin::Resumed,
                ));
            }
            Err(error) => tracing::info!(%error, "session/resume failed; trying other options"),
        }
    }
    if reopen.can_load {
        replaying.store(true, Ordering::SeqCst);
        let request = acp::LoadSessionRequest::new(id.clone(), cwd.to_path_buf())
            .mcp_servers(reopen.servers.to_vec())
            .system_prompt(reopen.system_prompt.clone());
        let loaded: Result<(acp::LoadSessionResponse, _), _> =
            open_session(connection, "session/load", &request).await;
        replaying.store(false, Ordering::SeqCst);
        match loaded {
            Ok((loaded, models)) => {
                return Some((
                    acp::SessionId::new(id),
                    loaded.config_options,
                    loaded.modes,
                    models,
                    SessionOrigin::Loaded,
                ));
            }
            Err(error) => tracing::info!(%error, "session/load failed; starting a new session"),
        }
    }
    None
}

/// Waits for the user to pick a sign-in method and signs in. Returns `false`
/// when the session should end instead.
async fn wait_for_sign_in(
    connection: &ConnectionTo<Agent>,
    commands: &Receiver<AgentCommand>,
    output: &Sender<AgentOutput>,
    methods: &[AuthChoice],
    deferred: &mut std::collections::VecDeque<AgentCommand>,
) -> Result<bool, agent_client_protocol::Error> {
    loop {
        let command = futures::select! {
            command = commands.recv().fuse() => command,
            _ = connection.incoming_closed().fuse() => return Ok(false),
        };
        match command {
            Ok(AgentCommand::Authenticate { method_id }) => {
                match connection
                    .send_request(acp::AuthenticateRequest::new(method_id))
                    .block_task()
                    .await
                {
                    Ok(_) => return Ok(true),
                    Err(error) => {
                        let _ = output.try_send(AgentOutput::NeedsAuth {
                            methods: methods.to_vec(),
                            error: Some(error.message),
                        });
                    }
                }
            }
            Ok(AgentCommand::Shutdown) | Err(_) => return Ok(false),
            Ok(AgentCommand::Cancel) => {}
            Ok(other) => deferred.push_back(other),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{
        FileLink, ImageFile, Message, acp, can_steer, message_blocks, prompt_blocks,
        provider_variable,
    };

    #[test]
    fn a_prompt_is_its_text_then_a_link_per_file() {
        let (blocks, unread) = prompt_blocks(
            "look at @src/main.rs".into(),
            &[
                FileLink {
                    size: Some(120),
                    ..FileLink::new("/work/my project/src/main.rs")
                },
                FileLink::new("/work/notes.md"),
            ],
            true,
        );
        assert!(unread.is_empty());
        assert_eq!(blocks.len(), 3);
        let acp::ContentBlock::Text(text) = &blocks[0] else {
            panic!("text first: {blocks:?}");
        };
        assert_eq!(text.text, "look at @src/main.rs");
        let acp::ContentBlock::ResourceLink(link) = &blocks[1] else {
            panic!("then a link: {blocks:?}");
        };
        assert_eq!(link.name, "main.rs");
        assert_eq!(link.uri, "file:///work/my%20project/src/main.rs");
        assert_eq!(link.size, Some(120));
        let acp::ContentBlock::ResourceLink(link) = &blocks[2] else {
            panic!("a link per file: {blocks:?}");
        };
        assert_eq!(link.uri, "file:///work/notes.md");
        assert_eq!(link.size, None);
    }

    #[test]
    fn several_messages_keep_their_files_beside_them() {
        let message = |text: &str, file: &str| Message {
            text: text.into(),
            files: vec![FileLink::new(file)],
        };
        let messages = vec![message("look", "/work/a.md"), message("and", "/work/b.md")];
        let (blocks, _) = message_blocks(messages, true);
        let order: Vec<&str> = blocks
            .iter()
            .map(|block| match block {
                acp::ContentBlock::Text(text) => text.text.as_str(),
                acp::ContentBlock::ResourceLink(link) => link.name.as_str(),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(order, ["look", "a.md", "and", "b.md"]);
    }

    #[test]
    fn an_agent_says_whether_it_takes_messages_while_it_works() {
        let says = |meta: serde_json::Value| can_steer(meta.as_object());
        assert!(says(json!({ "steering": { "supported": true } })));
        assert!(!says(json!({ "steering": { "supported": false } })));
        assert!(!says(json!({ "steering": true })));
        assert!(!can_steer(None));
    }

    #[test]
    fn relative_paths_are_not_linked() {
        let (blocks, _) = prompt_blocks("hi".into(), &[FileLink::new("src/main.rs")], true);
        assert_eq!(blocks.len(), 1);
    }

    /// A picture at `path`, sent from Helm's copy of it at `copy`.
    fn picture(path: &std::path::Path, copy: &std::path::Path) -> FileLink {
        FileLink {
            image: Some(ImageFile {
                path: copy.into(),
                mime_type: "image/png".into(),
            }),
            ..FileLink::new(path)
        }
    }

    #[test]
    fn a_picture_goes_with_its_link_to_an_agent_that_takes_images() {
        let place = tempfile::tempdir().unwrap();
        let (file, copy) = (place.path().join("shot.heic"), place.path().join("1.png"));
        std::fs::write(&copy, b"picture").unwrap();
        let files = [picture(&file, &copy)];

        // Without a word: only what's attached goes.
        let (blocks, unread) = prompt_blocks(String::new(), &files, true);
        assert!(unread.is_empty());
        let [
            acp::ContentBlock::Image(image),
            acp::ContentBlock::ResourceLink(link),
        ] = &blocks[..]
        else {
            panic!("the picture, then where it is: {blocks:?}");
        };
        assert_eq!(image.data, "cGljdHVyZQ==");
        assert_eq!(image.mime_type, "image/png");
        assert_eq!(link.name, "shot.heic");
        assert_eq!(image.uri.as_ref(), Some(&link.uri));

        // An agent that doesn't take images gets the link alone.
        let (blocks, unread) = prompt_blocks(String::new(), &files, false);
        assert!(unread.is_empty());
        assert!(matches!(
            &blocks[..],
            [acp::ContentBlock::ResourceLink(link)] if link.name == "shot.heic"
        ));
    }

    #[test]
    fn a_picture_that_cannot_be_read_is_reported() {
        let place = tempfile::tempdir().unwrap();
        let file = place.path().join("shot.png");
        let (blocks, unread) = prompt_blocks("see".into(), &[picture(&file, &file)], true);
        assert_eq!(blocks.len(), 2, "the text and a link");
        assert!(unread[0].contains("“shot.png”"), "{unread:?}");
    }

    #[test]
    fn providers_map_to_their_usual_variables() {
        assert_eq!(provider_variable("openai"), "OPENAI_API_KEY");
        assert_eq!(provider_variable("Anthropic"), "ANTHROPIC_API_KEY");
        assert_eq!(provider_variable("google"), "GEMINI_API_KEY");
        assert_eq!(provider_variable("mistral-ai"), "MISTRAL_AI_API_KEY");
    }
}
