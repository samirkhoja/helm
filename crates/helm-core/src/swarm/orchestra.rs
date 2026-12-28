//! Orchestrated swarms: a lead plans the board, starts workers for tasks,
//! reviews what they finish, and merges their branches into its own
//! integration branch.
//!
//! Helm pushes outcomes to the lead instead of making it poll: a worker that
//! completes its task, stops without finishing, or fails sends the lead a
//! message, and the Mailroom delivers them together in the lead's next turn.
//! Git work (diffs and merges) is the app's; the rules for when it may happen
//! are here.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{
    AgentPhase, DEFAULT_HANDLES, HUMAN, MergePolicy, MessageKind, Recipient, Swarm, SwarmAgent,
    SwarmEffect, SwarmKind, SwarmRole, SwarmState, TaskStatus,
};
use crate::ThreadId;

/// What a new worker runs on: its harness, and the model and reasoning
/// level it starts on (`None` keeps the agent's own default).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorkerSetup {
    pub harness: String,
    pub model: Option<String>,
    pub reasoning: Option<String>,
}

/// A merge the lead asked for that waits for the human.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeRequest {
    pub handle: String,
    pub task: u32,
    pub squash: bool,
    pub requested_at: i64,
}

/// A worker's changes at one moment, by git's own hashes: the commit its
/// branch forked from, and all its files with what isn't committed yet. The
/// same two mean exactly the same changes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkSnapshot {
    pub base: String,
    pub tree: String,
}

/// A merge that waits for its worker's turn to end: the worker called
/// `task_complete` but is still finishing its reply. See
/// [`Swarm::merge_after_turn`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitingMerge {
    pub handle: String,
    pub squash: bool,
    /// The human approved it; otherwise the lead asked for it.
    #[serde(default)]
    pub approved: bool,
    /// The changes they approved, when only those may be merged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewed: Option<WorkSnapshot>,
}

/// What to do about a merge whose worker's turn ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AfterTurn {
    /// Run this merge, then tell the lead how it went.
    Run(MergeJob),
    /// Settled without git; the lead is told.
    Done(Vec<SwarmEffect>),
}

/// A merge to run now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergeJob {
    pub handle: String,
    pub task: u32,
    /// The worker's branch, merged into the integration branch.
    pub branch: String,
    pub squash: bool,
    pub message: String,
    /// Merge only if the worker's changes are still exactly these.
    pub reviewed: Option<WorkSnapshot>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MergeDecision {
    /// Run this merge now (the lead may merge, or the human approved).
    Now(MergeJob),
    /// The swarm doesn't use worktrees: there is nothing to merge, so the
    /// task was simply accepted. What to tell the lead, and what to do.
    Accepted(String, Vec<SwarmEffect>),
    /// Recorded for the human to approve.
    AwaitingHuman,
    /// The worker is still finishing its turn: Helm merges when it ends
    /// and tells the lead. What to tell the lead now.
    AfterTurn(String),
}

/// How a merge the app ran turned out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MergeResult {
    Merged {
        /// The new commit's short hash.
        commit: String,
        /// Files of the architecture map that both sides had changed, where
        /// the merged branch's version was kept.
        taken: Vec<String>,
    },
    UpToDate,
    Conflicts(Vec<String>),
    /// Nothing was merged: the changes aren't the ones the human approved.
    Changed,
    Failed(String),
}

impl MergeResult {
    /// What to add about a merge that settled the map's files by itself.
    pub(super) fn note(&self) -> String {
        match self {
            MergeResult::Merged { taken, .. } if !taken.is_empty() => format!(
                " Both sides had changed {}, so the merged branch's version was kept; \
                 arch_read shows the map as it is now.",
                taken.join(", ")
            ),
            _ => String::new(),
        }
    }
}

impl Swarm {
    pub fn workers(&self) -> impl Iterator<Item = &SwarmAgent> {
        self.agents
            .iter()
            .filter(|agent| agent.role == SwarmRole::Worker)
    }

