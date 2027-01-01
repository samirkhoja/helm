//! The tools agents record architecture with, and what each does to the map.
//!
//! What they write is read at a glance, so the tools refuse anything longer
//! than that and say by how much.

use std::collections::BTreeSet;

use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    ArchMap, ComponentKind, Connection, Decision, Diagram, FlowStep, Program, guide, is_id,
};
use crate::swarm::ToolDef;

pub const READ: &str = "arch_read";
pub const UPDATE: &str = "arch_update";
pub const DECIDE: &str = "arch_decide";
pub const DIAGRAM: &str = "arch_diagram";

/// Every tool name, for recognizing these tools in permission requests.
pub const TOOL_NAMES: &[&str] = &[READ, UPDATE, DECIDE, DIAGRAM];

const MAX_NAME: usize = 32;
const MAX_SUMMARY: usize = 140;
const MAX_LABEL: usize = 40;
const MAX_TITLE: usize = 80;
const MAX_CHOICE: usize = 200;
const MAX_WHY: usize = 240;
const MAX_ALTERNATIVES: usize = 3;
const MAX_ALTERNATIVE: usize = 120;
const MAX_STEPS: usize = 10;
const MAX_STEP: usize = 80;
const MAX_FLOWS: usize = 20;
const MAX_DIAGRAMS: usize = 24;
const MAX_PATHS: usize = 8;
const MAX_PATH: usize = 200;
const MAX_CONNECTIONS: usize = 12;
/// More than this on one level is a wall of boxes.
pub const MAX_PER_LEVEL: usize = 12;
/// How many decisions `arch_read` lists.
const RECENT_DECISIONS: usize = 20;

/// What every agent in a tracked repository is told, when its session starts.
pub const BRIEFING: &str = "\
This repository's architecture is tracked in Helm, where the human sees it as a map, diagrams \
and a list of decisions. Helm's MCP server \"helm\" gives you the tools:\n\
- arch_read shows the map. Read it before you change how parts fit together. If it lists \
something to fix where you're working, fix it.\n\
- arch_update keeps it true. Call it when you add, remove, rename or reconnect a component, or \
change how a flow works; not for changes inside one.\n\
- arch_decide records a choice you made that the human didn't ask for: a dependency, a data \
format, a default, a boundary, a trade-off. Record it when you make it. Leave out what the human \
told you to do, and routine details. If they overrule one, record their choice in its place, with \
supersedes and overruled.\n\
- arch_diagram makes a diagram the human can try things in: what-ifs, branches, states, numbers. \
Make one when they ask how something behaves, or you change behaviour that's hard to follow. When \
you change what a diagram shows, change the diagram.\n\
Write for a glance: one short sentence at most. Use the tools rather than editing .helm/arch \
yourself, and when you commit your work, commit what they changed there with it.";

/// Added for an agent whose work merges through a swarm's lead.
pub const BRIEFING_MEMBER: &str = "\
Record what a task changed before you call task_complete: it merges with your branch.";

/// Added for an agent that works on a board's issue.
pub const BRIEFING_ISSUE: &str = "\
Record what your issue changed before you call issue_complete: it merges with your branch.";

/// Added for a swarm's lead.
pub const BRIEFING_LEAD: &str = "\
Workers record what they change, and it merges with their work. Record only what you decide or \
change yourself.";

/// What the MCP server says of these tools. For an agent that joined before
/// the repository was tracked, and can't be given a system prompt, this is all
/// there is.
pub const INSTRUCTIONS: &str = "\
Helm shows the human this repository's architecture as a map, diagrams and a list of decisions, \
kept by you as you work: arch_read before changing how parts fit together, arch_update when you \
change that, arch_decide when you make a choice they didn't ask for, and arch_diagram to show how \
something behaves.";

/// Sent ahead of the next prompt when a turn changed files and recorded
/// nothing.
pub const REMINDER: &str = "\
Your last turn changed files and recorded nothing in Helm. If you made a choice the human didn't \
ask for, changed how parts fit together, or made a diagram wrong, record that now with arch_decide, \
arch_update or arch_diagram; otherwise ignore this. Don't mention it in your reply.";

