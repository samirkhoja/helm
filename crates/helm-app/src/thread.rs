//! `ThreadModel`: one chat thread bound to one agent session.
//!
//! A thread is saved from its first prompt: its record and every event go to
//! the store. Threads restored at launch are *not running*; their transcript
//! loads the first time they are opened, and the next prompt reconnects to the
//! agent's own session (`session/resume` or `session/load`). When the agent
//! cannot do that, Helm starts a new session and sends it the conversation
//! with the next prompt (see handoff.rs).

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use gpui_kit::{App, AsyncApp, Context, EventEmitter, SharedString, Subscription, Task};
use helm_acp::{
    AgentCommand, AgentHandle, AgentOutput, AuthChoice, McpServerSpec, PendingPermission,
    SessionOrigin, SessionSetup,
};
use helm_core::{
    Change, ConfigCategory, ConfigOption, Item, NoticeSeverity, PermissionOutcome,
    PermissionRequest, ProjectId, StopReason, ThreadEvent, ThreadId, ToolKind, Transcript,
    TurnOrigin,
};
use helm_harness::{Availability, Harness};
use helm_remote::sync::{Feed, call_digest, slim_call, unique_stamp};
use helm_remote_proto::PermissionInfo;
use helm_sim::xcode;
use helm_store::{Store, ThreadRecord, now_ms};

use crate::app_state::{self, AppState};
use crate::completions;
use crate::handoff;
use crate::logging;
use crate::login_terminal::LoginRequest;
use crate::notify::Moment;
use crate::swarms::{self, Membership};

pub use helm_core::ThreadStatus;

/// What a thread view must refresh.
#[derive(Clone, Debug)]
pub enum ThreadModelEvent {
    Transcript,
    Status,
    /// Open the sign-in terminal for this thread's agent.
    LoginRequested(LoginRequest),
    /// Something the human may want to hear about while away: a turn ended,
    /// the agent failed, or it asks for an approval.
    Attention(Moment),
}

/// A permission request waiting for the human.
struct Asked {
    pending: PendingPermission,
    at: Instant,
    /// The same moment by the clock, to show elsewhere.
    at_ms: i64,
}

/// Why an agent can't see the thread's history.
enum Handoff {
    /// Its session couldn't be reopened.
    LostSession,
    /// It took over from another agent.
    From(String),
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
    /// Helm's briefing, for agents that can't take a system prompt.
    preamble: Option<String>,
    /// Send `preamble` ahead of the next prompt.
    preamble_due: bool,
    /// The agent has the tools to keep its repository's architecture map.
    keeps_arch: bool,
    /// Its last turn changed files and recorded nothing: say so ahead of the
    /// next prompt.
    arch_reminder: bool,
    /// The agent's own session id, used to reconnect after a restart.
    acp_session_id: Option<String>,
    /// The thread has a row in the store (true from its first prompt).
    persisted: bool,
    /// The thread was deleted: nothing more is written for it.
    deleted: bool,
    /// The transcript has been read from the store (always true for new threads).
    loaded: bool,
    /// The agent can't see the conversation; it goes along with the next
    /// prompt.
    handoff: Option<Handoff>,
    /// Sign-in methods the agent offered while it waits for one.
    auth_methods: Vec<AuthChoice>,
    /// A prompt that failed because the agent needed sign-in; resent after.
    retry_prompt: Option<(String, TurnOrigin)>,
    /// Settings chosen while no agent was running, sent once one starts.
    pending_config: Vec<(String, String)>,
    /// Waits for Helm to finish learning the agent's models, when one was
    /// chosen before then, to show what that model offers.
    learning_watch: Option<Subscription>,
    /// The agent and version being downloaded before this thread can start.
    installing: Option<String>,
    created_at: i64,
    handle: Option<AgentHandle>,
    /// Which run of the agent this is: its permission requests are numbered
    /// from the start each time, so an answer from a phone says both.
    agent_run: u64,
    /// Requests waiting for the human.
    permissions: HashMap<u64, Asked>,
    /// The latest events, once a paired phone has followed this thread.
    feed: Option<Feed>,
    queued: VecDeque<(String, TurnOrigin)>,
    /// The turn the first queued prompt already shows as: it went into the
    /// transcript when it was sent, while the agent was still starting.
    shown: Option<u32>,
    next_turn: u32,
    turn_started: Option<Instant>,
    /// The same moment by the clock, to show elsewhere.
    turn_started_ms: Option<i64>,
    /// When the agent got to the step of its plan that it's on.
    step_started: Option<Instant>,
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
            keeps_arch: false,
            arch_reminder: false,
            acp_session_id: None,
            persisted: false,
            deleted: false,
            loaded: true,
            handoff: None,
            auth_methods: Vec::new(),
            retry_prompt: None,
            pending_config: Vec::new(),
            learning_watch: None,
            installing: None,
            created_at: now_ms(),
            handle: None,
            agent_run: 0,
            permissions: HashMap::new(),
            feed: None,
            queued: VecDeque::new(),
            shown: None,
            next_turn: 1,
            turn_started: None,
            turn_started_ms: None,
            step_started: None,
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
            keeps_arch: false,
            arch_reminder: false,
            acp_session_id: record.acp_session_id,
            persisted: true,
            deleted: false,
            loaded: false,
            handoff: None,
            auth_methods: Vec::new(),
            retry_prompt: None,
            pending_config: Vec::new(),
            learning_watch: None,
            installing: None,
            created_at: record.created_at,
            handle: None,
            agent_run: 0,
            permissions: HashMap::new(),
            feed: None,
            queued: VecDeque::new(),
            shown: None,
            next_turn: record.next_turn,
            turn_started: None,
            turn_started_ms: None,
            step_started: None,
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

