use helm_core::{StopReason, ThreadEvent, Transcript, TurnOrigin};

use super::*;
use helm_core::ProjectId;

fn temp_store() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("nested/helm.db")).unwrap();
    (dir, store)
}

fn project(root: &str) -> ProjectRecord {
    ProjectRecord {
        id: ProjectId::new(),
        name: "demo".into(),
        root: root.into(),
        collapsed: false,
        created_at: now_ms(),
        last_opened_at: now_ms(),
    }
}

fn thread(project: ProjectId) -> ThreadRecord {
    ThreadRecord {
        id: ThreadId::new(),
        project_id: project,
        title: Some("Fix the build".into()),
        harness_id: "claude-acp".into(),
        root: "/tmp/demo".into(),
        agent_name: None,
        acp_session_id: None,
        unread: false,
        next_turn: 1,
        created_at: now_ms(),
        updated_at: now_ms(),
        swarm_id: None,
    }
}

#[test]
fn migrates_a_fresh_database_to_latest() {
    let (dir, store) = temp_store();
    let conn = open_connection(store.path()).unwrap();
    let version: i64 = conn
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version as usize, migrations::latest_version());
    drop(dir);
}

#[test]
fn reopening_keeps_data_and_does_not_remigrate() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("helm.db");
    let store = Store::open(&path).unwrap();
    let p = project("/tmp/demo");
    store.save_project(p.clone());
    store.flush();
    drop(store);

    let store = Store::open(&path).unwrap();
    assert_eq!(store.load_projects().unwrap(), vec![p]);
}

#[test]
fn rejects_a_database_from_a_newer_helm() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("helm.db");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.pragma_update(None, "user_version", 999).unwrap();
    }
    let error = Store::open(&path).err().expect("newer schema is refused");
    assert!(format!("{error:#}").contains("newer Helm"));
}

#[cfg(unix)]
#[test]
fn files_are_private_to_the_owner() {
    use std::os::unix::fs::PermissionsExt;
    let (dir, store) = temp_store();
    let file_mode = std::fs::metadata(store.path())
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    let dir_mode = std::fs::metadata(store.path().parent().unwrap())
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(file_mode, 0o600);
    assert_eq!(dir_mode, 0o700);
    drop(dir);
}

#[test]
fn threads_and_events_round_trip() {
    let (_dir, store) = temp_store();
    let p = project("/tmp/demo");
    let mut t = thread(p.id);
    store.save_project(p.clone());
    store.save_thread(t.clone());

    let events = vec![
        ThreadEvent::UserPrompt {
            turn: 1,
            text: "hello".into(),
            origin: TurnOrigin::User,
            attachments: Vec::new(),
        },
        ThreadEvent::AgentMessageChunk {
            message_id: None,
            text: "Hi ".into(),
        },
    ];
    store.append_events(t.id, events);
    store.append_events(
        t.id,
        vec![
            ThreadEvent::AgentMessageChunk {
                message_id: None,
                text: "there".into(),
            },
            ThreadEvent::TurnEnded {
                turn: 1,
                stop_reason: StopReason::EndTurn,
                error: None,
            },
        ],
    );
    t.acp_session_id = Some("session-1".into());
    t.next_turn = 2;
    store.save_thread(t.clone());
    store.flush();

    assert_eq!(store.load_threads().unwrap(), vec![t.clone()]);
    let loaded = store.load_events(t.id).unwrap();
    // The two reply chunks were merged into one row.
    assert_eq!(loaded.len(), 3);
    let mut transcript = Transcript::new();
    for event in &loaded {
        transcript.apply(event);
    }
    assert_eq!(transcript.last_agent_text(), Some("Hi there"));
}

