//! A repository's architecture, as its agents record it: a map of components
//! and how they connect, flows that run through the map, and the decisions
//! agents made that nobody asked for.
//!
//! Agents change it only through the tools in [`tools`], which hold every text
//! to a length you can take in at a glance. [`view`] picks what one level of
//! the map shows and [`layout`] places it. Reading and writing the files it's
//! kept in is `helm-arch`'s job.

mod diagram;
mod expr;
mod guide;
mod layout;
mod tools;
mod view;

use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};

pub use diagram::*;
pub use expr::Value;
pub use layout::*;
pub use tools::*;
pub use view::*;

/// Everything recorded about one repository. Items are keyed by id, which is
/// also the name of the file each is kept in.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ArchMap {
    pub components: BTreeMap<String, Component>,
    pub flows: BTreeMap<String, Flow>,
    pub diagrams: BTreeMap<String, Diagram>,
    pub decisions: BTreeMap<String, Decision>,
}

/// A part of the system.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Component {
    pub name: String,
    #[serde(default)]
    pub kind: ComponentKind,
    /// What it's for, in a sentence.
    #[serde(default)]
    pub summary: String,
    /// The component it's inside of; `None` at the top of the map.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// Its files and folders, relative to the repository.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub connections: Vec<Connection>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComponentKind {
    /// Something people run or open.
    App,
    /// A process other parts talk to.
    Service,
    Library,
    /// Where data is kept.
    Store,
    /// Something this repository uses but doesn't contain.
    External,
    /// Any other part, and any kind this Helm doesn't know.
    #[default]
    #[serde(other)]
    Module,
}

impl ComponentKind {
    pub const ALL: [ComponentKind; 6] = [
        Self::App,
        Self::Service,
        Self::Library,
        Self::Module,
        Self::Store,
        Self::External,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Self::App => "app",
            Self::Service => "service",
            Self::Library => "library",
            Self::Module => "module",
            Self::Store => "store",
            Self::External => "external",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::App => "App",
            Self::Service => "Service",
            Self::Library => "Library",
            Self::Module => "Module",
            Self::Store => "Store",
            Self::External => "External",
        }
    }
}

/// "This component `label` that one": "saves threads in".
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Connection {
    pub to: String,
    #[serde(default)]
    pub label: String,
}

/// How something happens, as steps between components.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Flow {
    pub title: String,
    #[serde(default)]
    pub steps: Vec<FlowStep>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlowStep {
    pub from: String,
    pub to: String,
    #[serde(default)]
    pub label: String,
}

/// A choice an agent made that the human didn't ask for.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Decision {
    pub title: String,
    pub choice: String,
    #[serde(default)]
    pub why: String,
    /// What else was considered, each with why not.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub alternatives: Vec<String>,
    /// The components it's about.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub components: Vec<String>,
    /// The decision this one replaces.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supersedes: Option<String>,
    /// The human made this one, in place of the one it replaces.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub overruled: bool,
    /// The agent that made it ("Claude Code").
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub agent: String,
    /// When, in milliseconds since the Unix epoch.
    #[serde(default)]
    pub at: i64,
}

impl ArchMap {
    /// The component `id` is inside of. A parent that doesn't exist, or that
    /// is inside `id` itself, counts as none: files merged from two branches
    /// can disagree.
    pub fn parent(&self, id: &str) -> Option<&str> {
        let parent = self.components.get(id)?.parent.as_deref()?;
        let (parent, _) = self.components.get_key_value(parent)?;
        let mut seen = HashSet::from([id]);
        let mut at = Some(parent.as_str());
        while let Some(next) = at {
            if !seen.insert(next) {
                return None;
            }
            at = self
                .components
                .get(next)
                .and_then(|component| component.parent.as_deref());
        }
        Some(parent)
    }

