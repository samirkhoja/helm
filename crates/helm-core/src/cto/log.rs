//! What stays of the CTO's decisions, whatever changes afterwards.
//!
//! A [`Ruled`] is for working with: it's marked when the human changes it, it
//! names records that can be edited or removed, and it goes when they have
//! the CTO forget. An entry here is written once. It holds copies, and what
//! happens later is another entry.

use serde::{Deserialize, Serialize};

use super::{Record, Ruled};
use crate::event::{model_setting, reasoning_setting};
use crate::{ConfigOption, ProjectId};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogEntry {
    /// In milliseconds since the Unix epoch.
    pub at: i64,
    pub board: ProjectId,
    /// The project's folder, for when the board is gone.
    pub project: String,
    #[serde(flatten)]
    pub what: Logged,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "entry", rename_all = "snake_case")]
pub enum Logged {
    /// The CTO decided, or left it to the human.
    Decision {
        ruled: Box<Ruled>,
        /// Who looked at it. `None` when nobody could, and for what was
        /// decided before there was a log.
        #[serde(default)]
        by: Option<DecidedBy>,
        #[serde(default)]
        seen: Seen,
        /// The records it rests on, as they were. What they come from is kept
        /// apart, by the ids in their evidence: those are the human's own
        /// words, which they can have forgotten.
        #[serde(default)]
        records: Vec<Record>,
    },
    /// The human changed a decision.
    Changed {
        /// The [`Ruled`] it was.
        ruling: u64,
        issue: u32,
        was: String,
        to: String,
    },
    /// From here on the CTO decides on this board, or no longer does.
    Delegating { on: bool },
    /// From here on this board's agents decide by themselves what's safe to
    /// run, so that the CTO isn't asked; or they no longer do.
    Auto { on: bool },
}

/// The agent behind a decision.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecidedBy {
    /// The harness, by its id.
    pub agent: String,
    /// As the agent names it to Helm. That can be an alias, which means
    /// another model later on, so what it said about it is kept too.
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub model_name: Option<String>,
    #[serde(default)]
    pub reasoning: Option<String>,
}

impl DecidedBy {
    /// From the settings an agent's session was on.
    pub fn new(agent: &str, config: &[ConfigOption]) -> Self {
        let model = model_setting(config);
        let value = |setting: Option<&ConfigOption>| Some(setting?.current_value()?.to_string());
        let model_name = model.and_then(|setting| {
            let current = setting.current_value()?;
            let mut choices = setting.choices().iter();
            let choice = choices.find(|choice| choice.value == current)?;
            Some(match choice.description.as_deref() {
                Some(about) if !about.is_empty() => format!("{}: {about}", choice.name),
                _ => choice.name.clone(),
            })
        });
        Self {
            agent: agent.to_string(),
            model: value(model),
            model_name,
            reasoning: value(reasoning_setting(config)),
        }
    }
}

/// The state of an issue's branch when the CTO looked.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seen {
    /// The last commit on it, in full.
    #[serde(default)]
    pub commit: Option<String>,
    /// For finished work, git's hash of every file it looked at. It isn't the
    /// commit's own when something wasn't committed.
    #[serde(default)]
    pub tree: Option<String>,
}
