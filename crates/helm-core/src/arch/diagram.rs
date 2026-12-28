//! Diagrams you can try things in.
//!
//! One is a few boxes and arrows with controls. What applies depends on how
//! the controls are set, and it can be walked through: as steps, which can
//! branch, or as states that events move between. All of it is data: an agent
//! describes it, [`Program::new`] checks it, and [`Run`] is someone trying it.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::expr::{Formula, Kind, Template, Value};
use super::{ArchMap, Edge, Node, View};

/// How many of the ways its controls can be set are tried when it's checked.
const MAX_TRIED: usize = 512;
/// A slider with at most this many positions is tried at every one.
const FEW_POSITIONS: f64 = 12.;
/// The most positions a slider can have; a rail isn't wide enough for more.
const MAX_POSITIONS: f64 = 1000.;
/// How far back a walk can be retraced.
const MAX_TRAIL: usize = 500;
/// How many points a chart is drawn from.
const CHART_POINTS: usize = 160;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Diagram {
    pub title: String,
    /// What there is to see in it, in a sentence.
    pub summary: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub controls: Vec<Control>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub values: Vec<Worked>,
    pub nodes: Vec<Part>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub edges: Vec<Link>,
    /// Walked through one at a time. Not with `start`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<Step>,
    /// The state it begins in: the nodes are states, the edges events.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<Note>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlKind {
    Switch,
    Choice,
    Slider,
}

/// Something the human can set.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Control {
    pub id: String,
    pub label: String,
    pub kind: ControlKind,
    /// How it's set at first; off, the first option or the least without it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<Choice>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<f64>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub unit: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Choice {
    pub id: String,
    pub label: String,
}

/// A number worked out from the controls.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Worked {
    pub id: String,
    pub label: String,
    pub formula: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub unit: String,
    /// The slider to draw it over, as a chart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub over: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Part {
    pub id: String,
    /// Its name; the component's when left out.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub label: String,
    /// A few more words under it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub detail: String,
    /// The component on the map it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub component: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Link {
    pub from: String,
    pub to: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<String>,
    /// How it leaves the controls set, when it's an event.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub set: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub from: String,
    /// The same as `from` when left out: something happens there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    /// What happens.
    pub label: String,
    /// It's passed over when this doesn't hold.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<String>,
    /// How it leaves the controls set.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub set: BTreeMap<String, String>,
    /// Where it can go; the next step in the list when left out, and nowhere
    /// when empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<Vec<Next>>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Next {
    pub to: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<String>,
}

/// Something worth saying about how the controls are set.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Note {
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<String>,
}

const MAX_TITLE: usize = 60;
const MAX_SUMMARY: usize = 140;
const MAX_NODES: usize = 12;
const MAX_EDGES: usize = 20;
const MAX_CONTROLS: usize = 5;
const MAX_OPTIONS: usize = 5;
const MAX_VALUES: usize = 4;
const MAX_STEPS: usize = 20;
const MAX_NOTES: usize = 8;
const MAX_NAME: usize = 28;
/// A control's name, or a branch to pick: they have a line of their own.
const MAX_LINE: usize = 44;
const MAX_DETAIL: usize = 40;
const MAX_EDGE_LABEL: usize = 40;
const MAX_STEP_LABEL: usize = 100;
const MAX_NOTE: usize = 140;
const MAX_UNIT: usize = 8;

impl Control {
    /// What it can be set to.
    fn takes(&self) -> Kind {
        match self.kind {
            ControlKind::Switch => Kind::Switch,
            ControlKind::Slider => Kind::Number,
            ControlKind::Choice => Kind::Choice(
                self.options
                    .iter()
                    .map(|option| option.id.clone())
                    .collect(),
            ),
        }
    }

    pub fn range(&self) -> (f64, f64, f64) {
        let min = self.min.unwrap_or(0.);
        let max = self.max.unwrap_or(min + 1.);
        (min, max, self.step.unwrap_or(1.))
    }

    fn first(&self) -> Value {
        let usual = match self.kind {
            ControlKind::Switch => Value::Switch(false),
            ControlKind::Slider => Value::Number(self.range().0),
            ControlKind::Choice => Value::Text(
                self.options
                    .first()
                    .map(|option| option.id.clone())
                    .unwrap_or_default(),
            ),
        };
        self.start.clone().unwrap_or(usual)
    }

    /// The nearest thing to `value` it can be set to.
    fn fit(&self, value: Value) -> Value {
        match (self.kind, &value) {
            (ControlKind::Slider, Value::Number(number)) if number.is_finite() => {
                let (min, max, step) = self.range();
                let steps = ((number - min) / step).round();
                Value::Number((min + steps * step).clamp(min, max))
            }
            (ControlKind::Switch, Value::Switch(_)) => value,
            (ControlKind::Choice, Value::Text(text))
                if self.options.iter().any(|option| option.id == *text) =>
            {
                value
            }
            _ => self.first(),
        }
    }

    fn positions(&self) -> f64 {
        let (min, max, step) = self.range();
        ((max - min) / step).floor() + 1.
    }

