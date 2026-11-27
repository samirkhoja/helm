//! The loop guard: stops a swarm from running away.
//!
//! Three limits, any of which pauses the swarm and asks the human:
//! - each agent gets at most `max_auto_turns` turns started by Helm (not by
//!   the human) within `guard_window_ms`;
//! - the swarm gets at most `turn_budget` such turns in all;
//! - two agents may exchange at most `max_pair_exchanges` messages while no
//!   task moves forward (agents politely thanking each other forever).

use std::collections::{HashMap, VecDeque};

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GuardLimits {
    pub max_auto_turns: u32,
    pub guard_window_ms: i64,
    pub turn_budget: u32,
    pub max_pair_exchanges: u32,
}

impl Default for GuardLimits {
    fn default() -> Self {
        Self {
            max_auto_turns: 30,
            guard_window_ms: 10 * 60 * 1000,
            turn_budget: 300,
            max_pair_exchanges: 12,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct LoopGuard {
    turns: HashMap<String, VecDeque<i64>>,
    pairs: HashMap<(String, String), u32>,
}

impl LoopGuard {
    /// Records a turn Helm is about to start for `handle`, or says why it
    /// shouldn't. `used` is the swarm's running total, which the caller keeps
    /// (and persists).
    pub fn begin_auto_turn(
        &mut self,
        handle: &str,
        used: u32,
        limits: &GuardLimits,
        now: i64,
    ) -> Result<(), String> {
        if used >= limits.turn_budget {
            return Err(format!(
                "The swarm used its budget of {} automatic turns.",
                limits.turn_budget
            ));
        }
        let turns = self.turns.entry(handle.to_string()).or_default();
        while turns
            .front()
            .is_some_and(|at| now - at >= limits.guard_window_ms)
        {
            turns.pop_front();
        }
        if turns.len() as u32 >= limits.max_auto_turns {
            return Err(format!(
                "{handle} was started {} times in {} minutes without you.",
                turns.len(),
                limits.guard_window_ms / 60_000
            ));
        }
        turns.push_back(now);
        Ok(())
    }

    /// Records a message between two agents, or says why the swarm should stop.
    pub fn note_message(
        &mut self,
        from: &str,
        to: &str,
        limits: &GuardLimits,
    ) -> Result<(), String> {
        let key = if from <= to {
            (from.to_string(), to.to_string())
        } else {
            (to.to_string(), from.to_string())
        };
        let count = self.pairs.entry(key).or_default();
        *count += 1;
        if *count > limits.max_pair_exchanges {
            return Err(format!(
                "{from} and {to} exchanged {} messages while no task moved.",
                *count - 1
            ));
        }
        Ok(())
    }

    /// A task moved forward: conversations so far were productive.
    pub fn note_progress(&mut self) {
        self.pairs.clear();
    }

    /// Forgets everything, as when the human resumes a paused swarm.
    pub fn reset(&mut self) {
        self.turns.clear();
        self.pairs.clear();
    }
}