    /// The ways to sign in to offer while the agent waits for one.
    pub fn sign_in_options(&self, cx: &App) -> SignInOptions {
        let (terminal, agent): (Vec<AuthChoice>, Vec<AuthChoice>) = self
            .auth_methods
            .iter()
            .cloned()
            .partition(|method| method.in_terminal);
        let key_method = agent
            .iter()
            .find(|method| method.api_key_provider.is_some())
            .cloned();
        let api_key = key_method
            .as_ref()
            .and_then(AuthChoice::api_key_variable)
            .or_else(|| self.harness.api_key_env.clone());
        // The agent's own login command, unless it has a terminal method.
        let login = terminal
            .is_empty()
            .then(|| AppState::global(cx).login_command(&self.harness))
            .flatten();
        SignInOptions {
            agent: agent
                .into_iter()
                .filter(|method| method.api_key_provider.is_none())
                .collect(),
            terminal,
            login,
            api_key,
        }
    }

    /// Signs in with one of the agent's methods (it may open a browser).
    pub fn authenticate(&mut self, method_id: String, cx: &mut Context<Self>) {
        if let Some(handle) = &self.handle {
            handle.send(AgentCommand::Authenticate { method_id });
            self.auth_methods.clear();
            self.set_status(ThreadStatus::Starting, cx);
        }
    }

    /// Whether the thread waits for the user to sign in to its agent.
    pub fn needs_sign_in(&self) -> bool {
        self.status == ThreadStatus::NeedsSignIn
    }

    /// The user signed in outside the session (a login command, an API
    /// key): start the agent again, so it picks the credentials up, and
    /// resend what failed.
    pub fn retry_after_sign_in(&mut self, cx: &mut Context<Self>) {
        if self.status != ThreadStatus::NeedsSignIn {
            return;
        }
        self.auth_methods.clear();
        if let Some(prompt) = self.retry_prompt.take() {
            self.queued.push_front(prompt);
        }
        self.stop_agent();
        self.status = ThreadStatus::Dormant;
        self.start(cx);
    }

    /// The user signed out of this thread's agent. An agent waiting for the
    /// next message stops, so that message starts it again and it asks the
    /// user to sign in; a turn under way is left to finish.
    pub fn stop_after_sign_out(&mut self, cx: &mut Context<Self>) {
        if self.status != ThreadStatus::Idle {
            return;
        }
        self.stop_agent();
        self.status = ThreadStatus::Dormant;
        cx.emit(ThreadModelEvent::Status);
        cx.notify();
    }

    /// Saves an API key for this thread's agent in the credential store and
    /// starts the agent again with it; the agent signs in with the key.
    pub fn use_api_key(&mut self, variable: String, key: String, cx: &mut Context<Self>) {
        let save = app_state::save_api_key(&self.harness.id, &variable, key, cx);
        self._load_task = Some(cx.spawn(async move |this, cx| {
            let saved = save.await;
            let _ = this.update(cx, |this, cx| match saved {
                Ok(()) => this.retry_after_sign_in(cx),
                Err(error) => this.notice(error, cx),
            });
        }));
    }

    /// Asks the workspace to open the sign-in terminal: for one of the
    /// agent's terminal sign-in methods, or else its own login command.
    pub fn open_login(&mut self, method: Option<AuthChoice>, cx: &mut Context<Self>) {
        let env = AppState::global(cx).env_or_inherited();
        let request = match &method {
            Some(method) => LoginRequest::method(&self.harness, method, &env, &self.root),
            None => LoginRequest::command(&self.harness, &env).map_err(|error| {
                let hint = self.harness.login_hint.clone().unwrap_or_default();
                format!("{error} {hint}")
            }),
        };
        match request {
            Ok(request) => cx.emit(ThreadModelEvent::LoginRequested(request)),
            Err(error) => self.notice(error, cx),
        }
    }

    /// Prompts waiting for a turn, not counting one the transcript already
    /// shows.
    pub fn queued_count(&self) -> usize {
        self.queued.len() - usize::from(self.shown.is_some())
    }

    pub fn turn_elapsed(&self) -> Option<Duration> {
        self.turn_started.map(|started| started.elapsed())
    }

    /// How long the agent has been on this step of its plan.
    pub fn step_elapsed(&self) -> Option<Duration> {
        self.step_started.map(|started| started.elapsed())
    }

    /// Permission requests waiting for the human, oldest first. Agents often
    /// leave the tool kind out of the request, so it comes from the tool call.
    pub fn pending_requests(&self) -> Vec<(PermissionRequest, Instant)> {
        let mut pending: Vec<_> = self
            .permissions
            .values()
            .map(|asked| {
                let mut request = asked.pending.request.clone();
                if request.tool_kind == ToolKind::Other
                    && let Some(call) = request
                        .tool_call_id
                        .as_deref()
                        .and_then(|id| self.transcript.tool_call(id))
                {
                    request.tool_kind = call.kind;
                }
                (request, asked.at)
            })
            .collect();
        pending.sort_by_key(|(_, at)| *at);
        pending
    }

