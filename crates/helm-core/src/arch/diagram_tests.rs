use serde_json::{Value as Json, json};

use super::expr::{Formula, Kind, Template};
use super::*;

/// Names a formula can use: `on` is a switch, `n` is 6, `agent` a choice.
fn known(name: &str) -> Option<Kind> {
    match name {
        "on" => Some(Kind::Switch),
        "n" => Some(Kind::Number),
        "agent" => Some(Kind::Choice(vec!["claude".into(), "codex".into()])),
        _ => None,
    }
}

fn value_of(name: &str) -> Option<Value> {
    match name {
        "on" => Some(Value::Switch(true)),
        "n" => Some(Value::Number(6.)),
        "agent" => Some(Value::Text("codex".into())),
        _ => None,
    }
}

fn work_out(text: &str) -> Value {
    let formula = Formula::parse(text).unwrap_or_else(|error| panic!("{text}: {error}"));
    formula
        .kind(&known)
        .unwrap_or_else(|error| panic!("{text}: {error}"));
    formula.value(&value_of)
}

#[test]
fn formulas_work_out_in_the_usual_order() {
    for (text, number) in [
        ("1 + 2 * 3", 7.),
        ("(1 + 2) * 3", 9.),
        ("10 - 4 - 3", 3.),
        ("-n + 10", 4.),
        ("2 * -3", -6.),
        ("n % 4", 2.),
        ("max(n, 10) / min(2, 5)", 5.),
        ("round(2.6) + floor(2.6) + ceil(2.1)", 8.),
        ("on ? 1 : 0", 1.),
        ("n > 10 ? 1 : n > 5 ? 2 : 3", 2.),
        ("sqrt(pow(3, 2) + 16)", 5.),
    ] {
        assert_eq!(work_out(text), Value::Number(number), "{text}");
    }
    for (text, on) in [
        ("on and agent == 'codex'", true),
        ("on && agent != \"codex\"", false),
        ("not on or n >= 6", true),
        ("not agent == 'claude'", true),
        ("!(n < 6) and true", true),
        ("0.1 + 0.2 == 0.3", true),
    ] {
        assert_eq!(work_out(text), Value::Switch(on), "{text}");
    }
    assert!(work_out("n / 0").number().is_infinite());
}

#[test]
fn formulas_that_make_no_sense_say_why() {
    for (text, why) in [
        ("", "it's empty"),
        ("1 +", "stops too soon"),
        ("(1 + 2", "\")\" is missing"),
        ("1 2", "left over"),
        ("on on", "\"on\" is out of place"),
        ("n = 1", "can't have \"=\""),
        ("agent == 'codex", "quote isn't closed"),
        ("1.2.3", "isn't a number"),
        ("eval(1)", "there's no eval()"),
        ("min(1)", "takes 2, not 1"),
        ("missing > 1", "no control or value called missing"),
        (
            "agent == 'codx'",
            "'codx' isn't one of the options (claude, codex)",
        ),
        ("on + 1", "needs a number where it has yes or no"),
        ("n and on", "needs yes or no where it has a number"),
        ("agent == 1", "compares a choice with a number"),
        ("on ? 1 : on", "one side of the ?"),
    ] {
        let error = Formula::parse(text)
            .and_then(|formula| formula.kind(&known))
            .expect_err(text);
        assert!(error.contains(why), "{text}: {error}");
    }
    assert!(Formula::parse(&"(".repeat(200)).is_err());
    assert!(
        Formula::parse(&"(".repeat(160)).is_err(),
        "deep, but no crash"
    );
}

#[test]
fn text_can_hold_formulas() {
    let template = Template::parse("{n} of {n * 2} for {agent}").unwrap();
    assert_eq!(template.formulas().count(), 3);
    let said = template.fill(|formula| format!("<{:?}>", formula.as_name()));
    assert_eq!(said, "<Some(\"n\")> of <None> for <Some(\"agent\")>");
    assert!(Template::parse("{n").is_err());
    assert!(Template::parse("{n +}").unwrap_err().contains("{n +}"));
}

