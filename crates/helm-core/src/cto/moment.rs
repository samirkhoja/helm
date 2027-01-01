//! Moments: the places in past sessions where the human decided something.
//!
//! They are found without a model, by `helm-history`, and are all the CTO
//! learns from. Each keeps enough of what surrounded it to be understood on
//! its own.

use serde::{Deserialize, Serialize};

/// The longest text kept of each part, in characters. A moment is read by a
/// model, so what doesn't help it decide is only cost.
pub const MAX_SAID: usize = 2_000;
pub const MAX_BEFORE: usize = 700;
pub const MAX_PLAN: usize = 3_000;
const MAX_QUESTION: usize = 700;
const MAX_LABEL: usize = 160;
const MAX_ABOUT: usize = 300;

/// Where a moment was found.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    ClaudeCode,
    Codex,
    /// A thread in Helm, or an issue on one of its boards.
    Helm,
    /// A decision overruled in the Arch tab.
    Arch,
}

impl Origin {
    pub fn label(self) -> &'static str {
        match self {
            Origin::ClaudeCode => "Claude Code",
            Origin::Codex => "Codex",
            Origin::Helm => "Helm",
            Origin::Arch => "Arch tab",
        }
    }
}

/// One of the answers a question offered.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Offered {
    pub label: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub about: String,
}

