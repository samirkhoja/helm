//! What one level of the map shows.
//!
//! A level is the inside of one component, or the top of the map. Connections
//! between components further in are drawn between the ones you can see, and a
//! component elsewhere that this level connects to stands at its edge.

use std::collections::BTreeMap;

use super::{ArchMap, Flow};

/// The boxes and arrows of one level.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct View {
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Node {
    pub id: String,
    /// It's elsewhere on the map; something here connects to it.
    pub outside: bool,
}

/// An arrow between two of a view's nodes, by index.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edge {
    pub from: usize,
    pub to: usize,
    /// What the connections it stands for say, each once.
    pub labels: Vec<String>,
    /// The steps of the shown flow that go along it, from 0.
    pub steps: Vec<usize>,
}

impl Edge {
    /// The words on the arrow: the first label, and how many more there are.
    pub fn caption(&self) -> String {
        match self.labels.as_slice() {
            [] => String::new(),
            [label] => label.clone(),
            [label, rest @ ..] => format!("{label} +{}", rest.len()),
        }
    }
}

impl View {
    pub fn node(&self, id: &str) -> Option<usize> {
        self.nodes.iter().position(|node| node.id == id)
    }
}

/// Which box stands for a component on a level, and whether it's outside.
/// `None` when the component contains the level, or isn't on the map.
fn stand_in<'a>(map: &'a ArchMap, id: &str, level: &[&str]) -> Option<(&'a str, bool)> {
    let line = map.lineage(id);
    let (&innermost, _) = line.split_first()?;
    if level.contains(&innermost) {
        return None;
    }
    // Go out from the component to the first thing that contains the level
    // too (or the top); the box just inside of that is the one to show.
    let shared = line
        .iter()
        .position(|id| level.contains(id))
        .unwrap_or(line.len());
    let shown = line[shared - 1];
    let outside = line.get(shared).copied() != level.first().copied();
    Some((shown, outside))
}

/// One level of the map: `level`'s inside, or the top. With a flow, also the
/// arrows its steps go along.
pub fn view(map: &ArchMap, level: Option<&str>, flow: Option<&Flow>) -> View {
    let level = level.map(|id| map.lineage(id)).unwrap_or_default();
    let mut nodes: Vec<Node> = map
        .children(level.first().copied())
        .map(|(id, _)| Node {
            id: id.to_string(),
            outside: false,
        })
        .collect();
    let mut edges: BTreeMap<(String, String), (Vec<String>, Vec<usize>)> = BTreeMap::new();
    let mut outsiders: Vec<String> = Vec::new();
    let mut join = |from: &str, to: &str, label: &str, step: Option<usize>| {
        let (Some((from, from_outside)), Some((to, to_outside))) =
            (stand_in(map, from, &level), stand_in(map, to, &level))
        else {
            return;
        };
        if from == to || (from_outside && to_outside) {
            return;
        }
        for (id, outside) in [(from, from_outside), (to, to_outside)] {
            if outside && !outsiders.iter().any(|known| known == id) {
                outsiders.push(id.to_string());
            }
        }
        let (labels, steps) = edges.entry((from.into(), to.into())).or_default();
        match step {
            Some(step) => steps.push(step),
            None if label.is_empty() || labels.iter().any(|known| known == label) => {}
            None => labels.push(label.to_string()),
        }
    };
    for (id, component) in &map.components {
        for connection in &component.connections {
            join(id, &connection.to, &connection.label, None);
        }
    }
    for (index, step) in flow.iter().flat_map(|flow| flow.steps.iter().enumerate()) {
        join(&step.from, &step.to, "", Some(index));
    }
    outsiders.sort();
    nodes.extend(outsiders.into_iter().map(|id| Node { id, outside: true }));
    let at = |id: &str| nodes.iter().position(|node| node.id == id);
    let edges = edges
        .into_iter()
        .filter_map(|((from, to), (labels, steps))| {
            Some(Edge {
                from: at(&from)?,
                to: at(&to)?,
                labels,
                steps,
            })
        })
        .collect();
    View { nodes, edges }
}

/// The boxes a flow's step goes between on `level`; both the same when it
/// stays inside one.
pub fn step_ends<'a>(
    map: &'a ArchMap,
    level: Option<&str>,
    flow: &Flow,
    step: usize,
) -> Option<(&'a str, &'a str)> {
    let step = flow.steps.get(step)?;
    let level = level.map(|id| map.lineage(id)).unwrap_or_default();
    let (from, _) = stand_in(map, &step.from, &level)?;
    let (to, _) = stand_in(map, &step.to, &level)?;
    Some((from, to))
}

/// The level that shows a flow best: the innermost one with all of it inside.
pub fn flow_level<'a>(map: &'a ArchMap, flow: &Flow) -> Option<&'a str> {
    let mut lines = flow
        .steps
        .iter()
        .flat_map(|step| [&step.from, &step.to])
        .map(|id| map.lineage(id))
        .filter(|line| !line.is_empty());
    let first = lines.next()?;
    // Not the component itself: a level shows what's inside it.
    let mut shared: Vec<&str> = first[1..].to_vec();
    for line in lines {
        shared.retain(|id| line[1..].contains(id));
    }
    shared.first().copied()
}
