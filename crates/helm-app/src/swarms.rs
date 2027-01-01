//! The swarm coordinator.
//!
//! `Swarms` owns every swarm's shared state (roster, task board, mailbox), the
//! MCP hub agents reach it through, and the Mailroom that delivers their
//! messages. Tool calls arrive on hub threads and are answered here, on the UI
//! thread, one at a time, so two agents racing for a task get one winner.
//!
//! The Mailroom never types into a running turn: mail waits until its
//! recipient is idle, then (after a short pause to batch what else arrives)
//! starts a turn whose prompt is a `<helm-messages>` block.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::{App, Context, Entity, EventEmitter, Global, Subscription, Task};
use helm_acp::{McpServerSpec, SessionSetup};
use helm_core::arch;
use helm_core::cto::Job;
use helm_core::swarm::{
    APP_TOOLS, AfterTurn, HELM, HUMAN, MergeDecision, MergeJob, MergeRequest, MergeResult,
    MessageKind, Offered, Recipient, Swarm, SwarmEffect, SwarmMessage, SwarmRole, SwarmState,
    ToolReply, WorkSnapshot, WorkerSetting, delivery_prompt, find_choice,
};
use helm_core::{ConfigChoice, ConfigOption, reasoning_setting};
use helm_core::{ProjectId, SwarmId, ThreadId, TurnOrigin};
use helm_mcp::{Backend, Caller, Hub, IssueSeat, Member};
use helm_store::{Store, now_ms};
use serde_json::Value;

use crate::app_state::AppState;
use crate::thread::{ThreadModel, ThreadModelEvent, ThreadStatus};

/// How long the Mailroom waits for more mail before starting a turn.
const BATCH_DELAY: Duration = Duration::from_millis(1500);

/// How a thread takes part in a swarm.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Membership {
    pub swarm: SwarmId,
    pub handle: String,
    pub role: SwarmRole,
}

/// Finds the coordinator from anywhere in the app.
pub struct SwarmsGlobal(pub Entity<Swarms>);

impl Global for SwarmsGlobal {}

pub fn swarms(cx: &App) -> Option<Entity<Swarms>> {
    cx.try_global::<SwarmsGlobal>()
        .map(|global| global.0.clone())
}

/// Something about swarms changed; views should redraw.
pub struct SwarmsChanged;

/// A lead started a worker: the workspace makes its worktree and thread,
/// then calls [`Swarms::worker_ready`].
pub struct WorkerWanted {
    pub swarm: SwarmId,
    pub handle: String,
}

/// A swarm was archived or deleted: the workspace drops its threads from
/// view.
pub struct SwarmRemoved {
    pub swarm: SwarmId,
    pub threads: Vec<ThreadId>,
}

/// The [`Merges`] key for combining a peer swarm's branches.
const COMBINE: &str = "*combine";

/// `harness_list`: each harness, whether it's ready, and the models it
/// offered when it last started; and what workers run on by default.
fn harness_list(swarm: &Swarm, cx: &App) -> String {
    let state = AppState::global(cx);
    let harnesses: Vec<Value> = state
        .harnesses()
        .iter()
        .map(|harness| {
            let ready = match state.availability(&harness.id) {
                None | Some(helm_harness::Availability::Ready) => "ready",
                Some(helm_harness::Availability::Installable { .. }) => "downloads on first use",
                Some(helm_harness::Availability::Missing { .. }) => "not installed",
            };
            let mut entry = serde_json::Map::new();
            entry.insert("id".into(), harness.id.clone().into());
            entry.insert("name".into(), harness.name.clone().into());
            entry.insert("status".into(), ready.into());
            if state.agent_settings(&harness.id).is_empty() {
                entry.insert(
                    "note".into(),
                    "Helm learns its models and reasoning levels the first time it runs; until \
                     then, leave model and reasoning out and it uses its defaults."
                        .into(),
                );
            }
            // Every reasoning level the harness offers, with names; each
            // model lists its own, where Helm knows them.
            let mut levels: Vec<ConfigChoice> = Vec::new();
            let mut add_levels = |setting: &ConfigOption| {
                for choice in setting.choices() {
                    if !levels.iter().any(|known| known.value == choice.value) {
                        levels.push(choice.clone());
                    }
                }
            };
            let default_reasoning = state.reasoning_setting(&harness.id);
            if let Some(setting) = default_reasoning {
                add_levels(setting);
            }
            if let Some(models) = state.model_setting(&harness.id) {
                let list: Vec<Value> = models
                    .choices()
                    .iter()
                    .map(|choice| {
                        let mut entry = choice_json(choice);
                        let learned = state.learned_settings(&harness.id, &choice.value);
                        if let Some(reasoning) = learned.as_deref().and_then(reasoning_setting) {
                            add_levels(reasoning);
                            let ids: Vec<&str> = reasoning
                                .choices()
                                .iter()
                                .map(|level| level.value.as_str())
                                .collect();
                            entry["reasoning_levels"] = serde_json::json!(ids);
                            entry["default_reasoning"] = reasoning.current_value().into();
                        }
                        entry
                    })
                    .collect();
                entry.insert("models".into(), list.into());
                entry.insert("default_model".into(), models.current_value().into());
            }
            if !levels.is_empty() {
                let list: Vec<Value> = levels.iter().map(choice_json).collect();
                entry.insert("reasoning_levels".into(), list.into());
                entry.insert(
                    "default_reasoning".into(),
                    default_reasoning
                        .and_then(ConfigOption::current_value)
                        .into(),
                );
            }
            Value::Object(entry)
        })
        .collect();
    let lead = swarm
        .lead()
        .map(|lead| lead.handle.clone())
        .unwrap_or_default();
    let defaults = swarm
        .worker_agent(&lead, &serde_json::json!({}))
        .map(|setup| {
            let mut defaults = serde_json::json!({
                "harness": setup.harness,
                "model": setup.model,
                "reasoning": setup.reasoning,
            });
            if swarm.workers_fixed() {
                defaults["note"] = "The human chose this for every worker; worker_spawn's \
                                    harness, model and reasoning don't apply."
                    .into();
            }
            defaults
        })
        .unwrap_or(Value::Null);
    serde_json::to_string_pretty(&serde_json::json!({
        "harnesses": harnesses,
        "worker_default": defaults,
    }))
    .unwrap_or_default()
}

/// A model or reasoning level for `harness_list`: id, name, and
/// description.
fn choice_json(choice: &ConfigChoice) -> Value {
    let mut entry = serde_json::json!({ "id": choice.value, "name": choice.name });
    if let Some(description) = &choice.description {
        entry["description"] = Value::String(description.clone());
    }
    entry
}

/// The longest diff `worker_diff` returns.
const MAX_DIFF_BYTES: usize = 64 * 1024;

/// Requests from hub threads, answered on the UI thread.
enum Request {
    Call {
        caller: Caller,
        tool: String,
        arguments: Value,
        reply: async_channel::Sender<ToolReply>,
    },
    Connected(Caller),
    Disconnected(Caller),
    /// An agent changed the architecture map at `home`.
    ArchChanged {
        thread: ThreadId,
        home: PathBuf,
        /// One it recorded, and whether it's the human's own.
        decision: Option<(String, bool)>,
    },
}

struct AppBackend {
    requests: async_channel::Sender<Request>,
}

impl Backend for AppBackend {
    fn call(&self, caller: &Caller, tool: &str, arguments: Value) -> ToolReply {
        // These only touch files, so they're done here, off the UI thread.
        if arch::TOOL_NAMES.contains(&tool)
            && let Some(home) = &caller.arch
        {
            let called = helm_arch::call(home, &caller.agent, tool, &arguments);
            if called.changed {
                let _ = self.requests.try_send(Request::ArchChanged {
                    thread: caller.thread,
                    home: home.clone(),
                    decision: called.decision,
                });
            }
            return called.reply;
        }
        let (reply, answer) = async_channel::bounded(1);
        let request = Request::Call {
            caller: caller.clone(),
            tool: tool.to_string(),
            arguments,
            reply,
        };
        let gone = ToolReply {
            is_error: true,
            text: "Helm is shutting down.".into(),
        };
        if self.requests.send_blocking(request).is_err() {
            return gone;
        }
        answer.recv_blocking().unwrap_or(gone)
    }

    fn connected(&self, caller: &Caller) {
        let _ = self.requests.try_send(Request::Connected(caller.clone()));
    }

    fn disconnected(&self, caller: &Caller) {
        let _ = self
            .requests
            .try_send(Request::Disconnected(caller.clone()));
    }
}

struct Entry {
    swarm: Swarm,
    threads: HashMap<ThreadId, Entity<ThreadModel>>,
    /// Each message's pending count when last saved, to save only changes.
    saved: HashMap<u64, usize>,
}

impl Entry {
    fn thread_for(&self, handle: &str) -> Option<Entity<ThreadModel>> {
        let agent = self.swarm.agent(handle)?;
        self.threads.get(&agent.thread).cloned()
    }
}

pub struct Swarms {
    entries: Vec<Entry>,
    hub: Option<Hub>,
    /// Why the hub couldn't start, shown to the human.
    pub hub_error: Option<String>,
    /// Threads whose MCP connection to the hub is open.
    attached: HashSet<ThreadId>,
    deliveries: HashMap<(SwarmId, String), Task<()>>,
    /// The outcome of the human's last action on each swarm (a merge, a
    /// clean-up), shown in its panel.
    pub notices: HashMap<SwarmId, String>,
    merges: Merges,
    /// Workers whose worktree and thread are being made.
    spawning: HashSet<(SwarmId, String)>,
    /// Git work in flight.
    _jobs: Vec<Task<()>>,
    _requests: Task<()>,
    _subscriptions: Vec<Subscription>,
}

/// Where a lead waiting on a merge hears how it went.
type MergeReply = async_channel::Sender<ToolReply>;