    /// Settings that between them show what it does, and whether that's all
    /// there are.
    fn samples(&self) -> (Vec<Value>, bool) {
        let all = match self.kind {
            ControlKind::Switch => vec![Value::Switch(false), Value::Switch(true)],
            ControlKind::Slider => {
                let (min, max, step) = self.range();
                if self.positions() > FEW_POSITIONS {
                    let some = vec![Value::Number(min), self.first(), Value::Number(max)];
                    return (some, false);
                }
                (0..self.positions() as usize)
                    .map(|at| self.fit(Value::Number(min + at as f64 * step)))
                    .collect()
            }
            ControlKind::Choice => self
                .options
                .iter()
                .map(|option| Value::Text(option.id.clone()))
                .collect(),
        };
        (all, true)
    }
}

/// Settings by control.
pub type Settings = BTreeMap<String, Value>;

type Changes = Vec<(String, Formula)>;

/// A diagram that has been checked, ready to try.
#[derive(Clone, Debug)]
pub struct Program {
    diagram: Diagram,
    values: Vec<Formula>,
    nodes: Vec<(Option<Formula>, Template, Template)>,
    edges: Vec<(Option<Formula>, Template, Changes)>,
    steps: Vec<(Option<Formula>, Template, Changes)>,
    /// Each step's conditions on where it can go.
    next: Vec<Vec<Option<Formula>>>,
    notes: Vec<(Option<Formula>, Template)>,
}

/// Where someone is in a diagram.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum At {
    Step(usize),
    State(usize),
}

/// Someone trying a diagram.
#[derive(Clone, Debug, PartialEq)]
pub struct Run {
    pub settings: Settings,
    pub at: Option<At>,
    /// Where they've been, and how things were set there.
    trail: Vec<(At, Settings)>,
}

impl Run {
    pub fn can_go_back(&self) -> bool {
        !self.trail.is_empty()
    }

    /// The steps or states they came through, in order.
    pub fn trail(&self) -> impl Iterator<Item = At> + '_ {
        self.trail.iter().map(|(at, _)| *at)
    }

    /// Whether they've been exactly here before: from here on, it would only
    /// happen again.
    pub fn has_come_round(&self) -> bool {
        self.trail
            .iter()
            .any(|(at, settings)| Some(*at) == self.at && *settings == self.settings)
    }

    pub fn back(&mut self) {
        if let Some((at, settings)) = self.trail.pop() {
            self.at = Some(at);
            self.settings = settings;
        }
    }
}

/// A way on from here.
#[derive(Clone, Debug, PartialEq)]
pub struct Move {
    pub to: At,
    /// What to call it; empty when it's the only way.
    pub label: String,
    /// The edge it goes along, when it's an event.
    edge: Option<usize>,
}

/// A diagram's formulas read one by one, noting what's wrong with each.
struct Reader<'a> {
    known: BTreeMap<&'a str, Kind>,
    used: BTreeSet<String>,
    wrong: Vec<String>,
}

impl Reader<'_> {
    fn formula(&mut self, of: &str, text: &str, wanted: Option<Kind>) -> Option<Formula> {
        let read = Formula::parse(text).and_then(|formula| {
            let kind = formula.kind(&|name| self.known.get(name).cloned())?;
            match wanted {
                Some(wanted) if kind != wanted => Err(match wanted {
                    Kind::Switch => "it has to be a condition".to_string(),
                    _ => "it has to be a number".to_string(),
                }),
                _ => Ok(formula),
            }
        });
        match read {
            Ok(formula) => {
                self.used
                    .extend(formula.names().into_iter().map(str::to_string));
                Some(formula)
            }
            Err(error) => {
                self.wrong.push(format!("{of}, \"{text}\": {error}."));
                None
            }
        }
    }

    fn when(&mut self, of: &str, text: &Option<String>) -> Option<Formula> {
        let text = text.as_ref()?;
        self.formula(&format!("{of}'s when"), text, Some(Kind::Switch))
    }

    fn template(&mut self, of: &str, text: &str, limit: usize) -> Template {
        let length = text.chars().count();
        if length > limit {
            self.wrong.push(format!(
                "{of} is {length} characters; {limit} is the most. Say it shorter."
            ));
        }
        let read = Template::parse(text).and_then(|template| {
            for formula in template.formulas() {
                formula.kind(&|name| self.known.get(name).cloned())?;
            }
            Ok(template)
        });
        match read {
            Ok(template) => {
                for formula in template.formulas() {
                    self.used
                        .extend(formula.names().into_iter().map(str::to_string));
                }
                template
            }
            Err(error) => {
                self.wrong.push(format!("{of}: {error}."));
                Template::default()
            }
        }
    }

    fn changes(&mut self, of: &str, set: &BTreeMap<String, String>, diagram: &Diagram) -> Changes {
        let mut changes = Vec::new();
        for (id, text) in set {
            let Some(control) = diagram.controls.iter().find(|control| control.id == *id) else {
                self.wrong
                    .push(format!("{of} sets {id}, which isn't a control."));
                continue;
            };
            let Some(formula) = self.formula(&format!("{of} setting {id}"), text, None) else {
                continue;
            };
            let kind = formula.kind(&|name| self.known.get(name).cloned());
            let fits = match (control.takes(), kind) {
                (Kind::Choice(options), Ok(Kind::Text(text))) => options.contains(&text),
                (wanted, Ok(kind)) => wanted == kind,
                (_, Err(_)) => false,
            };
            if fits {
                changes.push((id.clone(), formula));
            } else {
                self.wrong
                    .push(format!("{of} can't set {id} to \"{text}\"."));
            }
        }
        changes
    }

    fn short(&mut self, of: &str, text: &str, limit: usize) {
        let length = text.chars().count();
        if length > limit {
            self.wrong.push(format!(
                "{of} is {length} characters; {limit} is the most. Say it shorter."
            ));
        } else if text.trim().is_empty() {
            self.wrong.push(format!("{of} is empty."));
        }
    }

    fn at_most(&mut self, what: &str, count: usize, most: usize) {
        if count > most {
            self.wrong.push(format!(
                "It has {count} {what}; {most} is the most. Keep what matters, or split it in two."
            ));
        }
    }
}