#[test]
fn numbers_read_easily() {
    for (number, text) in [
        (0., "0"),
        (-0.001, "0"),
        (0.25, "0.25"),
        (16.666, "16.7"),
        (60., "60"),
        (1240.4, "1,240"),
        (-1_234_567., "-1,234,567"),
        (f64::INFINITY, "—"),
    ] {
        assert_eq!(tidy_number(number), text);
    }
    assert_eq!(with_unit(60., "ms"), "60 ms");
    assert_eq!(with_unit(45., "%"), "45%");
}

fn program(diagram: Json) -> Program {
    Program::new(&serde_json::from_value(diagram).unwrap())
        .unwrap_or_else(|wrong| panic!("{}", wrong.join("\n")))
}

fn wrong(diagram: Json) -> String {
    Program::new(&serde_json::from_value(diagram).unwrap())
        .expect_err("this should be refused")
        .join("\n")
}

/// Takes the way on called `label`.
fn go(program: &Program, run: &mut Run, label: &str) {
    let moves = program.moves(run);
    let way = moves
        .iter()
        .find(|way| way.label == label)
        .unwrap_or_else(|| panic!("no {label} in {moves:?}"));
    program.take(run, way);
}

fn step(program: &Program, run: &Run) -> String {
    match run.at {
        Some(At::Step(step)) => program.step_text(step, &run.settings),
        at => panic!("{at:?}"),
    }
}

#[test]
fn steps_branch_by_choice_and_by_setting() {
    let program = program(guide::steps_example());
    let mut run = program.start();
    assert_eq!(step(&program, &run), "The upload starts");
    assert_eq!(program.moves(&run).len(), 2, "the human picks");
    go(&program, &mut run, "The connection drops");
    // From here the switch decides: there's one way on.
    assert_eq!(program.moves(&run).len(), 1);
    go(&program, &mut run, "");
    assert_eq!(
        step(&program, &run),
        "The phone sends only the missing parts"
    );

    // Back, with the switch the other way, which going back doesn't undo.
    run.back();
    program.set(&mut run, "resume", Value::Switch(false));
    go(&program, &mut run, "");
    assert_eq!(step(&program, &run), "The phone sends the whole file again");
    run.back();
    assert_eq!(run.settings["resume"], Value::Switch(false));
    go(&program, &mut run, "");
    go(&program, &mut run, "");
    assert_eq!(step(&program, &run), "The server has the file");
    assert!(program.moves(&run).is_empty(), "an empty next ends it");
    assert_eq!(run.trail().count(), 3);

    // What doesn't apply is known, for dimming.
    assert!(!program.node_applies(2, &run.settings));
    assert!(!program.edge_applies(0, &run.settings));
    assert_eq!(program.notes(&run.settings).len(), 1);
    program.restart(&mut run);
    assert_eq!(step(&program, &run), "The upload starts");
    assert!(!run.can_go_back());
}

#[test]
fn a_step_that_stops_applying_starts_the_walk_again() {
    let program = program(json!({
        "title": "T", "summary": "S",
        "controls": [{ "id": "extra", "label": "Extra", "kind": "switch", "start": true }],
        "nodes": [{ "id": "a", "label": "A" }, { "id": "b", "label": "B" }],
        "steps": [
            { "from": "a", "to": "b", "label": "first", "when": "extra" },
            { "from": "b", "to": "a", "label": "second" }
        ]
    }));
    let mut run = program.start();
    assert_eq!(step(&program, &run), "first");
    program.set(&mut run, "extra", Value::Switch(false));
    assert_eq!(step(&program, &run), "second");
}

#[test]
fn events_move_between_states_and_change_settings() {
    let program = program(guide::states_example());
    let mut run = program.start();
    assert_eq!(run.at, Some(At::State(0)));
    for tries in 1..=3 {
        go(&program, &mut run, "a worker is free");
        assert_eq!(run.settings["tries"], Value::Number(f64::from(tries)));
        let map = ArchMap::default();
        let (_, detail) = program.node_text(1, &run.settings, &map);
        assert_eq!(detail, format!("try {tries} of 3"));
        if tries < 3 {
            go(&program, &mut run, "it fails");
        }
    }
    let labels: Vec<String> = program
        .moves(&run)
        .into_iter()
        .map(|way| way.label)
        .collect();
    assert_eq!(labels, ["it works", "it fails again"]);
    go(&program, &mut run, "it fails again");
    assert_eq!(run.at, Some(At::State(3)));
    assert!(program.moves(&run).is_empty());
    // Going back takes the count back too.
    for _ in 0..2 {
        run.back();
    }
    assert_eq!(run.at, Some(At::State(0)));
    assert_eq!(run.settings["tries"], Value::Number(2.));
}