    /// `id` and what it's inside of, innermost first.
    pub fn lineage<'a>(&'a self, id: &str) -> Vec<&'a str> {
        let mut line = Vec::new();
        let mut at = self.components.get_key_value(id).map(|(id, _)| id.as_str());
        while let Some(id) = at {
            line.push(id);
            at = self.parent(id);
        }
        line
    }

    /// The components directly inside `level` (`None`: the top of the map).
    pub fn children<'a>(
        &'a self,
        level: Option<&'a str>,
    ) -> impl Iterator<Item = (&'a str, &'a Component)> {
        self.components
            .iter()
            .filter(move |(id, _)| self.parent(id) == level)
            .map(|(id, component)| (id.as_str(), component))
    }

    /// Decisions another one replaced.
    pub fn superseded(&self) -> HashSet<&str> {
        self.decisions
            .values()
            .filter_map(|decision| decision.supersedes.as_deref())
            .collect()
    }

    /// The decisions about `id` that still stand, newest first.
    pub fn decisions_about(&self, id: &str) -> Vec<(&str, &Decision)> {
        let superseded = self.superseded();
        self.latest_decisions()
            .into_iter()
            .filter(|(key, decision)| {
                !superseded.contains(key) && decision.components.iter().any(|about| about == id)
            })
            .collect()
    }

    /// Every decision, newest first.
    pub fn latest_decisions(&self) -> Vec<(&str, &Decision)> {
        let mut decisions: Vec<(&str, &Decision)> = self
            .decisions
            .iter()
            .map(|(id, decision)| (id.as_str(), decision))
            .collect();
        decisions.sort_by(|a, b| b.1.at.cmp(&a.1.at).then_with(|| b.0.cmp(a.0)));
        decisions
    }

    /// What points at something that isn't there, for the agents to put
    /// right. The map leaves these out.
    pub fn problems(&self) -> Vec<String> {
        let mut problems = Vec::new();
        let known = |id: &str| self.components.contains_key(id);
        for (id, component) in &self.components {
            if let Some(parent) = &component.parent
                && self.parent(id).is_none()
            {
                problems.push(format!("Component {id}: its parent {parent} isn't usable."));
            }
            for connection in component.connections.iter().filter(|link| !known(&link.to)) {
                problems.push(format!(
                    "Component {id}: it connects to {}, which doesn't exist.",
                    connection.to
                ));
            }
        }
        for (id, flow) in &self.flows {
            for (index, step) in flow.steps.iter().enumerate() {
                for end in [&step.from, &step.to] {
                    if !known(end) {
                        problems.push(format!(
                            "Flow {id}: step {} names {end}, which doesn't exist.",
                            index + 1
                        ));
                    }
                }
            }
        }
        for (id, diagram) in &self.diagrams {
            for component in diagram.components().filter(|component| !known(component)) {
                problems.push(format!(
                    "Diagram {id}: it shows {component}, which doesn't exist."
                ));
            }
            if let Err(wrong) = Program::new(diagram) {
                problems.extend(wrong.iter().map(|wrong| format!("Diagram {id}: {wrong}")));
            }
        }
        problems
    }

    /// The diagrams a component, or anything inside it, is in.
    pub fn diagrams_about(&self, id: &str) -> Vec<(&str, &Diagram)> {
        self.diagrams
            .iter()
            .filter(|(_, diagram)| {
                diagram
                    .components()
                    .any(|component| self.lineage(component).contains(&id))
            })
            .map(|(id, diagram)| (id.as_str(), diagram))
            .collect()
    }
}

/// Whether `text` can be an id: lowercase words joined by dashes. Ids name
/// files, so nothing else gets through.
pub fn is_id(text: &str) -> bool {
    (1..=MAX_ID).contains(&text.len())
        && text
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        && !text.starts_with('-')
        && !text.ends_with('-')
}

/// The longest id, in bytes. A decision's holds its date, title and suffix.
pub const MAX_ID: usize = 64;

#[cfg(test)]
mod diagram_tests;
#[cfg(test)]
mod tests;