    /// Workers running now (not queued, merged or stopped).
    pub fn active_workers(&self) -> usize {
        self.workers()
            .filter(|worker| worker.phase == AgentPhase::Active)
            .count()
    }

    fn agent_mut(&mut self, handle: &str) -> Option<&mut SwarmAgent> {
        self.agents.iter_mut().find(|agent| agent.handle == handle)
    }

    fn free_handle(&self) -> String {
        DEFAULT_HANDLES
            .iter()
            .map(|handle| handle.to_string())
            .chain((1..).map(|n| format!("w{n}")))
            .find(|handle| self.agent(handle).is_none())
            .expect("an unused handle")
    }

    /// The prompt that starts a worker on its task.
    pub fn worker_brief(&self, handle: &str) -> Option<String> {
        let worker = self.agent(handle)?;
        let task = self.board.current_task(handle)?;
        let lead = self
            .lead()
            .map(|lead| format!("@{}", lead.handle))
            .unwrap_or_else(|| "the lead".into());
        let mut prompt = format!("Your task from {lead}: T{} · {}", task.number, task.title);
        if !task.detail.is_empty() {
            prompt.push_str(&format!("\n\n{}", task.detail));
        }
        if let Some(brief) = worker.brief.as_ref().filter(|brief| !brief.is_empty()) {
            prompt.push_str(&format!("\n\n{brief}"));
        }
        prompt.push_str(
            "\n\nWhen it's done, commit your work and call task_complete with a short summary; \
             the lead reviews and merges it. If you're blocked, message_send to \"lead\".",
        );
        Some(prompt)
    }

    /// Whether the human chose what workers run on, so the lead can't.
    pub fn workers_fixed(&self) -> bool {
        self.settings.worker_harness.is_some()
    }

    /// What a new worker runs on: what the human chose for every worker,
    /// if they did. Otherwise the harness, model and reasoning level the
    /// lead asked for in `args`; without a harness, the lead's own, and
    /// without a model or reasoning level, the agent's own (`None`).
    pub fn worker_agent(&self, lead: &str, args: &Value) -> Result<WorkerSetup, String> {
        if let Some(harness) = &self.settings.worker_harness {
            return Ok(WorkerSetup {
                harness: harness.clone(),
                model: self.settings.worker_model.clone(),
                reasoning: self.settings.worker_reasoning.clone(),
            });
        }
        let given = |key: &str| -> Result<Option<String>, String> {
            Ok(super::tools::optional_str(args, key)?
                .map(|text| text.trim().to_string())
                .filter(|text| !text.is_empty()))
        };
        let (harness, model, reasoning) = (given("harness")?, given("model")?, given("reasoning")?);
        let harness = harness
            .or_else(|| self.agent(lead).map(|lead| lead.harness.clone()))
            .unwrap_or_default();
        Ok(WorkerSetup {
            harness,
            model,
            reasoning,
        })
    }

