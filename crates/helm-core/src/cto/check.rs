//! Trying the CTO on questions the human has already answered.
//!
//! The newest answers are held back. What came before them is learned first,
//! the CTO is asked those questions, and only then is the rest learned. So
//! nothing it's tried on, or that came after, is in what it knows.

use serde::{Deserialize, Serialize};

use super::{Moment, Ruling, What};

/// One question in this many is held back.
const HELD_BACK: usize = 5;
/// Fewer say too little; more cost too much.
pub const MIN_TRIED: usize = 4;
const MAX_TRIED: usize = 30;

/// The time the held-back questions start at. What's from before is learned
/// before the check, the rest after it. `None` when there are too few
/// answered questions to try it on.
pub fn cut(moments: &[Moment]) -> Option<i64> {
    let mut times: Vec<i64> = moments
        .iter()
        .filter(|moment| moment.is_question())
        .map(|moment| moment.at)
        .collect();
    times.sort_unstable();
    let count = (times.len() / HELD_BACK).min(MAX_TRIED);
    if count < MIN_TRIED {
        return None;
    }
    times.get(times.len() - count).copied()
}

/// The questions to try, oldest first.
pub fn held_back<'a>(moments: impl IntoIterator<Item = &'a Moment>, cut: i64) -> Vec<&'a Moment> {
    let mut held: Vec<&Moment> = moments
        .into_iter()
        .filter(|moment| moment.at >= cut && moment.is_question())
        .collect();
    held.sort_by_key(|moment| (moment.at, moment.id.clone()));
    held.truncate(MAX_TRIED);
    held
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// It chose what they chose.
    Agreed,
    /// It would have asked them.
    Asked,
    /// It chose something else.
    Wrong,
}

/// How one question went.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Trial {
    /// The moment it was tried on.
    pub moment: String,
    pub outcome: Outcome,
    /// What it chose, by position.
    #[serde(default)]
    pub option: Option<usize>,
    /// What it would have guessed, when it would have asked.
    #[serde(default)]
    pub lean: Option<usize>,
    pub why: String,
    /// What it went by, as it was then.
    #[serde(default)]
    pub records: Vec<u32>,
}

impl Trial {
    pub fn new(moment: &Moment, ruling: &Ruling) -> Self {
        let chosen = match &moment.what {
            What::Picked { chosen, .. } => chosen.as_slice(),
            _ => &[],
        };
        match ruling {
            Ruling::Human { why, lean } => Self {
                moment: moment.id.clone(),
                outcome: Outcome::Asked,
                option: None,
                lean: *lean,
                why: why.clone(),
                records: Vec::new(),
            },
            Ruling::Answer {
                option,
                why,
                records,
                ..
            } => Self {
                moment: moment.id.clone(),
                // It can only give one, so where they picked several, one of
                // them is not the same answer.
                outcome: if chosen == [*option] {
                    Outcome::Agreed
                } else {
                    Outcome::Wrong
                },
                option: Some(*option),
                lean: None,
                why: why.clone(),
                records: records.clone(),
            },
        }
    }
}

/// How the whole check went.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Score {
    pub agreed: usize,
    pub asked: usize,
    pub wrong: usize,
    /// How many of all of them "take the agent's first option" gets right.
    /// Agents put what they recommend first, so this is what the CTO has to
    /// beat to be worth anything.
    pub first_option: usize,
    /// How often it had a guess when it would have asked, and how many of
    /// those were what they chose.
    pub leaned: usize,
    pub leaned_right: usize,
}

impl Score {
    pub fn of<'a>(trials: &'a [Trial], moment: impl Fn(&str) -> Option<&'a Moment>) -> Self {
        let mut score = Self::default();
        for trial in trials {
            match trial.outcome {
                Outcome::Agreed => score.agreed += 1,
                Outcome::Asked => score.asked += 1,
                Outcome::Wrong => score.wrong += 1,
            }
            let Some(What::Picked { chosen, .. }) = moment(&trial.moment).map(|m| &m.what) else {
                continue;
            };
            if chosen.as_slice() == [0] {
                score.first_option += 1;
            }
            if let Some(lean) = trial.lean {
                score.leaned += 1;
                score.leaned_right += usize::from(chosen.as_slice() == [lean]);
            }
        }
        score
    }

    pub fn total(&self) -> usize {
        self.agreed + self.asked + self.wrong
    }

    /// How many it answered by itself.
    pub fn answered(&self) -> usize {
        self.agreed + self.wrong
    }
}