#[test]
fn appends_continue_after_reopening() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("helm.db");
    let p = project("/tmp/demo");
    let t = thread(p.id);
    let prompt = |turn| ThreadEvent::UserPrompt {
        turn,
        text: format!("turn {turn}"),
        origin: TurnOrigin::User,
        attachments: Vec::new(),
    };
    {
        let store = Store::open(&path).unwrap();
        store.save_project(p.clone());
        store.save_thread(t.clone());
        store.append_events(t.id, vec![prompt(1)]);
        store.flush();
    }
    let store = Store::open(&path).unwrap();
    store.append_events(t.id, vec![prompt(2)]);
    store.flush();
    let loaded = store.load_events(t.id).unwrap();
    assert_eq!(loaded, vec![prompt(1), prompt(2)]);
}

#[test]
fn deleting_a_thread_removes_its_events() {
    let (_dir, store) = temp_store();
    let p = project("/tmp/demo");
    let t = thread(p.id);
    store.save_project(p.clone());
    store.save_thread(t.clone());
    store.append_events(
        t.id,
        vec![ThreadEvent::UserPrompt {
            turn: 1,
            text: "x".into(),
            origin: TurnOrigin::User,
            attachments: Vec::new(),
        }],
    );
    store.delete_thread(t.id);
    store.flush();
    assert!(store.load_threads().unwrap().is_empty());
    assert!(store.load_events(t.id).unwrap().is_empty());
}

#[test]
fn a_second_project_for_the_same_folder_is_ignored() {
    let (_dir, store) = temp_store();
    let first = project("/tmp/demo");
    store.save_project(first.clone());
    store.save_project(project("/tmp/demo"));
    store.flush();
    assert_eq!(store.load_projects().unwrap(), vec![first]);
}

#[test]
fn archived_threads_are_not_loaded() {
    let (_dir, store) = temp_store();
    let p = project("/tmp/demo");
    let t = thread(p.id);
    store.save_project(p);
    store.save_thread(t.clone());
    store.archive_thread(t.id);
    store.flush();
    assert!(store.load_threads().unwrap().is_empty());
}

#[test]
fn archived_threads_are_listed_and_can_come_back() {
    let (_dir, store) = temp_store();
    let p = project("/tmp/demo");
    let (first, second) = (thread(p.id), thread(p.id));
    store.save_project(p);
    store.save_thread(first.clone());
    store.save_thread(second.clone());
    store.archive_thread(first.id);
    store.flush();
    std::thread::sleep(std::time::Duration::from_millis(5));
    store.archive_thread(second.id);
    store.flush();

    let archived = store.load_archived_threads().unwrap();
    let ids: Vec<_> = archived.iter().map(|(record, _)| record.id).collect();
    assert_eq!(ids, vec![second.id, first.id], "newest archived first");
    assert_eq!(archived[1].0, first);
    assert!(archived[0].1 >= archived[1].1);

    store.unarchive_thread(first.id);
    store.flush();
    assert_eq!(store.load_threads().unwrap(), vec![first]);
    assert_eq!(store.load_archived_threads().unwrap().len(), 1);

    store.delete_thread(second.id);
    store.flush();
    assert!(store.load_archived_threads().unwrap().is_empty());
}

#[test]
fn deleting_a_project_deletes_its_threads_and_swarms() {
    let (_dir, store) = temp_store();
    let (gone, kept) = (project("/tmp/gone"), project("/tmp/kept"));
    let (live, archived, other) = (thread(gone.id), thread(gone.id), thread(kept.id));
    store.save_project(gone.clone());
    store.save_project(kept.clone());
    for t in [&live, &archived, &other] {
        store.save_thread(t.clone());
        store.append_events(
            t.id,
            vec![ThreadEvent::UserPrompt {
                turn: 1,
                text: "x".into(),
                origin: TurnOrigin::User,
                attachments: Vec::new(),
            }],
        );
    }
    store.archive_thread(archived.id);
    store.save_swarm(&swarm_with_agents(gone.id));
    store.save_swarm(&swarm_with_agents(kept.id));
    store.delete_project(gone.id);
    store.flush();

    assert_eq!(store.load_projects().unwrap(), vec![kept.clone()]);
    assert_eq!(store.load_threads().unwrap(), vec![other.clone()]);
    assert!(store.load_archived_threads().unwrap().is_empty());
    assert!(store.load_events(live.id).unwrap().is_empty());
    assert_eq!(store.load_events(other.id).unwrap().len(), 1);
    let swarms = store.load_swarms().unwrap();
    assert_eq!(swarms.len(), 1);
    assert_eq!(swarms[0].project, kept.id);
}