/// Whether a formula can call something this: a word, so `-` stays minus.
fn is_name(text: &str) -> bool {
    const TAKEN: &[&str] = &["and", "or", "not", "true", "false"];
    !text.is_empty()
        && text.len() <= MAX_NAME
        && text.starts_with(|c: char| c.is_ascii_lowercase())
        && text
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        && !TAKEN.contains(&text)
}

impl Program {
    /// Checks a diagram through: that it fits, that everything it names is
    /// there, that its formulas make sense, and that it works however its
    /// controls are set. Says everything that's wrong at once.
    pub fn new(diagram: &Diagram) -> Result<Self, Vec<String>> {
        let mut reader = Reader {
            known: BTreeMap::new(),
            used: BTreeSet::new(),
            wrong: Vec::new(),
        };
        reader.short("The title", &diagram.title, MAX_TITLE);
        reader.short("The summary", &diagram.summary, MAX_SUMMARY);
        reader.at_most("nodes", diagram.nodes.len(), MAX_NODES);
        reader.at_most("edges", diagram.edges.len(), MAX_EDGES);
        reader.at_most("controls", diagram.controls.len(), MAX_CONTROLS);
        reader.at_most("values", diagram.values.len(), MAX_VALUES);
        reader.at_most("steps", diagram.steps.len(), MAX_STEPS);
        reader.at_most("notes", diagram.notes.len(), MAX_NOTES);
        if diagram.nodes.len() < 2 {
            reader.wrong.push("It needs at least two nodes.".into());
        }
        if !diagram.steps.is_empty() && diagram.start.is_some() {
            reader
                .wrong
                .push("It has steps and a start; a diagram walks one or the other.".into());
        }
        if diagram.controls.is_empty() && diagram.steps.is_empty() && diagram.start.is_none() {
            reader.wrong.push(
                "There's nothing to try in it: give it controls, steps or a start. For how parts \
                 connect, use arch_update."
                    .into(),
            );
        }

        for control in &diagram.controls {
            read_control(control, &mut reader);
            if reader.known.insert(&control.id, control.takes()).is_some() {
                reader
                    .wrong
                    .push(format!("Two controls are called {}.", control.id));
            }
        }
        let mut values = Vec::new();
        for value in &diagram.values {
            let of = format!("Value {}", value.id);
            if !is_name(&value.id) {
                reader.wrong.push(bad_name(&value.id));
            }
            reader.short(&format!("{of}'s label"), &value.label, MAX_NAME);
            if value.unit.chars().count() > MAX_UNIT {
                reader.wrong.push(format!("{of}'s unit is too long."));
            }
            values.extend(reader.formula(&of, &value.formula, Some(Kind::Number)));
            if let Some(over) = &value.over {
                let slider = diagram
                    .controls
                    .iter()
                    .any(|control| control.id == *over && control.kind == ControlKind::Slider);
                if !slider {
                    reader
                        .wrong
                        .push(format!("{of} is drawn over {over}, which isn't a slider."));
                }
            }
            // Later ones can use it.
            if reader.known.insert(&value.id, Kind::Number).is_some() {
                reader
                    .wrong
                    .push(format!("Two controls or values are called {}.", value.id));
            }
        }

        let mut seen = BTreeSet::new();
        let mut nodes = Vec::new();
        for node in &diagram.nodes {
            let of = format!("Node {}", node.id);
            if !super::is_id(&node.id) {
                reader.wrong.push(format!(
                    "Node \"{}\": its id has to be lowercase words joined by dashes.",
                    node.id
                ));
            } else if !seen.insert(node.id.as_str()) {
                reader
                    .wrong
                    .push(format!("Two nodes are called {}.", node.id));
            }
            if node.label.is_empty() && node.component.is_none() {
                reader
                    .wrong
                    .push(format!("{of} needs a label or a component."));
            }
            nodes.push((
                reader.when(&of, &node.when),
                reader.template(&format!("{of}'s label"), &node.label, MAX_NAME),
                reader.template(&format!("{of}'s detail"), &node.detail, MAX_DETAIL),
            ));
        }
        let there = |id: &str| diagram.nodes.iter().any(|node| node.id == id);
        let mut edges = Vec::new();
        for edge in &diagram.edges {
            let of = format!("Edge {} to {}", edge.from, edge.to);
            for end in [&edge.from, &edge.to] {
                if !there(end) {
                    reader.wrong.push(format!("{of}: there's no node {end}."));
                }
            }
            if diagram.start.is_some() && edge.label.is_empty() {
                reader
                    .wrong
                    .push(format!("{of} needs a label: it's the event to click."));
            }
            if diagram.start.is_none() && !edge.set.is_empty() {
                reader.wrong.push(format!(
                    "{of} can only set something as an event, with a start."
                ));
            }
            edges.push((
                reader.when(&of, &edge.when),
                reader.template(&format!("{of}'s label"), &edge.label, MAX_EDGE_LABEL),
                reader.changes(&of, &edge.set, diagram),
            ));
        }
        if let Some(start) = &diagram.start
            && !there(start)
        {
            reader
                .wrong
                .push(format!("It starts at {start}, which isn't a node."));
        }
        let mut steps = Vec::new();
        let mut next = Vec::new();
        for (index, step) in diagram.steps.iter().enumerate() {
            let of = format!("Step {}", index + 1);
            for end in [Some(&step.from), step.to.as_ref()].into_iter().flatten() {
                if !there(end) {
                    reader.wrong.push(format!("{of}: there's no node {end}."));
                }
            }
            if step.id.is_some()
                && diagram.steps[..index]
                    .iter()
                    .any(|other| other.id == step.id)
            {
                reader
                    .wrong
                    .push(format!("{of} has the same id as an earlier one."));
            }
            if step.label.trim().is_empty() {
                reader.wrong.push(format!("{of}'s label is empty."));
            }
            if let Some(id) = step.id.as_ref().filter(|id| !super::is_id(id)) {
                reader.wrong.push(format!(
                    "{of}: \"{id}\" can't be its id: use lowercase words joined by dashes."
                ));
            }
            steps.push((
                reader.when(&of, &step.when),
                reader.template(&format!("{of}'s label"), &step.label, MAX_STEP_LABEL),
                reader.changes(&of, &step.set, diagram),
            ));
            let ways = step.next.as_deref().unwrap_or_default();
            let unconditional = ways.iter().filter(|way| way.when.is_none()).count();
            next.push(
                ways.iter()
                    .map(|way| {
                        if diagram.step(&way.to).is_none() {
                            reader
                                .wrong
                                .push(format!("{of} goes to step {}, which isn't there.", way.to));
                        }
                        if way.label.chars().count() > MAX_LINE {
                            reader.wrong.push(format!(
                                "{of}: \"{}\" is longer than {MAX_LINE} characters.",
                                way.label
                            ));
                        }
                        if way.label.is_empty() && unconditional > 1 {
                            reader.wrong.push(format!(
                                "{of}: label the ways on from it, for the human to pick from."
                            ));
                        }
                        reader.when(&of, &way.when)
                    })
                    .collect::<Vec<_>>(),
            );
        }
        let notes = diagram
            .notes
            .iter()
            .enumerate()
            .map(|(index, note)| {
                let of = format!("Note {}", index + 1);
                (
                    reader.when(&of, &note.when),
                    reader.template(&of, &note.text, MAX_NOTE),
                )
            })
            .collect();
        for control in &diagram.controls {
            let charted = diagram
                .values
                .iter()
                .any(|value| value.over.as_ref() == Some(&control.id));
            if !charted && !reader.used.contains(&control.id) {
                reader.wrong.push(format!(
                    "Setting {} changes nothing: use it in a when, a formula or a label.",
                    control.id
                ));
            }
        }
        if !reader.wrong.is_empty() {
            return Err(reader.wrong);
        }
        let program = Self {
            diagram: diagram.clone(),
            values,
            nodes,
            edges,
            steps,
            next,
            notes,
        };
        let wrong = program.try_out();
        if wrong.is_empty() {
            Ok(program)
        } else {
            Err(wrong)
        }
    }