    /// Starts a worker on a task: an existing one (`task`) or a new one
    /// (`title`), on `setup` (see [`Swarm::worker_agent`]). It runs at once
    /// if there is a free slot, else it queues.
    pub fn spawn_worker(
        &mut self,
        lead: &str,
        args: &Value,
        setup: WorkerSetup,
        now: i64,
    ) -> Result<(Value, Vec<SwarmEffect>), String> {
        let WorkerSetup {
            harness,
            model,
            reasoning,
        } = setup;
        if self.kind != SwarmKind::Orchestrated {
            return Err("Only an orchestrated swarm's lead can start workers.".into());
        }
        let brief = args
            .get("brief")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string();
        let mut effects = Vec::new();
        let number = match args.get("task") {
            Some(value) if !value.is_null() => {
                super::tools::as_number(value).ok_or("task must be a task number like 3.")?
            }
            _ => {
                let title = args
                    .get("title")
                    .and_then(Value::as_str)
                    .ok_or("Give the task to work on, or a title for a new one.")?;
                let detail = args
                    .get("detail")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let number = self
                    .board
                    .create(super::Actor::Agent(lead), title, detail, &[], now)
                    .map_err(|error| error.to_string())?;
                effects.push(SwarmEffect::Board {
                    added: vec![number],
                });
                number
            }
        };
        let handle = self.free_handle();
        self.board
            .claim(number, &handle, now)
            .map_err(|error| error.to_string().replace(&handle, "the new worker"))?;
        let phase = if self.active_workers() < self.settings.max_workers as usize {
            AgentPhase::Active
        } else {
            AgentPhase::Queued
        };
        self.agents.push(SwarmAgent {
            handle: handle.clone(),
            role: SwarmRole::Worker,
            thread: ThreadId::new(),
            harness: harness.clone(),
            model: model.clone(),
            reasoning: reasoning.clone(),
            summary: None,
            worktree: None,
            branch: None,
            phase,
            brief: (!brief.is_empty()).then_some(brief),
        });
        self.updated_at = now;
        effects.push(SwarmEffect::Board { added: Vec::new() });
        effects.push(SwarmEffect::Agents);
        if phase == AgentPhase::Active {
            effects.push(SwarmEffect::StartWorker(handle.clone()));
        }
        let mut note = if phase == AgentPhase::Active {
            "It starts now. Helm tells you when it finishes, stops or fails.".to_string()
        } else {
            "All worker slots are busy; it starts when one frees up.".to_string()
        };
        let picked = ["harness", "model", "reasoning"].iter().any(|key| {
            args.get(*key)
                .and_then(Value::as_str)
                .is_some_and(|value| !value.trim().is_empty())
        });
        if self.workers_fixed() && picked {
            note.push_str(
                " The human chose what every worker runs on, so the harness, model and \
                 reasoning you passed don't apply.",
            );
        }
        Ok((
            json!({
                "worker": handle,
                "task": number,
                "harness": harness,
                "model": model,
                "reasoning": reasoning,
                "state": if phase == AgentPhase::Active { "starting" } else { "queued" },
                "note": note,
            }),
            effects,
        ))
    }

    /// Starts the next queued worker if a slot is free.
    fn promote_queued(&mut self, effects: &mut Vec<SwarmEffect>) {
        while self.active_workers() < self.settings.max_workers as usize {
            let Some(next) = self
                .agents
                .iter_mut()
                .find(|agent| agent.role == SwarmRole::Worker && agent.phase == AgentPhase::Queued)
            else {
                return;
            };
            next.phase = AgentPhase::Active;
            effects.push(SwarmEffect::StartWorker(next.handle.clone()));
        }
    }

    pub fn worker_status(&self) -> Value {
        json!({
            "max_workers": self.settings.max_workers,
            "merge_policy": match self.settings.merge_policy {
                MergePolicy::AskHuman => "the human approves each merge",
                MergePolicy::LeadMerges => "you merge",
            },
            "workers": self.workers().map(|worker| {
                let task = self
                    .board
                    .tasks
                    .iter()
                    .find(|task| task.owner.as_deref() == Some(&worker.handle) && !task.status.is_closed())
                    .or_else(|| self.board.tasks.iter().rev().find(|task| task.owner.as_deref() == Some(&worker.handle)));
                json!({
                    "handle": worker.handle,
                    "phase": worker.phase.label().to_lowercase(),
                    "harness": worker.harness,
                    "model": worker.model,
                    "reasoning": worker.reasoning,
                    "task": task.map(|task| task.number),
                    "task_status": task.map(|task| task.status.key()),
                    "summary": worker.summary,
                    "branch": worker.branch,
                    "merge_waiting_for_human": self.merges.iter().any(|merge| merge.handle == worker.handle),
                })
            }).collect::<Vec<_>>(),
        })
    }

