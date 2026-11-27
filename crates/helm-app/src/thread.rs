//! `ThreadModel`: one chat thread bound to one agent session.
//!
//! A thread is saved from its first prompt: its record and every event go to
//! the store. Threads restored at launch are *not running*; their transcript
//! loads the first time they are opened, and the next prompt reconnects to the
//! agent's own session (`session/resume` or `session/load`). When the agent
//! cannot do that, Helm starts a new session and sends it a summary of the
//! thread with the next prompt.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use gpui_kit::{Context, EventEmitter, SharedString, Task};
use helm_acp::{
    AgentCommand, AgentHandle, AgentOutput, AuthChoice, PendingPermission, SessionOrigin,
};
use helm_core::{
    Change, Item, NoticeSeverity, PermissionOutcome, PermissionRequest, ProjectId, StopReason,
    ThreadEvent, ThreadId, ToolKind, ToolStatus, Transcript, TurnOrigin,
};
use helm_harness::{Availability, Harness};
use helm_store::{Store, ThreadRecord, now_ms};

use crate::app_state::{self, AppState};
use crate::swarms::{self, Membership};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ThreadStatus {
    /// Not started; the harness can still be changed.
    Draft,
    /// Restored from disk; the next prompt reconnects to the agent.
    Dormant,
    /// The agent process is starting.
    Starting,
    Idle,
    Running,
    /// Waiting for the human to answer a permission request.
    NeedsApproval,
    /// The agent needs the human to sign in before it can start.
    NeedsSignIn,
    /// The agent could not start or crashed.
    Failed,
    /// The agent process ended.
    Exited,
}

impl ThreadStatus {
    pub fn is_busy(&self) -> bool {
        matches!(
            self,
            ThreadStatus::Starting | ThreadStatus::Running | ThreadStatus::NeedsApproval
        )
    }

    pub fn label(&self) -> &'static str {
        match self {
            ThreadStatus::Draft => "New",
            ThreadStatus::Dormant => "Not running",
            ThreadStatus::Starting => "Starting",
            ThreadStatus::Idle => "Ready",
            ThreadStatus::Running => "Working",
            ThreadStatus::NeedsApproval => "Needs approval",
            ThreadStatus::NeedsSignIn => "Sign-in required",
            ThreadStatus::Failed => "Failed",
            ThreadStatus::Exited => "Ended",
        }
    }
}

/// What a thread view must refresh.
#[derive(Clone, Debug)]
pub enum ThreadModelEvent {
    Transcript,
    Status,
}

pub struct ThreadModel {
    pub id: ThreadId,
    pub project_id: ProjectId,
    pub project_name: SharedString,
    pub root: PathBuf,
    pub harness: Harness,
    pub title: Option<SharedString>,
    pub status: ThreadStatus,
    pub transcript: Transcript,
    pub agent_name: Option<String>,
    /// The thread finished work the human has not looked at yet.
    pub unread: bool,
    pub last_activity: Instant,
    /// Set for an agent in a swarm.
    pub membership: Option<Membership>,
    /// The swarm briefing, for agents that can't take a system prompt.
    preamble: Option<String>,
    /// Send `preamble` ahead of the next prompt.
    preamble_due: bool,
    /// The agent's own session id, used to reconnect after a restart.
    acp_session_id: Option<String>,
    /// The thread has a row in the store (true from its first prompt).
    persisted: bool,
    /// The transcript has been read from the store (always true for new threads).
    loaded: bool,
    /// The agent lost the conversation; send it a summary with the next prompt.
    needs_handoff: bool,
    /// Sign-in methods the agent offered while it waits for one.
    auth_methods: Vec<AuthChoice>,
    created_at: i64,
    handle: Option<AgentHandle>,
    /// Requests waiting for the human, with when they arrived.
    permissions: HashMap<u64, (PendingPermission, Instant)>,
    queued: VecDeque<(String, TurnOrigin)>,
    next_turn: u32,
    turn_started: Option<Instant>,
    _load_task: Option<Task<()>>,
    _output_task: Option<Task<()>>,
}

impl EventEmitter<ThreadModelEvent> for ThreadModel {}