    /// Every condition there is, with what it's on.
    fn conditions(&self) -> Vec<(String, &Formula)> {
        let diagram = &self.diagram;
        let nodes = diagram.nodes.iter().zip(&self.nodes);
        let edges = diagram.edges.iter().zip(&self.edges);
        let ways = self.next.iter().enumerate().flat_map(|(step, ways)| {
            ways.iter()
                .map(move |when| (format!("A way on from step {}", step + 1), when))
        });
        let steps = self.steps.iter().enumerate();
        let notes = self.notes.iter().enumerate();
        nodes
            .map(|(node, (when, ..))| (format!("Node {}", node.id), when))
            .chain(
                edges
                    .map(|(edge, (when, ..))| (format!("Edge {} to {}", edge.from, edge.to), when)),
            )
            .chain(steps.map(|(step, (when, ..))| (format!("Step {}", step + 1), when)))
            .chain(ways)
            .chain(notes.map(|(note, (when, _))| (format!("Note {}", note + 1), when)))
            .filter_map(|(of, when)| Some((of, when.as_ref()?)))
            .collect()
    }

    /// What goes wrong when it's used: numbers that aren't, a walk with no
    /// beginning, and parts of the walk nobody can get to.
    fn try_out(&self) -> Vec<String> {
        // One example of each is enough to go on.
        let mut examples: BTreeMap<String, String> = BTreeMap::new();
        let (combinations, all) = self.combinations();
        // Only when everything was tried is it sure that something never is.
        let never: Vec<String> = self
            .conditions()
            .into_iter()
            .filter(|(_, when)| {
                all && !combinations
                    .iter()
                    .any(|settings| self.work_out(when, settings).is_on())
            })
            .map(|(of, _)| format!("{of} can never apply: its when never holds."))
            .collect();
        for settings in combinations {
            let how = || {
                let set: Vec<String> = settings
                    .iter()
                    .map(|(id, value)| match value {
                        Value::Switch(on) => format!("{id} {}", if *on { "on" } else { "off" }),
                        Value::Number(number) => format!("{id} {}", tidy_number(*number)),
                        Value::Text(text) => format!("{id} {text}"),
                    })
                    .collect();
                set.join(", ")
            };
            for (value, number) in self.diagram.values.iter().zip(self.worked(&settings)) {
                if !number.is_finite() {
                    examples.entry(value.id.clone()).or_insert_with(|| {
                        format!("Value {} isn't a number with {}.", value.id, how())
                    });
                }
            }
            if !self.steps.is_empty() && self.step_from(0, &settings).is_none() {
                examples
                    .entry(String::new())
                    .or_insert_with(|| format!("No step applies with {}.", how()));
            }
        }
        let mut wrong: Vec<String> = examples.into_values().collect();
        wrong.extend(never);

        let mut reached = BTreeSet::new();
        let mut waiting: Vec<usize> = Vec::new();
        if let Some(start) = &self.diagram.start {
            waiting.extend(self.diagram.node(start));
            while let Some(at) = waiting.pop() {
                if reached.insert(at) {
                    let id = &self.diagram.nodes[at].id;
                    waiting.extend(
                        self.diagram
                            .edges
                            .iter()
                            .filter(|edge| edge.from == *id)
                            .filter_map(|edge| self.diagram.node(&edge.to)),
                    );
                }
            }
            for (index, node) in self.diagram.nodes.iter().enumerate() {
                if !reached.contains(&index) {
                    wrong.push(format!("No event leads to {}.", node.id));
                }
            }
        } else if !self.steps.is_empty() {
            // From one that may be passed over, the one after it too.
            let falls_to = |from: usize| -> Vec<usize> {
                let sure = (from..self.steps.len()).find(|&step| self.steps[step].0.is_none());
                let last = sure.map_or(self.steps.len(), |step| step + 1);
                (from..last).collect()
            };
            waiting = falls_to(0);
            while let Some(at) = waiting.pop() {
                if reached.insert(at) {
                    match &self.diagram.steps[at].next {
                        None => waiting.extend(falls_to(at + 1)),
                        Some(ways) => {
                            let named = ways.iter().filter_map(|way| self.diagram.step(&way.to));
                            waiting.extend(named.flat_map(&falls_to))
                        }
                    }
                }
            }
            for (index, step) in self.diagram.steps.iter().enumerate() {
                if !reached.contains(&index) {
                    wrong.push(format!(
                        "Nothing leads to step {}: \"{}\".",
                        index + 1,
                        step.label
                    ));
                }
            }
        }
        wrong
    }

