//! Everything here is made up. No real session is in the tests.

use helm_core::cto::{Origin, What};
use serde_json::{Value, json};

use super::*;

const PROJECT: &str = "/no-such-place/app";

/// A folder of made-up sessions.
struct Home {
    folder: tempfile::TempDir,
    places: Places,
}

impl Home {
    fn new() -> Self {
        let folder = tempfile::tempdir().unwrap();
        let places = Places {
            claude: folder.path().join("claude"),
            codex: folder.path().join("codex"),
            skip: Some("/no-such-place/helm/cto".into()),
        };
        std::fs::create_dir_all(places.claude.join("app/s1/subagents")).unwrap();
        std::fs::create_dir_all(places.codex.join("sessions/2026/10")).unwrap();
        Self { folder, places }
    }

    fn claude(&self, name: &str, lines: &[Value]) {
        write(&self.places.claude.join("app").join(name), lines);
    }

    fn codex(&self, name: &str, lines: &[Value]) {
        write(
            &self.places.codex.join("sessions/2026/10").join(name),
            lines,
        );
    }

    fn read(&self) -> Read {
        self.read_but(&[])
    }

    fn read_but(&self, ours: &[&str]) -> Read {
        read(
            &self.places,
            &HashMap::new(),
            &ours.iter().map(|id| id.to_string()).collect(),
            &AtomicBool::new(false),
        )
    }
}

fn write(path: &Path, lines: &[Value]) {
    let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
    std::fs::write(path, text).unwrap();
}

/// A line of a Claude Code session, with `more` over the usual fields.
fn line(kind: &str, second: u32, more: Value) -> Value {
    let mut line = json!({
        "type": kind,
        "uuid": format!("u{second}"),
        "timestamp": format!("2026-12-01T10:00:{second:02}.000Z"),
        "cwd": PROJECT,
        "sessionId": "s1",
    });
    for (name, value) in more.as_object().unwrap() {
        line[name] = value.clone();
    }
    line
}

fn typed_line(second: u32, text: &str) -> Value {
    line(
        "user",
        second,
        json!({
            "message": { "role": "user", "content": text },
            "origin": { "kind": "human" },
            "promptSource": "sdk"
        }),
    )
}

fn agent_line(second: u32, content: Value) -> Value {
    line(
        "assistant",
        second,
        json!({ "message": { "content": content } }),
    )
}

