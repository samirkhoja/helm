//! End-to-end tests of `helm-acp` against the scripted fake agent.

use std::time::Duration;

use helm_acp::{
    AgentCommand, AgentHandle, AgentLaunch, AgentOutput, FileLink, ImageFile, McpServerSpec,
    Message, SessionOrigin, SessionSetup, SignOut, Steered, learn_models, sign_out, start,
};
use helm_core::background::{Background, BackgroundEvent, TaskEnd};
use helm_core::{ConfigKind, ConfigOption, StopReason, ThreadEvent, Transcript};

fn launch() -> AgentLaunch {
    AgentLaunch {
        program: env!("CARGO_BIN_EXE_fake-acp-agent").into(),
        args: vec![],
        env: std::env::vars().collect(),
        cwd: std::env::temp_dir(),
        stderr_log: None,
    }
}

/// Collects output until `stop` returns true, applying events to a transcript.
async fn drive(
    outputs: &async_channel::Receiver<AgentOutput>,
    transcript: &mut Transcript,
    mut on_permission: impl FnMut(helm_acp::PendingPermission),
    mut stop: impl FnMut(&ThreadEvent) -> bool,
) {
    loop {
        let output = outputs.recv().await.expect("agent output");
        match output {
            AgentOutput::Events(events) => {
                for event in events {
                    transcript.apply(&event);
                    if stop(&event) {
                        return;
                    }
                }
            }
            AgentOutput::Permission(pending) => on_permission(pending),
            AgentOutput::Failed {
                message,
                stderr_tail,
            } => panic!("agent failed: {message}\n{stderr_tail}"),
            AgentOutput::Exited { code, stderr_tail } => {
                panic!("agent exited early: {code:?}\n{stderr_tail}")
            }
            AgentOutput::NeedsAuth { methods, .. } => panic!("unexpected sign-in: {methods:?}"),
            AgentOutput::Ready(_)
            | AgentOutput::SignedIn
            | AgentOutput::Steered { .. }
            | AgentOutput::Background(_) => {}
        }
    }
}

/// Takes in what the agent says, in its turns and between them, until `done`.
fn listen(
    outputs: &async_channel::Receiver<AgentOutput>,
    transcript: &mut Transcript,
    background: &mut Background,
    mut done: impl FnMut(&Transcript, &Background) -> bool,
) {
    let until = std::time::Instant::now() + Duration::from_secs(20);
    while !done(transcript, background) {
        assert!(std::time::Instant::now() < until, "{background:?}");
        match outputs.try_recv() {
            Ok(AgentOutput::Events(events)) => {
                for event in events {
                    transcript.apply(&event);
                }
            }
            Ok(AgentOutput::Background(event)) => {
                background.apply(event, 0);
            }
            Ok(AgentOutput::Permission(pending)) => pending.respond(Some("allow".into())),
            Ok(other) => panic!("{other:?}"),
            Err(_) => std::thread::sleep(Duration::from_millis(5)),
        }
    }
}

#[test]
fn what_it_leaves_running_is_told_and_can_be_stopped() {
    // As for Codex, and as for Claude Code.
    for command_output in [true, false] {
        let setup = SessionSetup {
            command_output,
            ..SessionSetup::default()
        };
        let (handle, outputs, driver) = start(launch(), None, setup).expect("spawn fake agent");
        let driver = run(driver);
        ready(&outputs);
        let (mut transcript, mut background) = (Transcript::new(), Background::default());

        handle.prompt(1, "start `vite --port 3000` and leave it running");
        listen(&outputs, &mut transcript, &mut background, |said, left| {
            said.open_turn().is_none() && !said.is_empty() && left.running().count() == 1
        });
        let task = background.tasks()[0].clone();
        assert_eq!(task.name, "vite --port 3000");
        let call = transcript.tool_call(task.tool_call.as_deref().unwrap());
        assert_eq!(call.unwrap().title, "vite --port 3000");
        // What it printed before it was known to stay, and since.
        if command_output {
            listen(&outputs, &mut transcript, &mut background, |_, left| {
                let output = &left.tasks()[0].output;
                output.contains("localhost:3000") && output.contains("GET /")
            });
        } else {
            listen(&outputs, &mut transcript, &mut background, |_, left| {
                left.tasks()[0].output_file.is_some()
            });
            let file = background.tasks()[0].output_file.clone().unwrap();
            assert!(
                std::fs::read_to_string(file)
                    .unwrap()
                    .contains("localhost:3000")
            );
        }

        // Also in the middle of a turn.
        handle.prompt(2, "slow");
        handle.send(AgentCommand::StopTask { id: task.id });
        listen(&outputs, &mut transcript, &mut background, |_, left| {
            left.tasks().is_empty()
        });
        handle.cancel();
        handle.send(AgentCommand::StopTask { id: "none".into() });
        let unknown = loop {
            match futures::executor::block_on(outputs.recv()).unwrap() {
                AgentOutput::Background(event) => break event,
                _ => continue,
            }
        };
        assert_eq!(unknown, BackgroundEvent::NotStopped { id: "none".into() });
        handle.shutdown();
        driver.join().unwrap();
    }
}

#[test]
fn it_goes_on_by_itself_once_that_ends() {
    let (handle, outputs, driver) =
        start(launch(), None, SessionSetup::default()).expect("spawn fake agent");
    let driver = run(driver);
    ready(&outputs);
    let (mut transcript, mut background) = (Transcript::new(), Background::default());
    handle.prompt(
        1,
        "build it, leave it running for 0.2 s and then ask, as it fails",
    );
    let mut own_turn = false;
    listen(&outputs, &mut transcript, &mut background, |said, left| {
        own_turn |= left.own_turn().is_some();
        own_turn && left.own_turn().is_none() && said.last_agent_text().is_some()
    });
    assert!(transcript.last_agent_text().unwrap().contains("had a look"));
    let failed = &background.tasks()[0];
    assert_eq!(
        (failed.end, background.tasks().len()),
        (Some(TaskEnd::Failed), 1)
    );
    handle.shutdown();
    driver.join().unwrap();
}