    /// The lead sends work in review back to its worker.
    pub fn request_changes(
        &mut self,
        lead: &str,
        handle: &str,
        feedback: &str,
        now: i64,
    ) -> Result<(Value, Vec<SwarmEffect>), String> {
        let worker = self.worker(handle)?;
        if worker.phase != AgentPhase::Active {
            return Err(format!(
                "@{handle} is {}.",
                worker.phase.label().to_lowercase()
            ));
        }
        let task = self
            .board
            .tasks
            .iter()
            .find(|task| {
                task.owner.as_deref() == Some(handle)
                    && matches!(task.status, TaskStatus::Review | TaskStatus::InProgress)
            })
            .map(|task| (task.number, task.status))
            .ok_or(format!("@{handle} has no task in review."))?;
        if task.1 == TaskStatus::Review {
            self.board
                .reopen(task.0, now)
                .map_err(|error| error.to_string())?;
        }
        self.merges.retain(|merge| merge.handle != handle);
        self.idle_reported.remove(handle);
        let (_, mut effects) = self.send(
            lead,
            Recipient::Agent(handle.to_string()),
            &format!("Changes requested on T{}:\n{feedback}", task.0),
            MessageKind::Message,
            now,
        )?;
        effects.push(SwarmEffect::Board { added: Vec::new() });
        Ok((
            json!({ "sent": handle, "task": task.0, "status": "in_progress" }),
            effects,
        ))
    }

    /// The lead (or the human) stops a worker; its task goes back on the board.
    pub fn stop_worker(
        &mut self,
        handle: &str,
        now: i64,
    ) -> Result<(Value, Vec<SwarmEffect>), String> {
        let worker = self.worker(handle)?;
        if matches!(worker.phase, AgentPhase::Merged | AgentPhase::Stopped) {
            return Err(format!("@{handle} has already finished."));
        }
        let open: Vec<u32> = self
            .board
            .tasks
            .iter()
            .filter(|task| {
                task.owner.as_deref() == Some(handle)
                    && matches!(task.status, TaskStatus::InProgress | TaskStatus::Review)
            })
            .map(|task| task.number)
            .collect();
        for number in &open {
            if let Some(task) = self
                .board
                .tasks
                .iter_mut()
                .find(|task| task.number == *number)
            {
                task.status = TaskStatus::Todo;
                task.owner = None;
                task.updated_at = now;
                task.version += 1;
            }
        }
        if let Some(worker) = self.agent_mut(handle) {
            worker.phase = AgentPhase::Stopped;
            worker.summary = None;
        }
        self.merges.retain(|merge| merge.handle != handle);
        self.updated_at = now;
        let mut effects = vec![
            SwarmEffect::StopWorker(handle.to_string()),
            SwarmEffect::Board { added: Vec::new() },
            SwarmEffect::Agents,
        ];
        self.promote_queued(&mut effects);
        Ok((
            json!({ "stopped": handle, "returned_to_board": open }),
            effects,
        ))
    }

    fn worker(&self, handle: &str) -> Result<&SwarmAgent, String> {
        let handle = handle.trim().trim_start_matches('@');
        self.agent(handle)
            .filter(|agent| agent.role == SwarmRole::Worker)
            .ok_or_else(|| format!("There's no worker called \"{handle}\"."))
    }