    /// The agent being downloaded for this thread, as "<name> <version>".
    pub fn installing(&self) -> Option<&str> {
        self.installing.as_deref()
    }

    /// True until the first prompt: changing the agent starts over, and
    /// nothing has been saved.
    pub fn is_new(&self) -> bool {
        !self.persisted && self.membership.is_none()
    }

    /// The agent's settings (model, mode, …): its session's, or, before it
    /// has one, what it offered last time.
    pub fn config<'a>(&'a self, cx: &'a App) -> &'a [ConfigOption] {
        if self.transcript.config.is_empty() {
            AppState::global(cx).agent_settings(&self.harness.id)
        } else {
            &self.transcript.config
        }
    }

    /// Whether the agent's settings are still on their way.
    pub fn config_loading(&self, cx: &App) -> bool {
        self.config(cx).is_empty()
            && (self.status == ThreadStatus::Starting
                || AppState::global(cx).is_learning(&self.harness.id))
    }

    /// Before the agent runs, learns what settings it offers with each of
    /// its models if Helm doesn't know yet, so they can be chosen before the
    /// first prompt.
    pub fn learn_settings(&self, cx: &mut Context<Self>) {
        if self.handle.is_none() {
            app_state::learn_settings(&self.harness, &self.root, cx);
        }
    }

    /// Whether the agent can be changed now: not while a turn is under way.
    pub fn can_switch_agent(&self) -> bool {
        !matches!(
            self.status,
            ThreadStatus::Running | ThreadStatus::NeedsApproval
        )
    }

    /// Changes the thread's agent. A new thread just starts over with it; a
    /// thread with history hands the conversation to the new agent, which
    /// gets it with the next prompt and carries on. Either way
    /// the agent starts with the next message.
    pub fn set_harness(&mut self, harness: Harness, cx: &mut Context<Self>) {
        // Choosing the same agent again retries one that failed to start.
        if harness.id == self.harness.id && self.status != ThreadStatus::Failed {
            return;
        }
        if !self.is_new() {
            self.switch_agent(harness, cx);
            return;
        }
        self.reset_agent(harness);
        self.transcript = Transcript::new();
        self.reset_feed();
        self.queued.clear();
        self.shown = None;
        self.retry_prompt = None;
        self.status = ThreadStatus::Draft;
        self.learn_settings(cx);
        cx.emit(ThreadModelEvent::Transcript);
        cx.emit(ThreadModelEvent::Status);
        cx.notify();
    }

    fn switch_agent(&mut self, harness: Harness, cx: &mut Context<Self>) {
        if !self.can_switch_agent() {
            return;
        }
        let previous = self.harness.name.clone();
        let switched = harness.id != self.harness.id;
        // A fresh session with the new agent; it hears the story so far.
        self.reset_agent(harness);
        // A message held until the old agent was signed in goes to the new
        // one instead.
        if let Some(prompt) = self.retry_prompt.take() {
            self.queued.push_front(prompt);
        }
        self.turn_started = None;
        // A reopened thread whose history is still loading has some: a thread
        // is saved from its first message. What the agent is told is written when
        // the next message goes out, by which time the history is in.
        let has_history = !self.loaded || self.has_history(self.shown);
        self.handoff = has_history.then(|| {
            if switched {
                Handoff::From(previous.clone())
            } else {
                Handoff::LostSession
            }
        });
        // The old agent's models and settings don't apply to the new one.
        let mut events = vec![ThreadEvent::ConfigOptions {
            options: Vec::new(),
        }];
        if switched {
            events.push(ThreadEvent::Notice {
                severity: NoticeSeverity::Info,
                text: if has_history {
                    format!(
                        "Switched from {previous} to {}. Helm sends {} this conversation, with \
                         what its tools returned, along with your next message.",
                        self.harness.name, self.harness.name
                    )
                } else {
                    format!("Switched from {previous} to {}.", self.harness.name)
                },
            });
        }
        self.apply(events, cx);
        self.status = ThreadStatus::Dormant;
        self.save(cx);
        // A message that already shows (it was sent as the old agent
        // started) goes to the new agent now.
        if self.shown.is_some() {
            self.start(cx);
        } else {
            self.learn_settings(cx);
        }
        cx.emit(ThreadModelEvent::Status);
        cx.notify();
    }

    /// Stops the agent process and its output, keeping the thread.
    fn stop_agent(&mut self) {
        self.shutdown();
        self._output_task = None;
    }

    /// Stops the agent and forgets everything tied to it, ready for `harness`.
    fn reset_agent(&mut self, harness: Harness) {
        self.stop_agent();
        self.harness = harness;
        self.acp_session_id = None;
        self.agent_name = None;
        // It was about what the agent before did.
        self.arch_reminder = false;
        self.pending_config.clear();
        self.learning_watch = None;
        self.installing = None;
        self.auth_methods.clear();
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
        if self.title.is_none() && origin.is_human() {
            self.title = Some(summarize_title(&text).into());
        }
        self.persist(cx);
        self.queued.push_back((text, origin));
        if !self.loaded {
            // Starts once the saved transcript is in place (see `replay`).
            self.ensure_loaded(cx);
            cx.emit(ThreadModelEvent::Status);
            cx.notify();
            return;
        }
        self.show_next_prompt(cx);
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
        let unsent = self.drop_unsent(StopReason::Cancelled);
        self.queued.clear();
        self.apply(unsent.into_iter().collect(), cx);
        if let Some(handle) = &self.handle
            && self.status.is_busy()
        {
            handle.cancel();
        }
        cx.emit(ThreadModelEvent::Status);
        cx.notify();
    }