fn run<F: std::future::Future<Output = ()> + Send + 'static>(
    driver: F,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || futures::executor::block_on(driver))
}

fn ready(outputs: &async_channel::Receiver<AgentOutput>) -> helm_acp::SessionReady {
    match futures::executor::block_on(outputs.recv()).expect("ready") {
        AgentOutput::Ready(ready) => ready,
        other => panic!("expected ready, got {other:?}"),
    }
}

fn turn_ended(event: &ThreadEvent) -> bool {
    matches!(event, ThreadEvent::TurnEnded { .. })
}

#[test]
fn streams_a_plain_reply() {
    let (handle, outputs, driver) =
        start(launch(), None, SessionSetup::default()).expect("spawn fake agent");
    let driver = run(driver);

    let ready = ready(&outputs);
    assert_eq!(ready.agent.name.as_deref(), Some("fake-acp-agent"));
    assert_eq!(ready.config[0].id, "model");

    handle.prompt(1, "plain hello there");
    let mut transcript = Transcript::new();
    futures::executor::block_on(drive(
        &outputs,
        &mut transcript,
        |_| panic!("no permission"),
        turn_ended,
    ));

    assert_eq!(
        transcript.last_agent_text(),
        Some("You said: plain hello there")
    );
    handle.shutdown();
    driver.join().unwrap();
    assert!(matches!(
        futures::executor::block_on(outputs.recv()),
        Ok(AgentOutput::Exited { .. })
    ));
}

#[test]
fn files_go_with_a_prompt_as_resource_links() {
    let place = tempfile_dir();
    let file = place.join("hello.txt");
    std::fs::write(&file, "hello\n").unwrap();
    let (handle, outputs, driver) =
        start(launch(), None, SessionSetup::default()).expect("spawn fake agent");
    let driver = run(driver);
    ready(&outputs);

    let link = FileLink {
        size: Some(6),
        ..FileLink::new(file.clone())
    };
    let uri = link.uri().expect("an absolute path");
    handle.prompt_with_files(1, "plain read @hello.txt", vec![link]);
    let mut transcript = Transcript::new();
    futures::executor::block_on(drive(
        &outputs,
        &mut transcript,
        |_| panic!("no permission"),
        turn_ended,
    ));

    let reply = transcript.last_agent_text().unwrap_or_default().to_string();
    assert!(
        reply.starts_with(&format!("Linked hello.txt <{uri}>")),
        "the agent got the link: {reply}"
    );
    assert!(
        reply.ends_with("You said: plain read @hello.txt"),
        "and the text as typed: {reply}"
    );
    handle.shutdown();
    driver.join().unwrap();
    let _ = std::fs::remove_dir_all(place);
}

#[test]
fn pictures_go_only_to_an_agent_that_takes_them() {
    let place = tempfile_dir();
    let (file, copy) = (place.join("shot.png"), place.join("copy.png"));
    std::fs::write(&copy, b"picture").unwrap();
    let link = FileLink {
        image: Some(ImageFile {
            path: copy,
            mime_type: "image/png".into(),
        }),
        ..FileLink::new(file)
    };
    let linked = format!("Linked shot.png <{}>\n", link.uri().unwrap());

    for (takes_images, expected) in [
        (true, format!("Saw image/png, 7 bytes\n{linked}")),
        // The fake agent, like some real ones, refuses a prompt with a
        // picture it never said it takes.
        (false, linked),
    ] {
        let mut launch = launch();
        launch.env.retain(|(name, _)| name != "FAKE_ACP_IMAGES");
        if takes_images {
            launch.env.push(("FAKE_ACP_IMAGES".into(), "1".into()));
        }
        let (handle, outputs, driver) =
            start(launch, None, SessionSetup::default()).expect("spawn fake agent");
        let driver = run(driver);
        assert_eq!(ready(&outputs).agent.takes_images, takes_images);

        handle.prompt_with_files(1, "plain", vec![link.clone()]);
        let mut transcript = Transcript::new();
        futures::executor::block_on(drive(
            &outputs,
            &mut transcript,
            |_| panic!("no permission"),
            turn_ended,
        ));
        let reply = transcript.last_agent_text().unwrap_or_default();
        assert_eq!(reply, format!("{expected}You said: plain"));
        handle.shutdown();
        driver.join().unwrap();
    }
    let _ = std::fs::remove_dir_all(place);
}

#[test]
fn permission_round_trip_applies_edit() {
    let (handle, outputs, driver) =
        start(launch(), None, SessionSetup::default()).expect("spawn fake agent");
    let driver = run(driver);
    ready(&outputs);

    handle.prompt(1, "please edit the greeting");
    let mut transcript = Transcript::new();
    let mut seen_request = None;
    futures::executor::block_on(drive(
        &outputs,
        &mut transcript,
        |pending| {
            seen_request = Some(pending.request.clone());
            pending.respond(Some("allow".into()));
        },
        turn_ended,
    ));

    let request = seen_request.expect("permission requested");
    assert_eq!(request.title, "Edit hello.txt");
    assert_eq!(request.options.len(), 3);
    assert_eq!(transcript.latest_plan().len(), 2);
    assert_eq!(helm_core::plan_step(transcript.latest_plan()), None);
    assert!(
        transcript
            .last_agent_text()
            .unwrap()
            .contains("greets Helm")
    );
    let tool = transcript
        .items()
        .iter()
        .find_map(|item| match item {
            helm_core::Item::Tool(call) => Some(call),
            _ => None,
        })
        .expect("tool call");
    assert_eq!(tool.status, helm_core::ToolStatus::Completed);
    assert!(matches!(
        tool.content[0],
        helm_core::ToolContent::Diff { .. }
    ));

    handle.shutdown();
    driver.join().unwrap();
}