#[test]
fn imports_project_folders_from_helm_1() {
    let dir = tempfile::tempdir().unwrap();
    let legacy = dir.path().join("state.db");
    let real = dir.path().join("repo");
    std::fs::create_dir(&real).unwrap();
    let conn = rusqlite::Connection::open(&legacy).unwrap();
    conn.execute_batch(&format!(
        "CREATE TABLE sessions (id INTEGER PRIMARY KEY, worktree_root_path TEXT, last_active_at INTEGER);
         INSERT INTO sessions (worktree_root_path, last_active_at) VALUES ('{}', 2), ('/does/not/exist', 3), ('{}', 1);",
        real.display(),
        real.display()
    ))
    .unwrap();
    assert_eq!(legacy_project_roots(&legacy), vec![real]);
    assert!(legacy_project_roots(&dir.path().join("missing.db")).is_empty());
}

#[test]
fn settings_round_trip() {
    let (_dir, store) = temp_store();
    assert_eq!(store.setting("ui.rail_open").unwrap(), None);
    store.set_setting("ui.rail_open", "true");
    store.set_setting("ui.rail_open", "false");
    store.flush();
    assert_eq!(
        store.setting("ui.rail_open").unwrap().as_deref(),
        Some("false")
    );
}

fn swarm_with_agents(project: ProjectId) -> helm_core::swarm::Swarm {
    use helm_core::swarm::{Swarm, SwarmAgent, SwarmKind, SwarmRole};
    let mut swarm = Swarm::new(
        project,
        SwarmKind::Mesh,
        "Parser",
        "Write a parser",
        now_ms(),
    );
    for handle in ["ada", "bo"] {
        swarm
            .add_agent(SwarmAgent {
                handle: handle.into(),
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

#[test]
fn swarms_round_trip_with_messages() {
    use helm_core::swarm::{MessageKind, Recipient};
    let (_dir, store) = temp_store();
    let project = project("/tmp/swarm");
    store.save_project(project.clone());
    let mut swarm = swarm_with_agents(project.id);
    swarm.call_tool(
        "ada",
        "task_create",
        &serde_json::json!({ "title": "Lexer" }),
        1,
    );
    store.save_swarm(&swarm);
    let (seq, _) = swarm
        .send(
            "ada",
            Recipient::Agent("bo".into()),
            "hello",
            MessageKind::Message,
            2,
        )
        .unwrap();
    store.save_message(swarm.id, &swarm.mail.messages[0]);
    let mut member = thread(project.id);
    member.id = swarm.agents[0].thread;
    member.swarm_id = Some(swarm.id);
    store.save_thread(member.clone());
    store.flush();

    let loaded = store.load_swarms().unwrap();
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].board, swarm.board);
    assert_eq!(loaded[0].agents, swarm.agents);
    assert_eq!(loaded[0].mail.messages[0].seq, seq);
    assert!(loaded[0].mail.messages[0].is_pending_for("bo"));
    assert_eq!(store.load_threads().unwrap()[0].swarm_id, Some(swarm.id));

    // Delivery updates the stored message in place.
    swarm.mail.take_for("bo");
    store.save_message(swarm.id, &swarm.mail.messages[0]);
    swarm.title = "Renamed".into();
    store.save_swarm(&swarm);
    store.flush();
    let loaded = store.load_swarms().unwrap();
    assert_eq!(loaded[0].title, "Renamed");
    assert_eq!(loaded[0].mail.messages.len(), 1);
    assert!(!loaded[0].mail.messages[0].is_pending_for("bo"));

    // Archiving hides the swarm and its threads, which aren't listed with
    // archived solo threads.
    store.archive_swarm(swarm.id);
    store.flush();
    assert!(store.load_swarms().unwrap().is_empty());
    assert!(store.load_threads().unwrap().is_empty());
    assert!(store.load_archived_threads().unwrap().is_empty());
}

#[test]
fn deleting_a_swarm_deletes_its_threads_and_messages() {
    use helm_core::swarm::{MessageKind, Recipient};
    let (_dir, store) = temp_store();
    let project = project("/tmp/swarm");
    store.save_project(project.clone());
    let (mut gone, kept) = (swarm_with_agents(project.id), swarm_with_agents(project.id));
    store.save_swarm(&gone);
    store.save_swarm(&kept);
    gone.send(
        "ada",
        Recipient::Agent("bo".into()),
        "hello",
        MessageKind::Message,
        1,
    )
    .unwrap();
    store.save_message(gone.id, &gone.mail.messages[0]);
    let mut member = thread(project.id);
    member.id = gone.agents[0].thread;
    member.swarm_id = Some(gone.id);
    let mut other = thread(project.id);
    other.swarm_id = Some(kept.id);
    let solo = thread(project.id);
    for t in [&member, &other, &solo] {
        store.save_thread(t.clone());
        store.append_events(
            t.id,
            vec![ThreadEvent::UserPrompt {
                turn: 1,
                text: "x".into(),
                origin: TurnOrigin::User,
                attachments: Vec::new(),
            }],
        );
    }
    store.delete_swarm(gone.id);
    store.flush();

    let swarms = store.load_swarms().unwrap();
    assert_eq!(swarms.len(), 1);
    assert_eq!(swarms[0].id, kept.id);
    let threads = store.load_threads().unwrap();
    assert_eq!(
        threads.len(),
        2,
        "its thread is gone, not left as a solo one"
    );
    assert!(threads.iter().all(|t| t.id != member.id));
    assert!(store.load_events(member.id).unwrap().is_empty());
    assert_eq!(store.load_events(other.id).unwrap().len(), 1);
    let conn = rusqlite::Connection::open(&store.path).unwrap();
    let messages: i64 = conn
        .query_row("SELECT COUNT(*) FROM swarm_messages", [], |row| row.get(0))
        .unwrap();
    assert_eq!(messages, 0);
}

#[test]
fn upgrades_a_version_1_database() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("helm.db");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(crate::migrations::MIGRATIONS[0])
            .unwrap();
        conn.pragma_update(None, "user_version", 1).unwrap();
        conn.execute(
            "INSERT INTO projects (id, name, root_path, created_at, last_opened_at)
             VALUES ('01J00000000000000000000000', 'old', '/tmp/old', 1, 1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO threads (id, project_id, harness_id, root_path, created_at, updated_at)
             VALUES ('01J00000000000000000000001', '01J00000000000000000000000', 'codex-acp', '/tmp/old', 1, 1)",
            [],
        )
        .unwrap();
    }
    let store = Store::open(&path).unwrap();
    let threads = store.load_threads().unwrap();
    assert_eq!(threads.len(), 1);
    assert_eq!(threads[0].swarm_id, None);
    assert!(store.load_swarms().unwrap().is_empty());
}

#[test]
fn boards_come_back_and_go_with_their_project() {
    use helm_core::board::{Board, Source};
    let (_dir, store) = temp_store();
    let p = project("/tmp/board");
    store.save_project(p.clone());
    let mut board = Board::new(p.id);
    board
        .add("Fix it", "", Source::Human, &[], false, 1)
        .unwrap();
    store.save_board(&board);
    board.allow_command("cargo test");
    store.save_board(&board);
    store.flush();
    assert_eq!(store.load_boards().unwrap(), [board]);
    store.delete_project(p.id);
    store.flush();
    assert!(store.load_boards().unwrap().is_empty());
}

#[test]
fn upgrades_the_database_of_0_2_4() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("helm.db");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        for migration in &crate::migrations::MIGRATIONS[..4] {
            conn.execute_batch(migration).unwrap();
        }
        conn.pragma_update(None, "user_version", 4).unwrap();
        conn.execute(
            "INSERT INTO projects (id, name, root_path, created_at, last_opened_at)
             VALUES ('01J00000000000000000000000', 'old', '/tmp/old', 1, 1)",
            [],
        )
        .unwrap();
    }
    let store = Store::open(&path).unwrap();
    assert_eq!(store.load_projects().unwrap().len(), 1);
    assert!(store.load_boards().unwrap().is_empty());
}