/// The prompt that maps a repository for the first time.
pub const MAP_PROMPT: &str = "\
Map this repository's architecture\n\n\
Read enough of the code to know its main parts and how they work together, then record them in \
Helm with arch_update: up to 12 components at the top, with \
others inside them where a part is worth opening up; how they connect; and two to four flows \
showing how the most important things happen. Point each component at its files. Then make one \
diagram with arch_diagram, of the behaviour that's hardest to follow from the map. Don't record \
past decisions, and don't change anything else. Then tell me what you mapped in a few lines.";

pub fn tool_defs() -> Vec<ToolDef> {
    let text = |limit: usize, what: &str| json!({ "type": "string", "maxLength": limit, "description": what });
    let ids =
        |what: &str| json!({ "type": "array", "items": { "type": "string" }, "description": what });
    let kinds: Vec<&str> = ComponentKind::ALL.iter().map(|kind| kind.key()).collect();
    vec![
        ToolDef {
            name: READ,
            description: "The repository's architecture map: its components, how they connect, \
                          its flows, diagrams and recent decisions, and anything on it that needs \
                          fixing. With component or diagram, that one in full.",
            input_schema: object(
                json!({
                    "component": { "type": "string", "description": "A component's id." },
                    "diagram": { "type": "string", "description": "A diagram's id." },
                    "guide": { "type": "boolean", "description": "How to make a diagram, with examples, instead." }
                }),
                &[],
            ),
        },
        ToolDef {
            name: UPDATE,
            description: "Change the architecture map: add or edit components and flows by id, \
                          or remove them. Fields you leave out stay as they are; connections, \
                          paths and steps replace the whole list. Either all of it is saved or, \
                          with an error, none.",
            input_schema: object(
                json!({
                    "components": {
                        "type": "array",
                        "items": object(
                            json!({
                                "id": { "type": "string", "description": "Lowercase words joined by dashes. Keep it when renaming." },
                                "name": text(MAX_NAME, "What people call it. Needed for a new one."),
                                "kind": { "type": "string", "enum": kinds },
                                "summary": text(MAX_SUMMARY, "What it's for, in one sentence. Needed for a new one."),
                                "parent": { "type": "string", "description": "The component it's inside of; \"\" for the top. At most 12 on a level." },
                                "paths": ids("Its files and folders, relative to the repository."),
                                "connections": {
                                    "type": "array",
                                    "items": object(
                                        json!({
                                            "to": { "type": "string" },
                                            "label": text(MAX_LABEL, "A verb phrase: \"saves threads in\".")
                                        }),
                                        &["to", "label"],
                                    ),
                                    "description": "Every component it uses."
                                }
                            }),
                            &["id"],
                        )
                    },
                    "remove_components": ids("Ids to remove, with their connections."),
                    "flows": {
                        "type": "array",
                        "items": object(
                            json!({
                                "id": { "type": "string" },
                                "title": text(MAX_TITLE, "What happens: \"Send a prompt\"."),
                                "steps": {
                                    "type": "array",
                                    "maxItems": MAX_STEPS,
                                    "items": object(
                                        json!({
                                            "from": { "type": "string" },
                                            "to": { "type": "string" },
                                            "label": text(MAX_STEP, "What happens in this step.")
                                        }),
                                        &["from", "to", "label"],
                                    )
                                }
                            }),
                            &["id"],
                        )
                    },
                    "remove_flows": ids("Ids to remove.")
                }),
                &[],
            ),
        },
        ToolDef {
            name: DECIDE,
            description: "Record a choice you made that the human didn't ask for, when you make \
                          it. They review it later; don't wait for them.",
            input_schema: object(
                json!({
                    "title": text(MAX_TITLE, "The choice in a few words: \"Keep logs in a ring buffer\"."),
                    "choice": text(MAX_CHOICE, "What you chose, in a sentence."),
                    "why": text(MAX_WHY, "Why, in a sentence or two."),
                    "alternatives": {
                        "type": "array",
                        "maxItems": MAX_ALTERNATIVES,
                        "items": text(MAX_ALTERNATIVE, "Another option, and why not."),
                    },
                    "components": ids("The components it's about."),
                    "supersedes": { "type": "string", "description": "The id of the decision this replaces." },
                    "overruled": { "type": "boolean", "description": "The human chose this instead of the one it replaces." }
                }),
                &["title", "choice", "why"],
            ),
        },
        ToolDef {
            name: DIAGRAM,
            description: "Make an interactive diagram, replace one, or remove it. It's data that \
                          Helm draws: boxes and arrows with switches, choices, sliders, branching \
                          steps, states and live numbers. Call arch_read with guide: true first, \
                          for the format and examples.",
            input_schema: object(
                json!({
                    "id": { "type": "string", "description": "Lowercase words joined by dashes." },
                    "diagram": { "type": "object", "description": "The whole diagram, as the guide says." },
                    "remove": { "type": "boolean", "description": "Remove it instead." }
                }),
                &["id"],
            ),
        },
    ]
}