impl ThreadModel {
    pub fn new(
        project_id: ProjectId,
        project_name: SharedString,
        root: PathBuf,
        harness: Harness,
    ) -> Self {
        Self {
            id: ThreadId::new(),
            project_id,
            project_name,
            root,
            harness,
            title: None,
            status: ThreadStatus::Draft,
            transcript: Transcript::new(),
            agent_name: None,
            unread: false,
            last_activity: Instant::now(),
            membership: None,
            preamble: None,
            preamble_due: false,
            acp_session_id: None,
            persisted: false,
            loaded: true,
            needs_handoff: false,
            auth_methods: Vec::new(),
            created_at: now_ms(),
            handle: None,
            permissions: HashMap::new(),
            queued: VecDeque::new(),
            next_turn: 1,
            turn_started: None,
            _load_task: None,
            _output_task: None,
        }
    }

    /// A thread saved in an earlier run. Its transcript loads on first open.
    pub fn restored(record: ThreadRecord, project_name: SharedString, harness: Harness) -> Self {
        let age = Duration::from_millis(now_ms().saturating_sub(record.updated_at).max(0) as u64);
        Self {
            id: record.id,
            project_id: record.project_id,
            project_name,
            root: record.root,
            harness,
            title: record.title.map(SharedString::from),
            status: ThreadStatus::Dormant,
            transcript: Transcript::new(),
            agent_name: record.agent_name,
            unread: record.unread,
            last_activity: Instant::now().checked_sub(age).unwrap_or_else(Instant::now),
            membership: None,
            preamble: None,
            preamble_due: false,
            acp_session_id: record.acp_session_id,
            persisted: true,
            loaded: false,
            needs_handoff: false,
            auth_methods: Vec::new(),
            created_at: record.created_at,
            handle: None,
            permissions: HashMap::new(),
            queued: VecDeque::new(),
            next_turn: record.next_turn,
            turn_started: None,
            _load_task: None,
            _output_task: None,
        }
    }

    pub fn display_title(&self) -> SharedString {
        self.title
            .clone()
            .or_else(|| self.transcript.title.clone().map(SharedString::from))
            .unwrap_or_else(|| "New thread".into())
    }

    /// Sign-in methods to offer, while the agent waits for one.
    pub fn auth_methods(&self) -> &[AuthChoice] {
        &self.auth_methods
    }

    /// Signs in with one of the agent's methods (it may open a browser).
    pub fn authenticate(&mut self, method_id: String, cx: &mut Context<Self>) {
        if let Some(handle) = &self.handle {
            handle.send(AgentCommand::Authenticate { method_id });
            self.auth_methods.clear();
            self.set_status(ThreadStatus::Starting, cx);
        }
    }

    pub fn queued_count(&self) -> usize {
        self.queued.len()
    }

    pub fn turn_elapsed(&self) -> Option<Duration> {
        self.turn_started.map(|started| started.elapsed())
    }

    /// Permission requests waiting for the human, oldest first. Agents often
    /// leave the tool kind out of the request, so it comes from the tool call.
    pub fn pending_requests(&self) -> Vec<(PermissionRequest, Instant)> {
        let mut pending: Vec<_> = self
            .permissions
            .values()
            .map(|(pending, at)| {
                let mut request = pending.request.clone();
                if request.tool_kind == ToolKind::Other
                    && let Some(call) = request
                        .tool_call_id
                        .as_deref()
                        .and_then(|id| self.transcript.tool_call(id))
                {
                    request.tool_kind = call.kind;
                }
                (request, *at)
            })
            .collect();
        pending.sort_by_key(|(_, at)| *at);
        pending
    }

    pub fn set_harness(&mut self, harness: Harness, cx: &mut Context<Self>) {
        if self.status == ThreadStatus::Draft {
            self.harness = harness;
            cx.emit(ThreadModelEvent::Status);
            cx.notify();
        }
    }

    pub fn mark_read(&mut self, cx: &mut Context<Self>) {
        if self.unread {
            self.unread = false;
            self.save(cx);
            cx.notify();
        }
    }

