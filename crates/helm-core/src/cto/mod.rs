//! What the CTO knows: the human's past choices, as a small graph.
//!
//! `helm-history` finds [`Moment`]s in past sessions without a model. A model
//! then turns them into [`Record`]s through the tools in [`tools`]: decisions
//! (what was chosen, where, why) and principles (how the human likes things
//! done), linked to each other. [`Knowledge`] keeps the rules a model isn't
//! trusted with: every record has evidence, newer beats older, what the human
//! wrote beats everything, and a project's decisions stay in that project.
//!
//! Nothing here does I/O.

mod around;
mod case;
mod check;
mod log;
mod moment;
mod tools;

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

pub use around::*;
pub use case::*;
pub use check::*;
pub use log::*;
pub use moment::*;
pub use tools::*;

const MAX_TITLE: usize = 120;
const MAX_CHOICE: usize = 400;
const MAX_WHY: usize = 500;
const MAX_TOPICS: usize = 5;
/// How many records one search gives back.
pub const MAX_FOUND: usize = 12;
/// How much of two records' words are the same when they likely say the same.
const ALIKE: f32 = 0.6;
/// The most records a run is told about that it hasn't seen.
const MAX_UNSEEN: usize = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// What was chosen once, in one project.
    Decision,
    /// How the human likes things done, anywhere.
    Principle,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub id: u32,
    pub kind: Kind,
    pub title: String,
    /// What was chosen, or what the principle says.
    pub choice: String,
    #[serde(default)]
    pub why: String,
    /// The folder of the project it applies in. `None` for a principle.
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub topics: Vec<String>,
    /// The moments it comes from. Empty only when the human wrote it.
    #[serde(default)]
    pub evidence: Vec<String>,
    /// When the human last showed it, in milliseconds since the Unix epoch.
    pub at: i64,
    /// The human wrote or changed it, so no model may.
    #[serde(default)]
    pub by_human: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkKind {
    /// A decision is an example of a principle.
    FollowsFrom,
    /// The human changed their mind: `to` no longer counts.
    Replaces,
    /// They can't both be right, and the human hasn't said which is.
    ConflictsWith,
    SimilarTo,
}

impl LinkKind {
    pub fn label(self) -> &'static str {
        match self {
            LinkKind::FollowsFrom => "follows from",
            LinkKind::Replaces => "replaces",
            LinkKind::ConflictsWith => "conflicts with",
            LinkKind::SimilarTo => "similar to",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Link {
    pub from: u32,
    pub to: u32,
    pub kind: LinkKind,
}

/// A record a model proposes, before it's checked.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Draft {
    pub principle: bool,
    pub title: String,
    pub choice: String,
    pub why: String,
    pub topics: Vec<String>,
    pub evidence: Vec<String>,
    pub follows_from: Vec<u32>,
    pub replaces: Vec<u32>,
    pub conflicts_with: Vec<u32>,
    pub similar_to: Vec<u32>,
}

/// What a change touched, for the app to save.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Changed {
    pub records: BTreeSet<u32>,
    pub removed: BTreeSet<u32>,
    pub links: bool,
}

/// A record that was looked up, with what it means for using it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found<'a> {
    pub record: &'a Record,
    /// Records it can't both be right with.
    pub conflicts: Vec<u32>,
    /// Principles it's an example of.
    pub follows_from: Vec<u32>,
}

/// Everything the CTO knows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Knowledge {
    records: BTreeMap<u32, Record>,
    links: BTreeSet<Link>,
    /// The highest number ever given out. A removed record's isn't used
    /// again: past rulings still name it.
    last_id: u32,
}

impl Knowledge {
    /// What was saved. Links to records that are gone are left out.
    pub fn restore(records: Vec<Record>, links: Vec<Link>, last_id: u32) -> Self {
        let records: BTreeMap<u32, Record> = records
            .into_iter()
            .map(|record| (record.id, record))
            .collect();
        let links = links
            .into_iter()
            .filter(|link| records.contains_key(&link.from) && records.contains_key(&link.to))
            .collect();
        let highest = records.keys().last().copied().unwrap_or(0);
        Self {
            records,
            links,
            last_id: last_id.max(highest),
        }
    }