/// The merges Helm has taken on. A swarm's merges share its integration
/// worktree, so they run one after another, and a worker has at most one
/// here: asking again while it runs or waits doesn't merge twice.
#[derive(Default)]
struct Merges {
    /// Running now, by swarm and worker, each with the lead's calls waiting
    /// on its result.
    running: HashMap<(SwarmId, String), Vec<MergeReply>>,
    /// Waiting for the one running in their swarm, oldest first.
    queued: HashMap<SwarmId, VecDeque<(MergeJob, Vec<MergeReply>)>>,
}

impl Merges {
    fn is_running(&self, swarm: SwarmId, handle: &str) -> bool {
        self.running.contains_key(&(swarm, handle.to_string()))
    }

    /// Whether this worker's merge is running or queued.
    fn contains(&self, swarm: SwarmId, handle: &str) -> bool {
        self.is_running(swarm, handle)
            || self
                .queued
                .get(&swarm)
                .is_some_and(|queued| queued.iter().any(|(job, _)| job.handle == handle))
    }

    /// Takes on a merge, and returns it if it should run now; otherwise it
    /// waits its turn. If the worker already has one, there's nothing more
    /// to run: `reply` gets that one's result.
    fn add(
        &mut self,
        swarm: SwarmId,
        job: MergeJob,
        reply: Option<MergeReply>,
    ) -> Option<MergeJob> {
        let key = (swarm, job.handle.clone());
        if let Some(replies) = self.running.get_mut(&key) {
            replies.extend(reply);
            return None;
        }
        let busy = self.running.keys().any(|(id, _)| *id == swarm);
        let queued = self.queued.entry(swarm).or_default();
        if let Some((_, replies)) = queued.iter_mut().find(|(job, _)| job.handle == key.1) {
            replies.extend(reply);
            return None;
        }
        let replies = Vec::from_iter(reply);
        if busy {
            queued.push_back((job, replies));
            return None;
        }
        self.running.insert(key, replies);
        Some(job)
    }

    /// A merge ended: the lead's calls waiting on its result.
    fn finish(&mut self, swarm: SwarmId, handle: &str) -> Vec<MergeReply> {
        self.running
            .remove(&(swarm, handle.to_string()))
            .unwrap_or_default()
    }

    /// The merge to run once a swarm's last one ended, if one waited.
    fn next(&mut self, swarm: SwarmId) -> Option<MergeJob> {
        let (job, replies) = self.queued.get_mut(&swarm)?.pop_front()?;
        self.running.insert((swarm, job.handle.clone()), replies);
        Some(job)
    }

    /// Calls off a queued merge: the lead's calls that waited on it. One
    /// that's running goes on.
    fn cancel(&mut self, swarm: SwarmId, handle: &str) -> Vec<MergeReply> {
        let Some(queued) = self.queued.get_mut(&swarm) else {
            return Vec::new();
        };
        queued
            .iter()
            .position(|(job, _)| job.handle == handle)
            .and_then(|at| queued.remove(at))
            .map(|(_, replies)| replies)
            .unwrap_or_default()
    }

    /// Drops a removed swarm's merges.
    fn forget(&mut self, swarm: SwarmId) {
        self.running.retain(|(id, _), _| *id != swarm);
        self.queued.remove(&swarm);
    }
}

impl EventEmitter<SwarmsChanged> for Swarms {}
impl EventEmitter<WorkerWanted> for Swarms {}
impl EventEmitter<SwarmRemoved> for Swarms {}