    /// Reads a restored thread's transcript from the store, once.
    pub fn ensure_loaded(&mut self, cx: &mut Context<Self>) {
        if self.loaded || self._load_task.is_some() {
            return;
        }
        let Some(store) = store(cx) else {
            self.loaded = true;
            return;
        };
        let id = self.id;
        self._load_task = Some(cx.spawn(async move |this, cx| {
            let events = cx
                .background_executor()
                .spawn(async move { store.load_events(id) })
                .await;
            let _ = this.update(cx, |this, cx| {
                match events {
                    Ok(events) => this.replay(events, cx),
                    Err(error) => {
                        tracing::error!(thread = %id, %error, "could not load thread");
                        this.apply(
                            vec![ThreadEvent::Notice {
                                severity: NoticeSeverity::Error,
                                text: format!("Helm could not load this thread's history: {error}"),
                            }],
                            cx,
                        );
                    }
                }
                this.loaded = true;
            });
        }));
    }

    /// Sends what the human typed now, or queues it until the agent is ready.
    pub fn send_prompt(&mut self, text: String, cx: &mut Context<Self>) {
        self.send_with_origin(text, TurnOrigin::User, cx);
    }

    /// Sends a prompt from the human, the Mailroom or Helm itself.
    pub fn send_with_origin(&mut self, text: String, origin: TurnOrigin, cx: &mut Context<Self>) {
        let text = text.trim().to_string();
        if text.is_empty() {
            return;
        }
        if self.title.is_none() && origin == TurnOrigin::User {
            self.title = Some(summarize_title(&text).into());
        }
        if !self.persisted {
            self.persisted = true;
            self.save(cx);
        }
        self.queued.push_back((text, origin));
        if !self.loaded {
            // Starts once the saved transcript is in place (see `replay`).
            self.ensure_loaded(cx);
            cx.emit(ThreadModelEvent::Status);
            cx.notify();
            return;
        }
        match self.status {
            ThreadStatus::Draft
            | ThreadStatus::Dormant
            | ThreadStatus::Exited
            | ThreadStatus::Failed => self.start(cx),
            ThreadStatus::Idle => self.dispatch_next(cx),
            _ => {
                cx.emit(ThreadModelEvent::Status);
                cx.notify();
            }
        }
    }

    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        self.queued.clear();
        if let Some(handle) = &self.handle
            && self.status.is_busy()
        {
            handle.cancel();
        }
        cx.notify();
    }

    pub fn set_config(&mut self, option_id: String, value: String, _cx: &mut Context<Self>) {
        if let Some(handle) = &self.handle {
            handle.send(AgentCommand::SetConfig { option_id, value });
        }
    }

    pub fn respond_permission(
        &mut self,
        request_id: u64,
        option_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some((pending, _)) = self.permissions.remove(&request_id) else {
            return;
        };
        let outcome = match &option_id {
            Some(id) => {
                let kind = pending
                    .request
                    .options
                    .iter()
                    .find(|option| &option.id == id)
                    .map(|option| option.kind)
                    .unwrap_or(helm_core::PermissionKind::RejectOnce);
                PermissionOutcome::Selected {
                    option_id: id.clone(),
                    kind,
                    automatic: false,
                }
            }
            None => PermissionOutcome::Cancelled,
        };
        pending.respond(option_id);
        self.apply(
            vec![ThreadEvent::PermissionResolved {
                request_id,
                outcome,
            }],
            cx,
        );
        if self.permissions.is_empty() && self.status == ThreadStatus::NeedsApproval {
            self.set_status(ThreadStatus::Running, cx);
        }
    }

    /// Saves the thread now, before its first prompt (swarm agents exist
    /// from the start).
    pub fn persist(&mut self, cx: &mut Context<Self>) {
        if !self.persisted {
            self.persisted = true;
            self.save(cx);
        }
    }

    /// Shows a note in the transcript.
    pub fn notice(&mut self, text: String, cx: &mut Context<Self>) {
        self.apply(
            vec![ThreadEvent::Notice {
                severity: NoticeSeverity::Warning,
                text,
            }],
            cx,
        );
    }

    /// Stops the agent and hides the thread, keeping its history on disk.
    pub fn archive(&mut self, cx: &mut Context<Self>) {
        self.shutdown();
        if self.persisted
            && let Some(store) = store(cx)
        {
            store.archive_thread(self.id);
        }
    }

    /// Stops the agent for good (a finished or stopped swarm worker).
    pub fn stop(&mut self, cx: &mut Context<Self>) {
        self.queued.clear();
        self.shutdown();
        self._output_task = None;
        self.turn_started = None;
        self.set_status(ThreadStatus::Exited, cx);
    }

    pub fn shutdown(&mut self) {
        self.permissions.clear();
        if let Some(handle) = self.handle.take() {
            handle.shutdown();
        }
    }

    fn record(&self) -> ThreadRecord {
        ThreadRecord {
            id: self.id,
            project_id: self.project_id,
            title: self.title.as_ref().map(|title| title.to_string()),
            harness_id: self.harness.id.clone(),
            root: self.root.clone(),
            agent_name: self.agent_name.clone(),
            acp_session_id: self.acp_session_id.clone(),
            unread: self.unread,
            next_turn: self.next_turn,
            created_at: self.created_at,
            updated_at: now_ms(),
            swarm_id: self.membership.as_ref().map(|membership| membership.swarm),
        }
    }

    fn save(&self, cx: &mut Context<Self>) {
        if self.persisted
            && let Some(store) = store(cx)
        {
            store.save_thread(self.record());
        }
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        self.set_status(ThreadStatus::Starting, cx);
        let harness = self.harness.clone();
        let root = self.root.clone();
        // Reconnect to the agent's session whenever this thread has had one.
        let resume = self.acp_session_id.clone();
        let (id, in_swarm) = (self.id, self.membership.is_some());
        self._output_task = Some(cx.spawn(async move |this, cx| {
            let env = app_state::environment(cx).await;
            // Swarm agents get Helm's MCP server and their briefing. Asked for
            // here, outside the thread's update, so the coordinator is free.
            let setup = if in_swarm {
                cx.update(|cx| {
                    swarms::swarms(cx).and_then(|swarms| swarms.read(cx).session_setup(id))
                })
                .unwrap_or_default()
            } else {
                helm_acp::SessionSetup::default()
            };
            let preamble = setup.system_prompt.clone();
            let _ = this.update(cx, |this, _| this.preamble = preamble);
            let launch = match harness.launch(&env, &root) {
                Ok(launch) => launch,
                Err(Availability::Installable { version }) => {
                    // First use of a downloaded agent: install it, then go on.
                    let _ = this.update(cx, |this, cx| {
                        this.apply(
                            vec![ThreadEvent::Notice {
                                severity: NoticeSeverity::Info,
                                text: format!(
                                    "Installing {} {version}. Helm downloads it once and \
                                     checks it against the registry's checksum.",
                                    harness.name
                                ),
                            }],
                            cx,
                        )
                    });
                    let installed = cx
                        .background_executor()
                        .spawn({
                            let (harness, env) = (harness.clone(), env.clone());
                            async move { harness.install(&env) }
                        })
                        .await;
                    let launch = installed.and_then(|_| {
                        harness
                            .launch(&env, &root)
                            .map_err(|error| format!("{error:?}"))
                    });
                    match launch {
                        Ok(launch) => launch,
                        Err(error) => {
                            let _ = this.update(cx, |this, cx| {
                                this.fail(
                                    format!("Could not install {}: {error}", harness.name),
                                    cx,
                                )
                            });
                            return;
                        }
                    }
                }
                Err(Availability::Missing { what, hint }) => {
                    let _ = this.update(cx, |this, cx| {
                        this.fail(
                            format!(
                                "{} is not available: {what} was not found.\n\n{hint}",
                                harness.name
                            ),
                            cx,
                        )
                    });
                    return;
                }
                Err(Availability::Ready) => unreachable!("launch errors are never Ready"),
            };
            tracing::info!(
                harness = %harness.id,
                command = %launch.display_command(),
                resume = resume.is_some(),
                "starting agent"
            );
            let resuming = resume.is_some();
            let (handle, outputs, driver) = match helm_acp::start(launch, resume, setup) {
                Ok(started) => started,
                Err(error) => {
                    let _ = this.update(cx, |this, cx| {
                        this.fail(format!("Could not start {}: {error}", harness.name), cx)
                    });
                    return;
                }
            };
            cx.background_executor().spawn(driver).detach();
            if this
                .update(cx, |this, _| this.handle = Some(handle))
                .is_err()
            {
                return;
            }
            while let Ok(first) = outputs.recv().await {
                let mut batch = vec![first];
                while let Ok(more) = outputs.try_recv() {
                    batch.push(more);
                }
                if this
                    .update(cx, |this, cx| this.handle_outputs(batch, resuming, cx))
                    .is_err()
                {
                    break;
                }
            }
        }));
    }

    fn handle_outputs(
        &mut self,
        outputs: Vec<AgentOutput>,
        resuming: bool,
        cx: &mut Context<Self>,
    ) {
        let mut events = Vec::new();
        let mut save = false;
        for output in outputs {
            match output {
                AgentOutput::NeedsAuth { methods, error } => {
                    if let Some(error) = error {
                        events.push(ThreadEvent::Notice {
                            severity: NoticeSeverity::Warning,
                            text: format!("Sign-in didn't work: {error}"),
                        });
                    }
                    self.auth_methods = methods;
                    self.status = ThreadStatus::NeedsSignIn;
                }
                AgentOutput::Ready(ready) => {
                    self.auth_methods.clear();
                    self.agent_name = ready.agent.name.clone();
                    self.acp_session_id = Some(ready.session_id.clone());
                    // A new session that couldn't take the briefing as a
                    // system prompt gets it ahead of its first prompt.
                    self.preamble_due = self.membership.is_some()
                        && !ready.system_prompt_applied
                        && ready.origin == SessionOrigin::New
                        && self.preamble.is_some();
                    if resuming && ready.origin == SessionOrigin::New {
                        self.needs_handoff = true;
                        events.push(ThreadEvent::Notice {
                            severity: NoticeSeverity::Info,
                            text: format!(
                                "{} couldn't reopen its earlier session, so this is a new one. \
                                 Helm will send it a summary of this thread with your message.",
                                self.harness.name
                            ),
                        });
                    }
                    events.push(ThreadEvent::ConfigOptions {
                        options: ready.config,
                    });
                    self.status = ThreadStatus::Idle;
                    save = true;
                }
                AgentOutput::Events(batch) => events.extend(batch),
                AgentOutput::Permission(pending) => {
                    // The tool call it is about arrived just before; apply it
                    // so the policy can see its kind and paths.
                    self.apply(std::mem::take(&mut events), cx);
                    let request = pending.request.clone();
                    match self.policy_choice(&request) {
                        Some(option) => {
                            let kind = request
                                .options
                                .iter()
                                .find(|choice| choice.id == option)
                                .map(|choice| choice.kind)
                                .unwrap_or(helm_core::PermissionKind::AllowOnce);
                            pending.respond(Some(option.clone()));
                            events.push(ThreadEvent::PermissionRequested(request.clone()));
                            events.push(ThreadEvent::PermissionResolved {
                                request_id: request.request_id,
                                outcome: PermissionOutcome::Selected {
                                    option_id: option,
                                    kind,
                                    automatic: true,
                                },
                            });
                        }
                        None => {
                            events.push(ThreadEvent::PermissionRequested(request));
                            self.permissions
                                .insert(pending.request.request_id, (pending, Instant::now()));
                            self.status = ThreadStatus::NeedsApproval;
                        }
                    }
                }
                AgentOutput::Failed {
                    message,
                    stderr_tail,
                } => {
                    self.handle = None;
                    events.push(ThreadEvent::Notice {
                        severity: NoticeSeverity::Error,
                        text: with_stderr(message, &stderr_tail),
                    });
                    self.status = ThreadStatus::Failed;
                }
                AgentOutput::Exited { code, stderr_tail } => {
                    self.handle = None;
                    if self.status != ThreadStatus::Failed {
                        let clean = code == Some(0) || code.is_none();
                        if !clean || self.status.is_busy() {
                            events.push(ThreadEvent::Notice {
                                severity: NoticeSeverity::Error,
                                text: with_stderr(
                                    format!(
                                        "The agent exited unexpectedly (code {}).",
                                        code.map(|c| c.to_string()).unwrap_or("unknown".into())
                                    ),
                                    &stderr_tail,
                                ),
                            });
                            self.status = ThreadStatus::Failed;
                        } else {
                            self.status = ThreadStatus::Exited;
                        }
                    }
                }
            }
        }

        let ended_turn = events.iter().find_map(|event| match event {
            ThreadEvent::TurnEnded { turn, .. } => Some(*turn),
            _ => None,
        });
        let turn_ended = ended_turn.is_some();
        if let (Some(turn), Some(started)) = (ended_turn, self.turn_started) {
            events.push(ThreadEvent::TurnStats {
                turn,
                duration_ms: Some(started.elapsed().as_millis() as u64),
                usage: None,
            });
        }
        let needs_sign_in = events.iter().any(|event| {
            matches!(
                event,
                ThreadEvent::TurnEnded {
                    stop_reason: StopReason::AuthRequired,
                    ..
                }
            )
        });
        if needs_sign_in {
            let hint = self
                .harness
                .login_hint
                .clone()
                .unwrap_or_else(|| "Sign in with the agent's own CLI in a terminal.".into());
            events.push(ThreadEvent::Notice {
                severity: NoticeSeverity::Warning,
                text: format!(
                    "**{} needs you to sign in.** {hint} Then send your message again.",
                    self.harness.name
                ),
            });
        }
        self.apply(events, cx);

        if turn_ended {
            self.turn_started = None;
            self.permissions.clear();
            self.status = ThreadStatus::Idle;
            self.unread = true;
            save = true;
        }
        if self.status == ThreadStatus::Idle {
            self.dispatch_next(cx);
        }
        if save {
            self.save(cx);
        }
        self.last_activity = Instant::now();
        cx.emit(ThreadModelEvent::Status);
        cx.notify();
    }

    /// The option Helm picks for a swarm agent's request when the swarm
    /// policy allows it without asking; `None` means ask the human.
    fn policy_choice(&self, request: &PermissionRequest) -> Option<String> {
        self.membership.as_ref()?;
        let call = request
            .tool_call_id
            .as_deref()
            .and_then(|id| self.transcript.tool_call(id));
        let kind = match (request.tool_kind, call) {
            (ToolKind::Other, Some(call)) => call.kind,
            (kind, _) => kind,
        };
        // Resolve symlinks first: a link inside the worktree that points
        // elsewhere must not pass as "inside".
        let worktree = self
            .root
            .canonicalize()
            .unwrap_or_else(|_| self.root.clone());
        let locations: Vec<PathBuf> = call
            .map(|call| {
                call.locations
                    .iter()
                    .map(|location| resolve_existing(&self.root, &location.path))
                    .collect()
            })
            .unwrap_or_default();
        let title = call
            .map(|call| call.title.as_str())
            .unwrap_or(&request.title);
        let decision = helm_core::swarm::decide(&helm_core::swarm::PolicyInput {
            kind,
            title,
            locations: &locations,
            worktree: &worktree,
        });
        if decision != helm_core::swarm::PolicyDecision::Allow {
            return None;
        }
        // Allow once where offered; never pick "always" on the human's behalf.
        request
            .options
            .iter()
            .find(|option| option.kind == helm_core::PermissionKind::AllowOnce)
            .map(|option| option.id.clone())
    }

    fn dispatch_next(&mut self, cx: &mut Context<Self>) {
        let Some(handle) = self.handle.clone() else {
            return;
        };
        let Some((text, origin)) = self.queued.pop_front() else {
            return;
        };
        // The transcript shows the prompt; the agent may also get context.
        let mut for_agent = if std::mem::take(&mut self.needs_handoff) {
            format!("{}{text}", handoff_context(&self.transcript))
        } else {
            text.clone()
        };
        if std::mem::take(&mut self.preamble_due)
            && let Some(preamble) = &self.preamble
        {
            for_agent =
                format!("<helm-swarm-briefing>\n{preamble}\n</helm-swarm-briefing>\n\n{for_agent}");
        }
        let turn = self.next_turn;
        self.next_turn += 1;
        self.apply(vec![ThreadEvent::UserPrompt { turn, text, origin }], cx);
        if handle.prompt(turn, for_agent) {
            self.turn_started = Some(Instant::now());
            self.set_status(ThreadStatus::Running, cx);
        } else {
            self.apply(
                vec![ThreadEvent::TurnEnded {
                    turn,
                    stop_reason: StopReason::Error,
                    error: Some("The agent is no longer running.".into()),
                }],
                cx,
            );
        }
        self.save(cx);
    }

    fn fail(&mut self, message: String, cx: &mut Context<Self>) {
        self.queued.clear();
        self.apply(
            vec![ThreadEvent::Notice {
                severity: NoticeSeverity::Error,
                text: message,
            }],
            cx,
        );
        self.set_status(ThreadStatus::Failed, cx);
    }

    /// Rebuilds the transcript from saved events without saving them again.
    fn replay(&mut self, events: Vec<ThreadEvent>, cx: &mut Context<Self>) {
        // Events that arrived before the load finished go after the saved ones.
        let live = std::mem::take(&mut self.transcript);
        for event in &events {
            self.transcript.apply(event);
        }
        for item_events in replay_tail(&live) {
            self.transcript.apply(&item_events);
        }
        if let Some(turn) = self.transcript.open_turn() {
            self.apply(
                vec![ThreadEvent::TurnEnded {
                    turn,
                    stop_reason: StopReason::Interrupted,
                    error: None,
                }],
                cx,
            );
        }
        self.loaded = true;
        if !self.queued.is_empty() && self.status == ThreadStatus::Dormant {
            self.start(cx);
        }
        cx.emit(ThreadModelEvent::Transcript);
        cx.notify();
    }

    fn apply(&mut self, events: Vec<ThreadEvent>, cx: &mut Context<Self>) {
        if events.is_empty() {
            return;
        }
        let changes: Vec<Change> = events
            .iter()
            .map(|event| self.transcript.apply(event))
            .filter(|change| *change != Change::None)
            .collect();
        if self.persisted
            && let Some(store) = store(cx)
        {
            store.append_events(self.id, events);
        }
        if !changes.is_empty() {
            cx.emit(ThreadModelEvent::Transcript);
            cx.notify();
        }
    }

    fn set_status(&mut self, status: ThreadStatus, cx: &mut Context<Self>) {
        if self.status != status {
            self.status = status;
            cx.emit(ThreadModelEvent::Status);
            cx.notify();
        }
    }
}

