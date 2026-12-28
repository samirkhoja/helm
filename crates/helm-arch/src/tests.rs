use std::fs;
use std::path::Path;

use helm_core::arch;
use serde_json::{Value, json};

use super::*;

fn tracked() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    start(dir.path()).unwrap();
    dir
}

fn run(home: &Path, tool: &str, args: Value) -> Called {
    call(home, "Claude Code", tool, &args)
}

fn two_parts() -> Value {
    json!({
        "components": [
            { "id": "app", "name": "App", "kind": "app", "summary": "The window.", "paths": ["src"],
              "connections": [{ "to": "store", "label": "saves in" }] },
            { "id": "store", "name": "Store", "kind": "store", "summary": "Keeps threads." }
        ],
        "flows": [{ "id": "save", "title": "Save", "steps": [
            { "from": "app", "to": "store", "label": "Writes a row" }
        ] }]
    })
}

#[test]
fn nothing_is_written_until_it_is_started() {
    let dir = tempfile::tempdir().unwrap();
    assert!(!is_tracked(dir.path()));
    assert_eq!(load(dir.path()), None);
    for tool in arch::TOOL_NAMES {
        let called = run(dir.path(), tool, two_parts());
        assert!(called.reply.is_error && !called.changed, "{tool}");
    }
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    start(dir.path()).unwrap();
    assert!(is_tracked(dir.path()));
    assert_eq!(load(dir.path()), Some(Loaded::default()));
}

#[test]
fn what_is_written_reads_back() {
    let dir = tracked();
    fs::create_dir(dir.path().join("src")).unwrap();
    let called = run(dir.path(), arch::UPDATE, two_parts());
    assert_eq!(called.reply.text, "Saved.");
    assert!(called.changed);
    let called = run(
        dir.path(),
        arch::DECIDE,
        json!({ "title": "Use SQLite", "choice": "One file.", "why": "Simple.", "components": ["store"] }),
    );
    let (id, theirs) = called.decision.expect("a decision");
    assert!(!theirs);
    let loaded = load(dir.path()).unwrap();
    assert_eq!(loaded.problems, Vec::<String>::new());
    assert_eq!(loaded.map.components["app"].connections[0].to, "store");
    assert_eq!(loaded.map.flows["save"].steps.len(), 1);
    assert_eq!(loaded.map.decisions[&id].agent, "Claude Code");
    assert!(loaded.map.decisions[&id].at > 1_700_000_000_000);
    // Starting again keeps it.
    start(dir.path()).unwrap();
    assert_eq!(load(dir.path()).unwrap(), loaded);

    // Files say what's in them, end in a newline, and leave no drafts behind.
    let store = dir.path().join(".helm/arch/components/store.json");
    assert_eq!(
        fs::read_to_string(&store).unwrap(),
        "{\n  \"name\": \"Store\",\n  \"kind\": \"store\",\n  \"summary\": \"Keeps threads.\"\n}\n"
    );
    let names: Vec<_> = fs::read_dir(store.parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    assert!(
        names.iter().all(|name| name.ends_with(".json")),
        "{names:?}"
    );

    let called = run(
        dir.path(),
        arch::UPDATE,
        json!({ "remove_components": ["store"], "remove_flows": ["save"] }),
    );
    assert!(called.changed, "{}", called.reply.text);
    assert!(!store.exists());
    assert!(
        load(dir.path()).unwrap().map.components["app"]
            .connections
            .is_empty()
    );
}

#[test]
fn a_refused_change_leaves_the_files_alone() {
    let dir = tracked();
    run(dir.path(), arch::UPDATE, two_parts());
    let before = load(dir.path());
    let called = run(
        dir.path(),
        arch::UPDATE,
        json!({ "components": [
            { "id": "app", "summary": "Fine." },
            { "id": "../../../escape", "name": "E", "summary": "S" }
        ] }),
    );
    assert!(called.reply.is_error && !called.changed);
    assert_eq!(load(dir.path()), before);
}

#[test]
fn files_that_cannot_be_used_are_reported() {
    let dir = tracked();
    run(dir.path(), arch::UPDATE, two_parts());
    let components = dir.path().join(".helm/arch/components");
    fs::write(
        components.join("store.json"),
        "<<<<<<< HEAD\n{}\n=======\n{}\n>>>>>>> b\n",
    )
    .unwrap();
    fs::write(components.join("Not An Id.json"), "{}").unwrap();
    fs::write(components.join("notes.txt"), "ignored").unwrap();
    let loaded = load(dir.path()).unwrap();
    let problems = loaded.problems.join("\n");
    assert!(problems.contains("store.json can't be used: it has merge conflicts"));
    assert!(problems.contains("Not An Id.json can't be used"));
    assert!(!problems.contains("notes.txt"));
    assert_eq!(loaded.map.components.len(), 1);
    // The app's folder was never made.
    assert!(problems.contains("Component app: src doesn't exist."));
    assert!(loaded.gone.contains("app"));

    // The agent is told, and writing the file again fixes it.
    let text = run(dir.path(), arch::READ, Value::Null).reply.text;
    assert!(text.contains("needs_fixing") && text.contains("merge conflicts"));
    let called = run(
        dir.path(),
        arch::UPDATE,
        json!({ "components": [{ "id": "store", "name": "Store", "summary": "Keeps threads." }] }),
    );
    assert!(called.changed);
    assert!(
        load(dir.path())
            .unwrap()
            .map
            .components
            .contains_key("store")
    );
}

#[test]
fn a_newer_format_is_shown_but_not_changed() {
    let dir = tracked();
    run(dir.path(), arch::UPDATE, two_parts());
    fs::write(
        dir.path().join(".helm/arch/arch.json"),
        "{ \"version\": 2, \"extra\": true }",
    )
    .unwrap();
    let loaded = load(dir.path()).unwrap();
    assert!(loaded.newer);
    assert_eq!(loaded.map.components.len(), 2);
    let called = run(dir.path(), arch::UPDATE, two_parts());
    assert!(called.reply.text.contains("newer Helm"));
}

#[cfg(unix)]
#[test]
fn links_are_not_followed() {
    use std::os::unix::fs::symlink;

    let outside = tempfile::tempdir().unwrap();
    // The whole folder is a link…
    let dir = tempfile::tempdir().unwrap();
    symlink(outside.path(), dir.path().join(".helm")).unwrap();
    assert!(start(dir.path()).is_err());
    // …or one inside it, or one file.
    let dir = tracked();
    symlink(outside.path(), dir.path().join(".helm/arch/components")).unwrap();
    assert!(run(dir.path(), arch::UPDATE, two_parts()).reply.is_error);
    assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);

    let dir = tracked();
    run(dir.path(), arch::UPDATE, two_parts());
    let secret = outside.path().join("secret.json");
    fs::write(&secret, "{ \"name\": \"secret\" }").unwrap();
    symlink(&secret, dir.path().join(".helm/arch/components/leak.json")).unwrap();
    let loaded = load(dir.path()).unwrap();
    assert!(!loaded.map.components.contains_key("leak"));
    assert!(
        !run(dir.path(), arch::READ, Value::Null)
            .reply
            .text
            .contains("secret")
    );
}

