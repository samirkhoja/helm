//! What the CTO is asked to decide while agents work a board, and what comes
//! of it.
//!
//! A model proposes; the functions here decide whether that counts. What they
//! won't let it decide goes to the human, with what the CTO made of it.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::tools::record_ids;
use super::{Knowledge, Offered};
use crate::ProjectId;

/// How often the CTO may send an issue's work back before the human decides.
pub const MAX_ROUNDS: u32 = 3;
/// How often one issue may turn to the CTO: past that, something is wrong.
pub const MAX_CASES: u32 = 20;
const MAX_WHY: usize = 500;
const MAX_SAY: usize = 400;
const MAX_POINTS: usize = 6;
const MAX_POINT: usize = 400;

/// What a case is about.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "about", rename_all = "snake_case")]
pub enum Matter {
    /// An agent asked for a decision.
    Question {
        id: u64,
        text: String,
        options: Vec<Offered>,
        /// Its agent says so.
        #[serde(default)]
        hard_to_undo: bool,
    },
    /// An agent wants to run something that isn't on the project's list.
    Command { request: u64, command: String },
    /// An agent finished, and its branch is up to date.
    Review {
        summary: String,
        #[serde(default)]
        tested: String,
    },
}

impl Matter {
    pub fn label(&self) -> &'static str {
        match self {
            Matter::Question { .. } => "Question",
            Matter::Command { .. } => "Command",
            Matter::Review { .. } => "Review",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decided", rename_all = "snake_case")]
pub enum Decided {
    Picked {
        option: usize,
    },
    Allowed,
    Refused,
    Approved,
    SentBack {
        points: Vec<String>,
    },
    /// It's the human's to decide.
    Passed,
}

/// What a run came to, once it has been checked.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Decision {
    #[serde(flatten)]
    pub decided: Decided,
    /// For the human.
    pub why: String,
    /// For the agent, which works in a repository others may read.
    #[serde(default)]
    pub say: String,
    #[serde(default)]
    pub records: Vec<u32>,
    /// What it would guess, when it passed on a question.
    #[serde(default)]
    pub lean: Option<usize>,
}

impl Decision {
    pub fn passed(why: impl Into<String>) -> Self {
        Self {
            decided: Decided::Passed,
            why: why.into(),
            say: String::new(),
            records: Vec::new(),
            lean: None,
        }
    }

    pub fn is_passed(&self) -> bool {
        self.decided == Decided::Passed
    }
}

/// A decision of the CTO's that was put to use, or handed to the human.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ruled {
    pub id: u64,
    pub at: i64,
    pub board: ProjectId,
    /// The project's folder.
    pub project: String,
    pub issue: u32,
    pub issue_title: String,
    pub matter: Matter,
    #[serde(flatten)]
    pub decision: Decision,
    /// It wasn't at work yet, so the human decided with this beside them.
    #[serde(default)]
    pub only_suggested: bool,
    #[serde(default)]
    pub overruled: Option<Overruled>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Overruled {
    pub at: i64,
    /// What the human wants instead, in a line.
    pub to: String,
}

impl Ruled {
    /// What it decided, in a few words.
    pub fn outcome(&self) -> String {
        match (&self.decision.decided, &self.matter) {
            (Decided::Picked { option }, Matter::Question { options, .. }) => options
                .get(*option)
                .map_or_else(|| "Answered".into(), |option| option.label.clone()),
            (Decided::Picked { .. }, _) => "Answered".into(),
            (Decided::Allowed, _) => "Allowed".into(),
            (Decided::Refused, _) => "Not allowed".into(),
            (Decided::Approved, _) => "Looks good".into(),
            (Decided::SentBack { .. }, _) => "Sent back".into(),
            (Decided::Passed, Matter::Question { options, .. }) => {
                match self.decision.lean.and_then(|lean| options.get(lean)) {
                    Some(option) => format!("Left to you, likely {}", option.label),
                    None => "Left to you".into(),
                }
            }
            (Decided::Passed, _) => "Left to you".into(),
        }
    }