#[test]
fn dropped_permission_counts_as_rejection() {
    let (handle, outputs, driver) =
        start(launch(), None, SessionSetup::default()).expect("spawn fake agent");
    let driver = run(driver);
    ready(&outputs);

    handle.prompt(1, "please edit");
    let mut transcript = Transcript::new();
    futures::executor::block_on(drive(&outputs, &mut transcript, drop, turn_ended));
    assert!(
        transcript
            .last_agent_text()
            .unwrap()
            .contains("left the file alone")
    );

    handle.shutdown();
    driver.join().unwrap();
}

#[test]
fn cancel_stops_a_running_turn() {
    let (handle, outputs, driver) =
        start(launch(), None, SessionSetup::default()).expect("spawn fake agent");
    let driver = run(driver);
    ready(&outputs);

    handle.prompt(1, "slow please");
    let mut transcript = Transcript::new();
    let mut cancelled = false;
    let mut stop_reason = None;
    futures::executor::block_on(drive(
        &outputs,
        &mut transcript,
        |_| {},
        |event| {
            if !cancelled && matches!(event, ThreadEvent::AgentMessageChunk { .. }) {
                cancelled = true;
                handle.cancel();
            }
            if let ThreadEvent::TurnEnded {
                stop_reason: reason,
                ..
            } = event
            {
                stop_reason = Some(reason.clone());
                return true;
            }
            false
        },
    ));
    assert_eq!(stop_reason, Some(StopReason::Cancelled));

    handle.shutdown();
    driver.join().unwrap();
}

#[test]
fn a_message_joins_the_turn_under_way() {
    let mut launch = launch();
    launch.env.push(("FAKE_ACP_STEER".into(), "1".into()));
    let (handle, outputs, driver) =
        start(launch, None, SessionSetup::default()).expect("spawn fake agent");
    let driver = run(driver);
    assert!(ready(&outputs).agent.can_steer);
    let message = |text: &str| {
        let text = text.to_string();
        vec![Message {
            text,
            files: vec![],
        }]
    };
    // What comes back until `stop`: how the messages went, and what was said.
    type Went = (Vec<u64>, Steered);
    let watch = |stop: &dyn Fn(&[Went], &str, bool) -> bool| {
        let (mut went, mut said, mut ended) = (Vec::new(), String::new(), false);
        while !stop(&went, &said, ended) {
            match futures::executor::block_on(outputs.recv()).expect("agent output") {
                AgentOutput::Steered { ids, outcome } => {
                    assert!(!ended, "always before the turn's end");
                    went.push((ids, outcome));
                }
                AgentOutput::Events(events) => {
                    for event in events {
                        match event {
                            ThreadEvent::AgentMessageChunk { text, .. } => said.push_str(&text),
                            ThreadEvent::TurnEnded { .. } => ended = true,
                            _ => {}
                        }
                    }
                }
                other => panic!("unexpected {other:?}"),
            }
        }
        went
    };

    handle.prompt(1, "slow please");
    watch(&|_, said, _| said.contains("tick"));
    handle.steer(vec![7, 8], message("and the tests"));
    let went = watch(&|_, said, _| said.contains("On it: and the tests"));
    assert_eq!(went, [(vec![7, 8], Steered::Joined)]);
    // One it won't take is given back, with why.
    handle.steer(vec![9], message("refuse this"));
    let went = watch(&|went, _, _| !went.is_empty());
    assert!(
        matches!(&went[..], [(ids, Steered::Refused(why))] if ids == &[9] && !why.is_empty()),
        "{went:?}"
    );
    // Sent as the turn stops: taken or not, that's known before its end.
    handle.cancel();
    handle.steer(vec![10], message("too late?"));
    let went = watch(&|_, _, ended| ended);
    assert!(went.len() <= 1, "{went:?}");
    // With no turn there's nothing to join.
    handle.steer(vec![11], message("hello?"));
    let mut went = watch(&|went, _, _| went.iter().any(|(ids, _)| ids == &[11]));
    assert_eq!(went.pop(), Some((vec![11], Steered::NoTurn)));

    handle.shutdown();
    driver.join().unwrap();
}

#[test]
fn config_option_changes_round_trip() {
    let (handle, outputs, driver) =
        start(launch(), None, SessionSetup::default()).expect("spawn fake agent");
    let driver = run(driver);
    ready(&outputs);

    handle.send(helm_acp::AgentCommand::SetConfig {
        option_id: "model".into(),
        value: "smart".into(),
        shown: None,
    });
    let mut transcript = Transcript::new();
    futures::executor::block_on(drive(
        &outputs,
        &mut transcript,
        |_| {},
        |event| matches!(event, ThreadEvent::ConfigOptions { .. }),
    ));
    let ConfigKind::Select { current, .. } = &transcript.config[0].kind else {
        panic!("select option");
    };
    assert_eq!(current, "smart");

    handle.shutdown();
    driver.join().unwrap();
}

#[test]
fn a_setting_changed_during_a_turn_is_taken_during_it() {
    let (handle, outputs, driver) = start(
        launch_with(&[("FAKE_ACP_OPTIONS", "full")]),
        None,
        SessionSetup::default(),
    )
    .expect("spawn fake agent");
    let driver = run(driver);
    ready(&outputs);
    handle.prompt(1, "slow");
    for (option_id, value) in [("model", "smart"), ("mode", "plan")] {
        handle.send(AgentCommand::SetConfig {
            option_id: option_id.into(),
            value: value.into(),
            shown: None,
        });
    }
    let mut transcript = Transcript::new();
    let mut changed_after_the_end = None;
    let on = |transcript: &Transcript, id: &str, value: &str| {
        let mut options = transcript.config.iter();
        options.any(|option| option.id == id && option.current_value() == Some(value))
    };
    while changed_after_the_end.is_none() {
        let Ok(AgentOutput::Events(events)) = futures::executor::block_on(outputs.recv()) else {
            continue;
        };
        for event in events {
            transcript.apply(&event);
            let ended = matches!(event, ThreadEvent::TurnEnded { .. });
            if on(&transcript, "mode", "plan") || ended {
                changed_after_the_end = Some(ended);
                break;
            }
        }
    }
    assert_eq!(changed_after_the_end, Some(false));
    // In the order they were made: only the smart model has that mode.
    assert!(on(&transcript, "model", "smart"));

    handle.shutdown();
    driver.join().unwrap();
}