    /// The lead asks to merge a worker's finished task.
    /// The lead asks to merge a worker's finished task. `busy` says whether
    /// the worker is still in its turn; then a merge that would happen now
    /// waits for the turn to end instead of being refused, so the lead
    /// doesn't have to ask again.
    pub fn request_merge(
        &mut self,
        handle: &str,
        squash: bool,
        busy: bool,
        now: i64,
    ) -> Result<MergeDecision, String> {
        let handle = handle.trim().trim_start_matches('@').to_string();
        let worker = self.worker(&handle)?;
        if worker.phase != AgentPhase::Active {
            return Err(format!(
                "@{handle} is {}.",
                worker.phase.label().to_lowercase()
            ));
        }
        let task = self
            .board
            .tasks
            .iter()
            .find(|task| {
                task.owner.as_deref() == Some(handle.as_str()) && task.status == TaskStatus::Review
            })
            .map(|task| task.number)
            .ok_or(format!(
                "@{handle} has nothing in review. Merge once it calls task_complete."
            ))?;
        if self.merges.iter().any(|merge| merge.handle == handle) {
            return Ok(MergeDecision::AwaitingHuman);
        }
        let asks_human =
            worker.branch.is_some() && self.settings.merge_policy == MergePolicy::AskHuman;
        if busy && !asks_human {
            self.wait_for_turn(
                WaitingMerge {
                    handle: handle.clone(),
                    squash,
                    approved: false,
                    reviewed: None,
                },
                now,
            );
            return Ok(MergeDecision::AfterTurn(format!(
                "@{handle} is still finishing its turn. Helm merges its T{task} as soon as the \
                 turn ends and tells you how it went, so you don't need to ask again."
            )));
        }
        let Some(branch) = worker.branch.clone() else {
            // No worktrees: the work is already in the shared folder.
            let job = self.job(&handle, task, String::new(), squash);
            let (_, effects) = self.finish_merge(&job, &MergeResult::UpToDate, false, now);
            return Ok(MergeDecision::Accepted(
                format!("Accepted @{handle}'s T{task}; its work is already in the shared folder."),
                effects,
            ));
        };
        match self.settings.merge_policy {
            MergePolicy::LeadMerges => {
                Ok(MergeDecision::Now(self.job(&handle, task, branch, squash)))
            }
            MergePolicy::AskHuman => {
                self.merges.push(MergeRequest {
                    handle,
                    task,
                    squash,
                    requested_at: now,
                });
                self.updated_at = now;
                Ok(MergeDecision::AwaitingHuman)
            }
        }
    }

    fn job(&self, handle: &str, task: u32, branch: String, squash: bool) -> MergeJob {
        let title = self
            .board
            .get(task)
            .map(|task| task.title.clone())
            .unwrap_or_default();
        MergeJob {
            handle: handle.to_string(),
            task,
            branch,
            squash,
            message: format!("T{task}: {title} (@{handle})"),
            reviewed: None,
        }
    }

    /// The human approves a waiting merge: the job to run.
    pub fn approve_merge(&self, handle: &str) -> Option<MergeJob> {
        let request = self.merges.iter().find(|merge| merge.handle == handle)?;
        let branch = self.agent(handle)?.branch.clone()?;
        Some(self.job(handle, request.task, branch, request.squash))
    }

    /// The human approved a merge while its worker is still in its turn: it
    /// runs when the turn ends, if the changes are still those `reviewed`
    /// (when given). False if nothing waits for approval.
    pub fn approve_after_turn(
        &mut self,
        handle: &str,
        reviewed: Option<WorkSnapshot>,
        now: i64,
    ) -> bool {
        let Some(request) = self.merges.iter().find(|merge| merge.handle == handle) else {
            return false;
        };
        let waiting = WaitingMerge {
            handle: handle.to_string(),
            squash: request.squash,
            approved: true,
            reviewed,
        };
        self.wait_for_turn(waiting, now);
        true
    }

    fn wait_for_turn(&mut self, merge: WaitingMerge, now: i64) {
        self.waiting_merges
            .retain(|waiting| waiting.handle != merge.handle);
        self.waiting_merges.push(merge);
        self.updated_at = now;
    }

    /// `handle`'s turn ended: a merge waiting for it goes ahead. Nothing if
    /// none waits, or if things changed meanwhile (the lead sent the work
    /// back, stopped the worker, or the human declined).
    pub fn merge_after_turn(&mut self, handle: &str, now: i64) -> Option<AfterTurn> {
        let index = self
            .waiting_merges
            .iter()
            .position(|waiting| waiting.handle == handle)?;
        let waiting = self.waiting_merges.remove(index);
        self.updated_at = now;
        if waiting.approved {
            let job = self.approve_merge(handle)?;
            return Some(AfterTurn::Run(MergeJob {
                reviewed: waiting.reviewed,
                ..job
            }));
        }
        match self.request_merge(handle, waiting.squash, false, now) {
            Ok(MergeDecision::Now(job)) => Some(AfterTurn::Run(job)),
            Ok(MergeDecision::Accepted(text, mut effects)) => {
                effects.extend(self.tell_lead(&text, MessageKind::Note, now));
                Some(AfterTurn::Done(effects))
            }
            Ok(MergeDecision::AwaitingHuman | MergeDecision::AfterTurn(_)) | Err(_) => None,
        }
    }