impl Swarms {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let (requests, incoming) = async_channel::unbounded();
        let (hub, hub_error) = match Hub::start(Arc::new(AppBackend { requests })) {
            Ok(hub) => (Some(hub), None),
            Err(error) => {
                tracing::error!(%error, "could not start the swarm MCP hub");
                (
                    None,
                    Some(format!("Helm couldn't open its swarm socket: {error}")),
                )
            }
        };
        if let Some(hub) = hub.clone() {
            cx.on_app_quit(move |_, _| {
                hub.shutdown();
                async {}
            })
            .detach();
        }
        let requests = cx.spawn(async move |this, cx| {
            while let Ok(request) = incoming.recv().await {
                if this
                    .update(cx, |this, cx| this.handle_request(request, cx))
                    .is_err()
                {
                    break;
                }
            }
        });
        Self {
            entries: Vec::new(),
            hub,
            hub_error,
            attached: HashSet::new(),
            deliveries: HashMap::new(),
            notices: HashMap::new(),
            merges: Merges::default(),
            spawning: HashSet::new(),
            _jobs: Vec::new(),
            _requests: requests,
            _subscriptions: Vec::new(),
        }
    }

    /// Swarms saved in an earlier run. Running ones come back paused: nothing
    /// starts on its own after a restart.
    pub fn restore(&mut self, swarms: Vec<Swarm>, cx: &mut Context<Self>) {
        for mut swarm in swarms {
            let saved = swarm
                .mail
                .messages
                .iter()
                .map(|message| (message.seq, message.pending.len()))
                .collect();
            if swarm.state == SwarmState::Running {
                swarm.pause(
                    "Helm restarted. Resume the swarm when you're ready.",
                    now_ms(),
                );
            }
            self.entries.push(Entry {
                swarm,
                threads: HashMap::new(),
                saved,
            });
        }
        cx.notify();
    }

    /// Adds a new swarm with its agents' threads.
    pub fn create(
        &mut self,
        swarm: Swarm,
        threads: &[Entity<ThreadModel>],
        cx: &mut Context<Self>,
    ) {
        let id = swarm.id;
        self.entries.push(Entry {
            swarm,
            threads: HashMap::new(),
            saved: HashMap::new(),
        });
        for thread in threads {
            self.attach_thread(thread, cx);
        }
        if let Some(index) = self.index(id) {
            self.persist(index, cx);
        }
        cx.emit(SwarmsChanged);
        cx.notify();
    }

    /// Connects a thread to its swarm (new or restored). Returns how it
    /// takes part, or `None` for a solo thread.
    pub fn attach_thread(
        &mut self,
        thread: &Entity<ThreadModel>,
        cx: &mut Context<Self>,
    ) -> Option<Membership> {
        let id = thread.read(cx).id;
        let entry = self
            .entries
            .iter_mut()
            .find(|entry| entry.swarm.agent_by_thread(id).is_some())?;
        let agent = entry.swarm.agent_by_thread(id)?;
        let membership = Membership {
            swarm: entry.swarm.id,
            handle: agent.handle.clone(),
            role: agent.role,
        };
        if entry.threads.insert(id, thread.clone()).is_none() {
            self._subscriptions.push(cx.subscribe(
                thread,
                |this, thread, event: &ThreadModelEvent, cx| {
                    if matches!(event, ThreadModelEvent::Status) {
                        this.thread_changed(&thread, cx);
                    }
                },
            ));
        }
        Some(membership)
    }

    pub fn all(&self) -> impl Iterator<Item = &Swarm> {
        self.entries.iter().map(|entry| &entry.swarm)
    }

    pub fn in_project(&self, project: ProjectId) -> Vec<&Swarm> {
        self.all()
            .filter(|swarm| swarm.project == project)
            .collect()
    }

    pub fn get(&self, id: SwarmId) -> Option<&Swarm> {
        self.all().find(|swarm| swarm.id == id)
    }

    pub fn thread(&self, swarm: SwarmId, handle: &str) -> Option<Entity<ThreadModel>> {
        self.entries
            .iter()
            .find(|entry| entry.swarm.id == swarm)?
            .thread_for(handle)
    }

    pub fn is_attached(&self, thread: ThreadId) -> bool {
        self.attached.contains(&thread)
    }

    /// Helm's MCP server and briefing for a thread's next session: for its
    /// place in a swarm, the board's issue it works on, for keeping the
    /// architecture of the checkout at `arch`, or more than one, or for a run
    /// of the CTO's. Each call issues a fresh token and retires the old one.
    pub fn session_setup(
        &self,
        thread: ThreadId,
        agent_name: &str,
        arch: Option<PathBuf>,
        issue: Option<(IssueSeat, String)>,
        cto: Option<(Job, String)>,
    ) -> SessionSetup {
        let mut briefing = Vec::new();
        let member = self.all().find_map(|swarm| {
            let agent = swarm.agent_by_thread(thread)?;
            briefing.push(swarm.briefing(&agent.handle));
            Some(Member {
                swarm: swarm.id,
                handle: agent.handle.clone(),
                role: agent.role,
            })
        });
        let issue = issue.map(|(seat, text)| {
            briefing.push(text);
            seat
        });
        let cto = cto.map(|(job, text)| {
            briefing.push(text);
            job
        });
        if arch.is_some() {
            briefing.push(arch::BRIEFING.into());
            match member.as_ref().map(|member| member.role) {
                Some(SwarmRole::Lead) => briefing.push(arch::BRIEFING_LEAD.into()),
                Some(_) => briefing.push(arch::BRIEFING_MEMBER.into()),
                None if issue.is_some() => briefing.push(arch::BRIEFING_ISSUE.into()),
                None => {}
            }
        }
        if briefing.is_empty() {
            return SessionSetup::default();
        }
        let mut setup = SessionSetup {
            system_prompt: Some(briefing.join("\n\n")),
            ..SessionSetup::default()
        };
        if let Some(hub) = &self.hub
            && let Ok(command) = std::env::current_exe()
        {
            let caller = Caller {
                thread,
                agent: agent_name.to_string(),
                arch,
                member,
                issue,
                cto,
            };
            match hub.register(caller) {
                Ok(token) => setup.mcp_servers.push(McpServerSpec {
                    name: helm_mcp::SERVER_NAME.into(),
                    command,
                    args: vec!["mcp-bridge".into()],
                    env: vec![
                        (helm_mcp::SOCKET_ENV.into(), hub.socket().into()),
                        (helm_mcp::TOKEN_ENV.into(), token),
                    ],
                }),
                Err(error) => tracing::error!(%error, "could not issue an MCP token"),
            }
        }
        setup
    }

    /// Stops answering a thread's agent: the thread is gone.
    pub fn forget(&self, thread: ThreadId) {
        if let Some(hub) = &self.hub {
            hub.revoke(thread);
        }
    }

    /// Messages agents wrote to the human that are still unread, oldest first.
    pub fn human_inbox(&self) -> Vec<(SwarmId, SwarmMessage)> {
        let mut inbox: Vec<(SwarmId, SwarmMessage)> = self
            .entries
            .iter()
            .flat_map(|entry| {
                entry
                    .swarm
                    .mail
                    .pending_for(HUMAN)
                    .into_iter()
                    .map(|message| (entry.swarm.id, message.clone()))
            })
            .collect();
        inbox.sort_by_key(|(_, message)| message.at);
        inbox
    }

    /// Paused swarms, with why.
    pub fn paused(&self) -> Vec<(SwarmId, String, String)> {
        self.all()
            .filter(|swarm| swarm.state == SwarmState::Paused)
            .map(|swarm| {
                (
                    swarm.id,
                    swarm.title.clone(),
                    swarm.paused_reason.clone().unwrap_or_default(),
                )
            })
            .collect()
    }

    pub fn dismiss_human_message(&mut self, swarm: SwarmId, seq: u64, cx: &mut Context<Self>) {
        let Some(index) = self.index(swarm) else {
            return;
        };
        if let Some(message) = self.entries[index]
            .swarm
            .mail
            .messages
            .iter_mut()
            .find(|message| message.seq == seq)
        {
            message.pending.retain(|pending| pending != HUMAN);
        }
        self.persist(index, cx);
        cx.emit(SwarmsChanged);
        cx.notify();
    }

    /// The human writes to an agent, or to everyone in the swarm.
    pub fn send_from_human(
        &mut self,
        swarm: SwarmId,
        to: Recipient,
        body: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let index = self.index(swarm).ok_or("That swarm is gone.")?;
        let (_, effects) =
            self.entries[index]
                .swarm
                .send(HUMAN, to, body, MessageKind::Message, now_ms())?;
        self.persist(index, cx);
        self.apply_effects(index, effects, cx);
        Ok(())
    }

    pub fn resume(&mut self, swarm: SwarmId, cx: &mut Context<Self>) {
        let Some(index) = self.index(swarm) else {
            return;
        };
        self.entries[index].swarm.resume(now_ms());
        // Workers whose start a quit cut off (no thread yet) start now.
        let unstarted: Vec<String> = {
            let entry = &self.entries[index];
            entry
                .swarm
                .workers()
                .filter(|worker| worker.phase == helm_core::swarm::AgentPhase::Active)
                .filter(|worker| !entry.threads.contains_key(&worker.thread))
                .map(|worker| worker.handle.clone())
                .collect()
        };
        for handle in unstarted {
            self.want_worker(swarm, handle, cx);
        }
        // Agents stopped mid-task (by the pause or a restart) pick it back up.
        let idle = self.idle_handles(index, cx);
        self.entries[index]
            .swarm
            .remind_idle_owners(&idle, now_ms());
        self.persist(index, cx);
        // Deliver whatever waited, and tell idle agents what's ready.
        for handle in self.entries[index].swarm.mail.waiting_handles() {
            self.schedule_delivery(swarm, handle, cx);
        }
        self.run_waiting_merges(index, cx);
        self.nudge(index, cx);
        cx.emit(SwarmsChanged);
        cx.notify();
    }

    pub fn pause(&mut self, swarm: SwarmId, cx: &mut Context<Self>) {
        let Some(index) = self.index(swarm) else {
            return;
        };
        self.entries[index].swarm.pause("Paused by you.", now_ms());
        self.deliveries.retain(|(id, _), _| *id != swarm);
        self.persist(index, cx);
        cx.emit(SwarmsChanged);
        cx.notify();
    }

    /// Starts a new mesh swarm: its first agent plans the board.
    pub fn kickoff(&mut self, swarm: SwarmId, cx: &mut Context<Self>) {
        let Some(index) = self.index(swarm) else {
            return;
        };
        let entry = &self.entries[index];
        let Some(first) = entry.swarm.agents.first() else {
            return;
        };
        let prompt = entry.swarm.kickoff();
        if let Some(thread) = entry.thread_for(&first.handle) {
            thread.update(cx, |thread, cx| {
                thread.send_with_origin(prompt, TurnOrigin::System, cx)
            });
        }
    }

    /// A worker's worktree and thread exist: attach it and start it on its
    /// brief.
    pub fn worker_ready(
        &mut self,
        swarm: SwarmId,
        handle: &str,
        thread: &Entity<ThreadModel>,
        worktree: Option<(PathBuf, String)>,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.index(swarm) else {
            return;
        };
        if let Some((path, branch)) = worktree
            && let Some(agent) = self.entries[index]
                .swarm
                .agents
                .iter_mut()
                .find(|agent| agent.handle == handle)
        {
            agent.worktree = Some(path);
            agent.branch = Some(branch);
        }
        self.spawning.remove(&(swarm, handle.to_string()));
        self.attach_thread(thread, cx);
        self.persist(index, cx);
        if let Some(brief) = self.entries[index].swarm.worker_brief(handle) {
            thread.update(cx, |thread, cx| {
                thread.persist(cx);
                thread.send_with_origin(brief, TurnOrigin::System, cx);
            });
        }
        cx.emit(SwarmsChanged);
        cx.notify();
    }

    /// Asks the workspace to make a worker's worktree and thread, once.
    fn want_worker(&mut self, swarm: SwarmId, handle: String, cx: &mut Context<Self>) {
        if self.spawning.insert((swarm, handle.clone())) {
            cx.emit(WorkerWanted { swarm, handle });
        }
    }

    /// Merges waiting for the human, oldest first.
    pub fn merge_requests(&self) -> Vec<(SwarmId, MergeRequest)> {
        let mut requests: Vec<(SwarmId, MergeRequest)> = self
            .all()
            .flat_map(|swarm| {
                swarm
                    .pending_merges()
                    .into_iter()
                    .map(|request| (swarm.id, request.clone()))
            })
            .collect();
        requests.sort_by_key(|(_, request)| (request.requested_at, request.task));
        requests
    }

    /// Whether a merge for this worker is running, or waits only for another
    /// merge in its swarm to end.
    pub fn is_merging(&self, swarm: SwarmId, handle: &str) -> bool {
        self.merges.contains(swarm, handle)
    }

    /// Whether this worker's merge has started, so it's too late to decline.
    pub fn merge_started(&self, swarm: SwarmId, handle: &str) -> bool {
        self.merges.is_running(swarm, handle)
    }

    /// Where a merge that waits for the human comes from and goes.
    pub fn merge_place(&self, swarm: SwarmId, handle: &str) -> Option<MergePlace> {
        let swarm = self.get(swarm)?;
        let worker = swarm.agent(handle)?;
        Some(MergePlace {
            branch: worker.branch.clone()?,
            worker: worker.worktree.clone(),
            integration: swarm.integration.as_ref()?.worktree.clone(),
        })
    }

    /// The human approves a merge the lead asked for: with `reviewed`, only
    /// if the worker's changes are still those.
    pub fn approve_merge(
        &mut self,
        swarm: SwarmId,
        handle: &str,
        reviewed: Option<WorkSnapshot>,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.index(swarm) else {
            return;
        };
        if self.is_merging(swarm, handle) {
            return;
        }
        let Some(mut job) = self.entries[index].swarm.approve_merge(handle) else {
            return;
        };
        if self.worker_busy(index, handle, cx) {
            if self.entries[index]
                .swarm
                .approve_after_turn(handle, reviewed, now_ms())
            {
                self.notices.insert(
                    swarm,
                    format!("@{handle} is still finishing its turn. Helm merges when it ends."),
                );
                self.persist(index, cx);
            }
            cx.notify();
            return;
        }
        job.reviewed = reviewed;
        self.run_merge(index, job, None, cx);
    }

    /// The human declines a merge the lead asked for. If they had approved it
    /// and it's still queued, it's called off; one that has started goes on.
    pub fn decline_merge(&mut self, swarm: SwarmId, handle: &str, cx: &mut Context<Self>) {
        let Some(index) = self.index(swarm) else {
            return;
        };
        if self.merge_started(swarm, handle) {
            return;
        }
        self.call_off_merge(swarm, handle);
        let effects = self.entries[index].swarm.decline_merge(handle, now_ms());
        self.persist(index, cx);
        self.apply_effects(index, effects, cx);
        cx.emit(SwarmsChanged);
        cx.notify();
    }

    /// Drops a worker's queued merge, whose request was taken back.
    fn call_off_merge(&mut self, swarm: SwarmId, handle: &str) {
        for reply in self.merges.cancel(swarm, handle) {
            let _ = reply.try_send(ToolReply::error(format!(
                "@{handle}'s merge was called off before it ran, so nothing was merged."
            )));
        }
    }

    /// The human finishes a swarm: its agents stop and nothing new starts.
    pub fn finish(&mut self, swarm: SwarmId, cx: &mut Context<Self>) {
        let Some(index) = self.index(swarm) else {
            return;
        };
        let effects = self.entries[index].swarm.finish_now(now_ms());
        self.deliveries.retain(|(id, _), _| *id != swarm);
        self.spawning.retain(|(id, _)| *id != swarm);
        self.persist(index, cx);
        self.apply_effects(index, effects, cx);
        cx.emit(SwarmsChanged);
        cx.notify();
    }

    pub fn is_combining(&self, swarm: SwarmId) -> bool {
        self.merges.is_running(swarm, COMBINE)
    }

    /// Merges each peer's branch into a finished peer swarm's integration
    /// branch, committing what a peer left uncommitted first.
    pub fn combine(&mut self, swarm: SwarmId, cx: &mut Context<Self>) {
        let Some(index) = self.index(swarm) else {
            return;
        };
        let entry = &self.entries[index];
        let Some(integration) = entry.swarm.integration.clone() else {
            return;
        };
        let plan: Vec<(helm_core::swarm::PeerMerge, Option<PathBuf>)> = entry
            .swarm
            .combine_plan()
            .into_iter()
            .map(|merge| {
                let worktree = entry
                    .swarm
                    .agent(&merge.handle)
                    .and_then(|agent| agent.worktree.clone());
                (merge, worktree)
            })
            .collect();
        if plan.is_empty() || self.is_combining(swarm) {
            return;
        }
        self.merges
            .running
            .insert((swarm, COMBINE.to_string()), Vec::new());
        cx.notify();
        let task = cx.spawn(async move |this, cx| {
            let results = {
                let plan = plan.clone();
                cx.background_executor()
                    .spawn(async move {
                        combine_peers(&integration.worktree, &plan, helm_git::Repo::discover)
                    })
                    .await
            };
            let _ = this.update(cx, |this, cx| {
                this.merges.finish(swarm, COMBINE);
                let Some(index) = this.index(swarm) else {
                    return;
                };
                let now = now_ms();
                let said: Vec<String> = plan
                    .iter()
                    .zip(&results)
                    .map(|((merge, _), result)| {
                        this.entries[index]
                            .swarm
                            .record_peer_merge(merge, result, now)
                    })
                    .collect();
                let mut notice = said.join(" ");
                if this.entries[index].swarm.combined() {
                    notice.push_str(
                        " Every branch is combined; merge it into your branch when you're ready.",
                    );
                }
                this.notices.insert(swarm, notice);
                this.persist(index, cx);
                cx.emit(SwarmsChanged);
                cx.notify();
            });
        });
        self._jobs.push(task);
    }

    /// Hides a swarm and its agents' threads, keeping their history. Its
    /// worktrees and branches are left alone.
    pub fn archive(&mut self, swarm: SwarmId, cx: &mut Context<Self>) {
        self.remove(swarm, false, cx);
    }

    /// Deletes a swarm for good: its agents stop, and the swarm, its
    /// threads and their histories leave Helm. Its worktrees and branches
    /// stay on disk.
    pub fn delete(&mut self, swarm: SwarmId, cx: &mut Context<Self>) {
        self.remove(swarm, true, cx);
    }

    fn remove(&mut self, swarm: SwarmId, delete: bool, cx: &mut Context<Self>) {
        let Some(index) = self.index(swarm) else {
            return;
        };
        let entry = self.entries.remove(index);
        for thread in entry.threads.values() {
            let id = thread.read(cx).id;
            if let Some(hub) = &self.hub {
                hub.revoke(id);
            }
            // Deleting also stops later events and saves from writing the
            // thread back.
            thread.update(cx, |thread, cx| {
                if delete {
                    thread.delete(cx)
                } else {
                    thread.stop(cx)
                }
            });
            self.attached.remove(&id);
        }
        self.deliveries.retain(|(id, _), _| *id != swarm);
        self.spawning.retain(|(id, _)| *id != swarm);
        self.merges.forget(swarm);
        self.notices.remove(&swarm);
        if let Some(store) = store(cx) {
            if delete {
                store.delete_swarm(swarm);
            } else {
                store.archive_swarm(swarm);
            }
        }
        let threads = entry
            .swarm
            .agents
            .iter()
            .map(|agent| agent.thread)
            .collect();
        cx.emit(SwarmRemoved { swarm, threads });
        cx.emit(SwarmsChanged);
        cx.notify();
    }

    /// Merges the swarm's integration branch into the human's checkout.
    pub fn merge_into_base(&mut self, swarm: SwarmId, cx: &mut Context<Self>) {
        let Some(swarm_data) = self.get(swarm) else {
            return;
        };
        let Some(integration) = swarm_data.integration.clone() else {
            return;
        };
        let message = format!("Merge swarm: {}", swarm_data.title);
        let task = cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_executor()
                .spawn(async move {
                    let lead = helm_git::Repo::discover(&integration.worktree)
                        .ok_or("The lead's worktree is missing.".to_string())?;
                    let root = lead.main_worktree().map_err(|error| error.to_string())?;
                    let main = helm_git::Repo::discover(&root)
                        .ok_or("Your checkout is missing.".to_string())?;
                    merge_into_checkout(&main, &integration, &message)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.notices
                    .insert(swarm, outcome.unwrap_or_else(|error| error));
                cx.notify();
            });
        });
        self._jobs.push(task);
    }

    /// Stops the swarm's agents and removes its worktrees. Branches stay.
    pub fn remove_worktrees(&mut self, swarm: SwarmId, cx: &mut Context<Self>) {
        let Some(index) = self.index(swarm) else {
            return;
        };
        for thread in self.entries[index].threads.values() {
            thread.update(cx, |thread, cx| thread.stop(cx));
        }
        let swarm_data = &self.entries[index].swarm;
        let mut paths: Vec<PathBuf> = swarm_data
            .agents
            .iter()
            .filter_map(|agent| agent.worktree.clone())
            .collect();
        if let Some(integration) = &swarm_data.integration
            && !paths.contains(&integration.worktree)
        {
            paths.push(integration.worktree.clone());
        }
        let task = cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let mut kept = Vec::new();
                    let mut removed = 0;
                    for path in &paths {
                        let main = helm_git::Repo::discover(path)
                            .and_then(|repo| repo.main_worktree().ok())
                            .and_then(|root| helm_git::Repo::discover(&root));
                        match main.map(|main| main.remove_worktree(path, false)) {
                            Some(Ok(())) => removed += 1,
                            Some(Err(error)) => kept.push(format!("{} ({error})", path.display())),
                            None => {}
                        }
                    }
                    if kept.is_empty() {
                        format!("Removed {removed} worktrees. The branches are still there.")
                    } else {
                        format!(
                            "Removed {removed} worktrees. Kept these, which have uncommitted work: {}",
                            kept.join("; ")
                        )
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.notices.insert(swarm, result);
                cx.notify();
            });
        });
        self._jobs.push(task);
    }

    fn worker_busy(&self, index: usize, handle: &str, cx: &App) -> bool {
        self.entries[index]
            .thread_for(handle)
            .is_some_and(|thread| thread.read(cx).status.is_busy())
    }

    /// Checks the model and reasoning level a lead asked a new worker to run
    /// on against the ones its harness offers, and puts their ids in
    /// `arguments`. The swarm itself explains arguments of the wrong type.
    fn check_choices(
        &self,
        index: usize,
        lead: &str,
        arguments: &mut Value,
        cx: &App,
    ) -> Result<(), String> {
        let swarm = &self.entries[index].swarm;
        // What the human chose for every worker applies whatever the lead
        // asked, so there's nothing of the lead's to check.
        if swarm.workers_fixed() {
            return Ok(());
        }
        let Ok(setup) = swarm.worker_agent(lead, arguments) else {
            return Ok(());
        };
        let state = AppState::global(cx);
        let name = state.harness_name(&setup.harness);
        // The model first: the reasoning levels on offer depend on it.
        let mut model = setup.model.clone();
        for setting in [WorkerSetting::Model, WorkerSetting::Reasoning] {
            // Only what the lead asked for: the swarm's defaults came from
            // the sheet's own lists.
            let Some(asked) = arguments
                .get(setting.key())
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|asked| !asked.is_empty())
                .map(str::to_string)
            else {
                continue;
            };
            let (found, label) = match setting {
                WorkerSetting::Model => {
                    (state.model_setting(&setup.harness).cloned(), name.clone())
                }
                WorkerSetting::Reasoning => {
                    let found = state.reasoning_for_model(&setup.harness, model.as_deref());
                    // Names the model when the levels are that model's own.
                    let with = model.as_deref().and_then(|model| {
                        state.learned_settings(&setup.harness, model)?;
                        Some(state.model_setting(&setup.harness)?.choice_label(model))
                    });
                    let label =
                        with.map_or_else(|| name.clone(), |model| format!("{name} with {model}"));
                    (found, label)
                }
            };
            let offered = match &found {
                Some(found) => Offered::Choices(found.choices()),
                None if state.agent_settings(&setup.harness).is_empty() => Offered::Unknown,
                None => Offered::Nothing,
            };
            let value = find_choice(setting, &asked, &label, offered)?;
            if setting == WorkerSetting::Model {
                model = Some(value.clone());
            }
            if let Some(arguments) = arguments.as_object_mut() {
                arguments.insert(setting.key().into(), Value::String(value));
            }
        }
        Ok(())
    }

    /// Lead tools that need git or the harness list.
    fn app_tool(
        &mut self,
        index: usize,
        tool: &str,
        arguments: &Value,
        reply: async_channel::Sender<ToolReply>,
        cx: &mut Context<Self>,
    ) {
        let answer = |text: String, is_error: bool| ToolReply { is_error, text };
        match tool {
            "harness_list" => {
                let text = harness_list(&self.entries[index].swarm, cx);
                let _ = reply.try_send(answer(text, false));
            }
            "worker_diff" => {
                let handle = arguments
                    .get("worker")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .trim_start_matches('@')
                    .to_string();
                let swarm = &self.entries[index].swarm;
                let worker = swarm
                    .agent(&handle)
                    .filter(|agent| agent.role == SwarmRole::Worker);
                let Some(worker) = worker else {
                    let _ = reply.try_send(answer(
                        format!("There's no worker called \"{handle}\"."),
                        true,
                    ));
                    return;
                };
                let (Some(integration), Some(branch), Some(worktree)) = (
                    swarm.integration.clone(),
                    worker.branch.clone(),
                    worker.worktree.clone(),
                ) else {
                    let _ = reply.try_send(answer(
                        format!("This swarm doesn't use worktrees: @{handle}'s changes are in the shared folder."),
                        false,
                    ));
                    return;
                };
                let task = cx.background_executor().spawn(async move {
                    let text = worker_diff(
                        &integration.worktree,
                        &integration.branch,
                        &branch,
                        &worktree,
                    );
                    let _ = reply.send(answer(text, false)).await;
                });
                self._jobs.push(cx.spawn(async move |_, _| task.await));
            }
            "worker_merge" => {
                let handle = arguments
                    .get("worker")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .trim_start_matches('@')
                    .to_string();
                let squash = arguments
                    .get("squash")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                // A worker still finishing its turn is merged when the turn
                // ends, and the lead is told then. One already being merged
                // has nothing to wait for: this call gets that merge's result.
                let busy = self.worker_busy(index, &handle, cx)
                    && !self.is_merging(self.entries[index].swarm.id, &handle);
                let decision =
                    self.entries[index]
                        .swarm
                        .request_merge(&handle, squash, busy, now_ms());
                match decision {
                    Err(error) => {
                        let _ = reply.try_send(answer(error, true));
                    }
                    Ok(MergeDecision::AfterTurn(text)) => {
                        let _ = reply.try_send(answer(text, false));
                        self.persist(index, cx);
                        cx.notify();
                    }
                    Ok(MergeDecision::AwaitingHuman) => {
                        let _ = reply.try_send(answer(
                            format!(
                                "Asked the human to approve merging @{handle}. Helm tells you \
                                 when it's merged; you can work on other things meanwhile."
                            ),
                            false,
                        ));
                        self.persist(index, cx);
                        cx.emit(SwarmsChanged);
                        cx.notify();
                    }
                    Ok(MergeDecision::Accepted(text, effects)) => {
                        let _ = reply.try_send(answer(text, false));
                        self.persist(index, cx);
                        self.apply_effects(index, effects, cx);
                        cx.emit(SwarmsChanged);
                        cx.notify();
                    }
                    Ok(MergeDecision::Now(job)) => self.run_merge(index, job, Some(reply), cx),
                }
            }
            _ => {
                let _ = reply.try_send(answer(format!("There's no tool called {tool}."), true));
            }
        }
    }

    /// Runs a merge, or queues it behind the one running in its swarm. With
    /// `reply`, the lead is waiting on the result; without, the human
    /// approved it and the lead gets a message.
    fn run_merge(
        &mut self,
        index: usize,
        job: MergeJob,
        reply: Option<MergeReply>,
        cx: &mut Context<Self>,
    ) {
        let swarm = self.entries[index].swarm.id;
        if let Some(job) = self.merges.add(swarm, job, reply) {
            self.start_merge(index, job, cx);
        }
        // A queued merge shows as busy too.
        cx.notify();
    }

    /// Merges off the UI thread, then starts the swarm's next queued merge.
    fn start_merge(&mut self, index: usize, job: MergeJob, cx: &mut Context<Self>) {
        let swarm = &self.entries[index].swarm;
        let swarm_id = swarm.id;
        let integration = swarm
            .integration
            .as_ref()
            .map(|integration| integration.worktree.clone());
        let worker = swarm
            .agent(&job.handle)
            .and_then(|agent| agent.worktree.clone());
        let task = cx.spawn(async move |this, cx| {
            let result = {
                let job = job.clone();
                cx.background_executor()
                    .spawn(async move {
                        merge_worker(
                            &job,
                            worker.as_deref(),
                            integration.as_deref(),
                            helm_git::Repo::discover,
                        )
                    })
                    .await
            };
            let _ = this.update(cx, |this, cx| {
                let replies = this.merges.finish(swarm_id, &job.handle);
                let Some(index) = this.index(swarm_id) else {
                    return;
                };
                let tell_lead = replies.is_empty();
                let (text, effects) =
                    this.entries[index]
                        .swarm
                        .finish_merge(&job, &result, tell_lead, now_ms());
                let failed = !matches!(result, MergeResult::Merged { .. } | MergeResult::UpToDate);
                for reply in replies {
                    let _ = reply.try_send(ToolReply {
                        is_error: failed,
                        text: text.clone(),
                    });
                }
                if tell_lead {
                    this.notices.insert(swarm_id, text);
                }
                this.persist(index, cx);
                this.apply_effects(index, effects, cx);
                // The next merge in this swarm, if one waited.
                if let Some(job) = this.merges.next(swarm_id) {
                    this.start_merge(index, job, cx);
                }
                cx.emit(SwarmsChanged);
                cx.notify();
            });
        });
        self._jobs.push(task);
    }

    fn index(&self, swarm: SwarmId) -> Option<usize> {
        self.entries
            .iter()
            .position(|entry| entry.swarm.id == swarm)
    }

    fn handle_request(&mut self, request: Request, cx: &mut Context<Self>) {
        match request {
            Request::Call {
                caller,
                tool,
                arguments,
                reply,
            } => {
                if caller.cto.is_some() {
                    cx.defer(move |cx| {
                        if let Some(cto) = crate::cto::cto(cx) {
                            cto.update(cx, |cto, cx| {
                                cto.call_tool(caller.thread, &tool, &arguments, reply, cx)
                            });
                        }
                    });
                    return;
                }
                if let Some(seat) = caller.issue {
                    // Once this is done: the board asks for threads of its own.
                    cx.defer(move |cx| {
                        let Some(boards) = crate::boards::boards(cx) else {
                            return;
                        };
                        boards.update(cx, |boards, cx| {
                            boards.call_tool(seat, &tool, &arguments, reply, cx)
                        });
                    });
                    return;
                }
                let place = caller
                    .member
                    .and_then(|member| Some((self.index(member.swarm)?, member.handle)));
                let Some((index, handle)) = place else {
                    let _ = reply.try_send(ToolReply::error("This swarm no longer exists."));
                    return;
                };
                let is_lead = self.entries[index]
                    .swarm
                    .agent(&handle)
                    .is_some_and(|agent| agent.role == SwarmRole::Lead);
                if is_lead && APP_TOOLS.contains(&tool.as_str()) {
                    self.app_tool(index, &tool, &arguments, reply, cx);
                    return;
                }
                let mut arguments = arguments;
                if is_lead
                    && tool == "worker_spawn"
                    && let Err(text) = self.check_choices(index, &handle, &mut arguments, cx)
                {
                    let _ = reply.try_send(ToolReply {
                        is_error: true,
                        text,
                    });
                    return;
                }
                let (answer, effects) =
                    self.entries[index]
                        .swarm
                        .call_tool(&handle, &tool, &arguments, now_ms());
                // Work sent back or stopped isn't to be merged as it was.
                if is_lead
                    && !answer.is_error
                    && matches!(tool.as_str(), "worker_request_changes" | "worker_stop")
                    && let Some(worker) = arguments.get("worker").and_then(Value::as_str)
                {
                    let swarm = self.entries[index].swarm.id;
                    self.call_off_merge(swarm, worker.trim().trim_start_matches('@'));
                }
                let _ = reply.try_send(answer);
                self.persist(index, cx);
                self.apply_effects(index, effects, cx);
                cx.emit(SwarmsChanged);
                cx.notify();
            }
            Request::Connected(caller) => {
                self.attached.insert(caller.thread);
                cx.notify();
            }
            Request::Disconnected(caller) => {
                self.attached.remove(&caller.thread);
                cx.notify();
            }
            Request::ArchChanged {
                thread,
                home,
                decision,
            } => crate::arch::architecture(cx)
                .update(cx, |arch, cx| arch.changed(thread, &home, decision, cx)),
        }
    }

    fn apply_effects(&mut self, index: usize, effects: Vec<SwarmEffect>, cx: &mut Context<Self>) {
        let swarm = self.entries[index].swarm.id;
        for effect in effects {
            match effect {
                SwarmEffect::Mail(handles) => {
                    for handle in handles {
                        self.schedule_delivery(swarm, handle, cx);
                    }
                }
                SwarmEffect::Board { .. } => self.nudge(index, cx),
                SwarmEffect::BoardComplete => {
                    let entry = &mut self.entries[index];
                    let already = entry
                        .swarm
                        .mail
                        .pending_for(HUMAN)
                        .iter()
                        .any(|message| message.from == HELM);
                    if !already {
                        let note = if entry.swarm.kind == helm_core::swarm::SwarmKind::Mesh
                            && entry.swarm.integration.is_some()
                        {
                            "Every task on the board is done. Finish the swarm, combine the \
                             agents' branches, then merge them into your branch. Or add more \
                             tasks."
                        } else {
                            "Every task on the board is done. Finish the swarm, or add more tasks."
                        };
                        let _ = entry.swarm.send(
                            HELM,
                            Recipient::Human,
                            note,
                            MessageKind::Note,
                            now_ms(),
                        );
                        self.persist(index, cx);
                    }
                }
                SwarmEffect::Paused(_) => {
                    self.deliveries.retain(|(id, _), _| *id != swarm);
                }
                SwarmEffect::StartWorker(handle) => self.want_worker(swarm, handle, cx),
                SwarmEffect::StopWorker(handle) => {
                    if let Some(thread) = self.entries[index].thread_for(&handle) {
                        let id = thread.read(cx).id;
                        if let Some(hub) = &self.hub {
                            hub.revoke(id);
                        }
                        thread.update(cx, |thread, cx| thread.stop(cx));
                    }
                }
                SwarmEffect::HumanMail | SwarmEffect::Agents | SwarmEffect::MergeRequested => {}
            }
        }
    }

    /// Agents free to take a turn now.
    fn idle_handles(&self, index: usize, cx: &App) -> Vec<String> {
        let entry = &self.entries[index];
        entry
            .swarm
            .agents
            .iter()
            .filter(|agent| {
                entry
                    .threads
                    .get(&agent.thread)
                    .is_some_and(|thread| is_free(thread.read(cx)))
            })
            .map(|agent| agent.handle.clone())
            .collect()
    }

    /// Tells idle agents about tasks they can claim.
    fn nudge(&mut self, index: usize, cx: &mut Context<Self>) {
        let idle = self.idle_handles(index, cx);
        let nudged = self.entries[index].swarm.nudge_idle(&idle, now_ms());
        if nudged.is_empty() {
            return;
        }
        self.persist(index, cx);
        let swarm = self.entries[index].swarm.id;
        for handle in nudged {
            self.schedule_delivery(swarm, handle, cx);
        }
    }

    fn schedule_delivery(&mut self, swarm: SwarmId, handle: String, cx: &mut Context<Self>) {
        let key = (swarm, handle.clone());
        if self.deliveries.contains_key(&key) {
            return;
        }
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(BATCH_DELAY).await;
            let _ = this.update(cx, |this, cx| {
                this.deliveries.remove(&(swarm, handle.clone()));
                this.deliver(swarm, &handle, cx);
            });
        });
        self.deliveries.insert(key, task);
    }

    /// Starts a turn for `handle` with its mail, if it's free to take one.
    fn deliver(&mut self, swarm: SwarmId, handle: &str, cx: &mut Context<Self>) {
        let Some(index) = self.index(swarm) else {
            return;
        };
        if self.entries[index].swarm.drop_stale_nudges(handle) {
            self.persist(index, cx);
        }
        let entry = &self.entries[index];
        if !entry.swarm.is_running() || entry.swarm.mail.pending_count(handle) == 0 {
            return;
        }
        let Some(thread) = entry.thread_for(handle) else {
            return;
        };
        if !is_free(thread.read(cx)) {
            // Delivered when its turn ends (see `thread_changed`).
            return;
        }
        let now = now_ms();
        if let Err(reason) = self.entries[index].swarm.begin_auto_turn(handle, now) {
            tracing::info!(%swarm, handle, reason, "swarm paused by the loop guard");
            self.deliveries.retain(|(id, _), _| *id != swarm);
            self.persist(index, cx);
            cx.emit(SwarmsChanged);
            cx.notify();
            return;
        }
        let messages = self.entries[index].swarm.mail.take_for(handle);
        self.persist(index, cx);
        let prompt = delivery_prompt(&messages);
        thread.update(cx, |thread, cx| {
            thread.send_with_origin(prompt, TurnOrigin::Messages, cx)
        });
        cx.emit(SwarmsChanged);
        cx.notify();
    }

    fn thread_changed(&mut self, thread: &Entity<ThreadModel>, cx: &mut Context<Self>) {
        let model = thread.read(cx);
        let id = model.id;
        let free = is_free(model);
        let failed = (model.status == ThreadStatus::Failed).then(|| last_notice(model));
        let busy = model.status.is_busy();
        let last_words = model.transcript.last_agent_text().map(str::to_string);
        let Some(index) = self
            .entries
            .iter()
            .position(|entry| entry.threads.contains_key(&id))
        else {
            return;
        };
        // Workers' outcomes go to their lead.
        if let Some(handle) = self.entries[index]
            .swarm
            .agent_by_thread(id)
            .filter(|agent| agent.role == SwarmRole::Worker)
            .map(|agent| agent.handle.clone())
        {
            let now = now_ms();
            let swarm = &mut self.entries[index].swarm;
            let effects = if let Some(error) = failed {
                swarm.worker_failed(&handle, &error, now)
            } else if free {
                swarm.worker_went_idle(&handle, last_words.as_deref(), now)
            } else {
                if busy {
                    swarm.worker_busy(&handle);
                }
                Vec::new()
            };
            if !effects.is_empty() {
                self.persist(index, cx);
                self.apply_effects(index, effects, cx);
            }
        }
        if free {
            let entry = &self.entries[index];
            let swarm = entry.swarm.id;
            if let Some(agent) = entry.swarm.agent_by_thread(id) {
                let handle = agent.handle.clone();
                if entry.swarm.mail.pending_count(&handle) > 0 {
                    self.schedule_delivery(swarm, handle, cx);
                }
            }
            self.run_waiting_merges(index, cx);
            self.nudge(index, cx);
        }
        cx.emit(SwarmsChanged);
        cx.notify();
    }

    /// Merges that waited for their worker's turn to end go ahead once the
    /// worker is free; the lead hears how each went.
    fn run_waiting_merges(&mut self, index: usize, cx: &mut Context<Self>) {
        let entry = &self.entries[index];
        if !entry.swarm.is_running() {
            return;
        }
        let ready: Vec<String> = entry
            .swarm
            .waiting_merges
            .iter()
            .map(|waiting| waiting.handle.clone())
            .filter(|handle| {
                !self.is_merging(entry.swarm.id, handle)
                    && entry
                        .thread_for(handle)
                        .is_none_or(|thread| is_free(thread.read(cx)))
            })
            .collect();
        for handle in ready {
            let after = self.entries[index]
                .swarm
                .merge_after_turn(&handle, now_ms());
            self.persist(index, cx);
            match after {
                Some(AfterTurn::Run(job)) => self.run_merge(index, job, None, cx),
                Some(AfterTurn::Done(effects)) => self.apply_effects(index, effects, cx),
                None => {}
            }
        }
    }

    /// Saves the swarm and any messages that are new or changed.
    fn persist(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(store) = store(cx) else {
            return;
        };
        let entry = &mut self.entries[index];
        store.save_swarm(&entry.swarm);
        for message in &entry.swarm.mail.messages {
            if entry.saved.get(&message.seq) != Some(&message.pending.len()) {
                store.save_message(entry.swarm.id, message);
                entry.saved.insert(message.seq, message.pending.len());
            }
        }
    }
}

