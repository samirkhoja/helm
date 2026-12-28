use serde_json::{Value, json};

use super::*;

const NOW: i64 = 1_798_380_000_000; // 2026-12-27

/// Helm itself, more or less: an app with parts inside, libraries and a store.
fn helm() -> ArchMap {
    let (map, _) = update(
        &ArchMap::default(),
        &json!({
            "components": [
                { "id": "app", "name": "Desktop app", "kind": "app", "summary": "The window.",
                  "paths": ["crates/helm-app/"] },
                { "id": "workspace", "name": "Workspace", "summary": "Lays the window out.", "parent": "app",
                  "connections": [{ "to": "thread", "label": "opens" }] },
                { "id": "thread", "name": "Thread", "summary": "One agent session.", "parent": "app",
                  "connections": [{ "to": "acp", "label": "prompts" }, { "to": "store", "label": "saves in" }] },
                { "id": "acp", "name": "ACP client", "kind": "library", "summary": "Talks to agents.",
                  "connections": [{ "to": "agent", "label": "starts" }] },
                { "id": "store", "name": "Store", "kind": "store", "summary": "Keeps threads." },
                { "id": "agent", "name": "Agent", "kind": "external", "summary": "Does the work." }
            ],
            "flows": [{ "id": "send", "title": "Send a prompt", "steps": [
                { "from": "workspace", "to": "thread", "label": "You press Enter" },
                { "from": "thread", "to": "acp", "label": "The prompt goes out" }
            ] }]
        }),
    )
    .unwrap();
    map
}

fn refused(map: &ArchMap, args: Value) -> String {
    update(map, &args).expect_err("this should be refused")
}

#[test]
fn an_update_changes_only_what_it_names() {
    let map = helm();
    let (new, touched) = update(
        &map,
        &json!({ "components": [{ "id": "store", "summary": "Keeps  threads\nand settings." }] }),
    )
    .unwrap();
    assert_eq!(
        new.components["store"].summary,
        "Keeps threads and settings."
    );
    assert_eq!(new.components["store"].name, "Store");
    assert_eq!(new.components["store"].kind, ComponentKind::Store);
    assert_eq!(
        touched.into_iter().collect::<Vec<_>>(),
        [Touched::Component("store".into())]
    );
    assert_eq!(map.components["app"].paths, ["crates/helm-app"]);
    let (new, _) = update(
        &new,
        &json!({ "components": [{ "id": "thread", "parent": "" }] }),
    )
    .unwrap();
    assert_eq!(new.components["thread"].parent, None);
}

#[test]
fn everything_wrong_is_said_at_once_and_nothing_is_saved() {
    let error = refused(
        &helm(),
        json!({ "components": [
            { "id": "store", "summary": "x".repeat(141) },
            { "id": "Bad Id", "name": "a", "summary": "b" },
            { "id": "fresh", "name": "No summary" },
            { "id": "acp", "paths": ["../elsewhere"], "connections": [{ "to": "nowhere", "label": "" }] }
        ] }),
    );
    for part in [
        "141 characters; 140 is the most",
        "\"Bad Id\" can't be an id",
        "fresh is new",
        "\"../elsewhere\" isn't a path inside",
        "connects to nowhere",
        "label for nowhere is empty",
    ] {
        assert!(error.contains(part), "{part} missing from: {error}");
    }
    assert!(refused(&helm(), json!({})).contains("nothing to change"));
    assert!(refused(&helm(), json!({ "component": [] })).contains("don't fit"));
}

#[test]
fn lengths_count_characters_not_bytes() {
    let summary = "é".repeat(140);
    assert!(
        update(
            &helm(),
            &json!({ "components": [{ "id": "store", "summary": summary }] })
        )
        .is_ok()
    );
}

#[test]
fn a_level_holds_twelve() {
    let many = |count: usize, parent: &str| {
        let components: Vec<Value> = (0..count)
            .map(
                |n| json!({ "id": format!("n{n}"), "name": "N", "summary": "S", "parent": parent }),
            )
            .collect();
        json!({ "components": components })
    };
    // Four are at the top already.
    assert!(update(&helm(), &many(8, "")).is_ok());
    assert!(refused(&helm(), many(9, "")).contains("The top level would hold 13"));
    assert!(update(&helm(), &many(12, "store")).is_ok());
    assert!(refused(&helm(), many(13, "store")).contains("store would hold 13"));
}

