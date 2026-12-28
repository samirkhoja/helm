use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::{
    Actor, BoardError, MessageKind, PolicyDecision, PolicyInput, Recipient, Swarm, SwarmAgent,
    SwarmEffect, SwarmKind, SwarmRole, SwarmState, TaskBoard, TaskStatus, decide, delivery_prompt,
    is_arch_tool, is_helm_tool, is_within, parse_delivery, validate_handle,
};
use crate::{ProjectId, ThreadId, ToolKind};

fn merged(commit: &str) -> super::MergeResult {
    super::MergeResult::Merged {
        commit: commit.into(),
        taken: Vec::new(),
    }
}

fn mesh(handles: &[&str]) -> Swarm {
    let mut swarm = Swarm::new(ProjectId::new(), SwarmKind::Mesh, "Test", "Build it", 0);
    for handle in handles {
        swarm
            .add_agent(SwarmAgent {
                handle: handle.to_string(),
                role: SwarmRole::Peer,
                thread: ThreadId::new(),
                harness: "fake".into(),
                model: None,
                reasoning: None,
                summary: None,
                worktree: None,
                branch: None,
                phase: Default::default(),
                brief: None,
            })
            .unwrap();
    }
    swarm
}

fn call(
    swarm: &mut Swarm,
    caller: &str,
    tool: &str,
    args: Value,
) -> (bool, Value, Vec<SwarmEffect>) {
    let (reply, effects) = swarm.call_tool(caller, tool, &args, 1);
    let value = serde_json::from_str(&reply.text).unwrap_or(Value::String(reply.text.clone()));
    (!reply.is_error, value, effects)
}

#[test]
fn claims_follow_the_rules() {
    let mut board = TaskBoard::default();
    let first = board.create(Actor::Human, "Schema", "", &[], 0).unwrap();
    let second = board.create(Actor::Human, "API", "", &[first], 0).unwrap();
    assert_eq!((first, second), (1, 2));

    assert_eq!(
        board.claim(second, "ada", 1),
        Err(BoardError::Blocked {
            number: 2,
            waiting_on: vec![1]
        })
    );
    board.claim(first, "ada", 1).unwrap();
    assert_eq!(
        board.claim(first, "bo", 1),
        Err(BoardError::AlreadyClaimed {
            number: 1,
            owner: "ada".into()
        })
    );
    let third = board
        .create(Actor::Agent("ada"), "Docs", "", &[], 1)
        .unwrap();
    assert_eq!(
        board.claim(third, "ada", 1),
        Err(BoardError::Busy { current: 1 })
    );
    assert!(matches!(
        board.complete(first, Actor::Agent("bo"), "done", false, 2),
        Err(BoardError::NotOwner { .. })
    ));
    assert!(
        board
            .complete(first, Actor::Agent("ada"), " ", false, 2)
            .is_err()
    );
    assert_eq!(
        board.complete(first, Actor::Agent("ada"), "Added tables", false, 2),
        Ok(TaskStatus::Done)
    );
    // Its dependent is now ready, and ada is free again.
    board.claim(second, "ada", 3).unwrap();
    assert_eq!(board.ready().len(), 1);
    assert_eq!(board.get(second).unwrap().version, 2);
    assert_eq!(
        board.create(Actor::Human, "Bad", "", &[9], 3),
        Err(BoardError::BadDependency(9))
    );
}

#[test]
fn release_review_and_assign() {
    let mut board = TaskBoard::default();
    let task = board.create(Actor::Human, "Fix bug", "", &[], 0).unwrap();
    board.claim(task, "ada", 1).unwrap();
    board.release(task, Actor::Agent("ada"), 2).unwrap();
    assert_eq!(board.get(task).unwrap().owner, None);

    board.assign(task, Some("bo"), 3).unwrap();
    assert!(matches!(
        board.claim(task, "ada", 4),
        Err(BoardError::AlreadyClaimed { .. })
    ));
    board.claim(task, "bo", 4).unwrap();
    assert_eq!(
        board.complete(task, Actor::Agent("bo"), "Fixed", true, 5),
        Ok(TaskStatus::Review)
    );
    board.reopen(task, 6).unwrap();
    assert_eq!(board.get(task).unwrap().status, TaskStatus::InProgress);
    board
        .complete(task, Actor::Human, "Fixed again", true, 7)
        .unwrap();
    board.approve(task, 8).unwrap();
    assert_eq!(board.counts().done, 1);
    assert!(board.cancel(task, 9).is_err());
}

#[test]
fn racing_claims_have_one_winner() {
    let mut swarm = mesh(&[]);
    let handles: Vec<String> = (0..32).map(|index| format!("a{index}")).collect();
    for handle in &handles {
        swarm
            .add_agent(SwarmAgent {
                handle: handle.clone(),
                role: SwarmRole::Peer,
                thread: ThreadId::new(),
                harness: "fake".into(),
                model: None,
                reasoning: None,
                summary: None,
                worktree: None,
                branch: None,
                phase: Default::default(),
                brief: None,
            })
            .unwrap();
    }
    call(
        &mut swarm,
        "a0",
        "task_create",
        json!({ "title": "Only one" }),
    );
    let winners: Vec<&String> = handles
        .iter()
        .filter(|handle| call(&mut swarm, handle, "task_claim", json!({ "number": 1 })).0)
        .collect();
    assert_eq!(winners.len(), 1);
    let (ok, refusal, _) = call(&mut swarm, "a5", "task_claim", json!({ "number": 1 }));
    assert!(!ok);
    assert!(refusal.as_str().unwrap().contains("already claimed by"));
}