    /// Work it found good comes to the human anyway, who can send it back.
    pub fn can_be_overruled(&self) -> bool {
        !self.only_suggested
            && self.overruled.is_none()
            && !matches!(self.decision.decided, Decided::Passed | Decided::Approved)
    }
}

/// Why something is the human's whatever the CTO thinks, going by its words.
/// It can take too much; what it misses, the CTO is asked to name.
pub fn off_limits(text: &str) -> Option<&'static str> {
    const ALWAYS: &[(&str, &[&str])] = &[
        (
            "It's about money.",
            &[
                "price",
                "prices",
                "pricing",
                "billing",
                "payment",
                "payments",
                "refund",
                "refunds",
                "subscription",
                "subscriptions",
                "paywall",
                "paid plan",
            ],
        ),
        (
            "It's about publishing.",
            &[
                "publish",
                "published",
                "publishing",
                "deploy",
                "deployed",
                "deployment",
                "app store",
                "go live",
                "goes live",
                "announce",
            ],
        ),
        (
            "It's about security.",
            &[
                "password",
                "passwords",
                "credential",
                "credentials",
                "authentication",
                "authorization",
                "encryption",
                "encrypt",
                "encrypted",
                "vulnerability",
                "api key",
                "api keys",
                "access token",
                "private key",
                "permissions",
            ],
        ),
        (
            "It's about deleting data.",
            &[
                "delete data",
                "delete the data",
                "delete user",
                "delete users",
                "deletes data",
                "deleting data",
                "delete all",
                "drop table",
                "drop the table",
                "drop column",
                "drop the column",
                "truncate table",
                "truncate the table",
                "wipe the database",
                "wipe data",
                "wipe the data",
                "erase data",
                "erase the data",
                "purge data",
                "purge old data",
            ],
        ),
        (
            "It's about dropping something people may use.",
            &[
                "drop support",
                "dropping support",
                "remove support",
                "stop supporting",
                "end support",
                "deprecate",
                "deprecated",
                "remove the feature",
                "drop the feature",
                "breaking change",
            ],
        ),
    ];
    // Between spaces, so that only whole words are found.
    let mut words = String::from(" ");
    for word in text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
    {
        words.push_str(&word.to_lowercase());
        words.push(' ');
    }
    ALWAYS
        .iter()
        .find(|(_, named)| {
            named
                .iter()
                .any(|name| words.contains(&format!(" {name} ")))
        })
        .map(|(why, _)| *why)
}