    pub fn last_id(&self) -> u32 {
        self.last_id
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    pub fn len(&self) -> usize {
        self.records.len()
    }

    pub fn get(&self, id: u32) -> Option<&Record> {
        self.records.get(&id)
    }

    pub fn records(&self) -> impl Iterator<Item = &Record> {
        self.records.values()
    }

    pub fn links(&self) -> impl Iterator<Item = Link> + '_ {
        self.links.iter().copied()
    }

    /// Links to and from a record.
    pub fn links_of(&self, id: u32) -> impl Iterator<Item = Link> + '_ {
        self.links()
            .filter(move |link| link.from == id || link.to == id)
    }

    /// Whether it still counts: nothing newer has replaced it.
    pub fn is_active(&self, id: u32) -> bool {
        self.records.contains_key(&id) && self.replaced_by(id).is_none()
    }

    pub fn replaced_by(&self, id: u32) -> Option<u32> {
        self.links
            .iter()
            .find(|link| link.kind == LinkKind::Replaces && link.to == id)
            .map(|link| link.from)
    }

    /// Pairs only the human can settle.
    pub fn conflicts(&self) -> Vec<(u32, u32)> {
        self.links
            .iter()
            .filter(|link| {
                link.kind == LinkKind::ConflictsWith
                    && self.is_active(link.from)
                    && self.is_active(link.to)
            })
            .map(|link| (link.from, link.to))
            .collect()
    }

    fn conflicts_of(&self, id: u32) -> Vec<u32> {
        self.conflicts()
            .into_iter()
            .filter_map(|(a, b)| match id {
                _ if id == a => Some(b),
                _ if id == b => Some(a),
                _ => None,
            })
            .collect()
    }

    /// Adds what a model learned from `read`, the moments it was given.
    pub fn learn(&mut self, draft: Draft, read: &[Moment]) -> Result<(u32, Changed), String> {
        let title = text("title", &draft.title, MAX_TITLE)?;
        let choice = text("choice", &draft.choice, MAX_CHOICE)?;
        let why = optional("why", &draft.why, MAX_WHY)?;
        let topics = topics(&draft.topics)?;

        let mut evidence: Vec<&Moment> = Vec::new();
        for id in &draft.evidence {
            let moment = read
                .iter()
                .find(|moment| moment.id == *id)
                .ok_or("evidence has a moment you weren't given.")?;
            if !evidence.iter().any(|known| known.id == moment.id) {
                evidence.push(moment);
            }
        }
        let at = evidence
            .iter()
            .map(|moment| moment.at)
            .max()
            .ok_or("Every record needs evidence: the moments it comes from.")?;
        let project = if draft.principle {
            None
        } else {
            let project = &evidence[0].project;
            if evidence.iter().any(|moment| moment.project != *project) {
                return Err(
                    "A decision belongs to one project. What holds in several is a principle."
                        .into(),
                );
            }
            Some(project.clone())
        };
        let kind = if draft.principle {
            Kind::Principle
        } else {
            Kind::Decision
        };

        for id in [
            &draft.follows_from,
            &draft.replaces,
            &draft.conflicts_with,
            &draft.similar_to,
        ]
        .into_iter()
        .flatten()
        {
            let other = self
                .get(*id)
                .ok_or_else(|| format!("There is no record R{id}."))?;
            if !self.applies(other, project.as_deref()) {
                return Err(format!("R{id} belongs to another project."));
            }
        }
        for id in &draft.follows_from {
            if self
                .get(*id)
                .is_some_and(|other| other.kind != Kind::Principle)
            {
                return Err(format!(
                    "R{id} is a decision; only a principle can be followed."
                ));
            }
        }

        for id in &draft.replaces {
            if self
                .get(*id)
                .is_some_and(|other| other.kind != kind || other.project != project)
            {
                return Err(format!(
                    "R{id} is another kind of record, so this can't replace it. An exception to a \
                     principle is a decision that says so in its choice."
                ));
            }
        }

        let same = |record: &&Record| {
            record.kind == kind
                && record.project == project
                && record.title.eq_ignore_ascii_case(&title)
        };
        if let Some(known) = self.records.values().find(same) {
            return Err(format!(
                "R{} already has that title. If it's the same thing, call cto_seen_again; \
                 if they changed their mind, use replaces with a title of its own.",
                known.id
            ));
        }

        // Projects are learned from side by side, so another run may have
        // recorded the same thing since this one looked.
        let linked = [
            &draft.follows_from,
            &draft.replaces,
            &draft.conflicts_with,
            &draft.similar_to,
        ];
        let words = words(&choice);
        let alike = self.records.values().find(|record| {
            record.kind == kind
                && record.project == project
                && self.is_active(record.id)
                && !linked.iter().any(|ids| ids.contains(&record.id))
                && likeness(&words, &self::words(&record.choice)) >= ALIKE
        });
        if let Some(known) = alike {
            return Err(format!(
                "R{id} says nearly the same: {choice} If it is the same, call cto_seen_again \
                 with it. If it isn't, record this again with similar_to: [{id}].",
                id = known.id,
                choice = known.choice
            ));
        }

        self.last_id += 1;
        let id = self.last_id;
        self.records.insert(
            id,
            Record {
                id,
                kind,
                title,
                choice,
                why,
                project,
                topics,
                evidence: evidence.iter().map(|moment| moment.id.clone()).collect(),
                at,
                by_human: false,
            },
        );
        for (others, kind) in [
            (&draft.follows_from, LinkKind::FollowsFrom),
            (&draft.replaces, LinkKind::Replaces),
            (&draft.conflicts_with, LinkKind::ConflictsWith),
            (&draft.similar_to, LinkKind::SimilarTo),
        ] {
            for other in others {
                self.link(id, *other, kind);
            }
        }
        Ok((
            id,
            Changed {
                records: BTreeSet::from([id]),
                removed: BTreeSet::new(),
                links: true,
            },
        ))
    }

    /// Records on what a draft is about that were made after `seen`, best
    /// known first: what a run that looked before then can't know of.
    fn made_since(&self, seen: u32, own: &BTreeSet<u32>, draft: &Draft) -> Vec<&Record> {
        let kind = if draft.principle {
            Kind::Principle
        } else {
            Kind::Decision
        };
        let about = topics(&draft.topics).unwrap_or_default();
        let mut made: Vec<&Record> = self
            .records
            .range(seen.saturating_add(1)..)
            .map(|(_, record)| record)
            .filter(|record| {
                record.kind == kind
                    && !own.contains(&record.id)
                    && self.is_active(record.id)
                    && record.topics.iter().any(|topic| about.contains(topic))
            })
            .collect();
        made.sort_by_key(|record| (std::cmp::Reverse(record.evidence.len()), record.id));
        made.truncate(MAX_UNSEEN);
        made
    }

    /// Links two records. A model can't replace what the human wrote, or
    /// something newer with something older: that's a conflict, for the human.
    fn link(&mut self, from: u32, to: u32, kind: LinkKind) {
        if from == to {
            return;
        }
        let (Some(newer), Some(older)) = (self.get(from), self.get(to)) else {
            return;
        };
        let kind = match kind {
            LinkKind::Replaces if older.by_human || older.at > newer.at => LinkKind::ConflictsWith,
            // One replacement is enough, and none that closes a circle.
            LinkKind::Replaces if !self.is_active(to) => LinkKind::SimilarTo,
            kind => kind,
        };
        self.links.insert(Link { from, to, kind });
    }

    /// The human showed the same thing again.
    pub fn seen_again(
        &mut self,
        id: u32,
        evidence: &[String],
        read: &[Moment],
    ) -> Result<Changed, String> {
        let moments: Vec<&Moment> = evidence
            .iter()
            .map(|id| {
                read.iter()
                    .find(|moment| moment.id == *id)
                    .ok_or("evidence has a moment you weren't given.")
            })
            .collect::<Result<_, _>>()?;
        if moments.is_empty() {
            return Err("Name the moments that show it again.".into());
        }
        let record = self
            .records
            .get_mut(&id)
            .ok_or_else(|| format!("There is no record R{id}."))?;
        if let Some(project) = &record.project
            && moments.iter().any(|moment| moment.project != *project)
        {
            return Err(format!("R{id} belongs to another project."));
        }
        for moment in moments {
            if !record.evidence.contains(&moment.id) {
                record.evidence.push(moment.id.clone());
            }
            record.at = record.at.max(moment.at);
        }
        Ok(Changed {
            records: BTreeSet::from([id]),
            ..Changed::default()
        })
    }

    /// What the human said in so many words, recorded as it is: they answered
    /// a question or overruled the CTO, so there's nothing to interpret. It
    /// counts from the next question on. Said before, it makes that stronger.
    pub fn told(
        &mut self,
        title: &str,
        choice: &str,
        why: &str,
        topics: &[String],
        moment: &Moment,
        by_human: bool,
    ) -> (u32, Changed) {
        let short = |text: &str, max: usize| {
            let mut text = moment::one_line(text);
            if let Some((at, _)) = text.char_indices().nth(max - 1) {
                text.truncate(at);
                text.push('…');
            }
            text
        };
        let (title, choice) = (short(title, MAX_TITLE), short(choice, MAX_CHOICE));
        let project = Some(moment.project.clone());
        let mut about: Vec<String> = Vec::new();
        for topic in topics {
            if !about.contains(topic) && about.len() < MAX_TOPICS {
                about.push(topic.clone());
            }
        }
        if about.is_empty() {
            about.push("answers".into());
        }
        let known = self.records.values_mut().find(|record| {
            record.project == project
                && record.title.eq_ignore_ascii_case(&title)
                && record.choice.eq_ignore_ascii_case(&choice)
        });
        if let Some(known) = known {
            if !known.evidence.contains(&moment.id) {
                known.evidence.push(moment.id.clone());
            }
            known.at = known.at.max(moment.at);
            known.by_human |= by_human;
            let id = known.id;
            return (
                id,
                Changed {
                    records: BTreeSet::from([id]),
                    ..Changed::default()
                },
            );
        }
        self.last_id += 1;
        let id = self.last_id;
        // The same question with another answer: they changed their mind.
        let before: Vec<u32> = self
            .records
            .values()
            .filter(|record| {
                record.project == project
                    && record.title.eq_ignore_ascii_case(&title)
                    && record.at <= moment.at
                    && (by_human || !record.by_human)
            })
            .map(|record| record.id)
            .filter(|id| self.is_active(*id))
            .collect();
        self.records.insert(
            id,
            Record {
                id,
                kind: Kind::Decision,
                title,
                choice,
                why: short(why, MAX_WHY),
                project,
                topics: about,
                evidence: vec![moment.id.clone()],
                at: moment.at,
                by_human,
            },
        );
        for old in &before {
            self.link(id, *old, LinkKind::Replaces);
        }
        (
            id,
            Changed {
                records: BTreeSet::from([id]),
                removed: BTreeSet::new(),
                links: !before.is_empty(),
            },
        )
    }

    /// What was known from moments before `cut` alone, to try it again on
    /// what came after. What the human wrote or changed since is left out:
    /// they may have done that knowing the answers.
    pub fn as_of(&self, cut: i64, when: impl Fn(&str) -> Option<i64>) -> Self {
        let records: BTreeMap<u32, Record> = self
            .records
            .values()
            .filter(|record| !(record.by_human && record.at >= cut))
            .filter_map(|record| {
                let mut record = record.clone();
                record
                    .evidence
                    .retain(|id| when(id).is_some_and(|at| at < cut));
                record.at = record.evidence.iter().filter_map(|id| when(id)).max()?;
                Some((record.id, record))
            })
            .collect();
        let links = self
            .links
            .iter()
            .filter(|link| records.contains_key(&link.from) && records.contains_key(&link.to))
            .copied()
            .collect();
        Self {
            records,
            links,
            last_id: self.last_id,
        }
    }

    /// The human's own edit. From then on no model may replace it.
    pub fn edit(
        &mut self,
        id: u32,
        title: &str,
        choice: &str,
        why: &str,
        now: i64,
    ) -> Result<Changed, String> {
        let title = text("title", title, MAX_TITLE)?;
        let choice = text("choice", choice, MAX_CHOICE)?;
        let why = optional("why", why, MAX_WHY)?;
        let record = self
            .records
            .get_mut(&id)
            .ok_or("That record is no longer there.")?;
        record.title = title;
        record.choice = choice;
        record.why = why;
        record.at = now;
        record.by_human = true;
        Ok(Changed {
            records: BTreeSet::from([id]),
            ..Changed::default()
        })
    }

    /// The human says which of two that conflict is right.
    pub fn settle(&mut self, keep: u32, drop: u32) -> Changed {
        if keep == drop || self.get(keep).is_none() || self.get(drop).is_none() {
            return Changed::default();
        }
        self.links.retain(|link| {
            !(link.kind == LinkKind::ConflictsWith
                && [(keep, drop), (drop, keep)].contains(&(link.from, link.to)))
        });
        // The other way round would leave neither.
        self.links.remove(&Link {
            from: drop,
            to: keep,
            kind: LinkKind::Replaces,
        });
        self.links.insert(Link {
            from: keep,
            to: drop,
            kind: LinkKind::Replaces,
        });
        Changed {
            links: true,
            ..Changed::default()
        }
    }

    /// The human says both of two that conflict are right, each in its place.
    pub fn both_hold(&mut self, a: u32, b: u32) -> Changed {
        let conflict = |from, to| Link {
            from,
            to,
            kind: LinkKind::ConflictsWith,
        };
        let mut found = false;
        for (from, to) in [(a, b), (b, a)] {
            if self.links.remove(&conflict(from, to)) {
                found = true;
                self.links.insert(Link {
                    from,
                    to,
                    kind: LinkKind::SimilarTo,
                });
            }
        }
        Changed {
            links: found,
            ..Changed::default()
        }
    }

    /// Takes a record out for good. Its moments aren't learned from again.
    pub fn remove(&mut self, id: u32) -> Changed {
        if self.records.remove(&id).is_none() {
            return Changed::default();
        }
        self.links.retain(|link| link.from != id && link.to != id);
        Changed {
            removed: BTreeSet::from([id]),
            links: true,
            ..Changed::default()
        }
    }

    /// Takes out what was learned only from these moments, and the evidence
    /// they gave the rest: their project was excluded.
    pub fn unlearn(&mut self, moments: &BTreeSet<String>) -> Changed {
        let mut changed = Changed::default();
        for record in self.records.values_mut() {
            let before = record.evidence.len();
            record.evidence.retain(|id| !moments.contains(id));
            if record.evidence.len() == before {
                continue;
            }
            if record.evidence.is_empty() && !record.by_human {
                changed.removed.insert(record.id);
            } else {
                changed.records.insert(record.id);
            }
        }
        for id in changed.removed.clone() {
            changed.links |= self.remove(id).links;
        }
        changed
    }

    /// Whether a record says anything about work in `project`: its own
    /// decisions do, and principles do everywhere.
    pub fn applies(&self, record: &Record, project: Option<&str>) -> bool {
        match (&record.project, project) {
            (None, _) => true,
            (Some(its), Some(project)) => its == project,
            // Looking from a principle, everything is an example.
            (Some(_), None) => true,
        }
    }

    /// Records for a question in `project`, from what a text search found,
    /// best first. Replaced ones lead to what replaced them, and decisions
    /// bring the principles they follow from.
    pub fn follow(&self, hits: &[u32], project: Option<&str>) -> Vec<Found<'_>> {
        let mut ids: Vec<u32> = Vec::new();
        let add = |id: u32, ids: &mut Vec<u32>| {
            let current = self.current(id);
            let applies = self
                .get(current)
                .is_some_and(|record| self.applies(record, project));
            if applies && !ids.contains(&current) && ids.len() < MAX_FOUND {
                ids.push(current);
            }
        };
        for hit in hits {
            add(*hit, &mut ids);
        }
        for id in ids.clone() {
            for link in self.links_of(id) {
                match link.kind {
                    LinkKind::FollowsFrom if link.from == id => add(link.to, &mut ids),
                    LinkKind::ConflictsWith => {
                        add(if link.from == id { link.to } else { link.from }, &mut ids)
                    }
                    _ => {}
                }
            }
        }
        ids.into_iter()
            .filter_map(|id| {
                Some(Found {
                    record: self.get(id)?,
                    conflicts: self.conflicts_of(id),
                    follows_from: self
                        .links_of(id)
                        .filter(|link| link.kind == LinkKind::FollowsFrom && link.from == id)
                        .map(|link| link.to)
                        .collect(),
                })
            })
            .collect()
    }

    /// What replaced a record, and what replaced that.
    fn current(&self, id: u32) -> u32 {
        let mut at = id;
        let mut seen = BTreeSet::from([id]);
        while let Some(next) = self.replaced_by(at) {
            if !seen.insert(next) {
                break;
            }
            at = next;
        }
        at
    }

    /// The topics in use, most used first.
    pub fn topics(&self) -> Vec<(&str, usize)> {
        let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
        for record in self.records.values() {
            for topic in &record.topics {
                *counts.entry(topic).or_default() += 1;
            }
        }
        let mut topics: Vec<_> = counts.into_iter().collect();
        topics.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
        topics
    }
}