/// Whether a thread can take a delivered turn now: not working, not waiting
/// on the human, nothing queued (but for what the human keeps back).
pub(crate) fn is_free(thread: &ThreadModel) -> bool {
    matches!(
        thread.status,
        ThreadStatus::Idle | ThreadStatus::Draft | ThreadStatus::Dormant | ThreadStatus::Exited
    ) && (thread.queued_count() == 0 || thread.holds_queue())
}

/// Merges peers' branches into the integration worktree, one at a time and
/// in order. A merge that conflicts is undone and the rest still go ahead.
pub(crate) fn combine_peers(
    integration: &std::path::Path,
    plan: &[(helm_core::swarm::PeerMerge, Option<PathBuf>)],
    discover: impl Fn(&std::path::Path) -> Option<helm_git::Repo>,
) -> Vec<MergeResult> {
    let Some(target) = discover(integration) else {
        return plan
            .iter()
            .map(|_| MergeResult::Failed("the integration worktree is missing".into()))
            .collect();
    };
    plan.iter()
        .map(|(merge, worktree)| {
            if let Some(peer) = worktree.as_deref().and_then(&discover)
                && let Err(error) =
                    peer.commit_all(&format!("Uncommitted work by @{}", merge.handle))
            {
                return MergeResult::Failed(format!("committing its leftover work: {error}"));
            }
            merge_branch(&target, &merge.branch, &merge.message, false)
        })
        .collect()
}