#[test]
fn nothing_can_be_inside_itself() {
    let error = refused(
        &helm(),
        json!({ "components": [{ "id": "app", "parent": "thread" }] }),
    );
    assert!(error.contains("can't be inside itself"), "{error}");
    let error = refused(
        &helm(),
        json!({ "components": [{ "id": "thread", "connections": [{ "to": "app", "label": "is in" }] }] }),
    );
    assert!(error.contains("one is inside the other"), "{error}");
}

#[test]
fn removing_a_component_takes_its_connections() {
    let (new, touched) = update(&helm(), &json!({ "remove_components": ["agent"] })).unwrap();
    assert!(new.components["acp"].connections.is_empty());
    assert_eq!(
        touched.into_iter().collect::<Vec<_>>(),
        [
            Touched::Component("acp".into()),
            Touched::Component("agent".into())
        ]
    );
    // Not out from under what's inside it, or a flow.
    let error = refused(&helm(), json!({ "remove_components": ["app"] }));
    assert!(error.contains("thread is inside app"), "{error}");
    let error = refused(&helm(), json!({ "remove_components": ["acp"] }));
    assert!(error.contains("Flow send goes through acp"), "{error}");
}

#[test]
fn decisions_are_brief_and_named_for_the_day() {
    let map = helm();
    let args = json!({
        "title": "Keep logs in a ring buffer",
        "choice": "Logs stay in memory, the last 10,000 lines.",
        "why": "Nobody reads older ones.",
        "alternatives": ["A file: needs rotating."],
        "components": ["store"]
    });
    let (map, first) = decide(&map, &args, "Claude Code", NOW, "7K2M").unwrap();
    assert_eq!(first, "2026-12-27-keep-logs-in-a-ring-buffer-7k2m");
    assert!(is_id(&first));
    let mut next = args.clone();
    next["supersedes"] = json!(first);
    let (map, second) = decide(&map, &next, "Codex", NOW + 1, "aaaa").unwrap();
    let about: Vec<&str> = map
        .decisions_about("store")
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert_eq!(about, [second.as_str()], "the first no longer stands");

    let mut long = args.clone();
    long["why"] = json!("w".repeat(241));
    long["components"] = json!(["nowhere"]);
    long["supersedes"] = json!("nothing");
    let error = decide(&map, &long, "Codex", NOW, "bbbb").unwrap_err();
    for part in [
        "241 characters; 240",
        "no component nowhere",
        "no decision nothing",
    ] {
        assert!(error.contains(part), "{part} missing from: {error}");
    }
}

#[test]
fn a_decision_id_always_fits() {
    let args = json!({
        "title": "日本語 — naïve ".to_string() + &"longword ".repeat(7),
        "choice": "c", "why": "w"
    });
    let (_, id) = decide(&ArchMap::default(), &args, "a", NOW, "zzzzzz").unwrap();
    assert!(is_id(&id), "{id}");
    let args = json!({ "title": "日本語", "choice": "c", "why": "w" });
    let (_, id) = decide(&ArchMap::default(), &args, "a", NOW, "zzzzzz").unwrap();
    assert_eq!(id, "2026-12-27-zzzzzz");
}

#[test]
fn reading_lists_the_map_or_one_component() {
    let map = helm();
    let all = read(&map, &Value::Null, &["flows/x.json can't be read".into()]).unwrap();
    assert_eq!(all["components"].as_array().unwrap().len(), 6);
    assert_eq!(
        all["flows"][0]["steps"][0],
        "workspace -> thread: You press Enter"
    );
    assert_eq!(all["needs_fixing"][0], "flows/x.json can't be read");
    let one = read(&map, &json!({ "component": "app" }), &[]).unwrap();
    assert_eq!(one["inside"], json!(["thread", "workspace"]));
    let one = read(&map, &json!({ "component": "acp" }), &[]).unwrap();
    assert_eq!(
        one["used_by"][0],
        json!({ "from": "thread", "label": "prompts" })
    );
    assert!(read(&map, &json!({ "component": "nope" }), &[]).is_err());
}