    /// The human declines a waiting merge; the lead is told. An approval
    /// that waited for the worker's turn to end goes with it, so it can't
    /// stand for a later request.
    pub fn decline_merge(&mut self, handle: &str, now: i64) -> Vec<SwarmEffect> {
        let Some(index) = self.merges.iter().position(|merge| merge.handle == handle) else {
            return Vec::new();
        };
        let request = self.merges.remove(index);
        self.waiting_merges
            .retain(|waiting| waiting.handle != handle);
        self.tell_lead(
            &format!(
                "The human declined merging @{handle}'s T{}. Ask them why in your reply, or send \
                 @{handle} changes with worker_request_changes.",
                request.task
            ),
            MessageKind::Note,
            now,
        )
    }

    /// Records how a merge went. `tell_lead` is set when the lead isn't
    /// waiting on the result (the human approved it).
    pub fn finish_merge(
        &mut self,
        job: &MergeJob,
        result: &MergeResult,
        tell_lead: bool,
        now: i64,
    ) -> (String, Vec<SwarmEffect>) {
        if *result == MergeResult::Changed {
            // It goes on waiting for the human, so there's nothing to tell
            // the lead yet.
            let text = format!(
                "@{} changed its work after you approved the merge, so nothing was merged. \
                 Review it again.",
                job.handle
            );
            return (text, Vec::new());
        }
        self.merges.retain(|merge| merge.handle != job.handle);
        let mut effects = Vec::new();
        let text = match result {
            MergeResult::Merged { .. } | MergeResult::UpToDate => {
                let how = match result {
                    MergeResult::Merged { commit, .. } => format!("as {commit}"),
                    _ => "(it had no new commits)".into(),
                };
                self.accept(&job.handle, job.task, now);
                effects.push(SwarmEffect::StopWorker(job.handle.clone()));
                effects.push(SwarmEffect::Board { added: Vec::new() });
                effects.push(SwarmEffect::Agents);
                self.promote_queued(&mut effects);
                let integration = self
                    .integration
                    .as_ref()
                    .map(|integration| integration.branch.clone())
                    .unwrap_or_else(|| "your branch".into());
                format!(
                    "Merged @{}'s T{} into {integration} {how}.{}",
                    job.handle,
                    job.task,
                    result.note()
                )
            }
            MergeResult::Conflicts(files) => format!(
                "Merging @{}'s T{} stopped on conflicts in {}, so it was undone. Ask @{} to merge \
                 the integration branch into its branch and resolve them (worker_request_changes).",
                job.handle,
                job.task,
                files.join(", "),
                job.handle
            ),
            // Answered above.
            MergeResult::Changed => String::new(),
            MergeResult::Failed(error) => {
                format!("Merging @{}'s T{} failed: {error}", job.handle, job.task)
            }
        };
        if tell_lead {
            effects.extend(self.tell_lead(&text, MessageKind::Note, now));
        }
        (text, effects)
    }

    /// A task in review is accepted: done, and its worker is finished.
    fn accept(&mut self, handle: &str, task: u32, now: i64) {
        let _ = self.board.approve(task, now);
        if let Some(worker) = self.agent_mut(handle) {
            worker.phase = AgentPhase::Merged;
            worker.summary = None;
        }
        self.guard.note_progress();
        self.updated_at = now;
    }