    /// Shows the prompt that goes next as soon as it's sent, when the agent
    /// isn't up to take it yet, rather than once the agent has started. Only
    /// that one: a prompt queued behind a turn shows when that turn ends.
    fn show_next_prompt(&mut self, cx: &mut Context<Self>) {
        let starting = matches!(
            self.status,
            ThreadStatus::Draft
                | ThreadStatus::Dormant
                | ThreadStatus::Exited
                | ThreadStatus::Failed
                | ThreadStatus::Starting
        );
        if !starting
            || self.shown.is_some()
            || self.retry_prompt.is_some()
            || self.queued.len() != 1
        {
            return;
        }
        let Some((text, origin)) = self.queued.front().cloned() else {
            return;
        };
        let turn = self.next_turn;
        self.next_turn += 1;
        self.shown = Some(turn);
        self.apply(vec![ThreadEvent::UserPrompt { turn, text, origin }], cx);
    }

    /// The prompt the transcript shows won't go to the agent after all (it
    /// was stopped, or failed to start): it leaves the queue, and its turn
    /// ends for `stop_reason`.
    fn drop_unsent(&mut self, stop_reason: StopReason) -> Option<ThreadEvent> {
        let turn = self.shown.take()?;
        self.queued.pop_front();
        Some(ThreadEvent::TurnEnded {
            turn,
            stop_reason,
            error: None,
        })
    }

    /// Whether the thread has a conversation before the prompt for `turn`
    /// (which may already show).
    fn has_history(&self, turn: Option<u32>) -> bool {
        self.transcript
            .items()
            .iter()
            .any(|item| matches!(item, Item::User { turn: other, .. } if Some(*other) != turn))
    }

    pub fn set_config(&mut self, option_id: String, value: String, cx: &mut Context<Self>) {
        let command = AgentCommand::SetConfig {
            option_id: option_id.clone(),
            value: value.clone(),
            shown: self.shown_setting(&option_id, cx),
        };
        if self
            .handle
            .as_ref()
            .is_some_and(|handle| handle.send(command))
        {
            return;
        }
        // No agent running (a new or reopened thread, or one still
        // starting): show the choice now and send it once the agent is there.
        if self.transcript.config.is_empty() {
            let options = self.config(cx).to_vec();
            self.apply(vec![ThreadEvent::ConfigOptions { options }], cx);
        }
        self.pending_config.retain(|(id, _)| id != &option_id);
        let model = helm_core::model_setting(&self.transcript.config)
            .is_some_and(|setting| setting.id == option_id);
        if !model {
            self.pending_config.push((option_id.clone(), value.clone()));
            self.apply(
                vec![ThreadEvent::ConfigValueChanged { option_id, value }],
                cx,
            );
            return;
        }
        // The model goes first: what else the agent offers, such as its
        // reasoning levels, can depend on it.
        self.pending_config
            .insert(0, (option_id.clone(), value.clone()));
        self.learning_watch = None;
        if self.show_model_settings(&value, cx) {
            return;
        }
        self.apply(
            vec![ThreadEvent::ConfigValueChanged { option_id, value }],
            cx,
        );
        // Helm may be learning the agent's models right now.
        if AppState::global(cx).is_learning(&self.harness.id) {
            self.learning_watch =
                Some(cx.observe_global::<AppState>(|this, cx| this.after_learning(cx)));
        }
    }

    /// The setting `option_id` as this thread shows it.
    fn shown_setting(&self, option_id: &str, cx: &App) -> Option<ConfigOption> {
        self.config(cx)
            .iter()
            .find(|option| option.id == option_id)
            .cloned()
    }

    /// Before the agent runs: shows what it offers with `model` chosen, such
    /// as that model's reasoning levels, keeping the choices made so far
    /// that it still offers. False when Helm hasn't learned that model.
    fn show_model_settings(&mut self, model: &str, cx: &mut Context<Self>) -> bool {
        let Some(mut options) = AppState::global(cx).learned_settings(&self.harness.id, model)
        else {
            return false;
        };
        self.pending_config = helm_core::keep_choices(&mut options, &self.pending_config);
        self.apply(vec![ThreadEvent::ConfigOptions { options }], cx);
        true
    }

    /// Once Helm has learned the agent's models, shows what the model chosen
    /// meanwhile offers.
    fn after_learning(&mut self, cx: &mut Context<Self>) {
        if AppState::global(cx).is_learning(&self.harness.id) {
            return;
        }
        self.learning_watch = None;
        let Some(setting) = helm_core::model_setting(&self.transcript.config) else {
            return;
        };
        let chosen = self
            .pending_config
            .iter()
            .find(|(id, _)| *id == setting.id)
            .map(|(_, model)| model.clone());
        if let Some(model) = chosen
            && self.handle.is_none()
        {
            self.show_model_settings(&model, cx);
        }
    }

