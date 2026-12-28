//! Wrapping a swarm up: the human finishes it, a peer swarm's branches are
//! combined into its integration branch, and the result goes to the human's
//! branch. (An orchestrated swarm's lead combines as it goes, with
//! `worker_merge`, and finishes itself with `swarm_finish`.)

use super::{AgentPhase, MergeResult, Swarm, SwarmEffect, SwarmKind, SwarmRole, SwarmState};

/// One peer's branch to merge into the integration branch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerMerge {
    pub handle: String,
    pub branch: String,
    pub message: String,
}

impl Swarm {
    /// The human finishes the swarm: every agent stops and Helm starts no
    /// more turns. Merges waiting for approval are dropped.
    pub fn finish_now(&mut self, now: i64) -> Vec<SwarmEffect> {
        if self.state == SwarmState::Finished {
            return Vec::new();
        }
        self.state = SwarmState::Finished;
        self.paused_reason = None;
        self.merges.clear();
        // Helm's own prompts to the human ("the board is done…") are answered.
        for message in &mut self.mail.messages {
            if message.from == super::HELM {
                message.pending.retain(|pending| pending != super::HUMAN);
            }
        }
        if self.finish_summary.is_none() {
            self.finish_summary = Some("Finished by you.".into());
        }
        self.updated_at = now;
        let mut effects = Vec::new();
        for agent in &mut self.agents {
            agent.summary = None;
            if agent.phase == AgentPhase::Queued {
                agent.phase = AgentPhase::Stopped;
            }
            effects.push(SwarmEffect::StopWorker(agent.handle.clone()));
        }
        effects.push(SwarmEffect::Agents);
        effects
    }

    /// Peers whose branches haven't been combined yet, in roster order.
    pub fn combine_plan(&self) -> Vec<PeerMerge> {
        if self.kind != SwarmKind::Mesh || self.integration.is_none() {
            return Vec::new();
        }
        self.agents
            .iter()
            .filter(|agent| agent.role == SwarmRole::Peer && agent.phase != AgentPhase::Merged)
            .filter_map(|agent| {
                let branch = agent.branch.clone()?;
                let tasks: Vec<String> = self
                    .board
                    .tasks
                    .iter()
                    .filter(|task| {
                        task.owner.as_deref() == Some(agent.handle.as_str())
                            && task.status == super::TaskStatus::Done
                    })
                    .map(|task| format!("T{}", task.number))
                    .collect();
                let message = if tasks.is_empty() {
                    format!("Merge @{}'s work", agent.handle)
                } else {
                    format!("Merge @{}'s work ({})", agent.handle, tasks.join(", "))
                };
                Some(PeerMerge {
                    handle: agent.handle.clone(),
                    branch,
                    message,
                })
            })
            .collect()
    }

    /// Records how combining one peer's branch went, and says so.
    pub fn record_peer_merge(
        &mut self,
        merge: &PeerMerge,
        result: &MergeResult,
        now: i64,
    ) -> String {
        let integration = self
            .integration
            .as_ref()
            .map(|integration| integration.branch.clone())
            .unwrap_or_default();
        match result {
            MergeResult::Merged { .. } | MergeResult::UpToDate => {
                if let Some(agent) = self
                    .agents
                    .iter_mut()
                    .find(|agent| agent.handle == merge.handle)
                {
                    agent.phase = AgentPhase::Merged;
                }
                self.updated_at = now;
                match result {
                    MergeResult::Merged { commit, .. } => {
                        format!("@{} merged as {commit}.{}", merge.handle, result.note())
                    }
                    _ => format!("@{} had nothing new.", merge.handle),
                }
            }
            MergeResult::Conflicts(files) => {
                let worktree = self
                    .integration
                    .as_ref()
                    .map(|integration| integration.worktree.display().to_string())
                    .unwrap_or_default();
                format!(
                    "@{}'s branch conflicts with {integration} in {}, so that merge was undone. \
                     Merge {} into {integration} yourself in {worktree}, commit, then combine \
                     again.",
                    merge.handle,
                    files.join(", "),
                    merge.branch
                )
            }
            MergeResult::Changed => format!("@{}'s work changed first.", merge.handle),
            MergeResult::Failed(error) => format!("@{} couldn't be merged: {error}", merge.handle),
        }
    }

    /// Whether every peer's branch is in the integration branch.
    pub fn combined(&self) -> bool {
        self.kind == SwarmKind::Mesh && self.integration.is_some() && self.combine_plan().is_empty()
    }
}