    fn tell_lead(&mut self, body: &str, kind: MessageKind, now: i64) -> Vec<SwarmEffect> {
        let Some(lead) = self.lead().map(|lead| lead.handle.clone()) else {
            return Vec::new();
        };
        self.mail.post(
            super::HELM,
            Recipient::Agent(lead.clone()),
            vec![lead.clone()],
            body,
            kind,
            now,
        );
        vec![SwarmEffect::Mail(vec![lead])]
    }

    /// A worker finished its task: the lead hears about it.
    pub(crate) fn report_completion(
        &mut self,
        handle: &str,
        task: u32,
        summary: &str,
        now: i64,
    ) -> Vec<SwarmEffect> {
        let title = self
            .board
            .get(task)
            .map(|task| task.title.clone())
            .unwrap_or_default();
        self.idle_reported.insert(handle.to_string());
        self.tell_lead(
            &format!(
                "@{handle} finished T{task} · {title}. Its summary:\n{summary}\n\nReview it with \
                 worker_diff, then worker_merge, or worker_request_changes."
            ),
            MessageKind::Completion,
            now,
        )
    }

    /// A worker's turn ended without finishing its task: the lead hears
    /// about it once, with what the worker last said.
    pub fn worker_went_idle(
        &mut self,
        handle: &str,
        last_words: Option<&str>,
        now: i64,
    ) -> Vec<SwarmEffect> {
        let Some(worker) = self.agent(handle) else {
            return Vec::new();
        };
        if worker.role != SwarmRole::Worker
            || worker.phase != AgentPhase::Active
            || self.state != SwarmState::Running
            || self.idle_reported.contains(handle)
            || self.mail.pending_count(handle) > 0
        {
            return Vec::new();
        }
        let Some(task) = self
            .board
            .current_task(handle)
            .map(|task| (task.number, task.title.clone()))
        else {
            return Vec::new();
        };
        self.idle_reported.insert(handle.to_string());
        let said = last_words
            .map(|words| {
                let clipped: String = words.chars().take(1200).collect();
                format!(" Its last message:\n{clipped}")
            })
            .unwrap_or_default();
        self.tell_lead(
            &format!(
                "@{handle} stopped without finishing T{} · {}.{said}\n\nReply with \
                 worker_request_changes to keep it going, or worker_stop.",
                task.0, task.1
            ),
            MessageKind::Idle,
            now,
        )
    }

    /// A worker is working again; a later stop is news.
    pub fn worker_busy(&mut self, handle: &str) {
        self.idle_reported.remove(handle);
    }

    /// A worker's agent crashed or couldn't start.
    pub fn worker_failed(&mut self, handle: &str, error: &str, now: i64) -> Vec<SwarmEffect> {
        let Some(worker) = self.agent(handle) else {
            return Vec::new();
        };
        if worker.role != SwarmRole::Worker
            || worker.phase != AgentPhase::Active
            || self.idle_reported.contains(handle)
        {
            return Vec::new();
        }
        self.idle_reported.insert(handle.to_string());
        let clipped: String = error.chars().take(2000).collect();
        self.tell_lead(
            &format!(
                "@{handle}'s agent failed:\n{clipped}\n\nworker_request_changes restarts it; \
                 worker_stop puts its task back on the board."
            ),
            MessageKind::Failed,
            now,
        )
    }

    /// The lead declares the swarm done.
    pub fn finish(
        &mut self,
        lead: &str,
        summary: &str,
        now: i64,
    ) -> Result<(Value, Vec<SwarmEffect>), String> {
        let unmerged: Vec<String> = self
            .workers()
            .filter(|worker| matches!(worker.phase, AgentPhase::Active | AgentPhase::Queued))
            .map(|worker| format!("@{}", worker.handle))
            .collect();
        if !unmerged.is_empty() {
            return Err(format!(
                "{} still running. Merge or stop them first.",
                unmerged.join(", ")
            ));
        }
        let summary = summary.trim();
        if summary.is_empty() {
            return Err("Say briefly what the swarm did.".into());
        }
        let (_, mut effects) = self.send(
            lead,
            Recipient::Human,
            &format!("The swarm is done.\n\n{summary}"),
            MessageKind::Completion,
            now,
        )?;
        self.state = SwarmState::Finished;
        self.finish_summary = Some(summary.to_string());
        for agent in &mut self.agents {
            agent.summary = None;
        }
        self.updated_at = now;
        effects.push(SwarmEffect::Agents);
        Ok((
            json!({ "finished": true, "note": "The human reviews the integration branch and merges it." }),
            effects,
        ))
    }