    /// Sets the agent's setting in `category` (its model, or its reasoning
    /// level) to `value`. Before the agent runs this is sent ahead of its
    /// first prompt, as when a model is picked in a new thread's composer.
    pub fn choose_setting(
        &mut self,
        category: ConfigCategory,
        value: &str,
        cx: &mut Context<Self>,
    ) {
        match helm_core::select_setting(self.config(cx), &category) {
            Some(setting) => {
                let id = setting.id.clone();
                self.set_config(id, value.to_string(), cx);
            }
            None => tracing::warn!(
                harness = %self.harness.id,
                ?category,
                value,
                "no such setting known; the agent starts on its default"
            ),
        }
    }

    /// Starts a swarm agent on the model and reasoning level chosen for it.
    /// The model goes first: the reasoning levels on offer can depend on it.
    pub fn choose_model_and_reasoning(
        &mut self,
        model: Option<&str>,
        reasoning: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        if let Some(model) = model {
            self.choose_setting(ConfigCategory::Model, model, cx);
        }
        let Some(reasoning) = reasoning else {
            return;
        };
        // A level the model doesn't offer (its levels changed since the swarm
        // began, say): it then runs on that model's own default.
        let learned = model.is_some_and(|model| {
            AppState::global(cx)
                .learned_settings(&self.harness.id, model)
                .is_some()
        });
        let offered = helm_core::reasoning_setting(self.config(cx))
            .is_some_and(|setting| setting.offers(reasoning));
        if learned && !offered {
            tracing::info!(
                harness = %self.harness.id,
                ?model,
                reasoning,
                "that model doesn't offer this reasoning level; it starts on its default"
            );
            return;
        }
        self.choose_setting(ConfigCategory::ThoughtLevel, reasoning, cx);
    }