/// Merges a finished swarm's integration branch into the human's checkout,
/// which must be on the branch the swarm started from: merging into whatever
/// happens to be checked out could land the work somewhere unexpected.
pub(crate) fn merge_into_checkout(
    main: &helm_git::Repo,
    integration: &helm_core::swarm::Integration,
    message: &str,
) -> Result<String, String> {
    let current = main.status().map_err(|error| error.to_string())?.branch;
    if let Some(base) = &integration.base
        && current.as_deref() != Some(base.as_str())
    {
        return Err(match current {
            Some(current) => format!(
                "Your checkout is on {current}, not {base}. Switch to {base} and try again."
            ),
            None => format!("Your checkout isn't on a branch. Switch to {base} and try again."),
        });
    }
    let branch = current.unwrap_or_else(|| "your branch".into());
    match merge_branch(main, &integration.branch, message, false) {
        MergeResult::Merged { commit, taken } => {
            let mut text = format!("Merged {} into {branch} as {commit}.", integration.branch);
            if !taken.is_empty() {
                text.push_str(&format!(
                    " Both had changed {}, so the swarm's version was kept.",
                    taken.join(", ")
                ));
            }
            Ok(text)
        }
        MergeResult::UpToDate => Ok(format!(
            "{branch} already has everything from {}.",
            integration.branch
        )),
        MergeResult::Conflicts(files) => Err(format!(
            "Merging into {branch} stopped on conflicts in {}, so it was undone. Merge {} \
             yourself to resolve them.",
            files.join(", "),
            integration.branch
        )),
        MergeResult::Changed => Err("The swarm's work changed first.".into()),
        MergeResult::Failed(error) => Err(error),
    }
}