/// The words that carry what a text says.
fn words(text: &str) -> BTreeSet<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| word.chars().count() > 2)
        .map(str::to_lowercase)
        .collect()
}

/// How many of the words in either of two texts are in both, from 0 to 1.
fn likeness(a: &BTreeSet<String>, b: &BTreeSet<String>) -> f32 {
    let either = a.union(b).count();
    if either == 0 {
        return 0.;
    }
    a.intersection(b).count() as f32 / either as f32
}

fn text(name: &str, value: &str, max: usize) -> Result<String, String> {
    let value = optional(name, value, max)?;
    if value.is_empty() {
        return Err(format!("{name} is empty."));
    }
    Ok(value)
}

fn optional(name: &str, value: &str, max: usize) -> Result<String, String> {
    let value = value.trim();
    let length = value.chars().count();
    if length > max {
        return Err(format!("{name} is {length} characters; keep it to {max}."));
    }
    Ok(value.to_string())
}

/// Topics are how records about the same thing meet, so they're kept alike:
/// lower case, no repeats.
fn topics(given: &[String]) -> Result<Vec<String>, String> {
    let mut topics: Vec<String> = Vec::new();
    for topic in given {
        let topic = topic
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase();
        if topic.is_empty() || topics.contains(&topic) {
            continue;
        }
        if topic.chars().count() > 40 {
            return Err("A topic is a word or two.".into());
        }
        topics.push(topic);
    }
    if topics.is_empty() {
        return Err("Give it 1 to 5 topics, a word or two each.".into());
    }
    if topics.len() > MAX_TOPICS {
        return Err(format!("At most {MAX_TOPICS} topics."));
    }
    Ok(topics)
}