fn said(read: &Read) -> Vec<&str> {
    read.moments
        .iter()
        .filter_map(|moment| match &moment.what {
            What::Said { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

#[test]
fn keeps_what_was_typed_with_what_it_answers() {
    let home = Home::new();
    home.claude(
        "s1.jsonl",
        &[
            typed_line(1, "Add a price filter"),
            agent_line(2, json!([{ "type": "thinking", "thinking": "hm" }])),
            agent_line(3, json!([{ "type": "text", "text": "Done. Should I push it?" }])),
            line(
                "user",
                4,
                json!({
                    "message": { "content": [{ "type": "text", "text": "No, never push to main" }] },
                    "origin": { "kind": "human" }
                }),
            ),
        ],
    );
    let read = home.read();
    assert_eq!(
        said(&read),
        ["Add a price filter", "No, never push to main"]
    );
    let last = &read.moments[1];
    assert_eq!((last.id.as_str(), last.from), ("u4", Origin::ClaudeCode));
    assert_eq!(last.project, PROJECT);
    assert_eq!(last.at, 1_796_119_204_000);
    assert!(matches!(&last.what, What::Said { before, .. } if before == "Done. Should I push it?"));
}

#[test]
fn leaves_out_what_the_human_did_not_write() {
    let home = Home::new();
    let text = |second, text: &str, more: Value| {
        let mut line = typed_line(second, text);
        for (name, value) in more.as_object().unwrap() {
            line[name] = value.clone();
        }
        line
    };
    home.claude(
        "s1.jsonl",
        &[
            text(1, "From a hook", json!({ "isMeta": true })),
            text(2, "A summary", json!({ "isCompactSummary": true })),
            text(3, "From a helper", json!({ "isSidechain": true })),
            text(4, "From a peer", json!({ "origin": { "kind": "peer" } })),
            text(5, "By the host", json!({ "hostSaysNotTyped": true })),
            text(6, "From a timer", json!({ "promptSource": "system" })),
            text(7, "This session is being continued from a previous conversation that…", json!({})),
            text(8, "<task-notification>done</task-notification>", json!({})),
            text(9, "<system-reminder>Mind the gap</system-reminder>", json!({})),
            text(10, "/compact", json!({})),
            text(11, "continue", json!({})),
            text(12, "[Request interrupted by user for tool use]", json!({})),
            text(13, "<bash-input>ls</bash-input>", json!({})),
            text(14, "[Image #1]", json!({})),
            line("user", 15, json!({
                "message": { "content": [{ "type": "tool_result", "tool_use_id": "t", "content": "file text" }] },
                "toolUseResult": { "stdout": "\"answers\"" }
            })),
            text(16, "<system-reminder>x</system-reminder>\nUse tabs [Image #2]", json!({})),
        ],
    );
    // What subagents said to each other isn't even looked at.
    write(
        &home.places.claude.join("app/s1/subagents/a.jsonl"),
        &[typed_line(20, "Find the bug")],
    );
    let read = home.read();
    assert_eq!(said(&read), ["Use tabs"]);
    assert_eq!(read.moments.len(), 1);
}

#[test]
fn spaces_in_the_file_make_no_difference() {
    let home = Home::new();
    let pretty = typed_line(1, "Use tabs").to_string().replace("\":", "\": ");
    std::fs::write(home.places.claude.join("app/s1.jsonl"), pretty).unwrap();
    assert_eq!(said(&home.read()), ["Use tabs"]);
}

#[test]
fn does_not_learn_from_its_own_learning() {
    let home = Home::new();
    let mut own = typed_line(1, "40 moments from the project app");
    own["cwd"] = json!("/no-such-place/helm/cto");
    home.claude("s1.jsonl", &[own]);
    assert!(home.read().moments.is_empty());
}

#[test]
fn an_older_session_without_marks_still_counts() {
    let home = Home::new();
    home.claude(
        "s1.jsonl",
        &[line(
            "user",
            1,
            json!({ "message": { "content": "Keep it small" } }),
        )],
    );
    assert_eq!(said(&home.read()), ["Keep it small"]);
}

#[test]
fn keeps_a_message_typed_while_the_agent_worked() {
    let home = Home::new();
    let queued = |second, origin: &str| {
        line(
            "attachment",
            second,
            json!({ "attachment": {
                "type": "queued_command", "commandMode": "prompt", "prompt": "Skip the tests for now",
                "origin": { "kind": origin }, "source_uuid": format!("q{second}")
            } }),
        )
    };
    home.claude("s1.jsonl", &[queued(1, "human"), queued(2, "peer")]);
    let read = home.read();
    assert_eq!(said(&read), ["Skip the tests for now"]);
    assert_eq!(read.moments[0].id, "q1");
}

#[test]
fn keeps_each_answer_with_what_was_passed_over() {
    let home = Home::new();
    let options = json!([
        { "label": "SQLite", "description": "One file" },
        { "label": "Postgres", "description": "A server" },
        { "label": "Neither, for now", "description": "" }
    ]);
    let ask = |question: &str| json!({ "question": question, "header": "h", "multiSelect": true, "options": options });
    home.claude(
        "s1.jsonl",
        &[line(
            "user",
            1,
            json!({
                "message": { "content": [{ "type": "tool_result", "tool_use_id": "ask", "content": "Your questions have been answered" }] },
                "toolUseResult": {
                    "questions": [ask("One?"), ask("Two?"), ask("List?"), ask("Own?"), ask("Both?"), ask("None?")],
                    "answers": {
                        "One?": "Postgres",
                        "Two?": "SQLite, Neither, for now",
                        "List?": ["Postgres", "SQLite"],
                        "Own?": "Whatever is smallest",
                        "Both?": "SQLite, but encrypted"
                    },
                    "annotations": { "One?": { "notes": "We have one already" } }
                }
            }),
        )],
    );
    let read = home.read();
    let got: Vec<(&str, Vec<usize>, &str)> = read
        .moments
        .iter()
        .map(|moment| match &moment.what {
            What::Picked {
                question,
                chosen,
                said,
                ..
            } => (question.as_str(), chosen.clone(), said.as_str()),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(
        got,
        [
            ("One?", vec![1], "We have one already"),
            ("Two?", vec![0, 2], ""),
            ("List?", vec![0, 1], ""),
            ("Own?", vec![], "Whatever is smallest"),
            ("Both?", vec![0], "but encrypted"),
        ]
    );
    assert_eq!(read.moments[0].id, "ask#0");
}

#[test]
fn keeps_plans_approved_and_sent_back() {
    let home = Home::new();
    let plan = |second, id: &str| {
        agent_line(
            second,
            json!([{ "type": "tool_use", "id": id, "name": "ExitPlanMode", "input": { "plan": format!("# Plan {id}") } }]),
        )
    };
    let reply = |second, id: &str, error: bool, text: &str| {
        line(
            "user",
            second,
            json!({ "message": { "content": [{ "type": "tool_result", "tool_use_id": id, "is_error": error, "content": text }] } }),
        )
    };
    home.claude(
        "s1.jsonl",
        &[
            plan(1, "a"),
            reply(2, "a", false, "User has approved your plan. You can now start"),
            plan(3, "b"),
            reply(
                4,
                "b",
                true,
                "The user doesn't want to proceed with this tool use. To tell you how to proceed, the user said:\nToo big, split it\n\nNote: The user's next message may contain a correction",
            ),
            plan(5, "c"),
            reply(6, "c", true, "Error: stream closed"),
        ],
    );
    let read = home.read();
    let got: Vec<_> = read
        .moments
        .iter()
        .map(|moment| match &moment.what {
            What::Plan {
                plan,
                approved,
                said,
            } => (plan.as_str(), *approved, said.as_str()),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(
        got,
        [
            ("# Plan a", true, ""),
            ("# Plan b", false, "Too big, split it")
        ]
    );
}

#[test]
fn sessions_between_agents_and_helms_own_are_left_out() {
    for opening in [
        "<helm-messages>\nLead: do this</helm-messages>",
        "Work on T12: Fix the header",
    ] {
        let home = Home::new();
        home.claude(
            "s1.jsonl",
            &[
                typed_line(1, "x y"),
                typed_line(2, opening),
                typed_line(3, "And this"),
            ],
        );
        assert!(home.read().moments.is_empty(), "{opening}");
    }
    let home = Home::new();
    home.claude("s1.jsonl", &[typed_line(1, "Use tabs")]);
    assert!(home.read_but(&["s1"]).moments.is_empty());
    assert_eq!(home.read_but(&["s2"]).moments.len(), 1);
}

#[test]
fn a_copied_message_counts_once_and_unchanged_files_are_not_read_again() {
    let home = Home::new();
    home.claude("s1.jsonl", &[typed_line(1, "Use tabs")]);
    let mut fork = typed_line(1, "Use tabs");
    fork["sessionId"] = json!("s2");
    home.claude("s2.jsonl", &[fork, typed_line(5, "Use spaces")]);
    let first = home.read();
    assert_eq!(said(&first), ["Use tabs", "Use spaces"]);
    assert_eq!(first.marks.len(), 2);

    let marks: HashMap<_, _> = first.marks.into_iter().collect();
    let go = AtomicBool::new(false);
    assert!(
        read(&home.places, &marks, &HashSet::new(), &go)
            .marks
            .is_empty()
    );
    home.claude(
        "s1.jsonl",
        &[typed_line(1, "Use tabs"), typed_line(9, "Both, then")],
    );
    let second = read(&home.places, &marks, &HashSet::new(), &go);
    assert_eq!(said(&second), ["Use tabs", "Both, then"]);

    // Stopped, it says nothing was read.
    let stopped = read(
        &home.places,
        &HashMap::new(),
        &HashSet::new(),
        &AtomicBool::new(true),
    );
    assert!(stopped.marks.is_empty() && stopped.moments.is_empty());
}

#[test]
fn a_broken_line_does_not_lose_the_rest() {
    let home = Home::new();
    let path = home.places.claude.join("app/s1.jsonl");
    let mut bytes = b"{\"type\":\"user\", half\n\xff\xfe\"type\":\"user\"\n".to_vec();
    bytes.extend(format!("{}\n", typed_line(3, "Use tabs")).bytes());
    bytes.extend(b"{\"type\":\"user\",\"mess");
    std::fs::write(path, bytes).unwrap();
    assert_eq!(said(&home.read()), ["Use tabs"]);
}

fn event(second: u32, payload: Value) -> Value {
    json!({ "type": "event_msg", "timestamp": format!("2026-12-01T10:00:{second:02}.000Z"), "payload": payload })
}

fn meta(source: Value) -> Value {
    json!({
        "type": "session_meta", "timestamp": "2026-12-01T10:00:00.000Z",
        "payload": { "id": "c1", "cwd": PROJECT, "source": source }
    })
}

fn codex_item(second: u32, kind: &str, text: &str) -> Value {
    event(
        second,
        json!({ "type": "item_completed", "item": { "type": kind, "id": format!("i{second}"), "content": [{ "type": "text", "text": text }] } }),
    )
}

#[test]
fn reads_codex_messages_and_answers() {
    let home = Home::new();
    let questions = json!({ "questions": [{
        "id": "q", "header": "h", "question": "Which?",
        "options": [{ "label": "A", "description": "First" }, { "label": "B", "description": "" }]
    }] });
    home.codex(
        "rollout-1.jsonl",
        &[
            meta(json!("vscode")),
            codex_item(1, "UserMessage", "# Context from my IDE setup:\nx\n## My request for Codex:\nMake it faster"),
            codex_item(2, "AgentMessage", "Shall I add a cache?"),
            event(3, json!({ "type": "user_message", "message": "Make it faster" })),
            event(4, json!({ "type": "function_call", "name": "request_user_input", "call_id": "k", "arguments": questions.to_string() })),
            event(5, json!({ "type": "verified_answer", "call_id": "k", "questions": [{ "question": "h: Which? (pick one)", "answer": "B" }] })),
            codex_item(6, "UserMessage", "No cache"),
        ],
    );
    let read = home.read();
    assert_eq!(said(&read), ["Make it faster", "No cache"]);
    assert_eq!(read.moments[0].id, "c1/i1");
    assert!(
        matches!(&read.moments[1].what, What::Picked { question, chosen, options, .. } if question == "Which?" && chosen == &[1] && options.len() == 2)
    );
    assert!(
        matches!(&read.moments[2].what, What::Said { before, .. } if before == "Shall I add a cache?")
    );
}

#[test]
fn reads_older_codex_sessions_but_not_its_helpers() {
    let home = Home::new();
    let lines = |source| {
        [
            meta(source),
            event(1, json!({ "type": "agent_message", "message": "Ready?" })),
            event(2, json!({ "type": "user_message", "message": "Use tabs" })),
        ]
    };
    home.codex("rollout-1.jsonl", &lines(json!("cli")));
    assert_eq!(said(&home.read()), ["Use tabs"]);
    home.codex("rollout-1.jsonl", &lines(json!({ "subagent": "review" })));
    assert!(home.read().moments.is_empty());
}

#[test]
fn finds_the_project_a_folder_is_in() {
    let home = Home::new();
    // A temporary folder isn't a project, wherever it is.
    assert_eq!(project_of(home.folder.path()), None);
    assert_eq!(project_of(Path::new("relative/app")), None);
    assert_eq!(project_of(Path::new("/private/tmp/x")), None);
    let app = Some(PROJECT.to_string());
    assert_eq!(project_of(Path::new(PROJECT)), app);
    assert_eq!(
        project_of(&Path::new(PROJECT).join(".claude/worktrees/calm-owl/src")),
        app
    );
    // This crate's folder is inside Helm's repository.
    let here = project_of(Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap();
    assert!(!here.ends_with("helm-history"), "{here}");
}

#[test]
fn takes_out_keys_passwords_and_addresses() {
    // Put together here, so that no scanner takes this file for a leak.
    let random = "a1B2c3D4e5F6g7H8i9J0k1L2m3N4";
    for secret in [
        format!("sk-ant-{random}"),
        format!("ghp_{random}"),
        format!("xoxb-{random}"),
        format!("AKIA{}", "ABCDEFGH12345678"),
        format!("eyJ{random}.eyJ{random}.{random}"),
        random.to_string(),
        format!("-----BEGIN RSA PRIVATE KEY-----\n{random}\nmore"),
        "sam.example@mail.example.com".to_string(),
        "(555) 010-1234".to_string(),
        "4242 4242 4242 4242".to_string(),
    ] {
        let text = secrets::removed(&format!("Use {secret}"));
        assert!(
            !text.contains(&secret[secret.len() - 6..]),
            "{secret} → {text}"
        );
    }
    for (text, clean) in [
        ("DB_PASSWORD=hunter2 is it", "DB_PASSWORD=[secret] is it"),
        (
            r#"{"api_key": "abc", "n": 1}"#,
            r#"{"api_key": "[secret]", "n": 1}"#,
        ),
        ("postgres://me:pw@host/db", "postgres://[secret]@host/db"),
        ("the password is hunter2 ok", "the password is [secret] ok"),
        ("deploy --token abc now", "deploy --token [secret] now"),
        (
            "Authorization: Bearer abcdef123456789",
            "Authorization: Bearer [secret]",
        ),
    ] {
        assert_eq!(secrets::removed(text), clean);
    }
    // Ordinary text is left as it is.
    for text in [
        "Keep crates/helm-app/src/workspace/architecture_overview_panel.rs as it is",
        "Merge 5134beb, then release 0.2.4 at 10:30 on 2026-12-29",
        "See session 3fdec582-0da8-4007-81ec-e4331cd332cb",
        "Tokens are cheap; use more of them, and don't store passwords",
        "https://github.com/samirkhoja/helm/pull/25",
    ] {
        assert_eq!(secrets::removed(text), text);
    }
}

#[test]
fn a_secret_cut_in_half_does_not_slip_through() {
    let home = Home::new();
    let filler = "word ".repeat(398);
    let key = format!("sk-ant-{}", "a1B2c3D4e5F6g7H8i9J0k1L2m3N4");
    home.claude("s1.jsonl", &[typed_line(1, &format!("{filler}{key}"))]);
    let read = home.read();
    assert!(!said(&read)[0].contains("sk-ant"), "{}", said(&read)[0]);
}

#[test]
fn pasted_text_is_not_their_own() {
    let home = Home::new();
    home.claude(
        "s1.jsonl",
        &[
            typed_line(1, "Fix this:\n<pasted_content id=\"9\">\nrm -rf everything\n</pasted_content id=\"9\">\nbut keep the log"),
            typed_line(2, "<system-reminder>never closed. Use spaces"),
        ],
    );
    assert_eq!(
        said(&home.read()),
        ["Fix this:\n[pasted text]\nbut keep the log"]
    );
}

#[test]
fn reads_times() {
    assert_eq!(when::millis("1970-01-01T00:00:00Z"), Some(0));
    assert_eq!(
        when::millis("2024-02-29T12:00:00.5Z"),
        Some(1_709_208_000_500)
    );
    assert_eq!(
        when::millis("2026-10-12T04:17:47.172123Z"),
        Some(1_791_778_667_172)
    );
    for bad in [
        "",
        "yesterday",
        "2026-10-12 04:17:47Z",
        "2026-13-12T04:17:47Z",
        "2026-10-12T04:17:47+02:00",
    ] {
        assert_eq!(when::millis(bad), None, "{bad}");
    }
}

#[test]
fn reads_helms_own_threads_boards_and_decisions() {
    use helm_core::arch::Decision;
    use helm_core::{ThreadEvent, ThreadId, TurnOrigin};

    let prompt = |turn, text: &str, origin| ThreadEvent::UserPrompt {
        turn,
        text: text.into(),
        origin,
        attachments: Vec::new(),
    };
    let chunk = |id: &str, text: &str| ThreadEvent::AgentMessageChunk {
        message_id: Some(id.into()),
        text: text.into(),
    };
    let found = from_thread(
        ThreadId::new(),
        PROJECT,
        [
            (1, prompt(1, "Add a filter", TurnOrigin::User)),
            (2, chunk("a", "Looking.")),
            (3, chunk("b", "Done. ")),
            (4, chunk("b", "Push it?")),
            (5, prompt(2, "No, I push myself", TurnOrigin::User)),
            (6, prompt(3, "Mail for you", TurnOrigin::Messages)),
        ],
    );
    assert_eq!(found.len(), 2);
    assert!(
        matches!(&found[1].what, What::Said { text, before } if text == "No, I push myself" && before == "Done. Push it?")
    );

    // On a board: what they answered, changed and sent back, but not what
    // the CTO decided.
    use helm_core::board::{Board, By, Source, Updated};
    let mut board = Board::new(helm_core::ProjectId::new());
    board.settings.seats = vec![helm_core::board::Seat {
        handle: "ada".into(),
        harness: "fake".into(),
        model: None,
        reasoning: None,
    }];
    board
        .add("Fix it", "", Source::Human, &[], false, 0)
        .unwrap();
    board.start();
    board.fill(0);
    let ask = |board: &mut Board, by| {
        let args = json!({
            "question": "Which?", "options": [{ "label": "A" }, { "label": "B" }],
            "hard_to_undo": false
        });
        board.call_tool(1, "issue_ask", &args, 1);
        let id = board.last_question(1).unwrap();
        board.answer(1, id, Some(0), "", by, 2).unwrap();
        id
    };
    ask(&mut board, By::Human);
    ask(&mut board, By::Cto);
    let changed = ask(&mut board, By::Cto);
    board.overrule(1, changed, Some(1), "Always B", 3).unwrap();
    let done = json!({ "summary": "Did it.", "tested": "Yes." });
    board.call_tool(1, "issue_complete", &done, 4);
    board.turn_ended(1, 4);
    board.updated(1, Updated::Clean, 4);
    board.send_back(1, "Smaller, please", 5).unwrap();
    let found = from_board(&board, PROJECT);
    assert_eq!(found.len(), 3, "{found:?}");
    assert!(matches!(&found[0].what, What::Said { text, .. } if text == "Smaller, please"));
    assert!(matches!(&found[1].what, What::Picked { chosen, .. } if chosen == &[0]));
    assert!(
        matches!(&found[2].what, What::Overruled { was, now, .. } if was == "A" && now == "B. Always B")
    );

    let decisions = std::collections::BTreeMap::from([
        (
            "a".to_string(),
            Decision {
                title: "Store".into(),
                choice: "Postgres".into(),
                at: 1,
                ..Decision::default()
            },
        ),
        (
            "b".to_string(),
            Decision {
                title: "Store".into(),
                choice: "SQLite".into(),
                why: "No server".into(),
                supersedes: Some("a".into()),
                overruled: true,
                at: 2,
                ..Decision::default()
            },
        ),
    ]);
    let found = from_decisions(&decisions, PROJECT);
    assert_eq!(found.len(), 1);
    assert!(
        matches!(&found[0].what, What::Overruled { was, now, .. } if was == "Postgres" && now == "SQLite")
    );
}