/// The last notice in a thread, which says why it failed.
pub(crate) fn last_notice(thread: &ThreadModel) -> String {
    thread
        .transcript
        .items()
        .iter()
        .rev()
        .find_map(|item| match item {
            helm_core::Item::Notice { text, .. } => Some(text.clone()),
            _ => None,
        })
        .unwrap_or_else(|| "The agent stopped.".into())
}

/// The folders and branch of a merge that waits for the human.
#[derive(Clone, Debug)]
pub struct MergePlace {
    pub branch: String,
    pub worker: Option<PathBuf>,
    pub integration: PathBuf,
}

impl MergePlace {
    /// What the merge would bring in now, and the repository it goes into.
    pub fn incoming(&self) -> helm_git::Result<(helm_git::Repo, helm_git::Incoming)> {
        let repo = helm_git::Repo::discover(&self.integration)
            .ok_or_else(|| helm_git::Error::Invalid("The lead's worktree is missing.".into()))?;
        let worker = self.worker.as_deref().and_then(helm_git::Repo::discover);
        let incoming = repo.incoming(&self.branch, worker.as_ref())?;
        Ok((repo, incoming))
    }
}

/// Whether these are the changes the human reviewed.
pub fn is_work(now: &helm_git::Incoming, reviewed: &WorkSnapshot) -> bool {
    now.base == reviewed.base && now.tree == reviewed.tree
}