impl Drop for ThreadModel {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn store(cx: &Context<ThreadModel>) -> Option<Store> {
    AppState::global(cx).store().cloned()
}

/// Restored threads only gain events after the load completes, so nothing is
/// normally pending; this keeps any that were.
fn replay_tail(live: &Transcript) -> Vec<ThreadEvent> {
    live.items()
        .iter()
        .filter_map(|item| match item {
            Item::Notice { severity, text } => Some(ThreadEvent::Notice {
                severity: *severity,
                text: text.clone(),
            }),
            _ => None,
        })
        .collect()
}

const HANDOFF_BUDGET: usize = 8000;
const HANDOFF_ITEM_LIMIT: usize = 1200;

/// A summary of the thread for an agent that lost the earlier session.
fn handoff_context(transcript: &Transcript) -> String {
    let lines: Vec<String> = transcript
        .items()
        .iter()
        .filter_map(|item| match item {
            Item::User { text, .. } => Some(format!("User: {}", clip(text, HANDOFF_ITEM_LIMIT))),
            Item::Agent { text, .. } => {
                Some(format!("Assistant: {}", clip(text, HANDOFF_ITEM_LIMIT)))
            }
            Item::Tool(call) if call.status == ToolStatus::Completed => {
                Some(format!("(Assistant used a tool: {})", call.title))
            }
            _ => None,
        })
        .collect();
    let mut kept = Vec::new();
    let mut used = 0;
    for line in lines.iter().rev() {
        used += line.len();
        if used > HANDOFF_BUDGET {
            break;
        }
        kept.push(line.as_str());
    }
    kept.reverse();
    format!(
        "<helm-context>\nThis conversation began in an earlier session you can no longer see. \
         Its recent history, oldest first:\n\n{}\n</helm-context>\n\n",
        kept.join("\n\n")
    )
}

/// `path` (relative to `root` when not absolute) with its deepest existing
/// folder resolved through symlinks, and the parts that don't exist yet
/// appended as written.
fn resolve_existing(root: &std::path::Path, path: &std::path::Path) -> PathBuf {
    let full = if path.is_absolute() {
        path.to_path_buf()
    } else {
        root.join(path)
    };
    let mut existing = full.as_path();
    let mut missing = Vec::new();
    loop {
        if let Ok(resolved) = existing.canonicalize() {
            let mut out = resolved;
            for part in missing.iter().rev() {
                out.push(part);
            }
            return out;
        }
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                missing.push(name.to_os_string());
                existing = parent;
            }
            _ => return full,
        }
    }
}

