//! Swarms: several agent threads working toward one goal.
//!
//! A [`Swarm`] owns everything its agents share: the roster, the task board,
//! the mailbox and the loop guard. Agents change it only through Helm's MCP
//! tools ([`Swarm::call_tool`]); the human changes it from the UI. Both paths
//! return [`SwarmEffect`]s that tell the app what to do next, such as waking an
//! idle agent that has mail. Nothing here does I/O.

mod board;
mod guard;
mod mail;
mod orchestra;
mod policy;
mod tools;
mod wrapup;

#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub use board::*;
pub use guard::*;
pub use mail::*;
pub use orchestra::*;
pub use policy::*;
pub use tools::*;
pub use wrapup::*;

use crate::{ProjectId, SwarmId, ThreadId};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SwarmKind {
    /// Peers share a task board; there is no lead.
    Mesh,
    /// A lead plans and merges; workers each take one task.
    Orchestrated,
}

impl SwarmKind {
    pub fn label(self) -> &'static str {
        match self {
            SwarmKind::Mesh => "Mesh",
            SwarmKind::Orchestrated => "Orchestrated",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SwarmRole {
    Lead,
    Worker,
    Peer,
}

impl SwarmRole {
    pub fn label(self) -> &'static str {
        match self {
            SwarmRole::Lead => "Lead",
            SwarmRole::Worker => "Worker",
            SwarmRole::Peer => "Peer",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            SwarmRole::Lead => "lead",
            SwarmRole::Worker => "worker",
            SwarmRole::Peer => "peer",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        match key {
            "lead" => Some(SwarmRole::Lead),
            "worker" => Some(SwarmRole::Worker),
            "peer" => Some(SwarmRole::Peer),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SwarmState {
    Running,
    /// Stopped by the loop guard, the human, or a restart: Helm starts no
    /// turns until the human resumes it.
    Paused,
    Finished,
}

impl SwarmState {
    pub fn label(self) -> &'static str {
        match self {
            SwarmState::Running => "Running",
            SwarmState::Paused => "Paused",
            SwarmState::Finished => "Finished",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SwarmSettings {
    #[serde(flatten)]
    pub limits: GuardLimits,
    /// Give each agent its own git worktree and branch.
    pub worktrees: bool,
    /// Workers running at once in an orchestrated swarm; more wait their turn.
    pub max_workers: u32,
    /// Who merges workers' branches.
    pub merge_policy: MergePolicy,
    /// The harness every worker runs on, when the human chose it; the lead
    /// can't pick another. `None` lets the lead pick for each worker (the
    /// lead's own harness when it doesn't).
    pub worker_harness: Option<String>,
    /// The model every worker on `worker_harness` starts on; `None` means
    /// the agent's own default.
    pub worker_model: Option<String>,
    /// The reasoning level every worker on `worker_harness` starts on;
    /// `None` means the agent's own default.
    pub worker_reasoning: Option<String>,
}

impl Default for SwarmSettings {
    fn default() -> Self {
        Self {
            limits: GuardLimits::default(),
            worktrees: true,
            max_workers: 3,
            merge_policy: MergePolicy::AskHuman,
            worker_harness: None,
            worker_model: None,
            worker_reasoning: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MergePolicy {
    /// The lead asks; the human approves each merge.
    #[default]
    AskHuman,
    /// The lead merges on its own.
    LeadMerges,
}

/// Where a worker is in its life.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentPhase {
    /// Running (or ready to run).
    #[default]
    Active,
    /// Waiting for a free worker slot.
    Queued,
    /// Its work was merged; it's done.
    Merged,
    /// Stopped by the lead or the human.
    Stopped,
}

impl AgentPhase {
    pub fn label(self) -> &'static str {
        match self {
            AgentPhase::Active => "Active",
            AgentPhase::Queued => "Queued",
            AgentPhase::Merged => "Merged",
            AgentPhase::Stopped => "Stopped",
        }
    }
}

/// The lead's worktree and branch, where workers' branches are merged.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Integration {
    pub worktree: PathBuf,
    pub branch: String,
    /// The branch the swarm started from (the human's), if known.
    #[serde(default)]
    pub base: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwarmAgent {
    pub handle: String,
    pub role: SwarmRole,
    pub thread: ThreadId,
    /// The harness id it runs on.
    pub harness: String,
    /// The model it starts on: a value of its harness's model setting.
    /// `None` leaves the agent on its own default.
    #[serde(default)]
    pub model: Option<String>,
    /// The reasoning level it starts on: a value of its harness's
    /// thought-level setting. `None` leaves the agent on its own default.
    #[serde(default)]
    pub reasoning: Option<String>,
    /// The one-line status the agent set with `summary_set`.
    #[serde(default)]
    pub summary: Option<String>,
    /// Its own worktree and branch, when the swarm uses them.
    #[serde(default)]
    pub worktree: Option<PathBuf>,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub phase: AgentPhase,
    /// A worker's instructions from the lead.
    #[serde(default)]
    pub brief: Option<String>,
}

/// What the app should do after a change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SwarmEffect {
    /// Mail is waiting for these agents.
    Mail(Vec<String>),
    /// An agent wrote to the human.
    HumanMail,
    /// The board changed; `added` lists new tasks.
    Board { added: Vec<u32> },
    /// Every task on the board is done (or cancelled).
    BoardComplete,
    /// An agent's summary changed.
    Agents,
    /// The swarm paused itself; the text says why.
    Paused(String),
    /// Make this worker's worktree and thread, and start it on its brief.
    StartWorker(String),
    /// Shut this worker's agent down.
    StopWorker(String),
    /// A merge waits for the human's approval.
    MergeRequested,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Swarm {
    pub id: SwarmId,
    pub project: ProjectId,
    pub kind: SwarmKind,
    pub title: String,
    pub goal: String,
    pub state: SwarmState,
    #[serde(default)]
    pub paused_reason: Option<String>,
    #[serde(default)]
    pub settings: SwarmSettings,
    pub agents: Vec<SwarmAgent>,
    #[serde(default)]
    pub board: TaskBoard,
    /// Turns Helm started on its own, against the budget.
    #[serde(default)]
    pub auto_turns: u32,
    pub created_at: i64,
    pub updated_at: i64,
    /// Stored separately, one row per message.
    #[serde(skip)]
    pub mail: Mailbox,
    #[serde(skip)]
    pub guard: LoopGuard,
    /// Ready tasks each agent has already been told about.
    #[serde(skip)]
    nudged: HashMap<String, Vec<u32>>,
    /// Orchestrated swarms: the lead's worktree and branch.
    #[serde(default)]
    pub integration: Option<Integration>,
    /// Merges waiting for the human.
    #[serde(default)]
    pub merges: Vec<MergeRequest>,
    /// Merges waiting for their worker's turn to end.
    #[serde(default)]
    pub waiting_merges: Vec<WaitingMerge>,
    /// What the lead said when it finished the swarm.
    #[serde(default)]
    pub finish_summary: Option<String>,
    /// Workers whose stop without finishing was already reported.
    #[serde(skip)]
    idle_reported: HashSet<String>,
}

/// Handles agents can't take: they mean something else in `message_send`.
const RESERVED: &[&str] = &["all", "everyone", "human", "you", "user", "lead", "helm"];

/// Checks a handle: 1–24 characters, lowercase letters, digits and dashes,
/// starting with a letter.
pub fn validate_handle(handle: &str) -> Result<(), String> {
    let valid = !handle.is_empty()
        && handle.len() <= 24
        && handle.starts_with(|c: char| c.is_ascii_lowercase())
        && handle
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if !valid {
        return Err(format!(
            "\"{handle}\" isn't a valid handle: use 1–24 lowercase letters, digits or dashes, starting with a letter."
        ));
    }
    if RESERVED.contains(&handle) {
        return Err(format!("\"{handle}\" is reserved; pick another handle."));
    }
    Ok(())
}

/// Default handles for new agents, in order.
pub const DEFAULT_HANDLES: &[&str] = &[
    "ada", "bo", "cy", "dee", "eli", "fay", "gus", "hal", "ivy", "jo", "kit", "lu",
];

impl Swarm {
    pub fn new(
        project: ProjectId,
        kind: SwarmKind,
        title: impl Into<String>,
        goal: impl Into<String>,
        now: i64,
    ) -> Self {
        Self {
            id: SwarmId::new(),
            project,
            kind,
            title: title.into(),
            goal: goal.into(),
            state: SwarmState::Running,
            paused_reason: None,
            settings: SwarmSettings::default(),
            agents: Vec::new(),
            board: TaskBoard::default(),
            auto_turns: 0,
            created_at: now,
            updated_at: now,
            mail: Mailbox::default(),
            guard: LoopGuard::default(),
            nudged: HashMap::new(),
            integration: None,
            merges: Vec::new(),
            waiting_merges: Vec::new(),
            finish_summary: None,
            idle_reported: HashSet::new(),
        }
    }

    /// A short title from the goal's first line.
    pub fn title_from_goal(goal: &str) -> String {
        let line = goal.lines().map(str::trim).find(|line| !line.is_empty());
        let line = line.unwrap_or("Swarm");
        let mut title: String = line.chars().take(48).collect();
        if line.chars().count() > 48 {
            title = title.trim_end().to_string();
            title.push('…');
        }
        title
    }

    pub fn add_agent(&mut self, agent: SwarmAgent) -> Result<(), String> {
        validate_handle(&agent.handle)?;
        if self.agent(&agent.handle).is_some() {
            return Err(format!("{} is already in the swarm.", agent.handle));
        }
        self.agents.push(agent);
        Ok(())
    }

    pub fn agent(&self, handle: &str) -> Option<&SwarmAgent> {
        self.agents.iter().find(|agent| agent.handle == handle)
    }

    pub fn agent_by_thread(&self, thread: ThreadId) -> Option<&SwarmAgent> {
        self.agents.iter().find(|agent| agent.thread == thread)
    }

    pub fn lead(&self) -> Option<&SwarmAgent> {
        self.agents
            .iter()
            .find(|agent| agent.role == SwarmRole::Lead)
    }

    pub fn is_running(&self) -> bool {
        self.state == SwarmState::Running
    }

    pub fn pause(&mut self, reason: impl Into<String>, now: i64) {
        if self.state == SwarmState::Running {
            self.state = SwarmState::Paused;
            self.paused_reason = Some(reason.into());
            self.updated_at = now;
        }
    }

    /// Resumes a paused swarm and gives the guard a fresh start.
    pub fn resume(&mut self, now: i64) {
        if self.state == SwarmState::Paused {
            self.state = SwarmState::Running;
            self.paused_reason = None;
            self.guard.reset();
            self.updated_at = now;
        }
    }

    /// Records a turn Helm is about to start for `handle` without the human.
    /// When a limit is hit the swarm pauses and the reason comes back.
    pub fn begin_auto_turn(&mut self, handle: &str, now: i64) -> Result<(), String> {
        if !self.is_running() {
            return Err(self.paused_reason.clone().unwrap_or_else(|| {
                format!("The swarm is {}.", self.state.label().to_lowercase())
            }));
        }
        match self
            .guard
            .begin_auto_turn(handle, self.auto_turns, &self.settings.limits, now)
        {
            Ok(()) => {
                self.auto_turns += 1;
                self.updated_at = now;
                Ok(())
            }
            Err(reason) => {
                self.pause(reason.clone(), now);
                Err(reason)
            }
        }
    }

    /// The handles a message to `to` reaches.
    fn recipients(&self, from: &str, to: &Recipient) -> Vec<String> {
        match to {
            Recipient::Agent(handle) => vec![handle.clone()],
            Recipient::All => self
                .agents
                .iter()
                .filter(|agent| agent.handle != from)
                .map(|agent| agent.handle.clone())
                .collect(),
            Recipient::Human => vec![HUMAN.to_string()],
        }
    }

    /// Resolves what an agent typed as `to`.
    pub fn parse_recipient(&self, from: &str, to: &str) -> Result<Recipient, String> {
        let to = to.trim().trim_start_matches('@').to_ascii_lowercase();
        let recipient = match to.as_str() {
            "all" | "everyone" => Recipient::All,
            "human" | "you" | "user" => Recipient::Human,
            "lead" => match self.lead() {
                Some(lead) => Recipient::Agent(lead.handle.clone()),
                None => {
                    return Err(
                        "This swarm has no lead; write to an agent's handle or \"all\".".into(),
                    );
                }
            },
            handle => match self.agent(handle) {
                Some(agent) => Recipient::Agent(agent.handle.clone()),
                None => {
                    let handles: Vec<&str> = self
                        .agents
                        .iter()
                        .map(|agent| agent.handle.as_str())
                        .collect();
                    return Err(format!(
                        "There's no agent called \"{handle}\". The swarm has: {}, plus \"all\" and \"human\".",
                        handles.join(", ")
                    ));
                }
            },
        };
        if recipient == Recipient::Agent(from.to_string()) {
            return Err("That's you; write to someone else.".into());
        }
        Ok(recipient)
    }

    /// Posts a message. Agents' messages count against the loop guard.
    pub fn send(
        &mut self,
        from: &str,
        to: Recipient,
        body: &str,
        kind: MessageKind,
        now: i64,
    ) -> Result<(u64, Vec<SwarmEffect>), String> {
        let body = body.trim();
        if body.is_empty() {
            return Err("The message is empty.".into());
        }
        if body.len() > MAX_MESSAGE_BYTES {
            return Err(format!(
                "Messages are limited to {} KB; put long material in a file or a task's detail.",
                MAX_MESSAGE_BYTES / 1024
            ));
        }
        let recipients = self.recipients(from, &to);
        let mut effects = Vec::new();
        if self.agent(from).is_some() {
            for recipient in &recipients {
                if recipient != HUMAN
                    && let Err(reason) =
                        self.guard
                            .note_message(from, recipient, &self.settings.limits)
                {
                    self.pause(reason.clone(), now);
                    effects.push(SwarmEffect::Paused(reason));
                }
            }
        }
        let seq = self
            .mail
            .post(from, to, recipients.clone(), body, kind, now);
        let agents: Vec<String> = recipients
            .iter()
            .filter(|handle| *handle != HUMAN)
            .cloned()
            .collect();
        if !agents.is_empty() {
            effects.push(SwarmEffect::Mail(agents));
        }
        if recipients.iter().any(|handle| handle == HUMAN) {
            effects.push(SwarmEffect::HumanMail);
        }
        self.updated_at = now;
        Ok((seq, effects))
    }

    /// Tells idle agents without a task about ready tasks they haven't heard
    /// of yet (mesh swarms only). Returns who now has mail.
    pub fn nudge_idle(&mut self, idle: &[String], now: i64) -> Vec<String> {
        if self.kind != SwarmKind::Mesh || !self.is_running() {
            return Vec::new();
        }
        let ready: Vec<(u32, String)> = self
            .board
            .ready()
            .into_iter()
            .map(|task| (task.number, task.title.clone()))
            .collect();
        if ready.is_empty() {
            return Vec::new();
        }
        let mut nudged = Vec::new();
        for handle in idle {
            if self.agent(handle).is_none() || self.board.current_task(handle).is_some() {
                continue;
            }
            let seen = self.nudged.entry(handle.clone()).or_default();
            let unseen: Vec<&(u32, String)> = ready
                .iter()
                .filter(|(number, _)| !seen.contains(number))
                .collect();
            if unseen.is_empty() {
                continue;
            }
            seen.extend(unseen.iter().map(|(number, _)| *number));
            let list: Vec<String> = unseen
                .iter()
                .map(|(number, title)| format!("T{number} · {title}"))
                .collect();
            let body = format!(
                "Tasks ready to claim:\n{}\nClaim one with task_claim, or stop if none suit you.",
                list.join("\n")
            );
            self.mail.post(
                HELM,
                Recipient::Agent(handle.clone()),
                vec![handle.clone()],
                &body,
                MessageKind::Note,
                now,
            );
            if let Some(note) = self.mail.messages.last_mut() {
                note.tasks = unseen.iter().map(|(number, _)| *number).collect();
            }
            nudged.push(handle.clone());
        }
        nudged
    }

    /// Reminds idle agents that still hold a task (after a restart, or a turn
    /// that ended mid-task) to carry on or give it back. Returns who now has
    /// mail.
    pub fn remind_idle_owners(&mut self, idle: &[String], now: i64) -> Vec<String> {
        let mut reminded = Vec::new();
        for handle in idle {
            let Some(task) = self.board.current_task(handle) else {
                continue;
            };
            let body = format!(
                "You're still holding T{} · {}. Carry on with it and finish with \
                 task_complete, or give it back with task_update (release: true).",
                task.number, task.title
            );
            self.mail.post(
                HELM,
                Recipient::Agent(handle.clone()),
                vec![handle.clone()],
                &body,
                MessageKind::Note,
                now,
            );
            reminded.push(handle.clone());
        }
        reminded
    }

    /// Drops "tasks ready" notes for `handle` whose tasks were all taken (or
    /// blocked) before it could be told, so it isn't woken for nothing.
    /// Returns whether any were dropped.
    pub fn drop_stale_nudges(&mut self, handle: &str) -> bool {
        let ready: Vec<u32> = self.board.ready().iter().map(|task| task.number).collect();
        let mut dropped = false;
        for message in &mut self.mail.messages {
            if message.from == HELM
                && !message.tasks.is_empty()
                && message.is_pending_for(handle)
                && !message.tasks.iter().any(|task| ready.contains(task))
            {
                message.pending.retain(|pending| pending != handle);
                dropped = true;
            }
        }
        dropped
    }

    /// The instructions every agent gets, as a system prompt where the
    /// harness supports one, else ahead of its first prompt.
    pub fn briefing(&self, handle: &str) -> String {
        let Some(me) = self.agent(handle) else {
            return String::new();
        };
        match me.role {
            SwarmRole::Lead => return self.lead_briefing(handle),
            SwarmRole::Worker => return self.worker_briefing(me),
            SwarmRole::Peer => {}
        }
        let others: Vec<String> = self
            .agents
            .iter()
            .filter(|agent| agent.handle != handle)
            .map(|agent| format!("{} ({})", agent.handle, agent.role.key()))
            .collect();
        let mut text = format!(
            "You are {handle}, one of {} agents in a Helm swarm.\n\nGoal:\n{}\n\n",
            self.agents.len(),
            self.goal.trim()
        );
        if !others.is_empty() {
            text.push_str(&format!("The other agents: {}.\n\n", others.join(", ")));
        }
        text.push_str(
            "How the swarm works:\n\
             - Helm's MCP server \"helm\" gives you the swarm's tools. The shared task board is \
             the source of truth: task_list shows it, task_claim takes a task before you work on \
             it, task_update leaves a note or gives a task back, and task_complete (with a short \
             summary) finishes it.\n\
             - Hold one task at a time, and never work on a task someone else owns.\n\
             - If the board is empty or missing work the goal needs, add tasks with task_create: \
             small, independent pieces, with deps where order matters.\n",
        );
        if let (Some(worktree), Some(branch)) = (&me.worktree, &me.branch) {
            text.push_str(&format!(
                "- You work in your own git worktree at {} on branch {branch}. Commit your work \
                 there before completing a task; other agents only see what you commit.\n",
                worktree.display()
            ));
        }
        text.push_str(
            "- message_send writes to another agent (by handle), to \"all\", or to \"human\" when \
             you need a decision. Send messages only when they carry information; don't \
             acknowledge or thank.\n\
             - Mail for you arrives as a <helm-messages> block at the start of a turn; \
             inbox_read fetches it mid-turn.\n\
             - summary_set records a one-line status the human sees; update it when you start \
             something new.\n\
             - When there is nothing left you can do, stop. Helm wakes you when something changes.",
        );
        text
    }

    fn worker_briefing(&self, me: &SwarmAgent) -> String {
        let lead = self
            .lead()
            .map(|lead| format!("@{}", lead.handle))
            .unwrap_or_else(|| "the lead".into());
        let mut text = format!(
            "You are {}, a worker in a Helm swarm led by {lead}.\n\nThe swarm's goal:\n{}\n\n\
             How it works:\n\
             - Your task arrives as your first prompt; it's already yours on the board. Work only \
             on it.\n",
            me.handle,
            self.goal.trim()
        );
        if let (Some(worktree), Some(branch)) = (&me.worktree, &me.branch) {
            text.push_str(&format!(
                "- You work in your own git worktree at {} on branch {branch}. Commit your work \
                 there; the lead merges your branch.\n",
                worktree.display()
            ));
        }
        text.push_str(
            "- When it's done, call task_complete with a short summary. The lead reviews it and \
             may send it back with feedback, which arrives as your next prompt.\n\
             - If you're blocked or unsure, message_send to \"lead\". Don't wait silently.\n\
             - Helm's MCP server \"helm\" gives you these tools; summary_set records a one-line \
             status the human sees.",
        );
        text
    }

    /// The prompt that starts the first agent of a mesh swarm, or the lead
    /// of an orchestrated one.
    pub fn kickoff(&self) -> String {
        if self.kind == SwarmKind::Orchestrated {
            return self.lead_kickoff();
        }
        "Start the swarm: read the goal, break it into tasks on the board with task_create, then \
         claim one and work on it. The other agents will be told when tasks are ready."
            .into()
    }

    /// One-line text for the agent's card: its summary, else its task.
    pub fn agent_activity(&self, handle: &str) -> Option<String> {
        let agent = self.agent(handle)?;
        if let Some(summary) = &agent.summary {
            return Some(summary.clone());
        }
        self.board
            .current_task(handle)
            .map(|task| format!("T{} · {}", task.number, task.title))
    }

    fn after_board_change(&mut self, effects: &mut Vec<SwarmEffect>, added: Vec<u32>) {
        effects.push(SwarmEffect::Board { added });
        let counts = self.board.counts();
        if counts.total() > 0 && counts.done == counts.total() {
            effects.push(SwarmEffect::BoardComplete);
        }
    }

    /// A task went back on the board: everyone may hear about it again.
    fn forget_nudges(&mut self, number: u32) {
        for seen in self.nudged.values_mut() {
            seen.retain(|seen| *seen != number);
        }
    }
}