#[test]
fn one_bad_change_does_not_lose_the_batch() {
    let (_dir, store) = temp_store();
    let project = project("/tmp/batch");
    store.save_project(project.clone());
    let mut orphan = thread(project.id);
    // Refers to a swarm that was never saved.
    orphan.swarm_id = Some(helm_core::SwarmId::new());
    store.save_thread(orphan);
    let good = thread(project.id);
    store.save_thread(good.clone());
    store.flush();
    let threads = store.load_threads().unwrap();
    assert_eq!(threads.len(), 1);
    assert_eq!(threads[0].id, good.id);
}

#[test]
fn a_database_from_before_remote_access_keeps_its_data() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("helm.db");
    let conn = open_connection(&path).unwrap();
    for migration in &migrations::MIGRATIONS[..2] {
        conn.execute_batch(migration).unwrap();
    }
    conn.pragma_update(None, "user_version", 2).unwrap();
    conn.execute(
        "INSERT INTO settings (key, value) VALUES ('kept', 'yes')",
        [],
    )
    .unwrap();
    drop(conn);

    let store = Store::open(&path).unwrap();
    assert_eq!(store.setting("kept").unwrap().as_deref(), Some("yes"));
    assert!(store.load_remote_devices().unwrap().is_empty());
}

#[test]
fn paired_phones_are_kept_until_removed() {
    let (_dir, store) = temp_store();
    let mut phone = RemoteDeviceRecord {
        id: "aa".into(),
        name: "iPhone".into(),
        p256: vec![4; 65],
        mldsa: vec![7; 1952],
        paired_at: 10,
        last_seen: None,
    };
    store.save_remote_device(phone.clone());
    store.save_remote_device(RemoteDeviceRecord {
        id: "bb".into(),
        paired_at: 5,
        ..phone.clone()
    });
    store.remote_device_seen("aa", 99);
    store.flush();
    phone.last_seen = Some(99);
    let devices = store.load_remote_devices().unwrap();
    assert_eq!(devices.len(), 2);
    assert_eq!(devices[1], phone);

    store.delete_remote_device("aa");
    store.flush();
    assert_eq!(store.load_remote_devices().unwrap()[0].id, "bb");
}