/// Commits what the worker left uncommitted, then merges its branch into
/// the integration worktree. A merge that was approved for certain changes
/// brings in those or nothing.
fn merge_worker(
    job: &MergeJob,
    worker: Option<&std::path::Path>,
    integration: Option<&std::path::Path>,
    discover: impl Fn(&std::path::Path) -> Option<helm_git::Repo>,
) -> MergeResult {
    let worker = worker.and_then(&discover);
    let target = integration.and_then(&discover);
    // Before committing: a refused merge leaves the worker's folder alone.
    if let (Some(repo), Some(reviewed)) = (&target, &job.reviewed) {
        match repo.incoming(&job.branch, worker.as_ref()) {
            Ok(now) if is_work(&now, reviewed) => {}
            Ok(_) => return MergeResult::Changed,
            Err(error) => return MergeResult::Failed(error.to_string()),
        }
    }
    if let Some(repo) = worker
        && let Err(error) = repo.commit_all(&format!(
            "Uncommitted work by @{} for T{}",
            job.handle, job.task
        ))
    {
        return MergeResult::Failed(format!(
            "committing @{}'s leftover work: {error}",
            job.handle
        ));
    }
    let Some(repo) = target else {
        return MergeResult::Failed("the lead's worktree is missing".into());
    };
    let mut from = job.branch.clone();
    if let Some(reviewed) = &job.reviewed {
        // The commit by its hash: the branch could still move.
        let committed = repo
            .branch_commit(&job.branch)
            .and_then(|commit| Ok((repo.incoming_commit(&commit)?, commit)));
        match committed {
            Ok((now, commit)) if is_work(&now, reviewed) => from = commit,
            Ok(_) => return MergeResult::Changed,
            Err(error) => return MergeResult::Failed(error.to_string()),
        }
    }
    // What the lead recorded on the map since; a merge needs a clean folder,
    // so nothing more is recorded until it's done.
    let _still = helm_arch::hold_still();
    if let Err(error) = repo.commit_only(helm_arch::FOLDER, "Update the architecture map") {
        return MergeResult::Failed(format!("committing the architecture map: {error}"));
    }
    merge_branch(&repo, &from, &job.message, job.squash)
}

/// Merges a branch. The architecture map never holds up the code: where both
/// sides changed the same item on it, and nothing else conflicts, the
/// branch's version is kept.
pub(crate) fn merge_branch(
    repo: &helm_git::Repo,
    branch: &str,
    message: &str,
    squash: bool,
) -> MergeResult {
    match repo.merge_taking(branch, message, squash, helm_arch::FOLDER) {
        Ok((helm_git::MergeOutcome::Merged(commit), taken)) => {
            MergeResult::Merged { commit, taken }
        }
        Ok((helm_git::MergeOutcome::UpToDate, _)) => MergeResult::UpToDate,
        Ok((helm_git::MergeOutcome::Conflicts(files), _)) => MergeResult::Conflicts(files),
        Err(error) => MergeResult::Failed(error.to_string()),
    }
}

/// What a worker changed: committed work on its branch since it forked
/// from the integration branch, then anything uncommitted.
fn worker_diff(
    integration: &std::path::Path,
    base: &str,
    branch: &str,
    worktree: &std::path::Path,
) -> String {
    let mut text = String::new();
    match helm_git::Repo::discover(integration)
        .map(|repo| (repo.diff_stat(base, branch), repo.diff_branch(base, branch)))
    {
        Some((Ok(stat), Ok(diff))) => {
            text.push_str(&format!(
                "Committed on {branch}: {} files, +{} -{}\n\n{diff}",
                stat.files, stat.added, stat.removed
            ));
        }
        Some((Err(error), _)) | Some((_, Err(error))) => {
            text.push_str(&format!("Couldn't diff {branch}: {error}\n"))
        }
        None => text.push_str("The lead's worktree is missing.\n"),
    }
    if let Some(repo) = helm_git::Repo::discover(worktree) {
        let uncommitted = repo.diff_uncommitted().unwrap_or_default();
        let untracked: Vec<String> = repo
            .status()
            .map(|status| status.untracked().map(|file| file.path.clone()).collect())
            .unwrap_or_default();
        if !uncommitted.trim().is_empty() || !untracked.is_empty() {
            text.push_str("\n\nNot committed yet (Helm commits it before merging):\n");
            text.push_str(&uncommitted);
            for path in untracked {
                text.push_str(&format!("new file: {path}\n"));
            }
        }
    }
    if text.len() > MAX_DIFF_BYTES {
        let mut end = MAX_DIFF_BYTES;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push_str("\n… (cut at 64 KB; ask the worker for details)");
    }
    text
}

fn store(cx: &App) -> Option<Store> {
    AppState::global(cx).store().cloned()
}

/// A short, branch-safe name for a swarm (`fix-the-login-a1b2`).
pub fn slug(title: &str, id: SwarmId) -> String {
    let mut slug = String::new();
    for c in title.chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c.to_ascii_lowercase());
        } else if !slug.ends_with('-') && !slug.is_empty() {
            slug.push('-');
        }
        if slug.len() >= 24 {
            break;
        }
    }
    let slug = slug.trim_end_matches('-');
    let id = id.to_string().to_ascii_lowercase();
    let suffix = &id[id.len() - 4..];
    if slug.is_empty() {
        format!("swarm-{suffix}")
    } else {
        format!("{slug}-{suffix}")
    }
}