#[test]
fn values_follow_the_controls_and_are_charted_over_one() {
    let program = program(guide::values_example());
    let mut run = program.start();
    assert_eq!(program.worked(&run.settings)[0].round(), 17.);
    let map = ArchMap::default();
    assert_eq!(program.node_text(1, &run.settings, &map).1, "16.7 /s");
    assert_eq!(
        program.view(&run.settings).edges[0].labels,
        ["every 60 ms".to_string()]
    );
    // A slider keeps to its steps and its ends.
    program.set(&mut run, "wait", Value::Number(203.));
    assert_eq!(run.settings["wait"], Value::Number(200.));
    program.set(&mut run, "wait", Value::Number(9999.));
    assert_eq!(run.settings["wait"], Value::Number(500.));
    assert_eq!(program.worked(&run.settings), [2.]);
    assert_eq!(
        program.notes(&run.settings),
        ["A crash now loses up to 500 ms of the reply."]
    );
    let chart = program.chart(0, &run.settings);
    assert_eq!(chart.first(), Some(&(10., 100.)));
    assert_eq!(chart.last(), Some(&(500., 2.)));
    // Something it isn't can't be set.
    program.set(&mut run, "wait", Value::Switch(true));
    assert_eq!(run.settings["wait"], Value::Number(60.));
}

#[test]
fn boxes_stay_where_they_are_as_controls_change() {
    let program = program(guide::steps_example());
    let mut run = program.start();
    let with = layout(&program.view(&run.settings), 2);
    program.set(&mut run, "resume", Value::Switch(false));
    let without = layout(&program.view(&run.settings), 2);
    assert_eq!(with.nodes, without.nodes);
    // One arrow each way between two boxes, however many steps use it.
    let view = program.view(&run.settings);
    assert_eq!(view.edges.len(), 2);
}

#[test]
fn a_dot_goes_from_one_end_of_a_route_to_the_other() {
    let route = [(0., 0.), (10., 50.), (10., 100.), (40., 150.)];
    assert_eq!(along_route(&route, 0.), route[0]);
    let (x, y) = along_route(&route, 1.);
    assert!((x - 40.).abs() < 0.01 && (y - 150.).abs() < 0.01);
    let mut last = -1.;
    for t in 0..=20 {
        let (_, y) = along_route(&route, t as f32 / 20.);
        assert!(y > last, "always onward");
        last = y;
    }
    assert_eq!(along_route(&[], 0.5), (0., 0.));
}

#[test]
fn a_diagram_that_would_not_work_is_refused_with_all_of_why() {
    let said = wrong(json!({
        "title": "T".repeat(61), "summary": "S",
        "controls": [
            { "id": "idle", "label": "Unused", "kind": "switch" },
            { "id": "a-b", "label": "Bad id", "kind": "switch" },
            { "id": "pick", "label": "One option", "kind": "choice", "options": [{ "id": "x", "label": "X" }] },
            { "id": "size", "label": "Backwards", "kind": "slider", "min": 5, "max": 1 }
        ],
        "values": [{ "id": "v", "label": "V", "formula": "size + later" }],
        "nodes": [
            { "id": "a", "label": "A", "when": "size" },
            { "id": "b", "detail": "{pick == 'y'}" }
        ],
        "edges": [{ "from": "a", "to": "gone", "set": { "size": "1" } }]
    }));
    for part in [
        "The title is 61 characters; 60",
        "Setting idle changes nothing",
        "\"a-b\" can't be a control's",
        "pick has 1 options",
        "size needs a min below its max",
        "no control or value called later",
        "Node a's when, \"size\": it has to be a condition",
        "Node b needs a label or a component",
        "'y' isn't one of the options (x)",
        "there's no node gone",
        "only set something as an event",
    ] {
        assert!(said.contains(part), "{part} missing from:\n{said}");
    }
}