#[test]
fn tools_drive_the_board_and_mail() {
    let mut swarm = mesh(&["ada", "bo"]);
    let (ok, created, effects) = call(
        &mut swarm,
        "ada",
        "task_create",
        json!({ "title": "Write parser", "detail": "In src/parse.rs" }),
    );
    assert!(ok);
    assert_eq!(created["created"], 1);
    assert_eq!(effects, vec![SwarmEffect::Board { added: vec![1] }]);

    // Numbers arrive in several shapes.
    let (ok, _, _) = call(&mut swarm, "bo", "task_claim", json!({ "number": "T1" }));
    assert!(ok);
    let (ok, listed, _) = call(
        &mut swarm,
        "ada",
        "task_list",
        json!({ "status": "in_progress" }),
    );
    assert!(ok);
    assert_eq!(listed["tasks"][0]["owner"], "bo");

    let (ok, _, effects) = call(
        &mut swarm,
        "ada",
        "message_send",
        json!({ "to": "@bo", "body": "Use the lexer in src/lex.rs" }),
    );
    assert!(ok);
    assert_eq!(effects, vec![SwarmEffect::Mail(vec!["bo".into()])]);
    let (_, info, _) = call(&mut swarm, "bo", "swarm_info", json!({}));
    assert_eq!(info["pending_messages"], 1);
    assert_eq!(info["you"]["current_task"], 1);

    let (_, inbox, _) = call(&mut swarm, "bo", "inbox_read", Value::Null);
    assert_eq!(inbox["messages"][0]["from"], "ada");
    assert_eq!(inbox["pending_messages"], 0);

    call(
        &mut swarm,
        "bo",
        "summary_set",
        json!({ "summary": "Parsing" }),
    );
    let (ok, done, effects) = call(
        &mut swarm,
        "bo",
        "task_complete",
        json!({ "number": 1, "summary": "Parser in src/parse.rs" }),
    );
    assert!(ok);
    assert_eq!(done["status"], "done");
    assert!(effects.contains(&SwarmEffect::BoardComplete));
    assert_eq!(
        swarm.agent("bo").unwrap().summary,
        None,
        "the status line ends with the task"
    );

    let (ok, _, effects) = call(
        &mut swarm,
        "ada",
        "message_send",
        json!({ "to": "human", "body": "Done!" }),
    );
    assert!(ok);
    assert_eq!(effects, vec![SwarmEffect::HumanMail]);
}

#[test]
fn tool_errors_explain_themselves() {
    let mut swarm = mesh(&["ada", "bo"]);
    let (ok, error, _) = call(&mut swarm, "zed", "task_list", json!({}));
    assert!(!ok);
    assert_eq!(error, "You aren't in this swarm.");
    let (ok, error, _) = call(&mut swarm, "ada", "worker_spawn", json!({}));
    assert!(!ok);
    assert!(error.as_str().unwrap().contains("no tool called"));
    let (ok, error, _) = call(
        &mut swarm,
        "ada",
        "message_send",
        json!({ "to": "lead", "body": "hi" }),
    );
    assert!(!ok);
    assert!(error.as_str().unwrap().contains("no lead"));
    let (ok, error, _) = call(
        &mut swarm,
        "ada",
        "message_send",
        json!({ "to": "ada", "body": "hi" }),
    );
    assert!(!ok);
    assert!(error.as_str().unwrap().contains("That's you"));
    let (ok, error, _) = call(&mut swarm, "ada", "task_claim", json!({}));
    assert!(!ok);
    assert_eq!(error, "number is required.");

    // Pending mail is mentioned even on errors.
    call(
        &mut swarm,
        "bo",
        "message_send",
        json!({ "to": "ada", "body": "ping" }),
    );
    let (_, error, _) = call(&mut swarm, "ada", "task_get", json!({ "number": 7 }));
    assert!(error.as_str().unwrap().contains("1 messages are waiting"));
}

#[test]
fn broadcasts_reach_everyone_else() {
    let mut swarm = mesh(&["ada", "bo", "cy"]);
    let (_, effects) = swarm
        .send("ada", Recipient::All, "Heads up", MessageKind::Message, 1)
        .unwrap();
    assert_eq!(
        effects,
        vec![SwarmEffect::Mail(vec!["bo".into(), "cy".into()])]
    );
    assert_eq!(swarm.mail.pending_count("ada"), 0);
    assert_eq!(swarm.mail.take_for("bo").len(), 1);
    assert_eq!(swarm.mail.waiting_handles(), vec!["cy".to_string()]);
}

#[test]
fn chatter_without_progress_pauses_the_swarm() {
    let mut swarm = mesh(&["ada", "bo"]);
    swarm.settings.limits.max_pair_exchanges = 3;
    for index in 0..3 {
        let (from, to) = if index % 2 == 0 {
            ("ada", "bo")
        } else {
            ("bo", "ada")
        };
        let (ok, _, _) = call(
            &mut swarm,
            from,
            "message_send",
            json!({ "to": to, "body": "thanks!" }),
        );
        assert!(ok);
    }
    assert_eq!(swarm.state, SwarmState::Running);
    let (ok, reply, effects) = call(
        &mut swarm,
        "ada",
        "message_send",
        json!({ "to": "bo", "body": "thanks!" }),
    );
    assert!(ok);
    assert!(reply["note"].as_str().unwrap().contains("paused"));
    assert!(matches!(effects[0], SwarmEffect::Paused(_)));
    assert_eq!(swarm.state, SwarmState::Paused);
    assert!(swarm.begin_auto_turn("bo", 2).is_err());

    swarm.resume(3);
    assert!(swarm.begin_auto_turn("bo", 3).is_ok());
    // Progress resets the count.
    for _ in 0..3 {
        call(
            &mut swarm,
            "ada",
            "message_send",
            json!({ "to": "bo", "body": "hm" }),
        );
    }
    call(&mut swarm, "ada", "task_create", json!({ "title": "T" }));
    call(&mut swarm, "ada", "task_claim", json!({ "number": 1 }));
    call(
        &mut swarm,
        "ada",
        "message_send",
        json!({ "to": "bo", "body": "claimed" }),
    );
    assert_eq!(swarm.state, SwarmState::Running);
}

#[test]
fn auto_turns_are_limited() {
    let mut swarm = mesh(&["ada"]);
    swarm.settings.limits.max_auto_turns = 2;
    swarm.settings.limits.guard_window_ms = 1000;
    assert!(swarm.begin_auto_turn("ada", 0).is_ok());
    assert!(swarm.begin_auto_turn("ada", 10).is_ok());
    assert!(swarm.begin_auto_turn("ada", 20).is_err());
    assert_eq!(swarm.state, SwarmState::Paused);
    swarm.resume(30);
    assert!(swarm.begin_auto_turn("ada", 2000).is_ok());

    swarm.settings.limits.turn_budget = 3;
    assert!(swarm.begin_auto_turn("ada", 3000).is_err());
    assert!(swarm.paused_reason.unwrap().contains("budget"));
}