#[test]
fn an_agent_that_lists_its_models_the_old_way_has_a_model_setting() {
    let legacy = || AgentLaunch {
        program: env!("CARGO_BIN_EXE_legacy-acp-agent").into(),
        ..launch()
    };
    for resume in [None, Some("legacy".to_string())] {
        let (handle, outputs, driver) =
            start(legacy(), resume, SessionSetup::default()).expect("spawn the agent");
        let driver = run(driver);
        let config = loop {
            match futures::executor::block_on(outputs.recv()).expect("agent output") {
                AgentOutput::Ready(ready) => break ready.config,
                AgentOutput::Failed { message, .. } => panic!("{message}"),
                _ => {}
            }
        };
        let model = helm_core::model_setting(&config).expect("a model setting");
        assert_eq!(model.current_value(), Some("auto"));
        assert_eq!(model.choices()[1].name, "Flash");
        let (mode, asks) = helm_core::board::asking_mode(&config).expect("a mode that asks");
        assert_eq!(asks, "default");
        assert!(helm_core::board::auto_mode(&config).is_none());

        for (option, value) in [(model, "flash"), (mode, "autoEdit")] {
            handle.send(AgentCommand::SetConfig {
                option_id: option.id.clone(),
                value: value.into(),
                shown: None,
            });
        }
        handle.prompt(1, "which?");
        let mut transcript = Transcript::new();
        transcript.config = config.clone();
        futures::executor::block_on(drive(
            &outputs,
            &mut transcript,
            |_| {},
            |event| matches!(event, ThreadEvent::TurnEnded { .. }),
        ));
        let said = transcript.items().iter().find_map(|item| match item {
            helm_core::Item::Agent { text, .. } => Some(text.clone()),
            _ => None,
        });
        assert_eq!(said.as_deref(), Some("flash in autoEdit"));
        let shown = helm_core::model_setting(&transcript.config).unwrap();
        assert_eq!(shown.current_value(), Some("flash"));

        // There's nothing to learn from trying each of them.
        let learned = futures::executor::block_on(learn_models(&handle, &outputs, &config));
        assert!(learned.commands.is_none());
        handle.shutdown();
        driver.join().unwrap();
    }
}

#[test]
fn learns_each_models_reasoning_levels_and_keeps_the_first_as_offered() {
    let (handle, outputs, driver) = start(
        launch_with(&[("FAKE_ACP_OPTIONS", "full"), ("FAKE_ACP_COMMANDS", "1")]),
        None,
        SessionSetup::default(),
    )
    .expect("spawn fake agent");
    let driver = run(driver);
    // They're listed as the session opens: before it's ready, or after.
    let mut commands = None;
    let offered = loop {
        match futures::executor::block_on(outputs.recv()).expect("agent output") {
            AgentOutput::Ready(ready) => break ready.config,
            AgentOutput::Events(events) => {
                commands = helm_acp::offered_commands(&events).map(<[_]>::to_vec);
            }
            other => panic!("expected ready, got {other:?}"),
        }
    };

    let learned = futures::executor::block_on(learn_models(&handle, &outputs, &offered));
    let commands = learned.commands.or(commands).expect("its slash commands");
    assert_eq!(commands[0].name, "review");
    let learned = learned.models;
    let levels = |model: &str| -> Vec<String> {
        let options = helm_core::settings_for_model(&offered, &learned, model).expect(model);
        helm_core::reasoning_setting(&options)
            .expect("an effort setting")
            .choices()
            .iter()
            .map(|choice| choice.value.clone())
            .collect()
    };
    assert_eq!(levels("fast"), ["low", "medium", "high"]);
    assert_eq!(levels("smart"), ["low", "medium", "high", "max"]);
    // The first model is kept as the new session offered it, not as it
    // would come back after the others.
    assert_eq!(
        helm_core::settings_for_model(&offered, &learned, "fast").as_deref(),
        Some(offered.as_slice())
    );

    handle.shutdown();
    driver.join().unwrap();
}

/// Sends `command` and gathers what comes back until a note arrives, or the
/// agent's settings when `settings` says they're the answer.
fn answer(
    handle: &AgentHandle,
    outputs: &async_channel::Receiver<AgentOutput>,
    command: AgentCommand,
    settings: bool,
) -> Vec<ThreadEvent> {
    handle.send(command);
    let mut events = Vec::new();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while std::time::Instant::now() < deadline {
        if let Ok(AgentOutput::Events(batch)) = futures::executor::block_on(outputs.recv()) {
            let done = batch.iter().any(|event| match event {
                ThreadEvent::Notice { .. } => true,
                ThreadEvent::ConfigOptions { .. } => settings,
                _ => false,
            });
            events.extend(batch);
            if done {
                return events;
            }
        }
    }
    panic!("no answer: {events:?}");
}