#[test]
fn walks_are_tried_before_they_are_saved() {
    let nodes = json!([{ "id": "a", "label": "A" }, { "id": "b", "label": "B" }, { "id": "c", "label": "C" }]);
    let said = wrong(json!({
        "title": "T", "summary": "S", "nodes": nodes,
        "steps": [
            { "from": "a", "to": "b", "label": "one", "next": [{ "to": "end" }] },
            { "from": "b", "to": "c", "label": "never" },
            { "id": "end", "from": "c", "label": "last", "next": [] }
        ]
    }));
    assert_eq!(said, "Nothing leads to step 2: \"never\".");
    let said = wrong(json!({
        "title": "T", "summary": "S", "nodes": nodes, "start": "a",
        "edges": [{ "from": "a", "to": "b", "label": "go" }, { "from": "c", "to": "a", "label": "back" }]
    }));
    assert_eq!(said, "No event leads to c.");
    // Only when it's off, and only at one end of the slider.
    let said = wrong(json!({
        "title": "T", "summary": "S", "nodes": nodes,
        "controls": [
            { "id": "on", "label": "On", "kind": "switch", "start": true },
            { "id": "n", "label": "N", "kind": "slider", "min": 0, "max": 9, "start": 3 }
        ],
        "values": [{ "id": "v", "label": "V", "formula": "1 / n" }],
        "steps": [{ "from": "a", "to": "b", "label": "one", "when": "on" }]
    }));
    assert!(said.contains("Value v isn't a number with n 0"), "{said}");
    assert!(said.contains("No step applies with n 0, on off"), "{said}");
    let said = wrong(json!({ "title": "T", "summary": "S", "nodes": nodes }));
    assert!(said.contains("nothing to try in it"), "{said}");
    let said = wrong(json!({
        "title": "T", "summary": "S", "nodes": nodes, "start": "a",
        "steps": [{ "from": "a", "label": "x" }]
    }));
    assert!(said.contains("walks one or the other"), "{said}");
}

#[test]
fn the_tool_saves_replaces_and_removes() {
    let (map, _) = update(
        &ArchMap::default(),
        &json!({ "components": [{ "id": "disk", "name": "Disk", "summary": "Keeps it." }] }),
    )
    .unwrap();
    let mut example = guide::values_example();
    example["nodes"][1] = json!({ "id": "disk", "component": "disk", "detail": "{saves}" });
    let args = json!({ "id": "batching", "diagram": example });
    let (map, touched) = diagram(&map, &args).unwrap();
    assert_eq!(touched, Touched::Diagram("batching".into()));
    // Its JSON in a string is the same thing.
    let text = json!({ "id": "batching", "diagram": example.to_string() });
    assert_eq!(diagram(&map, &text).unwrap().0, map);

    let listed = read(&map, &Json::Null, &[]).unwrap();
    assert_eq!(listed["diagrams"][0]["title"], "Batching writes");
    let whole = read(&map, &json!({ "diagram": "batching" }), &[]).unwrap();
    assert_eq!(whole["diagram"]["values"][0]["formula"], "1000 / wait");
    let part = read(&map, &json!({ "component": "disk" }), &[]).unwrap();
    assert_eq!(part["diagrams"], json!(["batching"]));
    // It's named from the map.
    let program = Program::new(&map.diagrams["batching"]).unwrap();
    assert_eq!(
        program.node_text(1, &program.start().settings, &map).0,
        "Disk"
    );

    // The map can't lose what a diagram shows.
    let error = update(&map, &json!({ "remove_components": ["disk"] })).unwrap_err();
    assert!(error.contains("Diagram batching shows disk"), "{error}");
    let mut other = args.clone();
    other["diagram"]["nodes"][1]["component"] = json!("gone");
    let error = diagram(&map, &other).unwrap_err();
    assert!(error.contains("no component gone"), "{error}");
    other["diagram"]["nodse"] = json!([]);
    let error = diagram(&map, &other).unwrap_err();
    assert!(error.contains("nodse"), "{error}");

    let (map, _) = diagram(&map, &json!({ "id": "batching", "remove": true })).unwrap();
    assert!(map.diagrams.is_empty());
    assert!(diagram(&map, &json!({ "id": "batching", "remove": true })).is_err());
}