#[test]
fn agents_sharing_a_folder_do_not_lose_each_others_work() {
    let dir = tracked();
    run(dir.path(), arch::UPDATE, two_parts());
    std::thread::scope(|scope| {
        for n in 0..8 {
            let home = dir.path();
            scope.spawn(move || {
                let called = run(
                    home,
                    arch::UPDATE,
                    json!({ "components": [
                        { "id": format!("part-{n}"), "name": "P", "summary": "S", "parent": "store" }
                    ] }),
                );
                assert!(called.changed, "{}", called.reply.text);
            });
        }
    });
    assert_eq!(load(dir.path()).unwrap().map.components.len(), 10);
}

#[test]
fn a_changed_part_points_at_the_diagrams_that_show_it() {
    let dir = tracked();
    run(dir.path(), arch::UPDATE, two_parts());
    let diagram = json!({
        "title": "Saving", "summary": "When it saves.",
        "controls": [{ "id": "auto", "label": "Autosave", "kind": "switch" }],
        "nodes": [{ "id": "app", "component": "app" }, { "id": "store", "component": "store" }],
        "edges": [{ "from": "app", "to": "store", "label": "saves", "when": "auto" }]
    });
    let called = run(
        dir.path(),
        arch::DIAGRAM,
        json!({ "id": "saving", "diagram": diagram }),
    );
    assert!(called.changed, "{}", called.reply.text);
    let changed = |id: &str| {
        let args = json!({ "components": [{ "id": id, "name": "New", "summary": "Changed." }] });
        run(dir.path(), arch::UPDATE, args).reply.text
    };
    assert_eq!(
        changed("store"),
        "Saved. Check that these diagrams still hold: saving."
    );
    assert_eq!(changed("brand-new"), "Saved.");
}

#[test]
fn a_choice_the_human_overruled_is_theirs() {
    let dir = tracked();
    let decide = |args: Value| run(dir.path(), arch::DECIDE, args);
    let first =
        decide(json!({ "title": "Use JSON", "choice": "Files are JSON.", "why": "Known." }));
    let (id, _) = first.decision.unwrap();
    let theirs = json!({
        "title": "Use TOML", "choice": "Files are TOML.", "why": "You edit them by hand.",
        "supersedes": id, "overruled": true
    });
    let (new, by_human) = decide(theirs.clone()).decision.unwrap();
    assert!(by_human);
    let loaded = load(dir.path()).unwrap();
    assert!(loaded.map.decisions[&new].overruled);
    assert!(loaded.map.superseded().contains(id.as_str()));
    let mut alone = theirs;
    alone["supersedes"] = Value::Null;
    assert!(decide(alone).reply.text.contains("in supersedes"));
}

#[cfg(unix)]
#[test]
fn a_draft_is_not_written_through_a_link() {
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(outside.path(), "mine\n").unwrap();
    let arch = dir.path().join(".helm/arch");
    std::fs::create_dir_all(arch.join("components")).unwrap();
    for draft in ["arch.tmp", "components/store.tmp"] {
        std::os::unix::fs::symlink(outside.path(), arch.join(draft)).unwrap();
    }
    start(dir.path()).unwrap();
    let args =
        json!({ "components": [{ "id": "store", "name": "Store", "summary": "Keeps it." }] });
    let called = call(dir.path(), "Fake", "arch_update", &args);
    assert!(called.changed, "{}", called.reply.text);
    assert_eq!(std::fs::read_to_string(outside.path()).unwrap(), "mine\n");
    let saved = std::fs::symlink_metadata(arch.join("components/store.json")).unwrap();
    assert!(saved.is_file());
}