#[test]
fn what_phones_did_is_logged_and_outlives_them() {
    let (_dir, store) = temp_store();
    let entry = |at: i64| RemoteAuditRecord {
        at,
        device_id: "aa".into(),
        device_name: "iPhone".into(),
        signed: at % 2 == 0,
        action: format!("Push {at}"),
        outcome: "done".into(),
    };
    for at in 0..4 {
        store.add_remote_audit(entry(at));
    }
    store.delete_remote_device("aa");
    store.flush();
    assert_eq!(
        store.load_remote_audit(3).unwrap(),
        [entry(3), entry(2), entry(1)]
    );
}

#[test]
fn decisions_keep_their_review_and_lose_a_deleted_thread() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("helm.db");
    let conn = rusqlite::Connection::open(&path).unwrap();
    for migration in &crate::migrations::MIGRATIONS[..3] {
        conn.execute_batch(migration).unwrap();
    }
    conn.pragma_update(None, "user_version", 3).unwrap();
    drop(conn);

    let store = Store::open(&path).unwrap();
    assert!(store.load_arch_decisions().unwrap().is_empty());
    let project = project("/tmp/arch");
    let thread = thread(project.id);
    store.save_project(project.clone());
    store.save_thread(thread.clone());
    let decision = |id: &str, thread| ArchDecisionRecord {
        id: id.into(),
        thread: Some(thread),
        made_at: 5,
        reviewed_at: None,
    };
    store.save_arch_decision(decision("a", thread.id));
    // One whose thread is already gone doesn't take the batch with it.
    store.save_arch_decision(decision("b", ThreadId::new()));
    store.review_arch_decision("a", 9);
    store.flush();
    let saved = store.load_arch_decisions().unwrap();
    assert_eq!(saved[0].thread, Some(thread.id));
    assert_eq!(saved[0].reviewed_at, Some(9));
    assert_eq!((saved[1].thread, saved[1].reviewed_at), (None, None));

    store.delete_thread(thread.id);
    store.flush();
    let saved = store.load_arch_decisions().unwrap();
    assert_eq!((saved[0].thread, saved[0].reviewed_at), (None, Some(9)));
}