#[test]
fn the_guide_teaches_diagrams_that_work() {
    let guide = read(&ArchMap::default(), &json!({ "guide": true }), &[]).unwrap();
    let examples = guide["examples"].as_object().unwrap();
    assert_eq!(examples.len(), 3);
    for (name, example) in examples {
        let args = json!({ "id": "example", "diagram": example });
        if let Err(error) = diagram(&ArchMap::default(), &args) {
            panic!("{name}: {error}");
        }
    }
    // Short enough to read every time.
    assert!(
        guide.to_string().len() < 8_000,
        "{}",
        guide.to_string().len()
    );
}

#[test]
fn what_can_never_happen_is_refused() {
    let nodes = json!([{ "id": "a", "label": "A" }, { "id": "b", "label": "B" }]);
    let with = |controls: Json, when: &str| {
        json!({
            "title": "T", "summary": "S", "nodes": nodes, "controls": controls,
            "edges": [{ "from": "a", "to": "b", "label": "always {n}" }],
            "notes": [{ "text": "now", "when": when }]
        })
    };
    let slider = |max: u32| json!([{ "id": "n", "label": "N", "kind": "slider", "min": 0, "max": max, "step": 1 }]);
    for when in ["false", "n > 9", "n == 1 and n == 2"] {
        let said = wrong(with(slider(9), when));
        assert_eq!(
            said, "Note 1 can never apply: its when never holds.",
            "{when}"
        );
    }
    // Between the ends of a slider there may be a place it holds: with few
    // positions they're all tried, and with many it's let through.
    program(with(slider(9), "n == 4"));
    program(with(slider(99), "n == 44"));
    // A branch and a step count too.
    let said = wrong(json!({
        "title": "T", "summary": "S", "nodes": nodes,
        "steps": [
            { "from": "a", "to": "b", "label": "go",
              "next": [{ "to": "end", "label": "on" }, { "to": "end", "label": "never", "when": "false" }] },
            { "id": "end", "from": "b", "label": "done", "next": [] }
        ]
    }));
    assert_eq!(
        said,
        "A way on from step 1 can never apply: its when never holds."
    );
}

#[test]
fn small_slips_are_caught_or_tidied() {
    let nodes = json!([{ "id": "a", "label": "A" }, { "id": "b", "label": "B" }]);
    let said = wrong(json!({
        "title": "T", "summary": "S", "nodes": nodes,
        "controls": [
            { "id": "pick", "label": "Pick", "kind": "choice",
              "options": [{ "id": "x", "label": "X" }, { "id": "x", "label": "Y" }] },
            { "id": "fine", "label": "Fine", "kind": "slider", "min": 0, "max": 1000000, "step": 1 }
        ],
        "notes": [{ "text": "{pick} {fine}" }],
        "steps": [{ "id": "Not One", "from": "a", "to": "b", "label": " " }]
    }));
    for part in [
        "two options called x",
        "too many positions; 1000",
        "\"Not One\" can't be its id",
        "Step 1's label is empty",
    ] {
        assert!(said.contains(part), "{part} missing from:\n{said}");
    }
    let loose = json!({
        "title": " Two\nlines ", "summary": "S", "nodes": nodes, "start": "a",
        "edges": [{ "from": "a", "to": "b", "label": "goes\n\n  on" }]
    });
    let args = json!({ "id": "loose", "diagram": loose });
    let (map, _) = diagram(&ArchMap::default(), &args).unwrap();
    assert_eq!(map.diagrams["loose"].title, "Two lines");
    assert_eq!(map.diagrams["loose"].edges[0].label, "goes on");
}

#[test]
fn a_walk_in_a_circle_is_noticed_and_kept_short() {
    let program = program(json!({
        "title": "T", "summary": "S",
        "nodes": [{ "id": "a", "label": "A" }, { "id": "b", "label": "B" }],
        "steps": [
            { "id": "one", "from": "a", "to": "b", "label": "there" },
            { "from": "b", "to": "a", "label": "and back", "next": [{ "to": "one" }] }
        ]
    }));
    let mut run = program.start();
    assert!(!run.has_come_round());
    go(&program, &mut run, "");
    assert!(!run.has_come_round());
    go(&program, &mut run, "");
    assert!(run.has_come_round());
    for _ in 0..2_000 {
        go(&program, &mut run, "");
    }
    assert_eq!(run.trail().count(), 500);
    run.back();
    assert!(run.at.is_some());
}