#[test]
fn idle_agents_hear_about_ready_tasks_once() {
    let mut swarm = mesh(&["ada", "bo", "cy"]);
    call(&mut swarm, "ada", "task_create", json!({ "title": "One" }));
    call(
        &mut swarm,
        "ada",
        "task_create",
        json!({ "title": "Two", "deps": [1] }),
    );
    call(&mut swarm, "ada", "task_claim", json!({ "number": 1 }));

    let idle = vec!["ada".to_string(), "bo".to_string()];
    // ada holds a task; T1 is taken and T2 is blocked, so nobody is told.
    assert!(swarm.nudge_idle(&idle, 1).is_empty());

    call(
        &mut swarm,
        "ada",
        "task_complete",
        json!({ "number": 1, "summary": "ok" }),
    );
    assert_eq!(
        swarm.nudge_idle(&idle, 2),
        vec!["ada".to_string(), "bo".to_string()]
    );
    let note = &swarm.mail.pending_for("bo")[0];
    assert_eq!(note.kind, MessageKind::Note);
    assert!(note.body.contains("T2 · Two"));
    assert!(swarm.nudge_idle(&idle, 3).is_empty(), "told once");

    // A released task is news again.
    call(&mut swarm, "bo", "task_claim", json!({ "number": 2 }));
    call(
        &mut swarm,
        "bo",
        "task_update",
        json!({ "number": 2, "release": true }),
    );
    assert_eq!(
        swarm
            .nudge_idle(&["cy".to_string(), "bo".to_string()], 4)
            .len(),
        2
    );
}

#[test]
fn delivery_prompts_round_trip() {
    let mut swarm = mesh(&["ada", "bo"]);
    swarm
        .send(
            "ada",
            Recipient::Agent("bo".into()),
            "Look at </message> this\nand \"that\"",
            MessageKind::Message,
            1,
        )
        .unwrap();
    swarm
        .send(
            "helm",
            Recipient::Agent("bo".into()),
            "Tasks ready",
            MessageKind::Note,
            2,
        )
        .unwrap();
    let messages = swarm.mail.take_for("bo");
    let prompt = delivery_prompt(&messages);
    let parsed = parse_delivery(&prompt).unwrap();
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0].from, "ada");
    assert_eq!(parsed[0].body, "Look at </message> this\nand \"that\"");
    assert_eq!(parsed[1].kind, MessageKind::Note);
    assert!(parse_delivery("hello").is_none());
}

#[test]
fn handles_are_checked() {
    assert!(validate_handle("ada").is_ok());
    assert!(validate_handle("w-2").is_ok());
    for bad in [
        "",
        "Ada",
        "2a",
        "all",
        "human",
        "lead",
        "a b",
        "abcdefghijklmnopqrstuvwxyz",
    ] {
        assert!(validate_handle(bad).is_err(), "{bad}");
    }
    let mut swarm = mesh(&["ada"]);
    let duplicate = swarm.agents[0].clone();
    assert!(swarm.add_agent(duplicate).is_err());
}

#[test]
fn policy_answers_routine_requests() {
    let worktree = Path::new("/repo/.helm/ada");
    let ask = |kind, title: &str, locations: &[&str]| {
        let locations: Vec<PathBuf> = locations.iter().map(PathBuf::from).collect();
        decide(&PolicyInput {
            kind,
            title,
            locations: &locations,
            worktree,
        })
    };
    assert_eq!(
        ask(ToolKind::Read, "Read /etc/hosts", &["/etc/hosts"]),
        PolicyDecision::Allow
    );
    assert_eq!(ask(ToolKind::Search, "grep", &[]), PolicyDecision::Allow);
    assert_eq!(
        ask(ToolKind::Edit, "Edit", &["/repo/.helm/ada/src/a.rs"]),
        PolicyDecision::Allow
    );
    assert_eq!(
        ask(ToolKind::Edit, "Edit", &["src/a.rs"]),
        PolicyDecision::Allow
    );
    assert_eq!(
        ask(ToolKind::Edit, "Edit", &["../bo/src/a.rs"]),
        PolicyDecision::Ask
    );
    assert_eq!(
        ask(ToolKind::Edit, "Edit", &["/repo/src/a.rs"]),
        PolicyDecision::Ask
    );
    assert_eq!(ask(ToolKind::Delete, "rm", &[]), PolicyDecision::Ask);
    assert_eq!(
        ask(ToolKind::Execute, "cargo test", &[]),
        PolicyDecision::Ask
    );
    assert_eq!(
        ask(ToolKind::Other, "mcp__helm__task_claim", &[]),
        PolicyDecision::Allow
    );
    assert_eq!(
        ask(ToolKind::Other, "mcp__github__create_issue", &[]),
        PolicyDecision::Ask
    );
}

#[test]
fn helm_tools_are_recognized() {
    assert!(is_helm_tool("mcp__helm__task_list"));
    assert!(is_helm_tool("helm.message_send"));
    assert!(is_helm_tool("helm/summary_set (MCP)"));
    assert!(is_helm_tool("Calling helm: worker_merge"));
    assert!(is_helm_tool("MCP__HELM__TASK_CLAIM"));
    // The architecture tools are Helm's too, and told apart from the swarm's.
    assert!(is_helm_tool("mcp__helm__arch_update"));
    assert!(is_arch_tool("helm.arch_decide"));
    assert!(!is_arch_tool("mcp__helm__task_list"));
    assert!(!is_arch_tool("mcp__other__arch_update"));
    assert!(!is_helm_tool("task_list"));
    assert!(!is_helm_tool("mcp__helm__task_listing"));
    assert!(!is_helm_tool("mcp__other__task_list_helmet"));
    // Other servers whose names merely contain "helm" don't count.
    assert!(!is_helm_tool("mcp__helmet__task_list"));
    assert!(!is_helm_tool("mcp__overhelm__task_list"));
    assert!(!is_helm_tool("mcp__helm-evil__task_list"));
    assert!(!is_helm_tool("mcp__k8s__helm_install"));
    assert!(!is_helm_tool("helm install chart"));
    assert!(is_within(Path::new("/a/b"), Path::new("/a/b/./c/../d")));
    assert!(!is_within(Path::new("/a/b"), Path::new("/a/bc")));
}