#[test]
fn attached_pictures_go_when_their_thread_does() {
    let (dir, store) = temp_store();
    let (kept, gone) = (project("/tmp/kept"), project("/tmp/gone"));
    let (first, second, other) = (thread(kept.id), thread(kept.id), thread(gone.id));
    store.save_project(kept);
    store.save_project(gone.clone());
    for thread in [&first, &second, &other] {
        store.save_thread(thread.clone());
        let pictures = store.attachments_dir(thread.id);
        assert!(pictures.starts_with(dir.path().join("nested/attachments")));
        std::fs::create_dir_all(&pictures).unwrap();
        std::fs::write(pictures.join("a.png"), "x").unwrap();
    }
    store.archive_thread(second.id);
    store.flush();
    let there = |thread: &ThreadRecord| store.attachments_dir(thread.id).exists();
    assert!(there(&first) && there(&second) && there(&other));

    store.delete_thread(first.id);
    store.delete_project(gone.id);
    store.flush();
    assert!(!there(&first) && !there(&other));
    assert!(there(&second), "an archived thread can come back");
}

// Windows doesn't open folders as files, to set their time.
#[cfg(unix)]
#[test]
fn pictures_that_were_never_sent_are_cleared_after_a_day() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("helm.db");
    let store = Store::open(&path).unwrap();
    let p = project("/tmp/demo");
    let saved = thread(p.id);
    store.save_project(p);
    store.save_thread(saved.clone());
    store.flush();
    let folder = |name: &str, hours: u64| {
        let folder = dir.path().join("attachments").join(name);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("a.png"), "x").unwrap();
        let at = std::time::SystemTime::now() - std::time::Duration::from_secs(hours * 60 * 60);
        // The folder's own time, which `sweep` goes by.
        std::fs::File::open(&folder)
            .unwrap()
            .set_modified(at)
            .unwrap();
        folder
    };
    let sent = folder(&saved.id.to_string(), 48);
    let stale = folder(&ThreadId::new().to_string(), 48);
    let fresh = folder(&ThreadId::new().to_string(), 1);
    let theirs = folder("something-else", 48);
    drop(store);

    let store = Store::open(&path).unwrap();
    store.flush();
    assert!(!stale.exists());
    assert!(sent.exists() && fresh.exists() && theirs.exists());
}