#[test]
fn every_tool_is_named_where_agents_are_told_about_them() {
    for text in [BRIEFING, INSTRUCTIONS] {
        for tool in TOOL_NAMES {
            assert!(text.contains(tool), "{tool} is missing from: {text}");
        }
    }
    // Said to every agent, every session: it has to earn its place.
    assert!(BRIEFING.len() < 1_700, "{}", BRIEFING.len());
}

#[test]
fn starting_over_undoes_what_the_walk_set() {
    // Tried until it's given up on, then again from the beginning.
    let states = program(guide::states_example());
    let mut run = states.start();
    for _ in 0..2 {
        go(&states, &mut run, "a worker is free");
        go(&states, &mut run, "it fails");
    }
    assert_eq!(run.settings["tries"], Value::Number(2.));
    states.restart(&mut run);
    assert_eq!(run.settings["tries"], Value::Number(0.));

    // What the human set stays, and the first step sets its own just once.
    let steps = program(json!({
        "title": "T", "summary": "S",
        "controls": [
            { "id": "count", "label": "Count", "kind": "slider", "min": 0, "max": 9, "step": 1 },
            { "id": "loud", "label": "Loud", "kind": "switch" }
        ],
        "nodes": [{ "id": "a", "label": "A {loud}" }, { "id": "b", "label": "B" }],
        "steps": [
            { "from": "a", "to": "b", "label": "one", "set": { "count": "count + 1" } },
            { "from": "b", "to": "a", "label": "two", "set": { "count": "count + 1" } }
        ]
    }));
    let mut run = steps.start();
    go(&steps, &mut run, "");
    steps.set(&mut run, "loud", Value::Switch(true));
    steps.restart(&mut run);
    assert_eq!(run.settings["count"], Value::Number(1.));
    assert!(run.settings["loud"].is_on());
}

#[test]
fn a_branch_passes_over_a_step_that_does_not_happen() {
    let program = program(json!({
        "title": "T", "summary": "S",
        "controls": [{ "id": "extra", "label": "Extra", "kind": "switch" }],
        "nodes": [{ "id": "a", "label": "A" }, { "id": "b", "label": "B" }],
        "steps": [
            { "from": "a", "to": "b", "label": "one", "next": [{ "to": "two" }] },
            { "id": "two", "from": "b", "to": "a", "label": "two", "when": "extra" },
            { "from": "b", "to": "a", "label": "three", "next": [] }
        ]
    }));
    let mut run = program.start();
    go(&program, &mut run, "");
    assert_eq!(step(&program, &run), "three");
    let mut run = program.start();
    program.set(&mut run, "extra", Value::Switch(true));
    go(&program, &mut run, "");
    assert_eq!(step(&program, &run), "two");
}

#[test]
fn values_built_on_values_stay_quick() {
    // Worked out again for each mention, the last would take 80 * 80 * 80
    // steps, for every setting tried and every point of its chart.
    let sum = |id: &str| vec![id; 80].join("+");
    let program = program(json!({
        "title": "T", "summary": "S",
        "controls": [{ "id": "s", "label": "S", "kind": "slider", "min": 0, "max": 9, "step": 1 }],
        "nodes": [{ "id": "a", "label": "A" }, { "id": "b", "label": "B" }],
        "values": [
            { "id": "a", "label": "A", "formula": "s" },
            { "id": "b", "label": "B", "formula": sum("a") },
            { "id": "c", "label": "C", "formula": sum("b") },
            { "id": "d", "label": "D", "formula": sum("c"), "over": "s" }
        ]
    }));
    let started = std::time::Instant::now();
    let run = program.start();
    assert_eq!(
        program.chart(3, &run.settings).last(),
        Some(&(9., 9. * 512_000.))
    );
    assert!(started.elapsed().as_secs() < 2, "{:?}", started.elapsed());
}