#[test]
fn swarms_serialize_without_runtime_state() {
    let mut swarm = mesh(&["ada", "bo"]);
    call(&mut swarm, "ada", "task_create", json!({ "title": "One" }));
    call(
        &mut swarm,
        "ada",
        "message_send",
        json!({ "to": "bo", "body": "hi" }),
    );
    let json = serde_json::to_string(&swarm).unwrap();
    assert!(!json.contains("\"mail\""));
    let back: Swarm = serde_json::from_str(&json).unwrap();
    assert_eq!(back.board, swarm.board);
    assert_eq!(back.agents, swarm.agents);
    assert!(back.mail.messages.is_empty());
    assert_eq!(back.settings.limits.max_pair_exchanges, 12);
    assert!(swarm.briefing("ada").contains("You are ada"));
    assert_eq!(
        Swarm::title_from_goal("\n  Fix the login flow\nmore"),
        "Fix the login flow"
    );
}

#[test]
fn stale_ready_notes_are_dropped_before_delivery() {
    let mut swarm = mesh(&["ada", "bo", "cy"]);
    call(&mut swarm, "ada", "task_create", json!({ "title": "One" }));
    call(&mut swarm, "ada", "task_create", json!({ "title": "Two" }));
    let idle = vec!["bo".to_string(), "cy".to_string()];
    assert_eq!(swarm.nudge_idle(&idle, 1).len(), 2);
    // Before delivery, ada and bo take both tasks.
    call(&mut swarm, "ada", "task_claim", json!({ "number": 1 }));
    call(&mut swarm, "bo", "task_claim", json!({ "number": 2 }));
    assert!(swarm.drop_stale_nudges("cy"));
    assert_eq!(swarm.mail.pending_count("cy"), 0);
    // A note with a task still ready is kept.
    call(
        &mut swarm,
        "ada",
        "task_create",
        json!({ "title": "Three" }),
    );
    swarm.nudge_idle(&["cy".to_string()], 2);
    assert!(!swarm.drop_stale_nudges("cy"));
    assert_eq!(swarm.mail.pending_count("cy"), 1);
    // Agents' own messages are never dropped.
    call(
        &mut swarm,
        "ada",
        "message_send",
        json!({ "to": "cy", "body": "hi" }),
    );
    call(
        &mut swarm,
        "ada",
        "task_complete",
        json!({ "number": 1, "summary": "ok" }),
    );
    let (claimed, _, _) = call(&mut swarm, "ada", "task_claim", json!({ "number": 3 }));
    assert!(claimed);
    assert!(swarm.drop_stale_nudges("cy"));
    assert_eq!(swarm.mail.pending_count("cy"), 1);
}

#[test]
fn idle_owners_are_reminded_of_their_task() {
    let mut swarm = mesh(&["ada", "bo"]);
    call(&mut swarm, "ada", "task_create", json!({ "title": "One" }));
    call(&mut swarm, "bo", "task_claim", json!({ "number": 1 }));
    let idle = vec!["ada".to_string(), "bo".to_string()];
    assert_eq!(swarm.remind_idle_owners(&idle, 1), vec!["bo".to_string()]);
    let note = &swarm.mail.pending_for("bo")[0];
    assert!(note.body.contains("T1 · One"));
    assert!(note.tasks.is_empty(), "a reminder never goes stale");
}

mod orchestrated {
    use serde_json::{Value, json};

    use super::call;
    use crate::swarm::{
        AfterTurn, AgentPhase, MergeDecision, MergePolicy, MergeResult, MessageKind, Swarm,
        SwarmAgent, SwarmEffect, SwarmKind, SwarmRole, SwarmState, TaskStatus, WorkSnapshot,
        tools_for,
    };
    use crate::{ProjectId, ThreadId};

    fn led(max_workers: u32) -> Swarm {
        let mut swarm = Swarm::new(
            ProjectId::new(),
            SwarmKind::Orchestrated,
            "Parser",
            "Write a parser",
            0,
        );
        swarm.settings.max_workers = max_workers;
        swarm
            .add_agent(SwarmAgent {
                handle: "ada".into(),
                role: SwarmRole::Lead,
                thread: ThreadId::new(),
                harness: "claude-acp".into(),
                model: None,
                reasoning: None,
                summary: None,
                worktree: None,
                branch: None,
                phase: AgentPhase::Active,
                brief: None,
            })
            .unwrap();
        swarm
    }

    fn give_branch(swarm: &mut Swarm, handle: &str) {
        let worker = swarm
            .agents
            .iter_mut()
            .find(|agent| agent.handle == handle)
            .unwrap();
        worker.branch = Some(format!("helm/parser/{handle}"));
    }

    #[test]
    fn only_the_lead_gets_lead_tools() {
        let lead: Vec<&str> = tools_for(SwarmRole::Lead)
            .iter()
            .map(|tool| tool.name)
            .collect();
        let worker: Vec<&str> = tools_for(SwarmRole::Worker)
            .iter()
            .map(|tool| tool.name)
            .collect();
        assert!(lead.contains(&"worker_spawn") && lead.contains(&"worker_merge"));
        assert!(!worker.contains(&"worker_spawn") && worker.contains(&"task_complete"));
    }