    /// Ways the controls can be set, as far as [`MAX_TRIED`], and whether
    /// they're all of them.
    fn combinations(&self) -> (Vec<Settings>, bool) {
        let mut tried = vec![Settings::new()];
        let mut all = true;
        for control in &self.diagram.controls {
            let (samples, complete) = control.samples();
            all &= complete && tried.len() * samples.len() <= MAX_TRIED;
            tried = tried
                .iter()
                .flat_map(|settings| {
                    samples.iter().map(|value| {
                        let mut settings = settings.clone();
                        settings.insert(control.id.clone(), value.clone());
                        settings
                    })
                })
                .take(MAX_TRIED)
                .collect();
        }
        (tried, all)
    }

    pub fn diagram(&self) -> &Diagram {
        &self.diagram
    }

    /// Someone starting on it, with everything as it is at first.
    pub fn start(&self) -> Run {
        let mut run = Run {
            settings: self
                .diagram
                .controls
                .iter()
                .map(|control| (control.id.clone(), control.first()))
                .collect(),
            at: None,
            trail: Vec::new(),
        };
        self.restart(&mut run);
        run
    }

    /// Back to the beginning of the walk. What the walk set is undone; what
    /// the human set stays.
    pub fn restart(&self, run: &mut Run) {
        // Settings from the trail have what the human set since (see `set`).
        let first = run.trail.first().cloned();
        run.trail.clear();
        let from = first.map(|(at, settings)| {
            run.settings = settings;
            at
        });
        run.at = match &self.diagram.start {
            Some(start) => self.diagram.node(start).map(At::State),
            None => self.step_from(0, &run.settings).map(At::Step),
        };
        // The step it began with has set what it sets already.
        if let Some(At::Step(step)) = run.at
            && run.at != from
        {
            self.apply(&self.steps[step].2, &mut run.settings);
        }
    }