    /// The instructions a lead gets.
    pub(crate) fn lead_briefing(&self, handle: &str) -> String {
        let mut text = format!(
            "You are {handle}, the lead of a Helm swarm.\n\nGoal:\n{}\n\n",
            self.goal.trim()
        );
        text.push_str(&format!(
            "How the swarm works:\n\
             - You plan and coordinate; workers do the work. Break the goal into tasks with \
             task_create (small, independent, with deps where order matters), then start a worker \
             for each ready task with worker_spawn. At most {} workers run at once; more queue.\n\
             - Each worker gets its own git worktree and branch from yours, and its task as its \
             brief. Put what it needs to know in the brief.\n\
             {}\n\
             - Helm tells you when a worker finishes (its task goes to review), stops without \
             finishing, or fails; those messages start your next turn. You don't need to poll.\n\
             - Review finished work with worker_diff. Then worker_merge it into your branch, or \
             send it back with worker_request_changes.{}\n\
             - worker_status shows every worker; worker_stop puts a worker's task back on the board.\n\
             - When every task is merged, call swarm_finish with a summary for the human.\n\
             - Write to the human with message_send to \"human\" when you need a decision.",
            self.settings.max_workers,
            self.workers_line(handle),
            match self.settings.merge_policy {
                MergePolicy::AskHuman => " The human approves each merge; Helm tells you when it's done.",
                MergePolicy::LeadMerges => "",
            }
        ));
        if let Some(integration) = &self.integration {
            text.push_str(&format!(
                "\n\nYour worktree is {} on branch {}. Workers' branches merge into it.",
                integration.worktree.display(),
                integration.branch
            ));
        }
        text
    }

    /// The briefing's line on what workers run on, and who decides.
    fn workers_line(&self, lead: &str) -> String {
        let setup = self.worker_default(lead);
        if self.workers_fixed() {
            format!(
                "- Every worker runs on {setup}, as the human chose. Leave worker_spawn's \
                 harness, model and reasoning out."
            )
        } else {
            format!(
                "- Workers run on {setup} unless you pass worker_spawn a harness, model or \
                 reasoning level; harness_list shows each harness with the models and reasoning \
                 levels it offers. A stronger model or more reasoning suits hard tasks; a faster \
                 model or less reasoning suits routine work."
            )
        }
    }

    /// What workers run on when the lead doesn't say, for its briefing.
    fn worker_default(&self, lead: &str) -> String {
        let setup = self.worker_agent(lead, &json!({})).unwrap_or_default();
        let model = match &setup.model {
            Some(model) => format!("model {model}"),
            None => "its default model".into(),
        };
        let reasoning = match &setup.reasoning {
            Some(reasoning) => format!("reasoning level {reasoning}"),
            None => "its default reasoning level".into(),
        };
        format!("{} with {model} and {reasoning}", setup.harness)
    }

    /// The prompt that starts an orchestrated swarm's lead.
    pub(crate) fn lead_kickoff(&self) -> String {
        "Start the swarm: plan the goal as tasks on the board with task_create, then start \
         workers for the ready ones with worker_spawn."
            .into()
    }

    /// Requests the human can act on, oldest first.
    pub fn pending_merges(&self) -> Vec<&MergeRequest> {
        self.merges.iter().collect()
    }

    /// Whether the human has something to look at in this swarm.
    pub fn needs_human(&self) -> usize {
        self.merges.len() + self.mail.pending_count(HUMAN)
    }
}