fn clip(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

fn with_stderr(message: String, stderr_tail: &str) -> String {
    let tail = stderr_tail.trim();
    if tail.is_empty() {
        message
    } else {
        format!("{message}\n\n```\n{tail}\n```")
    }
}

fn summarize_title(prompt: &str) -> String {
    let first_line = prompt.lines().next().unwrap_or(prompt).trim();
    let mut title: String = first_line.chars().take(60).collect();
    if first_line.chars().count() > 60 {
        title.push('…');
    }
    title
}

#[cfg(test)]
mod tests {
    use super::{clip, handoff_context, resolve_existing};
    use helm_core::{ThreadEvent, Transcript, TurnOrigin};

    #[test]
    fn handoff_summarizes_the_recent_conversation() {
        let mut transcript = Transcript::new();
        transcript.apply(&ThreadEvent::UserPrompt {
            turn: 1,
            text: "Fix the login bug".into(),
            origin: TurnOrigin::User,
        });
        transcript.apply(&ThreadEvent::AgentMessageChunk {
            message_id: None,
            text: "Fixed it in auth.rs".into(),
        });
        let context = handoff_context(&transcript);
        assert!(context.starts_with("<helm-context>"));
        assert!(context.contains("User: Fix the login bug"));
        assert!(context.contains("Assistant: Fixed it in auth.rs"));
    }

    #[test]
    fn handoff_keeps_the_most_recent_lines_within_budget() {
        let mut transcript = Transcript::new();
        for turn in 0..200 {
            transcript.apply(&ThreadEvent::UserPrompt {
                turn,
                text: format!("message {turn} {}", "x".repeat(200)),
                origin: TurnOrigin::User,
            });
        }
        let context = handoff_context(&transcript);
        assert!(context.len() < super::HANDOFF_BUDGET + 400);
        assert!(context.contains("message 199"));
        assert!(!context.contains("message 0 "));
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_out_of_the_worktree_are_seen_through() {
        use helm_core::swarm::is_within;
        let place = tempfile::tempdir().unwrap();
        let worktree = place.path().join("worktree");
        let outside = place.path().join("outside");
        std::fs::create_dir_all(worktree.join("src")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, worktree.join("escape")).unwrap();
        let root = worktree.canonicalize().unwrap();

        // Lexically these are all inside; resolved, the link isn't.
        let linked = resolve_existing(&worktree, std::path::Path::new("escape/new.txt"));
        assert!(!is_within(&root, &linked), "{}", linked.display());
        let plain = resolve_existing(&worktree, std::path::Path::new("src/new/file.rs"));
        assert!(is_within(&root, &plain), "{}", plain.display());
        let absolute = resolve_existing(&worktree, &worktree.join("src/main.rs"));
        assert!(is_within(&root, &absolute));
        let dotted = resolve_existing(&worktree, std::path::Path::new("src/../escape/x"));
        assert!(!is_within(&root, &dotted));
    }

    #[test]
    fn clip_respects_character_boundaries() {
        assert_eq!(clip("héllo", 2), "h…");
        assert_eq!(clip("short", 10), "short");
    }
}