/// The same, from what the CTO says a choice touches.
pub(super) fn touches(args: &Value) -> Result<Option<&'static str>, String> {
    let named = args
        .get("touches")
        .and_then(Value::as_array)
        .ok_or("Say what it touches, or give an empty list.")?;
    let reasons = named
        .iter()
        .map(|name| match name.as_str().unwrap_or_default() {
            "money" => Ok("It's about money."),
            "publishing" => Ok("It's about publishing."),
            "security" => Ok("It's about security."),
            "deleting_data" => Ok("It's about deleting data."),
            "dropping_something" => Ok("It's about dropping something people may use."),
            other => Err(format!("touches has no \"{other}\".")),
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(reasons.first().copied())
}

/// The records named in `args` that a decision in `project` can rest on.
/// `None` when two of them don't go together.
pub(super) fn grounds(
    knowledge: &Knowledge,
    args: &Value,
    project: &str,
) -> Result<Option<Vec<u32>>, String> {
    let mut holds = Vec::new();
    for id in record_ids(args, "records")? {
        let Some(record) = knowledge.get(id) else {
            return Err(format!("There is no record R{id}."));
        };
        if !knowledge.applies(record, Some(project)) {
            return Err(format!("R{id} belongs to another project."));
        }
        if !knowledge.conflicts_of(id).is_empty() {
            return Ok(None);
        }
        if knowledge.is_active(id) && !holds.contains(&id) {
            holds.push(id);
        }
    }
    Ok(Some(holds))
}

pub const HARD_TO_UNDO: &str = "It would be hard to undo.";
pub(super) const BOTH_WAYS: &str = "What you chose before points both ways.";

/// Reads what the CTO makes of a command. It's only asked about those that
/// Helm's own rules leave open, never about what's always the human's.
/// `Err` is for the model to put right.
pub fn on_command(knowledge: &Knowledge, args: &Value, project: &str) -> Result<Decision, String> {
    let why = said(args, "why", MAX_WHY)?;
    let Some(records) = grounds(knowledge, args, project)? else {
        return Ok(Decision::passed(BOTH_WAYS));
    };
    let is = |name: &str| args.get(name).and_then(Value::as_bool);
    let decision = |decided, say| Decision {
        decided,
        why: why.clone(),
        say,
        records: records.clone(),
        lean: None,
    };
    match args.get("allow").and_then(Value::as_str) {
        Some("yes") => {
            let (Some(inside), Some(undoable)) = (is("stays_inside"), is("can_be_undone")) else {
                return Err("Say whether it stays_inside and can_be_undone.".into());
            };
            if !inside {
                return Ok(Decision::passed(format!(
                    "It reaches outside the issue's folder. {why}"
                )));
            }
            if !undoable {
                return Ok(Decision::passed(format!("It couldn't be undone. {why}")));
            }
            Ok(decision(Decided::Allowed, String::new()))
        }
        Some("no") => Ok(decision(Decided::Refused, said(args, "say", MAX_SAY)?)),
        Some("ask") => Ok(decision(Decided::Passed, String::new())),
        _ => Err("allow is yes, no or ask.".into()),
    }
}

/// Reads a review of finished work. `rounds` is how often the CTO sent it
/// back already.
pub fn on_review(
    knowledge: &Knowledge,
    args: &Value,
    project: &str,
    rounds: u32,
) -> Result<Decision, String> {
    let why = said(args, "why", MAX_WHY)?;
    let Some(records) = grounds(knowledge, args, project)? else {
        return Ok(Decision::passed(BOTH_WAYS));
    };
    let decision = |decided| Decision {
        decided,
        why: why.clone(),
        say: String::new(),
        records: records.clone(),
        lean: None,
    };
    match args.get("verdict").and_then(Value::as_str) {
        Some("good") => Ok(decision(Decided::Approved)),
        Some("ask") => Ok(decision(Decided::Passed)),
        Some("send_back") => {
            let points: Vec<String> = args
                .get("points")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(|point| point.trim().to_string())
                .filter(|point| !point.is_empty())
                .collect();
            if points.is_empty() {
                return Err("Say what has to change, in points.".into());
            }
            if points.len() > MAX_POINTS {
                return Err(format!(
                    "At most {MAX_POINTS} points: those that matter most."
                ));
            }
            if points.iter().any(|point| point.chars().count() > MAX_POINT) {
                return Err(format!("Keep each point under {MAX_POINT} characters."));
            }
            if rounds >= MAX_ROUNDS {
                return Ok(Decision::passed(format!(
                    "It was sent back {rounds} times, and still: {}",
                    points.join(" ")
                )));
            }
            Ok(decision(Decided::SentBack { points }))
        }
        _ => Err("verdict is good, send_back or ask.".into()),
    }
}

/// A piece of text a decision has to come with.
pub(super) fn said(args: &Value, name: &str, max: usize) -> Result<String, String> {
    let text = args
        .get(name)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    if text.is_empty() {
        return Err(format!("{name} is empty."));
    }
    let length = text.chars().count();
    if length > max {
        return Err(format!("{name} is {length} characters; keep it to {max}."));
    }
    Ok(text.to_string())
}

/// What an agent may hear. It works in a repository others may read, so the
/// name of another project doesn't reach it, and neither do record numbers,
/// which mean nothing to it. `None` leaves the reason out.
pub fn for_agent(say: &str, others: &[String]) -> Option<String> {
    (!tells(say, others) && !say.trim().is_empty()).then(|| say.trim().to_string())
}

/// Has a decision put again when what its agent would hear of it says too
/// much: points for a change can't simply be left out.
pub fn fit_for_agent(decision: Decision, others: &[String]) -> Result<Decision, String> {
    let points = match &decision.decided {
        Decided::SentBack { points } => points.as_slice(),
        _ => &[],
    };
    if points
        .iter()
        .chain([&decision.say])
        .any(|text| tells(text, others))
    {
        return Err(
            "What the agent hears may end up in a public repository. Put say and points without \
             record numbers (R12) or the names of other projects."
                .into(),
        );
    }
    Ok(decision)
}

/// Whether a text names another project, or a record.
fn tells(text: &str, others: &[String]) -> bool {
    let words: Vec<String> = text
        .split(|c: char| !(c.is_alphanumeric() || c == '-' || c == '_'))
        .map(str::to_lowercase)
        .collect();
    let named = others.iter().any(|other| {
        // Short or common folder names would silence everything.
        other.chars().count() > 3 && words.contains(&other.to_lowercase())
    });
    let numbered = words.iter().any(|word| {
        word.strip_prefix('r')
            .is_some_and(|rest| !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()))
    });
    named || numbered
}