#[test]
fn files_that_disagree_are_reported_not_fatal() {
    let mut map = helm();
    // As two branches merged might leave them.
    map.components.get_mut("app").unwrap().parent = Some("thread".into());
    map.components.get_mut("store").unwrap().parent = Some("gone".into());
    map.components.get_mut("acp").unwrap().connections[0].to = "gone".into();
    assert_eq!(map.parent("app"), None);
    assert_eq!(map.parent("store"), None);
    let problems = map.problems().join("\n");
    for part in [
        "app: its parent",
        "store: its parent gone",
        "connects to gone",
    ] {
        assert!(problems.contains(part), "{part} missing from: {problems}");
    }
    // Everything still shows somewhere.
    let top = view(&map, None, None);
    assert!(top.node("store").is_some() && top.node("app").is_some());
    // And an unrelated change still goes through.
    assert!(
        update(
            &map,
            &json!({ "components": [{ "id": "agent", "summary": "Works." }] })
        )
        .is_ok()
    );
}

#[test]
fn a_level_rolls_up_what_is_further_in() {
    let map = helm();
    let top = view(&map, None, None);
    let ids: Vec<&str> = top.nodes.iter().map(|node| node.id.as_str()).collect();
    assert_eq!(ids, ["acp", "agent", "app", "store"]);
    assert!(top.nodes.iter().all(|node| !node.outside));
    let edge = |from: &str, to: &str| {
        let (from, to) = (top.node(from).unwrap(), top.node(to).unwrap());
        top.edges
            .iter()
            .find(|edge| (edge.from, edge.to) == (from, to))
    };
    // The thread's connections, drawn from the app it's inside of.
    assert_eq!(edge("app", "acp").unwrap().caption(), "prompts");
    assert_eq!(edge("app", "store").unwrap().caption(), "saves in");
    // Its own insides stay inside.
    assert_eq!(top.edges.len(), 3);
}

#[test]
fn inside_a_component_the_outside_stands_at_the_edge() {
    let map = helm();
    let inside = view(&map, Some("app"), None);
    let nodes: Vec<(&str, bool)> = inside
        .nodes
        .iter()
        .map(|node| (node.id.as_str(), node.outside))
        .collect();
    assert_eq!(
        nodes,
        [
            ("thread", false),
            ("workspace", false),
            ("acp", true),
            ("store", true)
        ]
    );
    // What two outsiders do with each other isn't this level's business.
    assert_eq!(inside.edges.len(), 3);
}

#[test]
fn a_flow_opens_on_the_level_that_holds_it() {
    let map = helm();
    let flow = &map.flows["send"];
    assert_eq!(flow_level(&map, flow), None);
    let shown = view(&map, None, Some(flow));
    // Its first step happens inside the app.
    assert_eq!(step_ends(&map, None, flow, 0), Some(("app", "app")));
    assert_eq!(step_ends(&map, None, flow, 1), Some(("app", "acp")));
    let edge = shown.edges.iter().find(|edge| edge.steps == [1]).unwrap();
    assert_eq!(shown.nodes[edge.to].id, "acp");

    let inner = Flow {
        title: "Inside".into(),
        steps: vec![FlowStep {
            from: "thread".into(),
            to: "workspace".into(),
            label: "Redraws".into(),
        }],
    };
    assert_eq!(flow_level(&map, &inner), Some("app"));
    // A step nothing connects gets an arrow while its flow shows.
    let shown = view(&map, Some("app"), Some(&inner));
    let edge = shown.edges.iter().find(|edge| edge.steps == [0]).unwrap();
    assert_eq!(shown.nodes[edge.from].id, "thread");
    assert!(edge.labels.is_empty());
}

/// A view with `count` nodes and these edges.
fn graph(count: usize, edges: &[(usize, usize)]) -> View {
    View {
        nodes: (0..count)
            .map(|n| Node {
                id: format!("n{n}"),
                outside: false,
            })
            .collect(),
        edges: edges
            .iter()
            .map(|&(from, to)| Edge {
                from,
                to,
                labels: vec!["talks to".into()],
                steps: Vec::new(),
            })
            .collect(),
    }
}