    /// The human set a control.
    pub fn set(&self, run: &mut Run, id: &str, value: Value) {
        let Some(control) = self
            .diagram
            .controls
            .iter()
            .find(|control| control.id == id)
        else {
            return;
        };
        let value = control.fit(value);
        // Going back doesn't undo it.
        for (_, settings) in &mut run.trail {
            settings.insert(id.to_string(), value.clone());
        }
        run.settings.insert(id.to_string(), value);
        if let Some(At::Step(step)) = run.at
            && !self.holds(&self.steps[step].0, &run.settings)
        {
            // That step doesn't happen now.
            run.trail.clear();
            run.at = self.step_from(0, &run.settings).map(At::Step);
        }
    }

    fn apply(&self, changes: &Changes, settings: &mut Settings) {
        let before = settings.clone();
        for (id, formula) in changes {
            if let Some(control) = self
                .diagram
                .controls
                .iter()
                .find(|control| control.id == *id)
            {
                let value = self.work_out(formula, &before);
                settings.insert(id.clone(), control.fit(value));
            }
        }
    }

    /// The first step from `from` that happens.
    fn step_from(&self, from: usize, settings: &Settings) -> Option<usize> {
        (from..self.steps.len()).find(|&index| self.holds(&self.steps[index].0, settings))
    }

    /// The ways on from here.
    pub fn moves(&self, run: &Run) -> Vec<Move> {
        match run.at {
            None => Vec::new(),
            Some(At::Step(step)) => match &self.diagram.steps[step].next {
                None => self
                    .step_from(step + 1, &run.settings)
                    .map(|to| Move {
                        to: At::Step(to),
                        label: String::new(),
                        edge: None,
                    })
                    .into_iter()
                    .collect(),
                Some(ways) => ways
                    .iter()
                    .zip(&self.next[step])
                    .filter(|(_, when)| self.holds(when, &run.settings))
                    .filter_map(|(way, _)| {
                        // One that doesn't happen is passed over here too.
                        let named = self.diagram.step(&way.to)?;
                        Some(Move {
                            to: At::Step(self.step_from(named, &run.settings)?),
                            label: way.label.clone(),
                            edge: None,
                        })
                    })
                    .collect(),
            },
            Some(At::State(state)) => {
                let here = &self.diagram.nodes[state].id;
                self.diagram
                    .edges
                    .iter()
                    .enumerate()
                    .filter(|(index, edge)| {
                        edge.from == *here && self.holds(&self.edges[*index].0, &run.settings)
                    })
                    .filter_map(|(index, edge)| {
                        Some(Move {
                            to: At::State(self.diagram.node(&edge.to)?),
                            label: self.say(&self.edges[index].1, &run.settings),
                            edge: Some(index),
                        })
                    })
                    .collect()
            }
        }
    }

    pub fn take(&self, run: &mut Run, way: &Move) {
        let Some(here) = run.at else {
            return;
        };
        if run.trail.len() >= MAX_TRAIL {
            run.trail.remove(0);
        }
        run.trail.push((here, run.settings.clone()));
        run.at = Some(way.to);
        match (way.to, way.edge) {
            (At::Step(step), _) => self.apply(&self.steps[step].2, &mut run.settings),
            (At::State(_), Some(edge)) => self.apply(&self.edges[edge].2, &mut run.settings),
            _ => {}
        }
    }

    /// The nodes a step goes between.
    pub fn ends(&self, step: usize) -> Option<(usize, usize)> {
        let step = self.diagram.steps.get(step)?;
        let from = self.diagram.node(&step.from)?;
        let to = match &step.to {
            Some(to) => self.diagram.node(to)?,
            None => from,
        };
        Some((from, to))
    }

    fn holds(&self, when: &Option<Formula>, settings: &Settings) -> bool {
        when.as_ref()
            .is_none_or(|formula| self.work_out(formula, settings).is_on())
    }

    fn work_out(&self, formula: &Formula, settings: &Settings) -> Value {
        // Most formulas only use controls.
        let uses_values = formula
            .names()
            .into_iter()
            .any(|name| !settings.contains_key(name));
        let worked = if uses_values {
            self.worked(settings)
        } else {
            Vec::new()
        };
        self.work_out_with(formula, settings, &worked)
    }

    /// Works out a formula from the controls and the values so far.
    fn work_out_with(&self, formula: &Formula, settings: &Settings, worked: &[f64]) -> Value {
        formula.value(&|name| match settings.get(name) {
            Some(value) => Some(value.clone()),
            None => self
                .diagram
                .values
                .iter()
                .zip(worked)
                .find(|(value, _)| value.id == name)
                .map(|(_, number)| Value::Number(*number)),
        })
    }

    /// Its values, in order. Each is worked out once, however often the ones
    /// after it use it: otherwise a few short formulas could take for ever.
    pub fn worked(&self, settings: &Settings) -> Vec<f64> {
        let mut worked = Vec::with_capacity(self.values.len());
        for formula in &self.values {
            let number = self.work_out_with(formula, settings, &worked).number();
            worked.push(number);
        }
        worked
    }