/// What the human did.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "what", rename_all = "snake_case")]
pub enum What {
    /// Answered an agent's question.
    Picked {
        question: String,
        options: Vec<Offered>,
        /// Which options, by position. Empty when they answered in their own
        /// words.
        chosen: Vec<usize>,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        said: String,
    },
    /// Approved a plan, or sent it back.
    Plan {
        plan: String,
        approved: bool,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        said: String,
    },
    /// Typed a message.
    Said {
        text: String,
        /// The end of what the agent had said, which it may answer.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        before: String,
    },
    /// Replaced a decision an agent had made.
    Overruled {
        title: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        was: String,
        now: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        why: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Moment {
    /// The same every time the same moment is read.
    pub id: String,
    pub from: Origin,
    pub session: String,
    /// The folder of the project it was in.
    pub project: String,
    /// When, in milliseconds since the Unix epoch.
    pub at: i64,
    #[serde(flatten)]
    pub what: What,
}

impl Moment {
    /// Cuts each part to the most that's kept of it.
    pub fn trimmed(mut self) -> Self {
        match &mut self.what {
            What::Picked {
                question,
                options,
                said,
                ..
            } => {
                head(question, MAX_QUESTION);
                head(said, MAX_SAID);
                for option in options {
                    head(&mut option.label, MAX_LABEL);
                    head(&mut option.about, MAX_ABOUT);
                }
            }
            What::Plan { plan, said, .. } => {
                head(plan, MAX_PLAN);
                head(said, MAX_SAID);
            }
            What::Said { text, before } => {
                head(text, MAX_SAID);
                tail(before, MAX_BEFORE);
            }
            What::Overruled {
                title,
                was,
                now,
                why,
            } => {
                head(title, MAX_LABEL);
                for text in [was, now, why] {
                    head(text, MAX_QUESTION);
                }
            }
        }
        self
    }

    /// Runs `change` over every piece of text in it.
    pub fn each_text(&mut self, mut change: impl FnMut(&mut String)) {
        match &mut self.what {
            What::Picked {
                question,
                options,
                said,
                ..
            } => {
                change(question);
                for option in options {
                    change(&mut option.label);
                    change(&mut option.about);
                }
                change(said);
            }
            What::Plan { plan, said, .. } => {
                change(plan);
                change(said);
            }
            What::Said { text, before } => {
                change(text);
                change(before);
            }
            What::Overruled {
                title,
                was,
                now,
                why,
            } => {
                for text in [title, was, now, why] {
                    change(text);
                }
            }
        }
    }

    /// The labels of the options picked.
    pub fn picked(&self) -> Vec<&str> {
        match &self.what {
            What::Picked {
                options, chosen, ..
            } => chosen
                .iter()
                .filter_map(|at| options.get(*at))
                .map(|option| option.label.as_str())
                .collect(),
            _ => Vec::new(),
        }
    }

    /// What the human did, in a line: evidence for a record.
    pub fn in_a_line(&self) -> String {
        match &self.what {
            What::Picked { question, said, .. } => {
                let mut answer = self.picked().join(", ");
                if !said.is_empty() {
                    if !answer.is_empty() {
                        answer.push_str(". ");
                    }
                    answer.push_str(said);
                }
                format!("{} → {}", one_line(question), one_line(&answer))
            }
            What::Plan {
                approved: true,
                plan,
                ..
            } => format!("Approved a plan: {}", one_line(title_of(plan))),
            What::Plan { said, plan, .. } => {
                let why = if said.is_empty() {
                    title_of(plan)
                } else {
                    said
                };
                format!("Sent a plan back: {}", one_line(why))
            }
            What::Said { text, .. } => one_line(text),
            What::Overruled { title, now, .. } => {
                format!("Overruled {}: {}", one_line(title), one_line(now))
            }
        }
    }

    /// The moment as the model that learns from it reads it. `label` is what
    /// it's called there, such as M3.
    pub fn for_reading(&self, label: &str) -> String {
        let mut out = format!("[{label}] ");
        match &self.what {
            What::Picked {
                question,
                options,
                chosen,
                said,
            } => {
                out += &format!("An agent asked: {question}\n");
                for (at, option) in options.iter().enumerate() {
                    let mark = if chosen.contains(&at) {
                        "PICKED"
                    } else {
                        "passed over"
                    };
                    out += &format!("  - ({mark}) {}", option.label);
                    if !option.about.is_empty() {
                        out += &format!(": {}", option.about);
                    }
                    out.push('\n');
                }
                if !said.is_empty() {
                    out += &format!("  In their own words: {said}\n");
                }
            }
            What::Plan {
                plan,
                approved,
                said,
            } => {
                out += if *approved {
                    "They APPROVED this plan"
                } else {
                    "They SENT BACK this plan"
                };
                if said.is_empty() {
                    out += ":\n";
                } else {
                    out += &format!(", saying: {said}\nThe plan:\n");
                }
                out += plan;
                out.push('\n');
            }
            What::Said { text, before } => {
                if !before.is_empty() {
                    out += &format!("The agent had said: …{before}\n");
                }
                out += &format!("They wrote: {text}\n");
            }
            What::Overruled {
                title,
                was,
                now,
                why,
            } => {
                out += &format!("They overruled an agent's decision, {title}.\n");
                if !was.is_empty() {
                    out += &format!("  Was: {was}\n");
                }
                out += &format!("  Now: {now}\n");
                if !why.is_empty() {
                    out += &format!("  Why: {why}\n");
                }
            }
        }
        out
    }

    /// Whether the CTO can be tried on it: a question with an answer that is
    /// known.
    pub fn is_question(&self) -> bool {
        matches!(&self.what, What::Picked { options, chosen, said, .. }
            if options.len() >= 2 && (!chosen.is_empty() || !said.is_empty()))
    }
}

/// Moments in the order they're learned from, cut into amounts a model reads
/// well in one go. Each has moments of one project, oldest first.
pub fn batches(mut moments: Vec<Moment>, max_chars: usize, max_count: usize) -> Vec<Vec<Moment>> {
    moments.sort_by(|a, b| (&a.project, a.at, &a.id).cmp(&(&b.project, b.at, &b.id)));
    let mut batches: Vec<Vec<Moment>> = Vec::new();
    let mut size = 0;
    for moment in moments {
        let length = moment.for_reading("M99").chars().count();
        let fits = batches.last().is_some_and(|batch| {
            batch.len() < max_count
                && size + length <= max_chars
                && batch
                    .first()
                    .is_some_and(|first| first.project == moment.project)
        });
        if fits {
            size += length;
            if let Some(batch) = batches.last_mut() {
                batch.push(moment);
            }
        } else {
            size = length;
            batches.push(vec![moment]);
        }
    }
    batches
}

fn title_of(plan: &str) -> &str {
    plan.lines()
        .map(|line| line.trim_start_matches('#').trim())
        .find(|line| !line.is_empty())
        .unwrap_or("a plan")
}

/// Text on one line, without runs of blanks.
pub(super) fn one_line(text: &str) -> String {
    let mut line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    head(&mut line, 240);
    line
}

fn head(text: &mut String, max: usize) {
    if let Some((at, _)) = text.char_indices().nth(max) {
        text.truncate(at);
        text.push('…');
    }
}

/// Keeps the end, where an agent says what it wants to know.
fn tail(text: &mut String, max: usize) {
    let count = text.chars().count();
    if count > max
        && let Some((at, _)) = text.char_indices().nth(count - max)
    {
        text.replace_range(..at, "");
    }
}