    #[test]
    fn workers_start_queue_and_report_back() {
        let mut swarm = led(1);
        call(
            &mut swarm,
            "ada",
            "task_create",
            json!({ "title": "Lexer" }),
        );
        let (ok, spawned, effects) = call(
            &mut swarm,
            "ada",
            "worker_spawn",
            json!({ "task": 1, "brief": "Use logos." }),
        );
        assert!(ok, "{spawned}");
        assert_eq!(spawned["worker"], "bo");
        assert_eq!(
            spawned["harness"], "claude-acp",
            "the lead's harness by default"
        );
        assert!(effects.contains(&SwarmEffect::StartWorker("bo".into())));
        assert_eq!(swarm.board.get(1).unwrap().owner.as_deref(), Some("bo"));
        let brief = swarm.worker_brief("bo").unwrap();
        assert!(brief.contains("T1 · Lexer") && brief.contains("Use logos."));
        assert!(
            swarm
                .briefing("bo")
                .contains("a worker in a Helm swarm led by @ada")
        );
        assert!(swarm.briefing("ada").contains("the lead of a Helm swarm"));

        // A second worker waits for the only slot; a new task is made for it.
        let (ok, queued, effects) = call(
            &mut swarm,
            "ada",
            "worker_spawn",
            json!({ "title": "Docs", "harness": "codex-acp" }),
        );
        assert!(ok);
        assert_eq!(queued["state"], "queued");
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, SwarmEffect::StartWorker(_)))
        );
        assert_eq!(swarm.agent("cy").unwrap().phase, AgentPhase::Queued);

        // Workers can't use the lead's tools.
        let (ok, _, _) = call(&mut swarm, "bo", "worker_spawn", json!({ "title": "x" }));
        assert!(!ok);

        // Finishing sends the task to review and tells the lead.
        let (ok, done, effects) = call(
            &mut swarm,
            "bo",
            "task_complete",
            json!({ "number": 1, "summary": "Lexer in src/lex.rs" }),
        );
        assert!(ok);
        assert_eq!(done["status"], "review");
        assert!(effects.contains(&SwarmEffect::Mail(vec!["ada".into()])));
        let report = &swarm.mail.pending_for("ada")[0];
        assert_eq!(report.kind, MessageKind::Completion);
        assert!(report.body.contains("Lexer in src/lex.rs"));
    }

    #[test]
    fn merges_wait_for_the_human_by_default() {
        let mut swarm = led(1);
        call(
            &mut swarm,
            "ada",
            "worker_spawn",
            json!({ "title": "Lexer" }),
        );
        call(
            &mut swarm,
            "ada",
            "worker_spawn",
            json!({ "title": "Docs" }),
        );
        give_branch(&mut swarm, "bo");
        assert!(
            swarm.request_merge("bo", false, false, 1).is_err(),
            "nothing in review yet"
        );
        call(
            &mut swarm,
            "bo",
            "task_complete",
            json!({ "number": 1, "summary": "done" }),
        );

        assert_eq!(
            swarm.request_merge("@bo", false, false, 2),
            Ok(MergeDecision::AwaitingHuman)
        );
        assert_eq!(swarm.pending_merges().len(), 1);
        assert_eq!(swarm.needs_human(), 1);
        let job = swarm.approve_merge("bo").unwrap();
        assert_eq!(job.branch, "helm/parser/bo");
        assert_eq!(job.message, "T1: Lexer (@bo)");

        let (text, effects) = swarm.finish_merge(&job, &super::merged("abc123"), true, 3);
        assert!(text.contains("Merged @bo's T1"));
        assert_eq!(swarm.board.get(1).unwrap().status, TaskStatus::Done);
        assert_eq!(swarm.agent("bo").unwrap().phase, AgentPhase::Merged);
        assert!(effects.contains(&SwarmEffect::StopWorker("bo".into())));
        assert!(
            effects.contains(&SwarmEffect::StartWorker("cy".into())),
            "the queued worker starts"
        );
        assert!(swarm.pending_merges().is_empty());
        assert!(
            swarm
                .mail
                .pending_for("ada")
                .iter()
                .any(|m| m.body.contains("Merged @bo"))
        );
    }

    #[test]
    fn leads_can_merge_and_handle_conflicts() {
        let mut swarm = led(2);
        swarm.settings.merge_policy = MergePolicy::LeadMerges;
        call(
            &mut swarm,
            "ada",
            "worker_spawn",
            json!({ "title": "Lexer" }),
        );
        give_branch(&mut swarm, "bo");
        call(
            &mut swarm,
            "bo",
            "task_complete",
            json!({ "number": 1, "summary": "done" }),
        );
        let MergeDecision::Now(job) = swarm.request_merge("bo", true, false, 1).unwrap() else {
            panic!("the lead merges");
        };
        assert!(job.squash);
        let (text, _) = swarm.finish_merge(
            &job,
            &MergeResult::Conflicts(vec!["src/lex.rs".into()]),
            false,
            2,
        );
        assert!(text.contains("conflicts in src/lex.rs"));
        assert_eq!(swarm.board.get(1).unwrap().status, TaskStatus::Review);
        assert_eq!(
            swarm.mail.pending_count("ada"),
            1,
            "only the completion report"
        );

        // Changes go back to the worker, and its next stop is news again.
        let (ok, _, effects) = call(
            &mut swarm,
            "ada",
            "worker_request_changes",
            json!({ "worker": "bo", "feedback": "Merge helm/parser/integration and fix src/lex.rs." }),
        );
        assert!(ok);
        assert!(effects.contains(&SwarmEffect::Mail(vec!["bo".into()])));
        assert_eq!(swarm.board.get(1).unwrap().status, TaskStatus::InProgress);
        swarm.mail.take_for("ada");
        swarm.mail.take_for("bo");
        assert_eq!(swarm.worker_went_idle("bo", Some("I'm stuck."), 3).len(), 1);
        assert!(
            swarm.worker_went_idle("bo", None, 4).is_empty(),
            "reported once"
        );
        assert!(swarm.mail.pending_for("ada")[0].body.contains("I'm stuck."));
        swarm.worker_busy("bo");
        assert_eq!(swarm.worker_went_idle("bo", None, 5).len(), 1);
    }

    #[test]
    fn swarms_without_worktrees_accept_work_directly() {
        let mut swarm = led(2);
        call(
            &mut swarm,
            "ada",
            "worker_spawn",
            json!({ "title": "Lexer" }),
        );
        call(
            &mut swarm,
            "bo",
            "task_complete",
            json!({ "number": 1, "summary": "done" }),
        );
        let Ok(MergeDecision::Accepted(text, effects)) = swarm.request_merge("bo", false, false, 1)
        else {
            panic!("accepted without a merge");
        };
        assert!(text.contains("shared folder"));
        assert!(effects.contains(&SwarmEffect::StopWorker("bo".into())));
        assert_eq!(swarm.board.get(1).unwrap().status, TaskStatus::Done);
    }

    /// A finished worker that is still writing its reply: the lead's merge
    /// waits for the turn to end instead of being refused.
    fn finished_but_busy(swarm: &mut Swarm) {
        call(swarm, "ada", "worker_spawn", json!({ "title": "Lexer" }));
        call(
            swarm,
            "bo",
            "task_complete",
            json!({ "number": 1, "summary": "done" }),
        );
        swarm.mail.take_for("ada");
    }

    #[test]
    fn merges_wait_for_a_busy_worker_without_worktrees() {
        let mut swarm = led(2);
        finished_but_busy(&mut swarm);
        let Ok(MergeDecision::AfterTurn(text)) = swarm.request_merge("bo", false, true, 1) else {
            panic!("the merge waits for the turn");
        };
        assert!(text.contains("as soon as the turn ends"));
        assert_eq!(swarm.board.get(1).unwrap().status, TaskStatus::Review);

        // The turn ends: the work is accepted and the lead hears about it.
        let Some(AfterTurn::Done(effects)) = swarm.merge_after_turn("bo", 2) else {
            panic!("accepted after the turn");
        };
        assert_eq!(swarm.board.get(1).unwrap().status, TaskStatus::Done);
        assert!(effects.contains(&SwarmEffect::StopWorker("bo".into())));
        assert!(effects.contains(&SwarmEffect::Mail(vec!["ada".into()])));
        assert!(
            swarm.mail.pending_for("ada")[0]
                .body
                .contains("Accepted @bo's T1")
        );
        assert_eq!(swarm.merge_after_turn("bo", 3), None, "only once");
    }

    #[test]
    fn a_leads_merge_runs_when_the_workers_turn_ends() {
        let mut swarm = led(2);
        swarm.settings.merge_policy = MergePolicy::LeadMerges;
        finished_but_busy(&mut swarm);
        give_branch(&mut swarm, "bo");
        assert!(matches!(
            swarm.request_merge("@bo", true, true, 1),
            Ok(MergeDecision::AfterTurn(_))
        ));
        let Some(AfterTurn::Run(job)) = swarm.merge_after_turn("bo", 2) else {
            panic!("the merge runs");
        };
        assert_eq!(job.branch, "helm/parser/bo");
        assert!(job.squash, "the lead's choice is kept");
    }

    #[test]
    fn a_waiting_merge_is_dropped_when_the_work_goes_back() {
        let mut swarm = led(2);
        swarm.settings.merge_policy = MergePolicy::LeadMerges;
        finished_but_busy(&mut swarm);
        give_branch(&mut swarm, "bo");
        swarm.request_merge("bo", false, true, 1).unwrap();
        call(
            &mut swarm,
            "ada",
            "worker_request_changes",
            json!({ "worker": "bo", "feedback": "Add tests." }),
        );
        assert_eq!(swarm.merge_after_turn("bo", 2), None);
    }

    #[test]
    fn the_human_can_approve_while_the_worker_finishes() {
        let mut swarm = led(2);
        finished_but_busy(&mut swarm);
        give_branch(&mut swarm, "bo");
        // Asking the human doesn't wait: nothing runs until they approve.
        assert_eq!(
            swarm.request_merge("bo", false, true, 1),
            Ok(MergeDecision::AwaitingHuman)
        );
        let reviewed = Some(WorkSnapshot {
            base: "b".into(),
            tree: "t".into(),
        });
        assert!(swarm.approve_after_turn("bo", reviewed.clone(), 2));
        let Some(AfterTurn::Run(job)) = swarm.merge_after_turn("bo", 3) else {
            panic!("the approved merge runs");
        };
        assert_eq!((job.handle.as_str(), &job.reviewed), ("bo", &reviewed));

        // The worker changed something after the human looked: it asks again.
        let (text, effects) = swarm.finish_merge(&job, &MergeResult::Changed, true, 3);
        assert!(text.contains("Review it again"), "{text}");
        assert!(effects.is_empty(), "the lead isn't told");
        assert_eq!(swarm.pending_merges().len(), 1);
        assert_eq!(swarm.board.get(1).unwrap().status, TaskStatus::Review);

        // Declined before the turn ended: nothing runs.
        assert!(swarm.approve_after_turn("bo", None, 4));
        swarm.decline_merge("bo", 5);
        assert_eq!(swarm.merge_after_turn("bo", 6), None);
        assert!(
            !swarm.approve_after_turn("bo", None, 7),
            "nothing to approve"
        );

        // Declined, then asked for again in the same turn: the earlier
        // approval doesn't count.
        swarm.request_merge("bo", false, true, 8).unwrap();
        assert!(swarm.approve_after_turn("bo", None, 9));
        swarm.decline_merge("bo", 10);
        swarm.request_merge("bo", false, true, 11).unwrap();
        assert_eq!(swarm.merge_after_turn("bo", 12), None);
        assert_eq!(swarm.pending_merges().len(), 1, "it waits for the human");
    }

    #[test]
    fn stopping_and_finishing() {
        let mut swarm = led(1);
        call(
            &mut swarm,
            "ada",
            "worker_spawn",
            json!({ "title": "Lexer" }),
        );
        call(
            &mut swarm,
            "ada",
            "worker_spawn",
            json!({ "title": "Docs" }),
        );
        let (ok, error, _) = call(
            &mut swarm,
            "ada",
            "swarm_finish",
            json!({ "summary": "All done" }),
        );
        assert!(!ok);
        assert!(error.as_str().unwrap().contains("still running"));

        let (ok, stopped, effects) =
            call(&mut swarm, "ada", "worker_stop", json!({ "worker": "@bo" }));
        assert!(ok);
        assert_eq!(stopped["returned_to_board"], json!([1]));
        assert!(effects.contains(&SwarmEffect::StopWorker("bo".into())));
        assert!(effects.contains(&SwarmEffect::StartWorker("cy".into())));
        assert_eq!(swarm.board.get(1).unwrap().status, TaskStatus::Todo);
        assert!(swarm.worker_failed("cy", "exit 3", 1).len() == 1);

        call(&mut swarm, "ada", "worker_stop", json!({ "worker": "cy" }));
        let (ok, _, effects) = call(
            &mut swarm,
            "ada",
            "swarm_finish",
            json!({ "summary": "Stopped early." }),
        );
        assert!(ok);
        assert!(effects.contains(&SwarmEffect::HumanMail));
        assert_eq!(swarm.state, SwarmState::Finished);
        let status: Value = swarm.worker_status();
        assert_eq!(status["workers"].as_array().unwrap().len(), 2);
    }

    /// Starts a worker as the lead; returns its harness, model and reasoning
    /// level, checked against the reply, and the reply's note.
    fn spawn_as_lead(
        swarm: &mut Swarm,
        args: Value,
    ) -> ((String, Option<String>, Option<String>), String) {
        let (ok, reply, _) = call(swarm, "ada", "worker_spawn", args);
        assert!(ok, "{reply}");
        let handle = reply["worker"].as_str().unwrap().to_string();
        let agent = swarm.agent(&handle).unwrap();
        assert_eq!(reply["harness"], json!(agent.harness));
        assert_eq!(reply["model"], json!(agent.model));
        assert_eq!(reply["reasoning"], json!(agent.reasoning));
        (
            (
                agent.harness.clone(),
                agent.model.clone(),
                agent.reasoning.clone(),
            ),
            reply["note"].as_str().unwrap_or_default().to_string(),
        )
    }

    #[test]
    fn what_the_human_chose_for_workers_is_what_every_worker_runs_on() {
        let mut swarm = led(8);
        swarm.settings.worker_harness = Some("claude-acp".into());
        swarm.settings.worker_model = Some("sonnet".into());
        swarm.settings.worker_reasoning = Some("high".into());
        assert!(swarm.workers_fixed());
        let briefing = swarm.briefing("ada");
        assert!(
            briefing.contains(
                "Every worker runs on claude-acp with model sonnet and reasoning level high, \
                 as the human chose."
            ),
            "{briefing}"
        );
        assert!(!briefing.contains("A stronger model"), "{briefing}");
        let chosen = || {
            (
                "claude-acp".to_string(),
                Some("sonnet".to_string()),
                Some("high".to_string()),
            )
        };

        let (picked, note) = spawn_as_lead(&mut swarm, json!({ "title": "Lexer" }));
        assert_eq!(picked, chosen());
        assert!(!note.contains("don't apply"), "{note}");
        // Whatever the lead asks for, each on its own or together.
        for args in [
            json!({ "title": "Docs", "model": "opus" }),
            json!({ "title": "Lint", "reasoning": "low" }),
            json!({ "title": "Bench", "harness": "codex-acp", "model": "gpt-5", "reasoning": "medium" }),
        ] {
            let (picked, note) = spawn_as_lead(&mut swarm, args);
            assert_eq!(picked, chosen());
            assert!(note.contains("don't apply"), "{note}");
        }
        let status = swarm.worker_status();
        for worker in status["workers"].as_array().unwrap() {
            assert_eq!(worker["model"], "sonnet");
            assert_eq!(worker["reasoning"], "high");
        }

        // The agent's own defaults, when the human chose only the agent.
        swarm.settings.worker_model = None;
        swarm.settings.worker_reasoning = None;
        assert!(swarm.briefing("ada").contains(
            "Every worker runs on claude-acp with its default model and its default reasoning \
             level, as the human chose."
        ));
        let (picked, _) = spawn_as_lead(&mut swarm, json!({ "title": "Fuzz", "model": "opus" }));
        assert_eq!(picked, ("claude-acp".into(), None, None));
    }

    #[test]
    fn without_the_humans_choice_the_lead_picks_what_each_worker_runs_on() {
        let mut swarm = led(8);
        assert!(!swarm.workers_fixed());
        let briefing = swarm.briefing("ada");
        assert!(
            briefing.contains(
                "Workers run on claude-acp with its default model and its default reasoning \
                 level unless you pass worker_spawn"
            ),
            "{briefing}"
        );
        assert!(briefing.contains("harness_list"));
        let some = |text: &str| Some(text.to_string());

        // Nothing named: the lead's harness on its defaults.
        let (picked, _) = spawn_as_lead(&mut swarm, json!({ "title": "Lexer" }));
        assert_eq!(picked, ("claude-acp".into(), None, None));
        // The lead's picks, each on its own or together.
        let (picked, note) =
            spawn_as_lead(&mut swarm, json!({ "title": "Docs", "model": " opus " }));
        assert_eq!(picked, ("claude-acp".into(), some("opus"), None));
        assert!(!note.contains("don't apply"), "{note}");
        let (picked, _) = spawn_as_lead(&mut swarm, json!({ "title": "Lint", "reasoning": "low" }));
        assert_eq!(picked, ("claude-acp".into(), None, some("low")));
        let (picked, _) = spawn_as_lead(
            &mut swarm,
            json!({ "title": "Bench", "harness": "codex-acp", "model": "gpt-5", "reasoning": "medium" }),
        );
        assert_eq!(picked, ("codex-acp".into(), some("gpt-5"), some("medium")));
        // Empty strings mean "not given".
        let (picked, _) = spawn_as_lead(
            &mut swarm,
            json!({ "title": "Fuzz", "harness": "", "model": "", "reasoning": " " }),
        );
        assert_eq!(picked, ("claude-acp".into(), None, None));

        for (key, bad) in [("model", json!(4)), ("reasoning", json!(true))] {
            let (ok, error, _) = call(
                &mut swarm,
                "ada",
                "worker_spawn",
                json!({ "title": "Bad", key: bad }),
            );
            assert!(!ok);
            assert_eq!(error, format!("{key} must be a string."));
        }
        assert_eq!(swarm.board.tasks.len(), 5, "a bad call makes no task");

        let status = swarm.worker_status();
        assert_eq!(status["workers"][1]["model"], "opus");
        assert_eq!(status["workers"][2]["reasoning"], "low");
        assert_eq!(status["workers"][3]["harness"], "codex-acp");
        let opus = status["workers"][1]["handle"].as_str().unwrap().to_string();
        let info = swarm.call_tool(&opus, "swarm_info", &json!({}), 1).0.text;
        assert!(info.contains("\"model\": \"opus\""), "{info}");
    }

    #[test]
    fn worker_spawn_takes_a_model_and_reasoning() {
        let tools = tools_for(SwarmRole::Lead);
        let spawn = tools
            .iter()
            .find(|tool| tool.name == "worker_spawn")
            .unwrap();
        for key in ["model", "reasoning"] {
            assert_eq!(
                spawn.input_schema["properties"][key]["type"],
                json!("string")
            );
        }
    }

    #[test]
    fn choices_match_by_id_or_name() {
        use crate::ConfigChoice;
        use crate::swarm::{Offered, WorkerSetting, find_choice};

        let choice = |value: &str, name: &str| ConfigChoice {
            value: value.into(),
            name: name.into(),
            description: None,
            group: None,
        };
        let models = [choice("fast", "Fast"), choice("smart-1", "Smart")];
        let model =
            |asked: &str, offered| find_choice(WorkerSetting::Model, asked, "Fake", offered);
        assert_eq!(
            model("smart-1", Offered::Choices(&models)).unwrap(),
            "smart-1"
        );
        assert_eq!(model(" FAST ", Offered::Choices(&models)).unwrap(), "fast");
        assert_eq!(
            model("smart", Offered::Choices(&models)).unwrap(),
            "smart-1"
        );
        let error = model("turbo", Offered::Choices(&models)).unwrap_err();
        assert!(error.contains("Fake has no model \"turbo\""), "{error}");
        assert!(error.contains("fast (Fast), smart-1 (Smart)"), "{error}");
        let error = model("fast", Offered::Unknown).unwrap_err();
        assert!(
            error.contains("doesn't know which models Fake offers"),
            "{error}"
        );
        assert!(error.contains("Leave model out"), "{error}");

        let levels = [choice("low", "Low"), choice("high", "High")];
        let reasoning =
            |asked: &str, offered| find_choice(WorkerSetting::Reasoning, asked, "Fake", offered);
        assert_eq!(
            reasoning("High", Offered::Choices(&levels)).unwrap(),
            "high"
        );
        let error = reasoning("max", Offered::Choices(&levels)).unwrap_err();
        assert!(
            error.contains("Fake has no reasoning level \"max\""),
            "{error}"
        );
        let error = reasoning("high", Offered::Nothing).unwrap_err();
        assert_eq!(
            error,
            "Fake has no reasoning level setting. Leave reasoning out."
        );
        let error = reasoning("high", Offered::Unknown).unwrap_err();
        assert!(
            error.contains("which reasoning levels Fake offers"),
            "{error}"
        );
    }

    #[test]
    fn worker_choices_are_saved_with_the_swarm() {
        let mut swarm = led(2);
        swarm.settings.worker_harness = Some("codex-acp".into());
        swarm.settings.worker_model = Some("gpt-5".into());
        swarm.settings.worker_reasoning = Some("high".into());
        call(
            &mut swarm,
            "ada",
            "worker_spawn",
            json!({ "title": "Lexer", "model": "mini", "reasoning": "low" }),
        );
        let back: Swarm = serde_json::from_str(&serde_json::to_string(&swarm).unwrap()).unwrap();
        assert_eq!(back.settings, swarm.settings);
        // What the human chose, not what the lead asked for.
        let worker = back.agent("bo").unwrap();
        assert_eq!(worker.model.as_deref(), Some("gpt-5"));
        assert_eq!(worker.reasoning.as_deref(), Some("high"));

        // Swarms saved before models and reasoning were chosen still load.
        let mut old = serde_json::to_value(&swarm).unwrap();
        for key in ["worker_harness", "worker_model", "worker_reasoning"] {
            old["settings"].as_object_mut().unwrap().remove(key);
        }
        for agent in old["agents"].as_array_mut().unwrap() {
            agent.as_object_mut().unwrap().remove("model");
            agent.as_object_mut().unwrap().remove("reasoning");
        }
        let old: Swarm = serde_json::from_value(old).unwrap();
        assert_eq!(old.settings.worker_harness, None);
        assert_eq!(old.settings.worker_reasoning, None);
        assert_eq!(old.agent("bo").unwrap().model, None);
        assert_eq!(old.agent("bo").unwrap().reasoning, None);
    }
}