/// Checks what every layout must hold to: boxes apart and on the page, arrows
/// that start and end on their boxes and cross no other, captions in the clear.
fn check_layout(view: &View, columns: usize) -> Layout {
    let placed = layout(view, columns);
    assert_eq!(
        placed,
        layout(view, columns),
        "the same view, the same layout"
    );
    assert_eq!(placed.nodes.len(), view.nodes.len());
    for (index, node) in placed.nodes.iter().enumerate() {
        assert!(node.x >= 0. && node.x + node.width <= placed.width + 0.01);
        assert!(node.y >= 0. && node.y + node.height <= placed.height + 0.01);
        for other in &placed.nodes[index + 1..] {
            assert!(!node.overlaps(other), "{node:?} is on {other:?}");
        }
        let beside = placed.nodes.iter().filter(|other| other.y == node.y);
        assert!(beside.count() <= columns);
    }
    let mut captions: Vec<Rect> = Vec::new();
    for (edge, route) in view.edges.iter().zip(&placed.edges) {
        let (start, end) = (route.points[0], *route.points.last().unwrap());
        for (at, node) in [(start, edge.from), (end, edge.to)] {
            let node = placed.nodes[node];
            assert!((node.x..=node.x + node.width).contains(&at.0));
            assert!(at.1 == node.y || at.1 == node.y + node.height);
        }
        for curve in curves(&route.points) {
            for t in 1..20 {
                let (x, y) = along(curve, t as f32 / 20.);
                for node in &placed.nodes {
                    assert!(
                        !(x > node.x
                            && x < node.x + node.width
                            && y > node.y
                            && y < node.y + node.height),
                        "an arrow crosses {node:?} at {x},{y}"
                    );
                }
            }
        }
        if let Some(label) = route.label {
            assert!(!placed.nodes.iter().any(|node| node.overlaps(&label)));
            assert!(!captions.iter().any(|other| other.overlaps(&label)));
            captions.push(label);
        }
    }
    placed
}

#[test]
fn layouts_hold_together() {
    let shapes: &[(usize, &[(usize, usize)])] = &[
        (1, &[]),
        (5, &[]),
        (2, &[(0, 1)]),
        // Both ways, a circle, and a circle nothing leads into.
        (2, &[(0, 1), (1, 0)]),
        (4, &[(0, 1), (1, 2), (2, 0), (2, 3)]),
        (3, &[(0, 1), (1, 2), (2, 0)]),
        // One that passes several rows, and a wide fan.
        (4, &[(0, 1), (1, 2), (2, 3), (0, 3), (0, 2)]),
        (
            8,
            &[
                (0, 1),
                (0, 2),
                (0, 3),
                (0, 4),
                (0, 5),
                (0, 6),
                (1, 7),
                (6, 7),
            ],
        ),
        (
            12,
            &[
                (0, 1),
                (0, 2),
                (1, 3),
                (2, 3),
                (3, 4),
                (3, 5),
                (3, 6),
                (4, 7),
                (5, 7),
                (6, 8),
                (0, 8),
                (1, 7),
                (8, 9),
                (9, 3),
                (10, 2),
                (2, 10),
            ],
        ),
    ];
    for (count, edges) in shapes {
        for columns in [1, 2, 3, 5] {
            check_layout(&graph(*count, edges), columns);
        }
    }
    assert_eq!(layout(&View::default(), 2), Layout::default());
}

#[test]
fn arrows_point_down_and_two_columns_fit_the_rail() {
    let placed = check_layout(&graph(5, &[(0, 1), (0, 2), (1, 3), (2, 3), (3, 4)]), 2);
    let y = |node: usize| placed.nodes[node].y;
    assert!(y(0) < y(1) && y(1) == y(2) && y(2) < y(3) && y(3) < y(4));
    assert!(placed.width <= 312., "{}", placed.width);
    assert!(placed.edges.iter().all(|route| route.label.is_some()));
}

#[test]
fn arrows_to_the_same_box_share_a_way_in() {
    // Five in a column that all use the last, two of them from far away.
    let edges = [(0, 1), (1, 2), (2, 3), (3, 4), (0, 4), (1, 4), (2, 4)];
    let placed = check_layout(&graph(5, &edges), 2);
    let end = |edge: usize| *placed.edges[edge].points.last().unwrap();
    assert!((3..7).all(|edge| end(edge) == end(3)));
    // One lane for all of them, so the page stays narrow.
    assert!(placed.width < NODE_WIDTH + 40., "{}", placed.width);
    // The other direction isn't mixed in with them.
    let placed = check_layout(&graph(3, &[(0, 1), (1, 2), (0, 2), (2, 0)]), 2);
    assert_ne!(
        placed.edges[2].points.last(),
        placed.edges[3].points.first()
    );
}

#[test]
fn schemas_name_every_tool_and_kind() {
    let defs = tool_defs();
    let names: Vec<&str> = defs.iter().map(|def| def.name).collect();
    assert_eq!(names, TOOL_NAMES);
    for kind in ComponentKind::ALL {
        assert_eq!(json!(kind), json!(kind.key()));
    }
    // A kind from a newer Helm still opens.
    assert_eq!(
        serde_json::from_value::<ComponentKind>(json!("satellite")).unwrap(),
        ComponentKind::Module
    );
}