    /// A value across the slider it's drawn over, everything else as it is.
    pub fn chart(&self, value: usize, settings: &Settings) -> Vec<(f64, f64)> {
        let control = self.diagram.values[value].over.as_ref().and_then(|over| {
            self.diagram
                .controls
                .iter()
                .find(|control| control.id == *over)
        });
        let Some(control) = control else {
            return Vec::new();
        };
        let (min, max, _) = control.range();
        let mut settings = settings.clone();
        (0..=CHART_POINTS)
            .map(|index| {
                let x = min + (max - min) * index as f64 / CHART_POINTS as f64;
                settings.insert(control.id.clone(), Value::Number(x));
                (x, self.work_out(&self.values[value], &settings).number())
            })
            .filter(|(_, y)| y.is_finite())
            .collect()
    }

    pub fn node_applies(&self, node: usize, settings: &Settings) -> bool {
        self.holds(&self.nodes[node].0, settings)
    }

    /// Whether an arrow applies, and both its ends do.
    pub fn edge_applies(&self, edge: usize, settings: &Settings) -> bool {
        let Link { from, to, .. } = &self.diagram.edges[edge];
        self.holds(&self.edges[edge].0, settings)
            && [from, to]
                .into_iter()
                .filter_map(|id| self.diagram.node(id))
                .all(|node| self.node_applies(node, settings))
    }

    /// A node's name and what's under it.
    pub fn node_text(&self, node: usize, settings: &Settings, map: &ArchMap) -> (String, String) {
        let label = self.say(&self.nodes[node].1, settings);
        let label = match &self.diagram.nodes[node].component {
            Some(id) if label.is_empty() => map
                .components
                .get(id)
                .map_or_else(|| id.clone(), |component| component.name.clone()),
            _ => label,
        };
        (label, self.say(&self.nodes[node].2, settings))
    }

    pub fn step_text(&self, step: usize, settings: &Settings) -> String {
        self.say(&self.steps[step].1, settings)
    }

    /// The notes that apply.
    pub fn notes(&self, settings: &Settings) -> Vec<String> {
        self.notes
            .iter()
            .filter(|(when, _)| self.holds(when, settings))
            .map(|(_, text)| self.say(text, settings))
            .collect()
    }

    fn say(&self, template: &Template, settings: &Settings) -> String {
        template.fill(|formula| {
            let name = formula.as_name();
            let control = self
                .diagram
                .controls
                .iter()
                .find(|control| Some(control.id.as_str()) == name);
            match self.work_out(formula, settings) {
                Value::Switch(on) => if on { "on" } else { "off" }.to_string(),
                Value::Text(text) => control
                    .and_then(|control| control.options.iter().find(|option| option.id == text))
                    .map_or(text, |option| option.label.clone()),
                Value::Number(number) => {
                    let unit = control.map(|control| control.unit.as_str()).or_else(|| {
                        let value = self
                            .diagram
                            .values
                            .iter()
                            .find(|value| Some(value.id.as_str()) == name)?;
                        Some(value.unit.as_str())
                    });
                    with_unit(number, unit.unwrap_or_default())
                }
            }
        })
    }

    /// The boxes and arrows to lay out: all of them, so nothing jumps as
    /// controls change. An arrow stands for every edge and step between its
    /// two boxes; its `steps` are those edges, by index.
    pub fn view(&self, settings: &Settings) -> View {
        let mut edges: Vec<Edge> = Vec::new();
        let mut join = |from: usize, to: usize| -> Option<usize> {
            if from == to {
                return None;
            }
            let known = edges
                .iter()
                .position(|edge| (edge.from, edge.to) == (from, to));
            Some(known.unwrap_or_else(|| {
                edges.push(Edge {
                    from,
                    to,
                    labels: Vec::new(),
                    steps: Vec::new(),
                });
                edges.len() - 1
            }))
        };
        let mut carried: Vec<(usize, usize)> = Vec::new();
        for (index, link) in self.diagram.edges.iter().enumerate() {
            let ends = (self.diagram.node(&link.from), self.diagram.node(&link.to));
            if let (Some(from), Some(to)) = ends
                && let Some(edge) = join(from, to)
            {
                carried.push((edge, index));
            }
        }
        for step in 0..self.steps.len() {
            if let Some((from, to)) = self.ends(step) {
                join(from, to);
            }
        }
        for (edge, index) in carried {
            edges[edge].steps.push(index);
            let label = self.say(&self.edges[index].1, settings);
            if self.edge_applies(index, settings) && !label.is_empty() {
                edges[edge].labels.push(label);
            }
        }
        View {
            nodes: self
                .diagram
                .nodes
                .iter()
                .map(|node| Node {
                    id: node.id.clone(),
                    outside: false,
                })
                .collect(),
            edges,
        }
    }
}

impl Diagram {
    fn node(&self, id: &str) -> Option<usize> {
        self.nodes.iter().position(|node| node.id == id)
    }