mod wrapup {
    use std::path::PathBuf;

    use serde_json::json;

    use super::{call, mesh};
    use crate::swarm::{AgentPhase, Integration, MergeResult, SwarmEffect, SwarmState};

    fn branches(swarm: &mut crate::swarm::Swarm) {
        swarm.integration = Some(Integration {
            worktree: PathBuf::from("/data/worktrees/p/s/integration"),
            branch: "helm/s/integration".into(),
            base: Some("main".into()),
        });
        for agent in &mut swarm.agents {
            agent.branch = Some(format!("helm/s/{}", agent.handle));
        }
    }

    #[test]
    fn finishing_stops_everyone_once() {
        let mut swarm = mesh(&["ada", "bo"]);
        call(
            &mut swarm,
            "ada",
            "summary_set",
            json!({ "summary": "busy" }),
        );
        swarm
            .send(
                crate::swarm::HELM,
                crate::swarm::Recipient::Human,
                "The board is done.",
                crate::swarm::MessageKind::Note,
                0,
            )
            .unwrap();
        call(
            &mut swarm,
            "ada",
            "message_send",
            json!({ "to": "human", "body": "Look at this" }),
        );
        let effects = swarm.finish_now(1);
        assert_eq!(swarm.state, SwarmState::Finished);
        assert!(effects.contains(&SwarmEffect::StopWorker("ada".into())));
        assert!(effects.contains(&SwarmEffect::StopWorker("bo".into())));
        assert_eq!(swarm.agent("ada").unwrap().summary, None);
        assert_eq!(swarm.finish_summary.as_deref(), Some("Finished by you."));
        // Helm's note is answered by finishing; ada's message still waits.
        let waiting = swarm.mail.pending_for(crate::swarm::HUMAN);
        assert_eq!(waiting.len(), 1);
        assert_eq!(waiting[0].from, "ada");
        assert!(swarm.finish_now(2).is_empty());
        // A finished swarm takes no more automatic turns.
        assert!(swarm.begin_auto_turn("ada", 3).is_err());
    }