#[test]
fn what_the_cto_knows_comes_back_and_can_be_searched_and_forgotten() {
    use helm_core::cto::{
        Changed, Decision, Draft, Knowledge, Matter, Moment, Origin, Outcome, Overruled, Ruled,
        Trial, What,
    };
    let moment = |id: &str, project: &str, at| Moment {
        id: id.into(),
        from: Origin::Codex,
        session: "s".into(),
        project: project.into(),
        at,
        what: What::Said {
            text: "Never push".into(),
            before: String::new(),
        },
    };
    let read = [moment("b", "/site", 2), moment("a", "/app", 1)];
    let (_dir, store) = temp_store();
    store.save_moments(vec![("/s.jsonl".into(), 7, 9)], read.to_vec());
    store.mark_learned(vec!["a".into()]);
    // Reading the same moment again doesn't make it new.
    store.save_moments(Vec::new(), vec![read[1].clone()]);

    let mut known = Knowledge::default();
    let mut learn = |title: &str, choice: &str, topic: &str, evidence: &str| {
        let draft = Draft {
            principle: true,
            title: title.into(),
            choice: choice.into(),
            topics: vec![topic.into()],
            evidence: vec![evidence.into()],
            similar_to: known.get(1).map(|record| record.id).into_iter().collect(),
            ..Draft::default()
        };
        let (id, changed) = known.learn(draft, &read).unwrap();
        store.save_knowledge(&known, &changed);
        id
    };
    let push = learn("Pushing", "They push branches themselves", "releases", "a");
    let tests = learn("Checks", "Run every test before merging", "testing", "b");
    let trial = Trial {
        moment: "b".into(),
        outcome: Outcome::Agreed,
        option: Some(0),
        lean: None,
        why: "x".into(),
        records: vec![push],
    };
    store.save_trial(&trial);
    let mut ruling = Ruled {
        id: 1,
        at: 5,
        board: ProjectId::new(),
        project: "/site".into(),
        issue: 3,
        issue_title: "Fix it".into(),
        matter: Matter::Command {
            request: 7,
            command: "npm ci".into(),
        },
        decision: Decision::passed("Not sure."),
        only_suggested: false,
        overruled: None,
    };
    store.save_ruling(&ruling);
    ruling.overruled = Some(Overruled {
        at: 6,
        to: "No".into(),
    });
    store.save_ruling(&ruling);
    store.flush();
    assert_eq!(store.load_cto().unwrap().rulings, [ruling]);

    let saved = store.load_cto().unwrap();
    assert_eq!(
        saved.moments,
        [(read[1].clone(), true), (read[0].clone(), false)]
    );
    assert_eq!(saved.files[std::path::Path::new("/s.jsonl")], (7, 9));
    assert_eq!(saved.trials, [trial]);
    assert_eq!(
        Knowledge::restore(saved.records, saved.links, known.last_id()),
        known
    );

    // By any form of a word, in any part, and never as an operator.
    let search = |query: &str| store.search_records(query, 10).unwrap();
    assert_eq!(search("Should we push to the release branch?"), [push]);
    assert_eq!(search("tested"), [tests]);
    assert_eq!(search("merge OR NOT \"tests\" * (").first(), Some(&tests));
    assert!(search("").is_empty() && search("should the").is_empty() && search("zebra").is_empty());

    let edited = known.edit(push, "Shipping", "Ask first", "", 5).unwrap();
    store.save_knowledge(&known, &edited);
    let removed = known.remove(tests);
    store.save_knowledge(&known, &removed);
    store.drop_moments_of("/site");
    store.flush();
    assert_eq!(search("shipping"), [push]);
    assert!(search("branches").is_empty() && search("testing").is_empty());
    let saved = store.load_cto().unwrap();
    assert_eq!(saved.moments.len(), 1);
    assert!(saved.links.is_empty() && saved.trials.is_empty() && saved.rulings.is_empty());

    store.save_knowledge(&known, &Changed::default());
    store.forget_cto();
    store.flush();
    let saved = store.load_cto().unwrap();
    assert!(saved.moments.is_empty() && saved.records.is_empty() && saved.files.is_empty());
    assert!(search("shipping").is_empty());
}