fn notes(events: &[ThreadEvent]) -> Vec<&str> {
    events
        .iter()
        .filter_map(|event| match event {
            ThreadEvent::Notice { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

#[test]
fn choices_the_agent_doesnt_offer_or_take_are_explained() {
    let (handle, outputs, driver) = start(
        launch_with(&[("FAKE_ACP_OPTIONS", "full")]),
        None,
        SessionSetup::default(),
    )
    .expect("spawn fake agent");
    let driver = run(driver);
    let offered = ready(&outputs).config;
    let mut shown = offered
        .iter()
        .find(|option| option.id == "mode")
        .expect("a mode setting")
        .clone();
    // As an older version showed it: with a YOLO mode, under another id.
    if let ConfigKind::Select { choices, .. } = &mut shown.kind {
        choices.push(helm_core::ConfigChoice {
            value: "yolo".into(),
            name: "YOLO".into(),
            description: None,
            group: None,
        });
    }
    shown.id = "approval_mode".into();

    // Not sent: the agent doesn't offer it. Its settings come back as they are.
    let events = answer(
        &handle,
        &outputs,
        AgentCommand::SetConfig {
            option_id: "approval_mode".into(),
            value: "yolo".into(),
            shown: Some(shown.clone()),
        },
        false,
    );
    assert_eq!(
        notes(&events),
        ["Mode: the agent doesn't offer YOLO now, so it stays on Auto."]
    );
    assert!(events.iter().any(
        |event| matches!(event, ThreadEvent::ConfigOptions { options } if options == &offered)
    ));

    // Found under its new id, offered, and taken.
    let events = answer(
        &handle,
        &outputs,
        AgentCommand::SetConfig {
            option_id: "approval_mode".into(),
            value: "default".into(),
            shown: Some(shown.clone()),
        },
        true,
    );
    assert!(notes(&events).is_empty(), "{events:?}");
    let mut transcript = Transcript::new();
    for event in &events {
        transcript.apply(event);
    }
    let mode = transcript.config.iter().find(|option| option.id == "mode");
    assert_eq!(mode.and_then(ConfigOption::current_value), Some("default"));

    // Offered, but the fast model stays out of Plan mode without a word.
    let events = answer(
        &handle,
        &outputs,
        AgentCommand::SetConfig {
            option_id: "mode".into(),
            value: "plan".into(),
            shown: None,
        },
        false,
    );
    assert_eq!(
        notes(&events),
        ["Mode: the agent set Default instead of Plan."]
    );

    handle.shutdown();
    driver.join().unwrap();
}

#[test]
fn crash_mid_turn_reports_exit() {
    let (handle, outputs, driver) =
        start(launch(), None, SessionSetup::default()).expect("spawn fake agent");
    let driver = run(driver);
    ready(&outputs);

    handle.prompt(1, "crash now");
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        assert!(std::time::Instant::now() < deadline, "no exit reported");
        match futures::executor::block_on(outputs.recv()) {
            Ok(AgentOutput::Exited { .. } | AgentOutput::Failed { .. }) => break,
            Ok(_) => continue,
            Err(_) => panic!("channel closed without exit"),
        }
    }
    driver.join().unwrap();
}

#[test]
fn agent_stderr_is_kept_in_its_log() {
    let dir = std::env::temp_dir().join(format!("helm-agent-log-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let path = dir.join("agents").join("thread.log");
    let mut launch = launch();
    launch.stderr_log = Some(path.clone());
    let (handle, outputs, driver) =
        start(launch, None, SessionSetup::default()).expect("spawn fake agent");
    let driver = run(driver);
    ready(&outputs);

    handle.prompt(1, "crash now");
    while let Ok(output) = futures::executor::block_on(outputs.recv()) {
        if matches!(
            output,
            AgentOutput::Exited { .. } | AgentOutput::Failed { .. }
        ) {
            break;
        }
    }
    driver.join().unwrap();

    // The exit is written once the agent's stderr has been read to the end.
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let log = loop {
        let log = std::fs::read_to_string(&path).unwrap_or_default();
        if log.contains(" ended (") || std::time::Instant::now() > deadline {
            break log;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let lines: Vec<&str> = log.lines().collect();
    assert_eq!(lines.len(), 3, "{log}");
    assert!(lines[0].starts_with("--- 20"), "{log}");
    assert!(lines[0].contains(" started: "), "{log}");
    assert!(lines[0].contains("fake-acp-agent"), "{log}");
    assert!(
        lines[1].ends_with("Z fake-acp-agent: crashing on purpose"),
        "{log}"
    );
    assert!(lines[2].ends_with(" ended (exit status: 3)"), "{log}");
    std::fs::remove_dir_all(&dir).unwrap();
}

fn launch_with(env: &[(&str, &str)]) -> AgentLaunch {
    let mut launch = launch();
    launch
        .env
        .extend(env.iter().map(|(k, v)| (k.to_string(), v.to_string())));
    launch
}

/// Reads outputs up to `Ready`, failing if any events arrive first.
fn ready_without_events(outputs: &async_channel::Receiver<AgentOutput>) -> helm_acp::SessionReady {
    match futures::executor::block_on(outputs.recv()).expect("output") {
        AgentOutput::Ready(ready) => ready,
        AgentOutput::Events(events) => panic!("replayed events leaked: {events:?}"),
        other => panic!("unexpected output before ready: {other:?}"),
    }
}

#[test]
fn resume_uses_session_load_and_hides_the_replay() {
    let (handle, outputs, driver) = start(
        launch(),
        Some("fake-session-1".into()),
        SessionSetup::default(),
    )
    .expect("spawn fake agent");
    let driver = run(driver);
    let ready = ready_without_events(&outputs);
    assert_eq!(ready.origin, SessionOrigin::Loaded);
    assert_eq!(ready.session_id, "fake-session-1");
    let ConfigKind::Select { current, .. } = &ready.config[0].kind else {
        panic!("select option");
    };
    assert_eq!(current, "smart");

    // The session keeps working after the load.
    handle.prompt(2, "plain after resume");
    let mut transcript = Transcript::new();
    futures::executor::block_on(drive(&outputs, &mut transcript, |_| {}, turn_ended));
    assert_eq!(
        transcript.last_agent_text(),
        Some("You said: plain after resume")
    );
    handle.shutdown();
    driver.join().unwrap();
}

#[test]
fn resume_prefers_session_resume_when_offered() {
    let (handle, outputs, driver) = start(
        launch_with(&[("FAKE_ACP_RESUME", "1")]),
        Some("fake-session-1".into()),
        SessionSetup::default(),
    )
    .expect("spawn fake agent");
    let driver = run(driver);
    let ready = ready_without_events(&outputs);
    assert_eq!(ready.origin, SessionOrigin::Resumed);
    handle.shutdown();
    driver.join().unwrap();
}

#[test]
fn resume_falls_back_to_a_new_session() {
    let (handle, outputs, driver) = start(
        launch_with(&[("FAKE_ACP_NO_LOAD", "1")]),
        Some("fake-session-1".into()),
        SessionSetup::default(),
    )
    .expect("spawn fake agent");
    let driver = run(driver);
    let ready = ready_without_events(&outputs);
    assert_eq!(ready.origin, SessionOrigin::New);
    handle.shutdown();
    driver.join().unwrap();
}

#[test]
fn sign_in_is_requested_and_then_the_session_starts() {
    let (handle, outputs, driver) = start(
        launch_with(&[("FAKE_ACP_AUTH", "1")]),
        None,
        SessionSetup::default(),
    )
    .expect("spawn fake agent");
    let driver = run(driver);

    let methods = match futures::executor::block_on(outputs.recv()).expect("output") {
        AgentOutput::NeedsAuth { methods, error } => {
            assert!(error.is_none());
            methods
        }
        other => panic!("expected a sign-in request, got {other:?}"),
    };
    assert_eq!(methods.len(), 1);
    assert_eq!(methods[0].id, "fake-login");
    assert!(!methods[0].in_terminal);

    // A wrong method is reported and asked again.
    handle.send(AgentCommand::Authenticate {
        method_id: "nope".into(),
    });
    match futures::executor::block_on(outputs.recv()).expect("output") {
        AgentOutput::NeedsAuth { error, .. } => assert!(error.is_some()),
        other => panic!("expected a retry, got {other:?}"),
    }

    // A prompt sent while signing in waits for the session.
    handle.prompt(1, "plain queued while signing in");
    handle.send(AgentCommand::Authenticate {
        method_id: "fake-login".into(),
    });
    match futures::executor::block_on(outputs.recv()).expect("output") {
        AgentOutput::Ready(ready) => assert_eq!(ready.origin, SessionOrigin::New),
        other => panic!("expected ready, got {other:?}"),
    }
    let mut transcript = Transcript::new();
    futures::executor::block_on(drive(&outputs, &mut transcript, |_| {}, turn_ended));
    assert_eq!(
        transcript.last_agent_text(),
        Some("You said: plain queued while signing in")
    );
    handle.shutdown();
    driver.join().unwrap();
}

#[test]
fn session_setup_reaches_the_agent() {
    let setup = SessionSetup {
        mcp_servers: vec![McpServerSpec {
            name: "helm".into(),
            command: "/bin/false".into(),
            args: vec![],
            env: vec![],
        }],
        system_prompt: Some("You are ada.\nMore lines.".into()),
        ..SessionSetup::default()
    };
    for (supported, expected) in [
        (true, "mcp: helm; system prompt: You are ada."),
        (false, "mcp: helm; system prompt: none"),
    ] {
        let env: &[(&str, &str)] = if supported {
            &[("FAKE_ACP_SYSTEM_PROMPT", "1")]
        } else {
            &[]
        };
        let (handle, outputs, driver) =
            start(launch_with(env), None, setup.clone()).expect("spawn fake agent");
        let driver = run(driver);
        assert_eq!(ready(&outputs).system_prompt_applied, supported);
        handle.prompt(1, "show setup");
        let mut transcript = Transcript::new();
        futures::executor::block_on(drive(&outputs, &mut transcript, |_| {}, turn_ended));
        assert_eq!(transcript.last_agent_text(), Some(expected));
        handle.shutdown();
        driver.join().unwrap();
    }
}

#[test]
fn api_key_sign_in_reads_the_key_from_the_environment() {
    // Without a key, the method is offered but refused.
    let (handle, outputs, driver) = start(
        launch_with(&[("FAKE_ACP_AUTH", "key"), ("OPENAI_API_KEY", "")]),
        None,
        SessionSetup::default(),
    )
    .expect("spawn fake agent");
    let driver = run(driver);
    let methods = match futures::executor::block_on(outputs.recv()).unwrap() {
        AgentOutput::NeedsAuth { methods, .. } => methods,
        other => panic!("expected a sign-in request, got {other:?}"),
    };
    assert_eq!(methods[0].id, "api-key");
    assert_eq!(methods[0].api_key_provider.as_deref(), Some("openai"));
    handle.send(AgentCommand::Authenticate {
        method_id: "api-key".into(),
    });
    assert!(matches!(
        futures::executor::block_on(outputs.recv()).unwrap(),
        AgentOutput::NeedsAuth { error: Some(_), .. }
    ));
    handle.shutdown();
    driver.join().unwrap();

    // With a key in its environment, the same method signs in.
    let (handle, outputs, driver) = start(
        launch_with(&[("FAKE_ACP_AUTH", "key"), ("OPENAI_API_KEY", "sk-test")]),
        None,
        SessionSetup::default(),
    )
    .expect("spawn fake agent");
    let driver = run(driver);
    assert!(matches!(
        futures::executor::block_on(outputs.recv()).unwrap(),
        AgentOutput::NeedsAuth { .. }
    ));
    handle.send(AgentCommand::Authenticate {
        method_id: "api-key".into(),
    });
    assert_eq!(ready(&outputs).agent.auth_methods[0].id, "api-key");
    handle.shutdown();
    driver.join().unwrap();

    // A key the user saved in Helm is used without asking.
    let (handle, outputs, driver) = start(
        launch_with(&[("FAKE_ACP_AUTH", "key"), ("OPENAI_API_KEY", "sk-test")]),
        None,
        SessionSetup {
            api_keys: vec!["OPENAI_API_KEY".into()],
            ..SessionSetup::default()
        },
    )
    .expect("spawn fake agent");
    let driver = run(driver);
    assert_eq!(ready(&outputs).agent.auth_methods[0].id, "api-key");
    handle.shutdown();
    driver.join().unwrap();
}

#[test]
fn a_turn_can_end_needing_sign_in_without_any_method() {
    let place = tempfile_dir();
    let marker = place.join("signed-in");
    let mode = format!("file:{}", marker.display());
    let (handle, outputs, driver) = start(
        launch_with(&[("FAKE_ACP_AUTH", mode.as_str())]),
        None,
        SessionSetup::default(),
    )
    .expect("spawn fake agent");
    let driver = run(driver);
    let ready = ready(&outputs);
    assert!(
        ready.agent.auth_methods.is_empty(),
        "like Claude Code: no ACP sign-in method"
    );
    handle.prompt(1, "plain hello");
    let mut transcript = Transcript::new();
    let mut stop = None;
    futures::executor::block_on(drive(
        &outputs,
        &mut transcript,
        |_| {},
        |event| {
            if let ThreadEvent::TurnEnded { stop_reason, .. } = event {
                stop = Some(stop_reason.clone());
                true
            } else {
                false
            }
        },
    ));
    assert_eq!(stop, Some(StopReason::AuthRequired));
    // The client hears that sign-in is needed, with no way to do it over ACP.
    match futures::executor::block_on(outputs.recv()).unwrap() {
        AgentOutput::NeedsAuth { methods, error } => {
            assert!(methods.is_empty() && error.is_none());
        }
        other => panic!("expected a sign-in request, got {other:?}"),
    }

    // Once the user signs in outside the session, the next prompt works.
    std::fs::write(&marker, "").unwrap();
    handle.prompt(2, "plain again");
    futures::executor::block_on(drive(&outputs, &mut transcript, |_| {}, turn_ended));
    assert_eq!(transcript.last_agent_text(), Some("You said: plain again"));
    handle.shutdown();
    driver.join().unwrap();
    let _ = std::fs::remove_dir_all(place);
}

#[test]
fn sign_out_asks_the_agent_to_log_out() {
    let place = tempfile_dir();
    let marker = place.join("signed-in");
    std::fs::write(&marker, "").unwrap();
    let mode = format!("file:{}", marker.display());
    let env = [("FAKE_ACP_AUTH", mode.as_str()), ("FAKE_ACP_LOGOUT", "1")];

    // A session says the agent can sign out.
    let (handle, outputs, driver) =
        start(launch_with(&env), None, SessionSetup::default()).expect("spawn fake agent");
    let driver = run(driver);
    assert!(ready(&outputs).agent.can_sign_out);
    handle.shutdown();
    driver.join().unwrap();

    let signed_out =
        futures::executor::block_on(sign_out(launch_with(&env)).expect("spawn fake agent"));
    assert_eq!(signed_out, Ok(SignOut::Done));
    assert!(!marker.exists(), "the agent forgot the sign-in");

    // The next session needs sign-in again.
    let (handle, outputs, driver) =
        start(launch_with(&env), None, SessionSetup::default()).expect("spawn fake agent");
    let driver = run(driver);
    ready(&outputs);
    handle.prompt(1, "plain hello");
    let mut transcript = Transcript::new();
    let mut stop = None;
    futures::executor::block_on(drive(
        &outputs,
        &mut transcript,
        |_| {},
        |event| {
            if let ThreadEvent::TurnEnded { stop_reason, .. } = event {
                stop = Some(stop_reason.clone());
                true
            } else {
                false
            }
        },
    ));
    assert_eq!(stop, Some(StopReason::AuthRequired));
    handle.shutdown();
    driver.join().unwrap();
    let _ = std::fs::remove_dir_all(place);
}

#[test]
fn sign_out_needs_an_agent_that_offers_it() {
    let (handle, outputs, driver) =
        start(launch(), None, SessionSetup::default()).expect("spawn fake agent");
    let driver = run(driver);
    assert!(!ready(&outputs).agent.can_sign_out);
    handle.shutdown();
    driver.join().unwrap();

    let signed_out = futures::executor::block_on(sign_out(launch()).expect("spawn fake agent"));
    assert_eq!(signed_out, Ok(SignOut::Unsupported));
}

fn tempfile_dir() -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "helm-acp-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

mod swarm {
    use std::sync::{Arc, Mutex};

    use helm_core::swarm::{
        Swarm, SwarmAgent, SwarmKind, SwarmRole, TaskStatus, ToolReply, delivery_prompt,
    };
    use helm_core::{ProjectId, ThreadId};
    use helm_mcp::{Backend, Caller, Hub, Member};
    use serde_json::Value;

    use super::*;

    struct SwarmBackend(Mutex<Swarm>);

    impl Backend for SwarmBackend {
        fn call(&self, caller: &Caller, tool: &str, arguments: Value) -> ToolReply {
            self.0
                .lock()
                .unwrap()
                .call_tool(&caller.member.as_ref().unwrap().handle, tool, &arguments, 0)
                .0
        }
    }

    fn setup_for(hub: &Hub, swarm: &Swarm, handle: &str) -> SessionSetup {
        let agent = swarm.agent(handle).unwrap();
        let token = hub
            .register(Caller {
                thread: agent.thread,
                agent: "Fake agent".into(),
                arch: None,
                member: Some(Member {
                    swarm: swarm.id,
                    handle: handle.into(),
                    role: agent.role,
                }),
                issue: None,
                cto: None,
            })
            .unwrap();
        SessionSetup {
            mcp_servers: vec![McpServerSpec {
                name: "helm".into(),
                command: env!("CARGO_BIN_EXE_test-mcp-bridge").into(),
                args: vec![],
                env: vec![
                    (helm_mcp::SOCKET_ENV.into(), hub.socket().into()),
                    (helm_mcp::TOKEN_ENV.into(), token),
                ],
            }],
            system_prompt: Some(swarm.briefing(handle)),
            ..SessionSetup::default()
        }
    }

    /// Runs one turn of a fake agent in the swarm, allowing every request.
    fn turn(setup: SessionSetup, prompt: String) -> Transcript {
        let (handle, outputs, driver) = start(launch(), None, setup).expect("spawn fake agent");
        let driver = run(driver);
        ready(&outputs);
        handle.prompt(1, prompt);
        let mut transcript = Transcript::new();
        futures::executor::block_on(drive(
            &outputs,
            &mut transcript,
            |pending| pending.respond(Some("allow".into())),
            turn_ended,
        ));
        handle.shutdown();
        driver.join().unwrap();
        transcript
    }

    #[test]
    fn fake_agents_work_a_board_through_the_real_bridge() {
        let mut swarm = Swarm::new(
            ProjectId::new(),
            SwarmKind::Mesh,
            "Parser",
            "Write a parser",
            0,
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
        let backend = Arc::new(SwarmBackend(Mutex::new(swarm.clone())));
        let hub = Hub::start(backend.clone()).unwrap();

        let ada = turn(setup_for(&hub, &swarm, "ada"), swarm.kickoff());
        assert!(
            ada.last_agent_text().unwrap().contains("parser is done"),
            "{:?}",
            ada.last_agent_text()
        );
        {
            let swarm = backend.0.lock().unwrap();
            assert_eq!(swarm.board.tasks.len(), 3);
            assert_eq!(swarm.board.tasks[0].status, TaskStatus::Done);
            assert_eq!(swarm.board.tasks[0].owner.as_deref(), Some("ada"));
            assert_eq!(
                swarm.mail.pending_count("bo"),
                1,
                "ada's broadcast waits for bo"
            );
        }

        // Helm tells idle bo what's ready and delivers its mail in one turn.
        let prompt = {
            let mut swarm = backend.0.lock().unwrap();
            swarm.nudge_idle(&["bo".to_string()], 1);
            let mail = swarm.mail.take_for("bo");
            assert_eq!(mail.len(), 2);
            delivery_prompt(&mail)
        };
        let bo = turn(setup_for(&hub, &swarm, "bo"), prompt);
        assert_eq!(bo.last_agent_text(), Some("T2 is done."));
        let swarm = backend.0.lock().unwrap();
        assert_eq!(swarm.board.get(2).unwrap().status, TaskStatus::Done);
        assert_eq!(swarm.board.get(2).unwrap().owner.as_deref(), Some("bo"));
        // bo set a status line while working; finishing the task cleared it.
        assert_eq!(swarm.agent("bo").unwrap().summary, None);
        assert_eq!(
            swarm.board.get(2).unwrap().summary.as_deref(),
            Some("Finished T2; tests pass.")
        );
        hub.shutdown();
    }

    #[test]
    fn a_fake_lead_plans_and_a_fake_worker_hands_in_its_task() {
        use helm_core::swarm::{AgentPhase, MessageKind};
        let mut swarm = Swarm::new(
            ProjectId::new(),
            SwarmKind::Orchestrated,
            "Parser",
            "Write a parser and document it",
            0,
        );
        swarm
            .add_agent(SwarmAgent {
                handle: "ada".into(),
                role: SwarmRole::Lead,
                thread: ThreadId::new(),
                harness: "fake".into(),
                model: None,
                reasoning: None,
                summary: None,
                worktree: None,
                branch: None,
                phase: AgentPhase::Active,
                brief: None,
            })
            .unwrap();
        let backend = Arc::new(SwarmBackend(Mutex::new(swarm.clone())));
        let hub = Hub::start(backend.clone()).unwrap();

        let lead = turn(setup_for(&hub, &swarm, "ada"), swarm.kickoff());
        assert_eq!(
            lead.last_agent_text(),
            Some("Two workers are on it. I'll review each as it finishes.")
        );
        let (brief, current) = {
            let swarm = backend.0.lock().unwrap();
            assert_eq!(swarm.board.tasks.len(), 2);
            let workers: Vec<&str> = swarm
                .workers()
                .map(|worker| worker.handle.as_str())
                .collect();
            assert_eq!(workers, vec!["bo", "cy"]);
            assert_eq!(swarm.board.get(1).unwrap().owner.as_deref(), Some("bo"));
            (swarm.worker_brief("bo").unwrap(), swarm.clone())
        };

        let worker = turn(setup_for(&hub, &current, "bo"), brief);
        assert_eq!(worker.last_agent_text(), Some("T1 is ready for review."));
        let swarm = backend.0.lock().unwrap();
        assert_eq!(swarm.board.get(1).unwrap().status, TaskStatus::Review);
        let report = &swarm.mail.pending_for("ada")[0];
        assert_eq!(report.kind, MessageKind::Completion);
        assert!(report.body.contains("@bo finished T1"));
        hub.shutdown();
    }

    /// A solo agent in a tracked repository, as the app answers it.
    struct ArchBackend;

    impl Backend for ArchBackend {
        fn call(&self, caller: &Caller, tool: &str, arguments: Value) -> ToolReply {
            let home = caller.arch.as_deref().unwrap();
            helm_arch::call(home, &caller.agent, tool, &arguments).reply
        }
    }

    #[test]
    fn a_fake_agent_maps_a_repository_through_the_real_bridge() {
        let dir = tempfile::tempdir().unwrap();
        helm_arch::start(dir.path()).unwrap();
        let hub = Hub::start(Arc::new(ArchBackend)).unwrap();
        let token = hub
            .register(Caller {
                thread: ThreadId::new(),
                agent: "Fake agent".into(),
                arch: Some(dir.path().to_path_buf()),
                member: None,
                issue: None,
                cto: None,
            })
            .unwrap();
        let setup = SessionSetup {
            mcp_servers: vec![McpServerSpec {
                name: "helm".into(),
                command: env!("CARGO_BIN_EXE_test-mcp-bridge").into(),
                args: vec![],
                env: vec![
                    (helm_mcp::SOCKET_ENV.into(), hub.socket().into()),
                    (helm_mcp::TOKEN_ENV.into(), token),
                ],
            }],
            system_prompt: Some(helm_core::arch::BRIEFING.into()),
            ..SessionSetup::default()
        };
        // Helm's own prompt for it is one the fake agent knows.
        let mapped = turn(setup, helm_core::arch::MAP_PROMPT.into());
        assert_eq!(
            mapped.last_agent_text(),
            Some(
                "I mapped nine parts and two flows, made three diagrams, and noted two decisions."
            )
        );
        let loaded = helm_arch::load(dir.path()).unwrap();
        assert_eq!(loaded.map.components.len(), 9);
        assert_eq!(loaded.map.flows.len(), 2);
        assert_eq!(loaded.map.decisions.len(), 2);
        assert_eq!(loaded.map.diagrams.len(), 3);
        assert!(loaded.map.problems().is_empty());
        assert!(
            loaded
                .map
                .decisions
                .values()
                .all(|decision| decision.agent == "Fake agent")
        );
        hub.shutdown();
    }
}