    #[test]
    fn peers_branches_combine_one_by_one() {
        let mut swarm = mesh(&["ada", "bo", "cy"]);
        assert!(
            swarm.combine_plan().is_empty(),
            "no integration branch, nothing to combine"
        );
        branches(&mut swarm);
        call(
            &mut swarm,
            "ada",
            "task_create",
            json!({ "title": "Parser" }),
        );
        call(&mut swarm, "ada", "task_claim", json!({ "number": 1 }));
        call(
            &mut swarm,
            "ada",
            "task_complete",
            json!({ "number": 1, "summary": "ok" }),
        );

        let plan = swarm.combine_plan();
        let handles: Vec<&str> = plan.iter().map(|merge| merge.handle.as_str()).collect();
        assert_eq!(handles, vec!["ada", "bo", "cy"]);
        assert_eq!(plan[0].message, "Merge @ada's work (T1)");
        assert_eq!(plan[1].branch, "helm/s/bo");

        let said = swarm.record_peer_merge(&plan[0], &super::merged("abc"), 1);
        assert_eq!(said, "@ada merged as abc.");
        swarm.record_peer_merge(&plan[1], &MergeResult::UpToDate, 1);
        let said =
            swarm.record_peer_merge(&plan[2], &MergeResult::Conflicts(vec!["a.rs".into()]), 1);
        assert!(
            said.contains("conflicts with helm/s/integration in a.rs"),
            "{said}"
        );
        assert_eq!(swarm.agent("ada").unwrap().phase, AgentPhase::Merged);
        assert_eq!(swarm.agent("cy").unwrap().phase, AgentPhase::Active);
        assert!(!swarm.combined());

        // Combining again only retries what's left.
        let again = swarm.combine_plan();
        assert_eq!(again.len(), 1);
        swarm.record_peer_merge(&again[0], &super::merged("def"), 2);
        assert!(swarm.combined());
    }
}