    pub fn respond_permission(
        &mut self,
        request_id: u64,
        option_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(Asked { pending, .. }) = self.permissions.remove(&request_id) else {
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
        if self.persisted {
            return;
        }
        self.persisted = true;
        self.save(cx);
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

    /// The thread as saved, if it has been (threads are saved from their
    /// first prompt).
    pub fn saved_record(&self) -> Option<ThreadRecord> {
        (self.persisted && !self.deleted).then(|| self.record())
    }

    /// Stops the agent and removes the thread and its history for good.
    pub fn delete(&mut self, cx: &mut Context<Self>) {
        self.queued.clear();
        self.shown = None;
        self.stop_agent();
        // Late events or saves would bring the row back.
        self.deleted = true;
        if self.persisted
            && let Some(store) = store(cx)
        {
            store.delete_thread(self.id);
        }
    }

    /// Stops the agent for good (a finished or stopped swarm worker).
    pub fn stop(&mut self, cx: &mut Context<Self>) {
        let unsent = self.drop_unsent(StopReason::Cancelled);
        self.queued.clear();
        self.apply(unsent.into_iter().collect(), cx);
        self.stop_agent();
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
            && !self.deleted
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
        let id = self.id;
        self._output_task = Some(cx.spawn(async move |this, cx| {
            let env = app_state::environment(cx).await;
            let (setup, keys, keeps_arch) = session_setup(id, &harness, &root, cx).await;
            let preamble = setup.system_prompt.clone();
            let _ = this.update(cx, |this, _| {
                this.preamble = preamble;
                this.keeps_arch = keeps_arch;
                this.arch_reminder &= keeps_arch;
            });
            let launch = match app_state::agent_launch(&harness, &env, &root) {
                Ok(launch) => launch,
                Err(Availability::Installable { version }) => {
                    // First use of a downloaded agent: install it, then go
                    // on. The thread says so only while it's downloading.
                    let _ = this.update(cx, |this, cx| {
                        this.installing = Some(format!("{} {version}", harness.name));
                        cx.emit(ThreadModelEvent::Status);
                        cx.notify();
                    });
                    let install =
                        cx.update(|cx| app_state::install_task(&harness.id, Some(env.clone()), cx));
                    let installed = match install {
                        Some(install) => install.await,
                        None => Err("Helm's environment isn't ready yet".to_string()),
                    };
                    let _ = this.update(cx, |this, cx| {
                        this.installing = None;
                        cx.emit(ThreadModelEvent::Status);
                        cx.notify();
                    });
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
                thread = %id,
                harness = %harness.id,
                command = %launch.display_command(),
                resume = resume.is_some(),
                tools = ?setup.mcp_servers.iter().map(|server| &server.name).collect::<Vec<_>>(),
                "starting agent"
            );
            let resuming = resume.is_some();
            // Saved API keys go straight into the agent's environment.
            let mut launch = app_state::with_api_keys(launch, &keys);
            if let Some(cli) = app_state::find_cli(&harness, &env, cx).await {
                cli.give(&mut launch);
            }
            launch.stderr_log = logging::agent_log(id);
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
                .update(cx, |this, _| {
                    // The agent takes these in order once its session is up,
                    // ahead of any prompt, checking each against what it
                    // offers then.
                    for (option_id, value) in std::mem::take(&mut this.pending_config) {
                        let shown = this
                            .transcript
                            .config
                            .iter()
                            .find(|option| option.id == option_id)
                            .cloned();
                        handle.send(AgentCommand::SetConfig {
                            option_id,
                            value,
                            shown,
                        });
                    }
                    this.agent_run = unique_stamp();
                    this.handle = Some(handle)
                })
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
        // What the human may want to hear about.
        let mut failure = None;
        let mut asked = None;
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
                AgentOutput::SignedIn => {
                    self.auth_methods.clear();
                    if let Some(prompt) = self.retry_prompt.take() {
                        self.queued.push_front(prompt);
                    }
                    self.status = ThreadStatus::Idle;
                }
                AgentOutput::Ready(ready) => {
                    self.auth_methods.clear();
                    self.agent_name = ready.agent.name.clone();
                    let state = cx.global_mut::<AppState>();
                    state.note_sign_out(&self.harness.id, ready.agent.can_sign_out);
                    // An agent updated since Helm learned its models (while
                    // Helm ran) is learned again: its options may have changed.
                    let updated =
                        state.note_version(&self.harness.id, ready.agent.version.as_deref());
                    // What a new session offers, before anything is chosen,
                    // is what the next new thread with this agent shows.
                    if ready.origin == SessionOrigin::New {
                        state.remember_settings(&self.harness.id, &ready.config);
                        state.remember_model_settings(&self.harness.id, &ready.config);
                    }
                    if updated {
                        app_state::learn_settings(&self.harness, &self.root, cx);
                    }
                    self.acp_session_id = Some(ready.session_id.clone());
                    // A new session that couldn't take the briefing as a
                    // system prompt gets it ahead of its first prompt.
                    self.preamble_due = !ready.system_prompt_applied
                        && ready.origin == SessionOrigin::New
                        && self.preamble.is_some();
                    if resuming && ready.origin == SessionOrigin::New {
                        self.handoff = Some(Handoff::LostSession);
                        events.push(ThreadEvent::Notice {
                            severity: NoticeSeverity::Info,
                            text: format!(
                                "{} couldn't reopen its earlier session, so this is a new one. \
                                 Helm sends it this conversation along with your message.",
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
                AgentOutput::Events(batch) => {
                    for event in &batch {
                        if let ThreadEvent::Usage(usage) = event {
                            let state = cx.global::<AppState>();
                            if state.context_window(&self.harness.id) != Some(usage.context_size) {
                                let state = cx.global_mut::<AppState>();
                                state.note_context_window(&self.harness.id, usage.context_size);
                            }
                        }
                    }
                    events.extend(batch)
                }
                AgentOutput::Permission(mut pending) => {
                    // The tool call it is about arrived just before; apply it
                    // so the policy can see its kind and paths.
                    self.apply(std::mem::take(&mut events), cx);
                    name_request(&mut pending.request, &self.transcript);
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
                            asked = Some(request.title.clone());
                            events.push(ThreadEvent::PermissionRequested(request));
                            let asked = Asked {
                                pending,
                                at: Instant::now(),
                                at_ms: now_ms(),
                            };
                            self.permissions
                                .insert(asked.pending.request.request_id, asked);
                            self.status = ThreadStatus::NeedsApproval;
                        }
                    }
                }
                AgentOutput::Failed {
                    message,
                    stderr_tail,
                } => {
                    self.handle = None;
                    failure = Some(message.clone());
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
                            let message = format!(
                                "The agent exited unexpectedly (code {}).",
                                code.map(|c| c.to_string()).unwrap_or("unknown".into())
                            );
                            failure = Some(message.clone());
                            events.push(ThreadEvent::Notice {
                                severity: NoticeSeverity::Error,
                                text: with_stderr(message, &stderr_tail),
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
        let turn_end = events.iter().find_map(|event| match event {
            ThreadEvent::TurnEnded {
                stop_reason, error, ..
            } => Some(Moment::turn_ended(stop_reason, error.as_deref())),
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
        // A turn that ended because the agent needs sign-in is sent again
        // once the user has signed in.
        let signed_out_turn = events.iter().find_map(|event| match event {
            ThreadEvent::TurnEnded {
                turn,
                stop_reason: StopReason::AuthRequired,
                ..
            } => Some(*turn),
            _ => None,
        });
        if signed_out_turn.is_some() {
            events.push(ThreadEvent::Notice {
                severity: NoticeSeverity::Warning,
                text: format!(
                    "**{} needs you to sign in.** Helm sends your message again once you have.",
                    self.harness.name
                ),
            });
        }
        // The agent stopped before it took the prompt that already shows.
        if matches!(self.status, ThreadStatus::Failed | ThreadStatus::Exited) {
            events.extend(self.drop_unsent(StopReason::Error));
        }
        self.apply(events, cx);

        if turn_ended {
            let recorded =
                crate::arch::architecture(cx).update(cx, |arch, _| arch.take_recorded(self.id));
            // One that still waits (see `dispatch_next`) goes on waiting.
            self.arch_reminder = self.keeps_arch
                && !recorded
                && (self.arch_reminder || self.transcript.last_turn_edited_files());
            self.turn_started = None;
            self.permissions.clear();
            self.status = ThreadStatus::Idle;
            self.unread = true;
            save = true;
        }
        if let Some(turn) = signed_out_turn {
            // Wait for the user to sign in; the agent says how it can.
            self.status = ThreadStatus::NeedsSignIn;
            self.retry_prompt = self
                .transcript
                .prompt(turn)
                .map(|(text, origin)| (text.to_string(), origin));
        }
        if self.status == ThreadStatus::Idle {
            self.dispatch_next(cx);
        }
        if save {
            self.save(cx);
        }
        self.last_activity = Instant::now();
        cx.emit(ThreadModelEvent::Status);
        // A failure says the most; a turn that ended is news only if no
        // queued prompt took its place; an approval asked for in a turn that
        // has since ended no longer waits.
        let moment = match (failure, turn_end, asked) {
            (Some(failure), _, _) => Some(Moment::Failed(failure)),
            (None, Some(_), _) if self.status.is_busy() => None,
            (None, Some(turn_end), _) => Some(turn_end),
            (None, None, asked) => asked.map(Moment::NeedsApproval),
        };
        if let Some(moment) = moment {
            cx.emit(ThreadModelEvent::Attention(moment));
        }
        cx.notify();
    }

    /// The option Helm picks for a request it allows without asking: what the
    /// policy allows a swarm agent, and any agent's use of the architecture
    /// tools. `None` means ask the human.
    fn policy_choice(&self, request: &PermissionRequest) -> Option<String> {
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
        if self.membership.is_none()
            && !(self.keeps_arch
                && kind == ToolKind::Other
                && helm_core::swarm::is_arch_tool(title))
        {
            return None;
        }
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
        // It may already show, if it was sent while the agent started.
        let shown = self.shown.take();
        let turn = shown.unwrap_or_else(|| {
            self.next_turn += 1;
            self.next_turn - 1
        });
        // An agent's own command has to come first in the prompt, so what Helm
        // has to say waits for the next one.
        let command = text.starts_with('/');
        // The transcript shows the prompt; the agent may also get context.
        let handoff = (!command)
            .then(|| self.handoff.take())
            .flatten()
            .filter(|_| self.has_history(Some(turn)));
        let mut for_agent = match handoff {
            Some(handoff) => {
                let from = match &handoff {
                    Handoff::From(agent) => Some(agent.as_str()),
                    Handoff::LostSession => None,
                };
                let window = AppState::global(cx).context_window(&self.harness.id);
                let budget = handoff::budget(window);
                let context = handoff::context(&self.transcript, from, turn, budget);
                format!("{context}{text}")
            }
            None => text.clone(),
        };
        if !command
            && std::mem::take(&mut self.preamble_due)
            && let Some(preamble) = &self.preamble
        {
            for_agent = format!("<helm-briefing>\n{preamble}\n</helm-briefing>\n\n{for_agent}");
        }
        if !command && std::mem::take(&mut self.arch_reminder) {
            for_agent = format!(
                "<helm-reminder>\n{}\n</helm-reminder>\n\n{for_agent}",
                helm_core::arch::REMINDER
            );
        }
        // Files the human mentioned go along as links; the transcript keeps
        // the text as typed.
        let files = if origin.is_human() {
            completions::mentioned_files(&self.root, &text)
        } else {
            Vec::new()
        };
        if shown.is_none() {
            self.apply(vec![ThreadEvent::UserPrompt { turn, text, origin }], cx);
        }
        if handle.prompt_with_files(turn, for_agent, files) {
            self.turn_started = Some(Instant::now());
            self.turn_started_ms = Some(now_ms());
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
        let mut events = vec![ThreadEvent::Notice {
            severity: NoticeSeverity::Error,
            text: message.clone(),
        }];
        events.extend(self.drop_unsent(StopReason::Error));
        self.queued.clear();
        self.apply(events, cx);
        self.set_status(ThreadStatus::Failed, cx);
        cx.emit(ThreadModelEvent::Attention(Moment::Failed(message)));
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
        self.reset_feed();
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
            self.show_next_prompt(cx);
            self.start(cx);
        }
        cx.emit(ThreadModelEvent::Transcript);
        cx.notify();
    }

    fn apply(&mut self, events: Vec<ThreadEvent>, cx: &mut Context<Self>) {
        if events.is_empty() {
            return;
        }
        let step = |transcript: &Transcript| {
            let at = helm_core::plan_step(&transcript.plan)?;
            Some((at, transcript.plan[at].content.clone()))
        };
        let before = events
            .iter()
            .any(|event| matches!(event, ThreadEvent::Plan { .. }))
            .then(|| step(&self.transcript));
        let changes: Vec<Change> = events
            .iter()
            .map(|event| self.transcript.apply(event))
            .filter(|change| *change != Change::None)
            .collect();
        if before.is_some_and(|before| before != step(&self.transcript)) {
            self.step_started = Some(Instant::now());
        }
        if let Some(feed) = &mut self.feed {
            events.iter().for_each(|event| feed.push(event));
        }
        if self.persisted
            && !self.deleted
            && let Some(store) = store(cx)
        {
            store.append_events(self.id, events);
        }
        if !changes.is_empty() {
            cx.emit(ThreadModelEvent::Transcript);
            cx.notify();
        }
    }

    /// What this thread's agent waits on the human for, as a paired phone
    /// sees it, oldest first.
    pub fn permission_infos(&self) -> Vec<PermissionInfo> {
        self.pending_requests()
            .into_iter()
            .map(|(request, _)| {
                let call = request
                    .tool_call_id
                    .as_deref()
                    .and_then(|id| self.transcript.tool_call(id));
                PermissionInfo {
                    thread: self.id,
                    title: self.display_title().to_string(),
                    harness: self.harness.name.clone(),
                    generation: self.agent_run,
                    digest: call.map(call_digest),
                    call: call.map(slim_call),
                    since: self
                        .permissions
                        .get(&request.request_id)
                        .map_or(0, |asked| asked.at_ms),
                    request,
                }
            })
            .collect()
    }

    /// When the turn under way started, in ms since 1970.
    pub fn turn_since(&self) -> Option<i64> {
        self.turn_started_ms.filter(|_| self.turn_started.is_some())
    }

    /// Whether the transcript is all here (see [`Self::ensure_loaded`]).
    pub fn is_loaded(&self) -> bool {
        self.loaded
    }

    /// The thread's latest events, kept from now on.
    pub fn feed(&mut self) -> &Feed {
        self.feed.get_or_insert_default()
    }

    /// Stops keeping events for paired phones.
    pub fn drop_feed(&mut self) {
        self.feed = None;
    }

    /// The transcript was replaced rather than added to.
    fn reset_feed(&mut self) {
        if let Some(feed) = &mut self.feed {
            feed.reset();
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

/// The ways to sign in to an agent that waits for it.
pub struct SignInOptions {
    /// Methods the agent signs in with itself (it may open a browser).
    pub agent: Vec<AuthChoice>,
    /// Methods that run the agent's own program in Helm's sign-in terminal.
    pub terminal: Vec<AuthChoice>,
    /// The agent's own login command, when it has no terminal method.
    pub login: Option<Vec<String>>,
    /// The environment variable an API key for the agent goes in.
    pub api_key: Option<String>,
}

/// What Helm adds to a session: its MCP server and briefing, for a swarm
/// agent or in a repository with an architecture map, Xcode's tools in an
/// Xcode project, and the saved API keys the agent may sign in with (returned
/// too, for its environment), with whether it keeps the map. The checks on
/// the folder and the credential store are read side by side, in the
/// background.
async fn session_setup(
    id: ThreadId,
    harness: &Harness,
    root: &Path,
    cx: &mut AsyncApp,
) -> (SessionSetup, Vec<(String, String)>, bool) {
    let arch = cx.update(|cx| AppState::global(cx).arch_tools()).then(|| {
        let root = root.to_path_buf();
        cx.background_executor()
            .spawn(async move { crate::arch::kept_by(&root) })
    });
    let keys = cx.update(|cx| app_state::api_keys(&harness.id, cx));
    let xcode = cx.update(|cx| AppState::global(cx).xcode_tools()).then(|| {
        let root = root.to_path_buf();
        cx.background_executor()
            .spawn(async move { xcode::tools_for(&root) })
    });
    let keys = keys.await;
    let arch = match arch {
        Some(arch) => arch.await,
        None => None,
    };
    let tracked = arch.is_some();
    // Asked for here, outside the thread's update, so the coordinator is free.
    let mut setup = cx
        .update(|cx| {
            let swarms = swarms::swarms(cx)?;
            Some(swarms.read(cx).session_setup(id, &harness.name, arch))
        })
        .unwrap_or_default();
    let keeps_arch = tracked && !setup.mcp_servers.is_empty();
    if let Some(xcode) = xcode
        && xcode.await
    {
        setup.mcp_servers.push(McpServerSpec {
            name: "xcode".into(),
            command: xcode::TOOLS_COMMAND.into(),
            args: xcode::TOOLS_ARGS
                .iter()
                .map(|arg| arg.to_string())
                .collect(),
            env: Vec::new(),
        });
    }
    setup.api_keys = keys.iter().map(|(variable, _)| variable.clone()).collect();
    (setup, keys, keeps_arch)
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

/// Names a request after its tool call when the agent sent it without a
/// title: the human has to see what they're asked about.
fn name_request(request: &mut PermissionRequest, transcript: &Transcript) {
    if !request.title.trim().is_empty() {
        return;
    }
    request.title = request
        .tool_call_id
        .as_deref()
        .and_then(|id| transcript.tool_call(id))
        .map(|call| call.title.trim())
        .filter(|title| !title.is_empty() && *title != helm_core::ToolCall::UNTITLED)
        .unwrap_or("Permission requested")
        .to_string();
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
    use super::{name_request, resolve_existing};
    use helm_core::{PermissionRequest, ThreadEvent, ToolCallPatch, ToolKind, Transcript};

    #[test]
    fn a_request_without_a_title_is_named_after_its_call() {
        let mut transcript = Transcript::new();
        for (id, title) in [("a", Some("mcp.github.delete_repo")), ("b", None)] {
            transcript.apply(&ThreadEvent::ToolCallUpdate(ToolCallPatch {
                id: id.into(),
                title: title.map(str::to_string),
                ..ToolCallPatch::default()
            }));
        }
        let named = |title: &str, call: &str| {
            let mut request = PermissionRequest {
                request_id: 1,
                tool_call_id: Some(call.into()),
                title: title.into(),
                tool_kind: ToolKind::Execute,
                options: Vec::new(),
            };
            name_request(&mut request, &transcript);
            request.title
        };
        assert_eq!(named("", "a"), "mcp.github.delete_repo");
        assert_eq!(named("Run it?", "a"), "Run it?");
        assert_eq!(named("", "b"), "Permission requested");
        assert_eq!(named(" ", "gone"), "Permission requested");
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
}