/// Where Helm puts a swarm's worktrees: `<data>/worktrees/<project>/<slug>`.
pub fn worktree_folder(project_name: &str, slug: &str) -> Option<PathBuf> {
    let data = crate::app_state::data_dir()?;
    let project: String = project_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    Some(data.join("worktrees").join(project).join(slug))
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::path::Path;
    use std::process::Command;

    use super::{Merges, combine_peers, merge_into_checkout, merge_worker, slug};
    use helm_core::SwarmId;
    use helm_core::swarm::{Integration, MergeJob, MergeResult, WorkSnapshot};

    fn hermetic() -> Vec<(OsString, OsString)> {
        vec![
            ("GIT_CONFIG_GLOBAL".into(), "/dev/null".into()),
            ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
            ("GIT_AUTHOR_NAME".into(), "Helm Test".into()),
            ("GIT_AUTHOR_EMAIL".into(), "test@example.invalid".into()),
            ("GIT_COMMITTER_NAME".into(), "Helm Test".into()),
            ("GIT_COMMITTER_EMAIL".into(), "test@example.invalid".into()),
        ]
    }

    fn git(dir: &Path, args: &[&str]) {
        let output = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .envs(hermetic())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[cfg(unix)]
    #[test]
    fn combines_peers_and_undoes_a_conflict() {
        use helm_core::swarm::PeerMerge;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repo");
        std::fs::create_dir_all(&root).unwrap();
        git(&root, &["init", "-q", "-b", "main"]);
        std::fs::write(root.join("shared.txt"), "one\n").unwrap();
        git(&root, &["add", "-A"]);
        git(&root, &["commit", "-q", "-m", "first"]);
        let place = dir.path().join("worktrees");
        let add = |name: &str, branch: &str| {
            let path = place.join(name);
            git(
                &root,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    branch,
                    path.to_str().unwrap(),
                ],
            );
            path
        };
        let integration = add("integration", "helm/s/integration");
        let ada = add("ada", "helm/s/ada");
        let bo = add("bo", "helm/s/bo");
        let cy = add("cy", "helm/s/cy");
        // ada commits; bo leaves its work uncommitted; cy clashes with ada.
        std::fs::write(ada.join("ada.txt"), "ada\n").unwrap();
        std::fs::write(ada.join("shared.txt"), "ada's line\n").unwrap();
        git(&ada, &["add", "-A"]);
        git(&ada, &["commit", "-q", "-m", "ada"]);
        std::fs::write(bo.join("bo.txt"), "bo\n").unwrap();
        std::fs::write(cy.join("shared.txt"), "cy's line\n").unwrap();

        let merge = |handle: &str| PeerMerge {
            handle: handle.into(),
            branch: format!("helm/s/{handle}"),
            message: format!("Merge @{handle}'s work"),
        };
        let plan = vec![
            (merge("ada"), Some(ada)),
            (merge("bo"), Some(bo)),
            (merge("cy"), Some(cy)),
        ];
        let discover = |path: &Path| helm_git::Repo::discover_with_env(path, hermetic());
        let results = combine_peers(&integration, &plan, discover);
        assert!(
            matches!(results[0], MergeResult::Merged { .. }),
            "{results:?}"
        );
        assert!(
            matches!(results[1], MergeResult::Merged { .. }),
            "bo's leftover work is committed and merged"
        );
        assert_eq!(
            results[2],
            MergeResult::Conflicts(vec!["shared.txt".into()])
        );
        assert!(integration.join("ada.txt").exists() && integration.join("bo.txt").exists());
        assert_eq!(
            std::fs::read_to_string(integration.join("shared.txt")).unwrap(),
            "ada's line\n"
        );
        let clean = helm_git::Repo::discover_with_env(&integration, hermetic()).unwrap();
        assert!(clean.status().unwrap().is_clean(), "cy's merge was undone");
    }

    #[cfg(unix)]
    #[test]
    fn a_reviewed_merge_brings_in_what_was_reviewed_or_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repo");
        std::fs::create_dir_all(&root).unwrap();
        git(&root, &["init", "-q", "-b", "main"]);
        std::fs::write(root.join("a.txt"), "one\n").unwrap();
        git(&root, &["add", "-A"]);
        git(&root, &["commit", "-q", "-m", "first"]);
        let bo = dir.path().join("bo");
        let path = bo.to_str().unwrap();
        git(&root, &["worktree", "add", "-q", "-b", "helm/bo", path]);
        std::fs::write(bo.join("done.txt"), "done\n").unwrap();
        git(&bo, &["add", "-A"]);
        git(&bo, &["commit", "-q", "-m", "done"]);
        std::fs::write(bo.join("left.txt"), "left over\n").unwrap();

        let discover = |path: &Path| helm_git::Repo::discover_with_env(path, hermetic());
        let (main, worker) = (discover(&root).unwrap(), discover(&bo).unwrap());
        let seen = main.incoming("helm/bo", Some(&worker)).unwrap();
        let job = MergeJob {
            handle: "bo".into(),
            task: 1,
            branch: "helm/bo".into(),
            squash: false,
            message: "T1".into(),
            reviewed: Some(WorkSnapshot {
                base: seen.base,
                tree: seen.tree,
            }),
        };
        let merge = |job: &MergeJob| merge_worker(job, Some(&bo), Some(&root), discover);

        // It wrote something after the human looked.
        std::fs::write(bo.join("late.txt"), "late\n").unwrap();
        assert_eq!(merge(&job), MergeResult::Changed);
        assert!(!root.join("done.txt").exists());
        assert!(
            !worker.status().unwrap().is_clean(),
            "its folder is as it was"
        );

        // Exactly what they looked at, uncommitted work included.
        std::fs::remove_file(bo.join("late.txt")).unwrap();
        assert!(matches!(merge(&job), MergeResult::Merged { .. }));
        assert!(root.join("done.txt").exists() && root.join("left.txt").exists());

        // Without a review it merges what's there, as before.
        std::fs::write(bo.join("more.txt"), "more\n").unwrap();
        let trusted = MergeJob {
            reviewed: None,
            ..job
        };
        assert!(matches!(merge(&trusted), MergeResult::Merged { .. }));
        assert!(root.join("more.txt").exists());
    }

    #[cfg(unix)]
    #[test]
    fn the_architecture_map_never_holds_up_a_merge() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("lead");
        let bo = dir.path().join("bo");
        std::fs::create_dir(&root).unwrap();
        git(&root, &["init", "-q", "-b", "main"]);
        let record = |folder: &Path, summary: &str| {
            let args = serde_json::json!({ "components": [
                { "id": "store", "name": "Store", "summary": summary }
            ] });
            let called = helm_arch::call(folder, "Fake", "arch_update", &args);
            assert!(called.changed, "{}", called.reply.text);
        };
        helm_arch::start(&root).unwrap();
        record(&root, "As it began.");
        git(&root, &["add", "-A"]);
        git(&root, &["commit", "-q", "-m", "first"]);
        git(
            &root,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "helm/bo",
                bo.to_str().unwrap(),
            ],
        );

        // Both change the same part, and the lead hasn't committed its own.
        record(&bo, "As bo made it.");
        std::fs::write(bo.join("done.txt"), "done\n").unwrap();
        record(&root, "As the lead sees it.");
        let discover = |path: &Path| helm_git::Repo::discover_with_env(path, hermetic());
        let job = MergeJob {
            handle: "bo".into(),
            task: 1,
            branch: "helm/bo".into(),
            message: "Merge bo".into(),
            squash: false,
            reviewed: None,
        };
        let MergeResult::Merged { taken, .. } =
            merge_worker(&job, Some(&bo), Some(&root), discover)
        else {
            panic!("the map held it up");
        };
        assert_eq!(taken, [".helm/arch/components/store.json"]);
        assert!(root.join("done.txt").exists());
        let loaded = helm_arch::load(&root).unwrap();
        assert_eq!(loaded.map.components["store"].summary, "As bo made it.");
        assert!(loaded.problems.is_empty(), "{:?}", loaded.problems);

        // Anything else uncommitted there still stops it.
        std::fs::write(bo.join("more.txt"), "more\n").unwrap();
        std::fs::write(root.join("done.txt"), "edited\n").unwrap();
        let result = merge_worker(&job, Some(&bo), Some(&root), discover);
        assert!(matches!(result, MergeResult::Failed(_)), "{result:?}");
    }

    #[cfg(unix)]
    #[test]
    fn merges_a_swarm_only_into_the_branch_it_started_from() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        git(root, &["init", "-q", "-b", "main"]);
        std::fs::write(root.join("a.txt"), "a\n").unwrap();
        git(root, &["add", "-A"]);
        git(root, &["commit", "-q", "-m", "first"]);
        git(root, &["branch", "helm/s/integration"]);
        git(root, &["switch", "-q", "helm/s/integration"]);
        std::fs::write(root.join("b.txt"), "b\n").unwrap();
        git(root, &["add", "-A"]);
        git(root, &["commit", "-q", "-m", "swarm work"]);
        git(root, &["switch", "-q", "-c", "elsewhere", "main"]);

        let main = helm_git::Repo::discover_with_env(root, hermetic()).unwrap();
        let integration = Integration {
            worktree: root.to_path_buf(),
            branch: "helm/s/integration".into(),
            base: Some("main".into()),
        };
        let refused = merge_into_checkout(&main, &integration, "Merge swarm").unwrap_err();
        assert!(refused.contains("on elsewhere, not main"), "{refused}");
        assert!(!root.join("b.txt").exists());

        git(root, &["switch", "-q", "main"]);
        let merged = merge_into_checkout(&main, &integration, "Merge swarm").unwrap();
        assert!(
            merged.starts_with("Merged helm/s/integration into main"),
            "{merged}"
        );
        assert!(root.join("b.txt").exists());
    }

    fn job(handle: &str) -> MergeJob {
        MergeJob {
            handle: handle.into(),
            task: 1,
            branch: format!("helm/{handle}"),
            squash: false,
            message: "T1".into(),
            reviewed: None,
        }
    }

    #[test]
    fn a_queued_merge_approved_twice_runs_once() {
        let mut merges = Merges::default();
        let (swarm, other) = (SwarmId::new(), SwarmId::new());
        assert_eq!(merges.add(swarm, job("bo"), None), Some(job("bo")));
        assert_eq!(merges.add(swarm, job("cy"), None), None, "waits for bo's");
        assert!(merges.contains(swarm, "cy"), "its button shows as busy");
        assert!(!merges.is_running(swarm, "cy"));

        // Approved again while it waits, and bo's while it runs.
        assert_eq!(merges.add(swarm, job("cy"), None), None);
        assert_eq!(merges.add(swarm, job("bo"), None), None);
        assert_eq!(
            merges.add(other, job("cy"), None),
            Some(job("cy")),
            "another swarm has its own worktree and its own cy"
        );

        merges.finish(swarm, "bo");
        assert!(!merges.contains(swarm, "bo"));
        assert_eq!(merges.next(swarm), Some(job("cy")));
        assert!(merges.is_running(swarm, "cy"));
        assert_eq!(merges.add(swarm, job("cy"), None), None);
        merges.finish(swarm, "cy");
        assert_eq!(merges.next(swarm), None, "it was queued once");
        assert!(!merges.contains(swarm, "cy"));

        // Done, it can be asked for again (after a conflict, say).
        assert_eq!(merges.add(swarm, job("cy"), None), Some(job("cy")));
    }

    #[test]
    fn a_queued_merge_can_be_called_off() {
        let mut merges = Merges::default();
        let swarm = SwarmId::new();
        let (reply, _answer) = async_channel::bounded(1);
        merges.add(swarm, job("bo"), None);
        merges.add(swarm, job("cy"), Some(reply.clone()));
        merges.add(swarm, job("di"), None);

        assert!(merges.cancel(swarm, "bo").is_empty());
        assert!(merges.is_running(swarm, "bo"), "it had started");
        let replies = merges.cancel(swarm, "cy");
        assert_eq!(replies.len(), 1);
        assert!(
            replies[0].same_channel(&reply),
            "the lead isn't left waiting"
        );
        assert!(!merges.contains(swarm, "cy"));
        assert!(merges.cancel(swarm, "cy").is_empty());

        merges.finish(swarm, "bo");
        assert_eq!(merges.next(swarm), Some(job("di")), "cy's never runs");
        // Asked for again, cy's is a new merge.
        assert_eq!(merges.add(swarm, job("cy"), None), None);
        merges.finish(swarm, "di");
        assert_eq!(merges.next(swarm), Some(job("cy")));
    }

    #[test]
    fn a_lead_asking_again_gets_the_same_merges_result() {
        let mut merges = Merges::default();
        let swarm = SwarmId::new();
        let (first, _first) = async_channel::bounded(1);
        let (second, _second) = async_channel::bounded(1);
        let (third, _third) = async_channel::bounded(1);
        assert!(merges.add(swarm, job("bo"), None).is_some());
        assert_eq!(merges.add(swarm, job("bo"), Some(first.clone())), None);
        assert_eq!(merges.add(swarm, job("cy"), Some(second.clone())), None);
        assert_eq!(merges.add(swarm, job("cy"), Some(third.clone())), None);

        let replies = merges.finish(swarm, "bo");
        assert_eq!(replies.len(), 1);
        assert!(replies[0].same_channel(&first));
        assert_eq!(merges.next(swarm), Some(job("cy")));
        let replies = merges.finish(swarm, "cy");
        assert_eq!(replies.len(), 2);
        assert!(replies[0].same_channel(&second) && replies[1].same_channel(&third));
        assert_eq!(merges.next(swarm), None);
    }

    #[test]
    fn slugs_are_branch_safe() {
        let id = SwarmId::new();
        let made = slug("Fix the login flow!! (again)", id);
        assert!(made.starts_with("fix-the-login-flow-again-"), "{made}");
        assert!(made.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'));
        assert!(slug("???", id).starts_with("swarm-"));
    }
}