/// A decision of the CTO's, as version 7 of the database had it.
const RULED: &str = r#"{"id":4,"at":10,"board":"01J00000000000000000000000",
    "project":"/app","issue":3,"issue_title":"Fix it",
    "matter":{"about":"command","request":7,"command":"npm ci"},
    "decided":"allowed","why":"R1.","records":[1],
    "overruled":{"at":12,"to":"Ask me"}}"#;

#[test]
fn the_log_starts_with_what_was_decided_before_it() {
    use helm_core::cto::{Decided, Logged};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("helm.db");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        for migration in &crate::migrations::MIGRATIONS[..7] {
            conn.execute_batch(migration).unwrap();
        }
        conn.pragma_update(None, "user_version", 7).unwrap();
        let later = RULED.replace(r#""id":4,"at":10"#, r#""id":5,"at":11"#);
        let later = later.replace(r#"{"at":12,"to":"Ask me"}"#, "null");
        for (id, at, data) in [(4, 10, RULED), (5, 11, &later)] {
            conn.execute(
                "INSERT INTO cto_rulings (id, at, data) VALUES (?1, ?2, ?3)",
                rusqlite::params![id, at, data],
            )
            .unwrap();
        }
    }
    let store = Store::open(&path).unwrap();
    assert_eq!(store.load_cto().unwrap().logged, 3);
    assert_eq!(store.load_cto().unwrap().rulings.len(), 2);
    let log = store.decision_log().unwrap();
    let at: Vec<_> = log.iter().map(|(_, entry)| entry.at).collect();
    assert_eq!(at, [10, 11, 12]);
    let Logged::Decision {
        ruled, by, records, ..
    } = &log[0].1.what
    else {
        panic!("{log:?}");
    };
    assert_eq!((ruled.id, &ruled.decision.decided), (4, &Decided::Allowed));
    assert!(ruled.overruled.is_none() && by.is_none() && records.is_empty());
    let Logged::Changed {
        ruling: 4,
        issue: 3,
        to,
        ..
    } = &log[2].1.what
    else {
        panic!("{log:?}");
    };
    assert_eq!(to, "Ask me");
}

#[test]
fn an_entry_of_the_log_is_never_changed_and_no_number_comes_twice() {
    use helm_core::cto::{LogEntry, Logged, Moment, Origin, What};
    let (_dir, store) = temp_store();
    let board = ProjectId::new();
    let entry = |at, on| LogEntry {
        at,
        board,
        project: "/app".into(),
        what: Logged::Delegating { on },
    };
    let quote = |id: &str, project: &str| Moment {
        id: id.into(),
        from: Origin::Codex,
        session: "s".into(),
        project: project.into(),
        at: 1,
        what: What::Said {
            text: "Never push".into(),
            before: String::new(),
        },
    };
    store.log_decision(
        entry(1, true),
        vec![quote("a", "/app"), quote("b", "/site")],
    );
    store.log_decision(entry(2, false), vec![quote("a", "/app")]);
    store.flush();
    assert_eq!(store.log_quotes().unwrap().len(), 2);
    assert!(!store.logged_switches().unwrap()[&board].delegating);

    let conn = open_connection(&store.path).unwrap();
    let changed = conn.execute("UPDATE decision_log SET at = 5", []);
    assert!(changed.unwrap_err().to_string().contains("never changed"));

    // Leaving a project out, or forgetting everything, only takes the quotes.
    store.drop_moments_of("/site");
    store.flush();
    assert_eq!(store.log_quotes().unwrap(), [quote("a", "/app")]);
    store.forget_cto();
    store.flush();
    assert!(store.log_quotes().unwrap().is_empty());
    let log = store.decision_log().unwrap();
    assert_eq!(log, [(1, entry(1, true)), (2, entry(2, false))]);

    store.clear_log();
    store.log_decision(entry(3, true), Vec::new());
    store.flush();
    assert_eq!(store.decision_log().unwrap(), [(3, entry(3, true))]);
}