    fn step(&self, id: &str) -> Option<usize> {
        self.steps
            .iter()
            .position(|step| step.id.as_deref() == Some(id))
    }

    /// With its texts on one line each, without stray space.
    pub(super) fn tidied(mut self) -> Self {
        let tidy = |text: &mut String| *text = super::tidy(text);
        tidy(&mut self.title);
        tidy(&mut self.summary);
        for control in &mut self.controls {
            tidy(&mut control.label);
            tidy(&mut control.unit);
            control
                .options
                .iter_mut()
                .for_each(|option| tidy(&mut option.label));
        }
        for value in &mut self.values {
            tidy(&mut value.label);
            tidy(&mut value.unit);
        }
        for node in &mut self.nodes {
            tidy(&mut node.label);
            tidy(&mut node.detail);
        }
        self.edges.iter_mut().for_each(|edge| tidy(&mut edge.label));
        for step in &mut self.steps {
            tidy(&mut step.label);
            for way in step.next.iter_mut().flatten() {
                tidy(&mut way.label);
            }
        }
        self.notes.iter_mut().for_each(|note| tidy(&mut note.text));
        self
    }

    /// The components on the map it's about.
    pub fn components(&self) -> impl Iterator<Item = &str> {
        self.nodes
            .iter()
            .filter_map(|node| node.component.as_deref())
    }
}

fn read_control(control: &Control, reader: &mut Reader<'_>) {
    let of = format!("Control {}", control.id);
    if !is_name(&control.id) {
        reader.wrong.push(bad_name(&control.id));
    }
    reader.short(&format!("{of}'s label"), &control.label, MAX_LINE);
    if control.unit.chars().count() > MAX_UNIT {
        reader.wrong.push(format!("{of}'s unit is too long."));
    }
    match control.kind {
        ControlKind::Switch => {
            if !matches!(control.start, None | Some(Value::Switch(_))) {
                reader
                    .wrong
                    .push(format!("{of} starts as true or false: it's a switch."));
            }
        }
        ControlKind::Choice => {
            if !(2..=MAX_OPTIONS).contains(&control.options.len()) {
                reader.wrong.push(format!(
                    "{of} has {} options; it needs 2 to {MAX_OPTIONS}.",
                    control.options.len()
                ));
            }
            for option in &control.options {
                reader.short(&format!("{of}'s option"), &option.label, MAX_NAME);
                if option.id.is_empty() || option.id.contains(['\'', '"']) {
                    reader
                        .wrong
                        .push(format!("{of}: \"{}\" can't be an option's id.", option.id));
                }
                let same = |other: &&Choice| other.id == option.id;
                if control.options.iter().filter(same).count() > 1 {
                    reader
                        .wrong
                        .push(format!("{of} has two options called {}.", option.id));
                }
            }
            if let Some(start) = &control.start
                && !control
                    .options
                    .iter()
                    .any(|option| *start == Value::Text(option.id.clone()))
            {
                reader
                    .wrong
                    .push(format!("{of} starts as something that isn't an option."));
            }
        }
        ControlKind::Slider => {
            let (min, max, step) = control.range();
            let sound = control.max.is_some()
                && [min, max, step].iter().all(|number| number.is_finite())
                && min < max
                && step > 0.
                && step <= max - min;
            if !sound {
                reader.wrong.push(format!(
                    "{of} needs a min below its max, and a step that fits between them."
                ));
            } else if control.positions() > MAX_POSITIONS {
                reader.wrong.push(format!(
                    "{of} has too many positions; {MAX_POSITIONS} is the most. Use a larger step."
                ));
            }
            let within = match &control.start {
                None => true,
                Some(Value::Number(start)) => (min..=max).contains(start),
                Some(_) => false,
            };
            if !within {
                reader
                    .wrong
                    .push(format!("{of} starts outside its min and max."));
            }
        }
    }
}

fn bad_name(id: &str) -> String {
    format!(
        "\"{id}\" can't be a control's or value's id: use a lowercase word, with _ between words."
    )
}

/// A number to read: `1,240`, `16.7`, `0.25`.
pub fn tidy_number(number: f64) -> String {
    if !number.is_finite() {
        return "—".into();
    }
    let size = number.abs();
    let places = match size {
        size if size >= 100. => 0,
        size if size >= 10. => 1,
        _ => 2,
    };
    let text = format!("{size:.places$}");
    let (whole, part) = text.split_once('.').unwrap_or((&text, ""));
    let mut grouped = String::new();
    for (index, digit) in whole.chars().enumerate() {
        if index > 0 && (whole.len() - index).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    let part = part.trim_end_matches('0');
    let sign = if number < 0. && (grouped != "0" || !part.is_empty()) {
        "-"
    } else {
        ""
    };
    if part.is_empty() {
        format!("{sign}{grouped}")
    } else {
        format!("{sign}{grouped}.{part}")
    }
}

/// A number with its unit: `60 ms`, `45%`.
pub fn with_unit(number: f64, unit: &str) -> String {
    let number = tidy_number(number);
    match unit {
        "" => number,
        "%" | "×" => format!("{number}{unit}"),
        _ => format!("{number} {unit}"),
    }
}