fn object(properties: Value, required: &[&str]) -> Value {
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false,
    })
}

/// An item a tool changed: to save if it's on the new map, else to delete.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Touched {
    Component(String),
    Flow(String),
    Decision(String),
    Diagram(String),
}

/// Something `arch_update` found wrong, one line each.
type Problems = Vec<String>;

fn parse<T: for<'de> Deserialize<'de>>(args: &Value) -> Result<T, String> {
    let empty = json!({});
    let args = if args.is_null() { &empty } else { args };
    T::deserialize(args).map_err(|error| format!("Those arguments don't fit: {error}."))
}

/// `arch_read`. `problems` are everything found wrong with the map.
pub fn read(map: &ArchMap, args: &Value, problems: &[String]) -> Result<Value, String> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Args {
        #[serde(default)]
        component: Option<String>,
        #[serde(default)]
        diagram: Option<String>,
        #[serde(default)]
        guide: bool,
    }
    let args: Args = parse(args)?;
    if args.guide {
        return Ok(guide::guide());
    }
    if let Some(id) = args.diagram.filter(|id| !id.is_empty()) {
        let diagram = map
            .diagrams
            .get(&id)
            .ok_or_else(|| format!("There's no diagram {id}. arch_read lists them."))?;
        return Ok(json!({ "id": id, "diagram": diagram }));
    }
    if let Some(id) = args.component.filter(|id| !id.is_empty()) {
        let component = map
            .components
            .get(&id)
            .ok_or_else(|| format!("There's no component {id}. arch_read lists them."))?;
        let mut value = json!(component);
        value["id"] = json!(id);
        value["inside"] = json!(
            map.children(Some(&id))
                .map(|(id, _)| id)
                .collect::<Vec<_>>()
        );
        value["used_by"] = json!(
            map.components
                .iter()
                .flat_map(|(from, component)| component
                    .connections
                    .iter()
                    .filter(|link| link.to == id)
                    .map(move |link| json!({ "from": from, "label": link.label })))
                .collect::<Vec<_>>()
        );
        value["diagrams"] = json!(
            map.diagrams_about(&id)
                .into_iter()
                .map(|(id, _)| id)
                .collect::<Vec<_>>()
        );
        value["decisions"] = json!(
            map.decisions_about(&id)
                .into_iter()
                .map(|(id, decision)| json!({
                    "id": id,
                    "title": decision.title,
                    "choice": decision.choice,
                    "why": decision.why,
                }))
                .collect::<Vec<_>>()
        );
        return Ok(value);
    }
    let superseded = map.superseded();
    let mut value = json!({
        "components": map.components.iter().map(|(id, component)| json!({
            "id": id,
            "name": component.name,
            "kind": component.kind.key(),
            "summary": component.summary,
            "parent": component.parent,
            "uses": component.connections.iter()
                .map(|link| format!("{}: {}", link.to, link.label))
                .collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
        "flows": map.flows.iter().map(|(id, flow)| json!({
            "id": id,
            "title": flow.title,
            "steps": flow.steps.iter()
                .map(|step| format!("{} -> {}: {}", step.from, step.to, step.label))
                .collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
        "diagrams": map.diagrams.iter()
            .map(|(id, diagram)| json!({
                "id": id,
                "title": diagram.title,
                "summary": diagram.summary,
            }))
            .collect::<Vec<_>>(),
        "recent_decisions": map.latest_decisions().into_iter()
            .filter(|(id, _)| !superseded.contains(id))
            .take(RECENT_DECISIONS)
            .map(|(id, decision)| json!({ "id": id, "title": decision.title }))
            .collect::<Vec<_>>(),
    });
    if !problems.is_empty() {
        value["needs_fixing"] = json!(problems);
    }
    Ok(value)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateArgs {
    #[serde(default)]
    components: Vec<ComponentEdit>,
    #[serde(default)]
    remove_components: Vec<String>,
    #[serde(default)]
    flows: Vec<FlowEdit>,
    #[serde(default)]
    remove_flows: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ComponentEdit {
    id: String,
    name: Option<String>,
    kind: Option<ComponentKind>,
    summary: Option<String>,
    /// `Some("")` moves it to the top.
    parent: Option<String>,
    paths: Option<Vec<String>>,
    connections: Option<Vec<Connection>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FlowEdit {
    id: String,
    title: Option<String>,
    steps: Option<Vec<FlowStep>>,
}

/// `arch_update`: the new map and what changed on it. Everything wrong is
/// reported at once, so one more call can put it right.
pub fn update(map: &ArchMap, args: &Value) -> Result<(ArchMap, BTreeSet<Touched>), String> {
    let args: UpdateArgs = parse(args)?;
    let mut new = map.clone();
    let mut touched = BTreeSet::new();
    let mut wrong = Problems::new();

    for id in &args.remove_components {
        if new.components.remove(id).is_none() {
            wrong.push(format!("There's no component {id} to remove."));
            continue;
        }
        touched.insert(Touched::Component(id.clone()));
        for (other, component) in &mut new.components {
            let before = component.connections.len();
            component.connections.retain(|link| link.to != *id);
            if component.connections.len() != before {
                touched.insert(Touched::Component(other.clone()));
            }
        }
    }
    for id in &args.remove_flows {
        if new.flows.remove(id).is_none() {
            wrong.push(format!("There's no flow {id} to remove."));
        }
        touched.insert(Touched::Flow(id.clone()));
    }
    for edit in args.components {
        if !is_id(&edit.id) {
            wrong.push(bad_id(&edit.id));
            continue;
        }
        let is_new = !new.components.contains_key(&edit.id);
        if is_new && (edit.name.is_none() || edit.summary.is_none()) {
            wrong.push(format!(
                "Component {} is new, so it needs a name and a summary.",
                edit.id
            ));
            continue;
        }
        let component = new.components.entry(edit.id.clone()).or_default();
        if let Some(name) = edit.name {
            component.name = tidy(&name);
        }
        if let Some(kind) = edit.kind {
            component.kind = kind;
        }
        if let Some(summary) = edit.summary {
            component.summary = tidy(&summary);
        }
        if let Some(parent) = edit.parent {
            component.parent = Some(parent).filter(|parent| !parent.is_empty());
        }
        if let Some(paths) = edit.paths {
            component.paths = paths.iter().map(|path| tidy_path(path)).collect();
        }
        if let Some(connections) = edit.connections {
            component.connections = connections
                .into_iter()
                .map(|link| Connection {
                    label: tidy(&link.label),
                    ..link
                })
                .collect();
        }
        touched.insert(Touched::Component(edit.id));
    }
    for edit in args.flows {
        if !is_id(&edit.id) {
            wrong.push(bad_id(&edit.id));
            continue;
        }
        if !new.flows.contains_key(&edit.id) && (edit.title.is_none() || edit.steps.is_none()) {
            wrong.push(format!(
                "Flow {} is new, so it needs a title and steps.",
                edit.id
            ));
            continue;
        }
        let flow = new.flows.entry(edit.id.clone()).or_default();
        if let Some(title) = edit.title {
            flow.title = tidy(&title);
        }
        if let Some(steps) = edit.steps {
            flow.steps = steps
                .into_iter()
                .map(|step| FlowStep {
                    label: tidy(&step.label),
                    ..step
                })
                .collect();
        }
        touched.insert(Touched::Flow(edit.id));
    }
    if touched.is_empty() && wrong.is_empty() {
        return Err("There's nothing to change: give components, flows or ids to remove.".into());
    }
    check(map, &new, &touched, &mut wrong);
    if wrong.is_empty() {
        Ok((new, touched))
    } else {
        Err(format!(
            "Nothing was saved. Fix these and call again:\n- {}",
            wrong.join("\n- ")
        ))
    }
}

/// What's wrong with the items a change touched, and with what it left
/// behind. Older problems elsewhere don't stand in its way.
fn check(old: &ArchMap, new: &ArchMap, touched: &BTreeSet<Touched>, wrong: &mut Problems) {
    let known = |id: &str| new.components.contains_key(id);
    let mut levels = BTreeSet::new();
    for item in touched {
        match item {
            Touched::Component(id) => {
                let Some(component) = new.components.get(id) else {
                    // Removed: nothing may be left inside it or in a flow.
                    for (child, _) in new
                        .components
                        .iter()
                        .filter(|(_, component)| component.parent.as_ref() == Some(id))
                    {
                        wrong.push(format!("{child} is inside {id}: move it or remove it too."));
                    }
                    for (flow, _) in new.flows.iter().filter(|(_, flow)| {
                        flow.steps
                            .iter()
                            .any(|step| step.from == *id || step.to == *id)
                    }) {
                        wrong.push(format!(
                            "Flow {flow} goes through {id}: change or remove it too."
                        ));
                    }
                    for (diagram, _) in new.diagrams.iter().filter(|(_, diagram)| {
                        diagram.components().any(|component| component == id)
                    }) {
                        wrong.push(format!(
                            "Diagram {diagram} shows {id}: change it with arch_diagram first."
                        ));
                    }
                    continue;
                };
                let of = format!("Component {id}");
                fits(wrong, &of, "name", &component.name, MAX_NAME);
                fits(wrong, &of, "summary", &component.summary, MAX_SUMMARY);
                if let Some(parent) = &component.parent {
                    if !known(parent) {
                        wrong.push(format!("{of}: there's no component {parent} to be inside."));
                    } else if new.parent(id).is_none() {
                        wrong.push(format!("{of}: it can't be inside itself."));
                    }
                }
                if !old.components.contains_key(id) || old.components[id].parent != component.parent
                {
                    levels.insert(component.parent.clone());
                }
                if component.paths.len() > MAX_PATHS {
                    wrong.push(format!(
                        "{of}: {} paths; give at most {MAX_PATHS}, folders where you can.",
                        component.paths.len()
                    ));
                }
                for path in &component.paths {
                    if !is_inside(path) || path.chars().count() > MAX_PATH {
                        wrong.push(format!(
                            "{of}: \"{path}\" isn't a path inside the repository."
                        ));
                    }
                }
                if component.connections.len() > MAX_CONNECTIONS {
                    wrong.push(format!(
                        "{of}: {} connections; keep the {MAX_CONNECTIONS} that matter most.",
                        component.connections.len()
                    ));
                }
                for link in &component.connections {
                    let to = &link.to;
                    if !known(to) {
                        wrong.push(format!("{of}: it connects to {to}, which doesn't exist."));
                    } else if new.lineage(id).contains(&to.as_str())
                        || new.lineage(to).contains(&id.as_str())
                    {
                        wrong.push(format!(
                            "{of}: it can't connect to {to}; one is inside the other."
                        ));
                    }
                    let what = format!("label for {to}");
                    fits(wrong, &of, &what, &link.label, MAX_LABEL);
                }
            }
            Touched::Flow(id) => {
                let Some(flow) = new.flows.get(id) else {
                    continue;
                };
                let of = format!("Flow {id}");
                fits(wrong, &of, "title", &flow.title, MAX_TITLE);
                if !(1..=MAX_STEPS).contains(&flow.steps.len()) {
                    wrong.push(format!(
                        "{of}: {} steps; it needs 1 to {MAX_STEPS}.",
                        flow.steps.len()
                    ));
                }
                for (index, step) in flow.steps.iter().enumerate() {
                    for end in [&step.from, &step.to] {
                        if !known(end) {
                            wrong.push(format!(
                                "{of}: step {} names {end}, which doesn't exist.",
                                index + 1
                            ));
                        }
                    }
                    let what = format!("step {} label", index + 1);
                    fits(wrong, &of, &what, &step.label, MAX_STEP);
                }
            }
            Touched::Decision(_) | Touched::Diagram(_) => {}
        }
    }
    for level in levels {
        let count = new.children(level.as_deref()).count();
        if count > MAX_PER_LEVEL {
            wrong.push(format!(
                "{} would hold {count} components; {MAX_PER_LEVEL} is the most a level can. \
                 Group some inside another component.",
                level.as_deref().unwrap_or("The top level")
            ));
        }
    }
    if new.flows.len() > MAX_FLOWS && new.flows.len() > old.flows.len() {
        wrong.push(format!(
            "That makes {} flows; keep the {MAX_FLOWS} that matter most.",
            new.flows.len()
        ));
    }
}

/// `arch_decide`: the new map and the decision's id. `suffix` is a few random
/// characters, so ids made on two branches don't meet.
pub fn decide(
    map: &ArchMap,
    args: &Value,
    agent: &str,
    now: i64,
    suffix: &str,
) -> Result<(ArchMap, String), String> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Args {
        title: String,
        choice: String,
        why: String,
        #[serde(default)]
        alternatives: Vec<String>,
        #[serde(default)]
        components: Vec<String>,
        #[serde(default)]
        supersedes: Option<String>,
        #[serde(default)]
        overruled: bool,
    }
    let args: Args = parse(args)?;
    let decision = Decision {
        title: tidy(&args.title),
        choice: tidy(&args.choice),
        why: tidy(&args.why),
        alternatives: args.alternatives.iter().map(|text| tidy(text)).collect(),
        components: args.components,
        supersedes: args.supersedes.filter(|id| !id.is_empty()),
        overruled: args.overruled,
        agent: agent.to_string(),
        at: now,
    };
    let mut wrong = Problems::new();
    let of = "The decision";
    fits(&mut wrong, of, "title", &decision.title, MAX_TITLE);
    fits(&mut wrong, of, "choice", &decision.choice, MAX_CHOICE);
    fits(&mut wrong, of, "why", &decision.why, MAX_WHY);
    if decision.alternatives.len() > MAX_ALTERNATIVES {
        wrong.push(format!(
            "{} alternatives; keep the {MAX_ALTERNATIVES} that came closest.",
            decision.alternatives.len()
        ));
    }
    for text in &decision.alternatives {
        fits(&mut wrong, of, "alternative", text, MAX_ALTERNATIVE);
    }
    for id in &decision.components {
        if !map.components.contains_key(id) {
            wrong.push(format!("There's no component {id}. arch_read lists them."));
        }
    }
    if let Some(id) = &decision.supersedes
        && !map.decisions.contains_key(id)
    {
        wrong.push(format!("There's no decision {id} to supersede."));
    }
    if decision.overruled && decision.supersedes.is_none() {
        wrong.push("With overruled, name the decision it replaces in supersedes.".into());
    }
    if !wrong.is_empty() {
        return Err(format!(
            "The decision wasn't saved. Fix these and call again:\n- {}",
            wrong.join("\n- ")
        ));
    }
    let id = decision_id(&decision.title, now, suffix);
    let mut new = map.clone();
    new.decisions.insert(id.clone(), decision);
    Ok((new, id))
}

/// `arch_diagram`: the new map and what changed on it.
pub fn diagram(map: &ArchMap, args: &Value) -> Result<(ArchMap, Touched), String> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Args {
        id: String,
        #[serde(default)]
        diagram: Option<Value>,
        #[serde(default)]
        remove: bool,
    }
    let args: Args = parse(args)?;
    let mut new = map.clone();
    let touched = Touched::Diagram(args.id.clone());
    if args.remove {
        return match new.diagrams.remove(&args.id) {
            Some(_) => Ok((new, touched)),
            None => Err(format!("There's no diagram {} to remove.", args.id)),
        };
    }
    if !is_id(&args.id) {
        return Err(bad_id(&args.id));
    }
    let diagram = match args.diagram {
        // Some agents send an object as its JSON.
        Some(Value::String(text)) => serde_json::from_str(&text)
            .map_err(|error| format!("The diagram isn't JSON: {error}."))?,
        Some(diagram) => diagram,
        None => return Err("Give the diagram, or remove: true.".into()),
    };
    let diagram: Diagram = parse::<Diagram>(&diagram)?.tidied();
    let mut wrong = Program::new(&diagram).err().unwrap_or_default();
    wrong.extend(
        diagram
            .components()
            .filter(|id| !map.components.contains_key(*id))
            .map(|id| format!("There's no component {id} on the map. Add it, or use a label.")),
    );
    if !map.diagrams.contains_key(&args.id) && map.diagrams.len() >= MAX_DIAGRAMS {
        wrong.push(format!(
            "There are {MAX_DIAGRAMS} diagrams already; change or remove one instead."
        ));
    }
    if !wrong.is_empty() {
        return Err(format!(
            "The diagram wasn't saved. Fix these and call again:\n- {}",
            wrong.join("\n- ")
        ));
    }
    new.diagrams.insert(args.id, diagram);
    Ok((new, touched))
}

/// `2026-12-27-keep-logs-in-a-ring-buffer-7k2m9q`: sorts by date, and says
/// what it is in a folder listing.
fn decision_id(title: &str, now: i64, suffix: &str) -> String {
    const MAX_SLUG: usize = 40;
    let mut slug = String::new();
    for word in title
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
    {
        if slug.len() + word.len() >= MAX_SLUG {
            break;
        }
        if !slug.is_empty() {
            slug.push('-');
        }
        slug.push_str(&word.to_ascii_lowercase());
    }
    let parts = [date(now), slug, suffix.to_ascii_lowercase()];
    let parts: Vec<String> = parts.into_iter().filter(|part| !part.is_empty()).collect();
    parts.join("-")
}

/// The UTC day `ms` falls on, as `2026-12-27`.
fn date(ms: i64) -> String {
    // Howard Hinnant's days-to-civil.
    let days = ms.div_euclid(86_400_000) + 719_468;
    let era = days.div_euclid(146_097);
    let of_era = days.rem_euclid(146_097);
    let year_of_era = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
    let day_of_year = of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted + 2) / 5 + 1;
    let month = if shifted < 10 {
        shifted + 3
    } else {
        shifted - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

fn bad_id(id: &str) -> String {
    format!("\"{id}\" can't be an id: use lowercase words joined by dashes.")
}

/// One line, without stray space.
pub(super) fn tidy(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn tidy_path(path: &str) -> String {
    let path = path.trim().replace('\\', "/");
    let path = path.strip_prefix("./").unwrap_or(&path);
    path.trim_end_matches('/').to_string()
}

/// Whether a path names something under the repository.
fn is_inside(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with('/')
        && !path.contains(':')
        && path.split('/').all(|part| !part.is_empty() && part != "..")
}

fn fits(wrong: &mut Problems, of: &str, what: &str, text: &str, limit: usize) {
    let length = text.chars().count();
    if length > limit {
        wrong.push(format!(
            "{of}: the {what} is {length} characters; {limit} is the most. Say it shorter."
        ));
    } else if length == 0 {
        wrong.push(format!("{of}: the {what} is empty."));
    }
}
