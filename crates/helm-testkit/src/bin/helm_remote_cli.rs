//! A paired phone without the phone, to try remote access from a terminal:
//!
//! ```text
//! HELM_DEV_REMOTE=/tmp/code HELM_SECRETS_IN_MEMORY=1 HELM_HARNESS=fake \
//!     cargo run --features helm-app/dev-tools
//! printf 'new Fix it\nwait ask\nallow\nwait quiet\nshow\n' | helm-remote-cli /tmp/code
//! ```
//!
//! With `HELM_REMOTE_FAR=1` it leaves out the computer's own addresses, as if
//! it were on another network: the relay has to bring them together.
//!
//! Its argument is a pairing code, or a file that has one (waited for). Then
//! each line of its input is a command; the first that fails ends it with an
//! error, unless the line starts with `!`, which means it has to fail.

use std::io::BufRead as _;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::executor::block_on;
use helm_remote::crypto::software::SoftwareKeys;
use helm_remote::proto::Ticket;
use helm_remote_client::*;

/// How long `wait` waits.
const WAIT: Duration = Duration::from_secs(30);

struct Keys(SoftwareKeys);

impl Signer for Keys {
    fn sign(&self, message: Vec<u8>, reason: String) -> Result<Signatures, SignerError> {
        println!("  (Face ID: {reason})");
        let (p256, mldsa) = self.0.sign(&message);
        Ok(Signatures {
            p256: p256.0,
            mldsa: mldsa.0,
        })
    }
}

struct Listener(Mutex<mpsc::Sender<Changed>>);

impl ClientListener for Listener {
    fn changed(&self, what: Changed) {
        let _ = self.0.lock().unwrap().send(what);
    }
}

struct Digits;

impl PairingListener for Digits {
    fn confirm(&self, digits: String) {
        println!("Confirm on the computer: {digits}");
    }
}

fn main() {
    let Some(code) = std::env::args().nth(1) else {
        eprintln!("usage: helm-remote-cli <pairing code, or a file with one>");
        std::process::exit(2);
    };
    if let Err(error) = run(&code) {
        eprintln!("error: {error}");
        std::process::exit(1);
    }
}

fn run(code: &str) -> Result<(), String> {
    let mut code = read_code(code)?;
    if std::env::var("HELM_REMOTE_FAR").is_ok_and(|value| value == "1") {
        let mut ticket = Ticket::decode(&code).map_err(|error| error.to_string())?;
        ticket.address.direct.clear();
        code = ticket.encode();
    }
    let keys = SoftwareKeys::generate();
    let public = keys.public();
    let identity = new_identity();
    let computer = block_on(pair(
        identity.clone(),
        code,
        "Test phone".into(),
        public.p256().to_vec(),
        public.mldsa().to_vec(),
        Arc::new(Digits),
    ))
    .map_err(|error| error.to_string())?;
    println!("Paired with {}", computer.name);

    let (changes, changed) = mpsc::channel();
    let client = HelmClient::new(
        identity,
        computer.record,
        Arc::new(Keys(keys)),
        Arc::new(Listener(Mutex::new(changes))),
    )
    .map_err(|error| error.to_string())?;
    client.start();
    let mut phone = Phone {
        client,
        changed,
        thread: None,
        review: None,
    };
    phone.wait("the lists", |phone| {
        matches!(phone.client.link(), Link::Online { .. })
            && !phone.client.lists().projects.is_empty()
    })?;
    for line in std::io::stdin().lock().lines() {
        let line = line.map_err(|error| error.to_string())?;
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        println!("> {line}");
        match line.strip_prefix('!') {
            None => phone.command(line)?,
            Some(line) => match phone.command(line.trim()) {
                Ok(()) => return Err(format!("“{line}” worked, and shouldn't have")),
                Err(error) => println!("  refused: {error}"),
            },
        }
    }
    phone.client.stop();
    // Long enough to say goodbye.
    std::thread::sleep(Duration::from_millis(200));
    Ok(())
}

fn number(text: &str) -> Result<u32, String> {
    text.trim_start_matches('T')
        .parse()
        .map_err(|_| "which issue?".into())
}

fn read_code(argument: &str) -> Result<String, String> {
    if argument.starts_with("HELM") {
        return Ok(argument.to_string());
    }
    let start = Instant::now();
    loop {
        match std::fs::read_to_string(argument) {
            Ok(code) if !code.trim().is_empty() => return Ok(code),
            _ if start.elapsed() > WAIT => return Err(format!("{argument} has no code")),
            _ => std::thread::sleep(Duration::from_millis(100)),
        }
    }
}

struct Phone {
    client: Arc<HelmClient>,
    changed: mpsc::Receiver<Changed>,
    /// The open thread.
    thread: Option<String>,
    /// The merge that was looked over last.
    review: Option<Review>,
}

impl Phone {
    fn command(&mut self, line: &str) -> Result<(), String> {
        let (word, rest) = line.split_once(' ').unwrap_or((line, ""));
        let rest = rest.trim();
        match word {
            "lists" => self.show_lists(),
            "open" => {
                let thread = self
                    .client
                    .lists()
                    .threads
                    .into_iter()
                    .find(|thread| thread.id == rest || thread.title.contains(rest))
                    .ok_or("no such thread")?;
                self.open(thread.id);
            }
            "new" => {
                let thread = text(self.client.new_thread(
                    self.project()?,
                    self.agent()?,
                    rest.into(),
                ))?;
                self.open(thread);
            }
            "swarm" | "peers" => {
                let led = word == "swarm";
                let agent = self.agent()?;
                let thread = text(self.client.new_swarm(SwarmForm {
                    project: self.project()?,
                    goal: rest.into(),
                    led,
                    agents: vec![agent; if led { 1 } else { 2 }],
                    workers: None,
                    max_workers: 2,
                    ask_before_merge: true,
                }))?;
                self.open(thread);
            }
            "send" => text(self.client.send(self.thread()?, rest.into()))?,
            "stop" => text(self.client.stop_turn(self.thread()?))?,
            "read" => self.client.mark_read(self.thread()?),
            "show" => self.show_thread()?,
            "allow" | "reject" => self.answer(word == "allow")?,
            // Answers an earlier run's request, or one that never was.
            "allow-stale" => {
                let ask = self.ask()?;
                text(self.client.allow(
                    ask.thread,
                    ask.generation + 1,
                    ask.request_id,
                    ask.options[0].id.clone(),
                    ask.title,
                    ask.digest,
                ))?;
            }
            // Allows a call that isn't quite the one that's asked about.
            "allow-changed" => {
                let ask = self.ask()?;
                text(self.client.allow(
                    ask.thread,
                    ask.generation,
                    ask.request_id,
                    ask.options[0].id.clone(),
                    ask.title,
                    ask.digest.map(|digest| digest + "0"),
                ))?;
            }
            // What the request's card shows, and with `whole` all of it.
            "asked" => {
                let ask = self.ask()?;
                println!("  {}", ask.title);
                let Some(call) = ask.call else { return Ok(()) };
                let call = if rest == "whole" {
                    let whole = text(self.client.whole_tool(ask.thread, call.id))?;
                    if Some(whole.digest) != ask.digest {
                        return Err("that's another call".into());
                    }
                    whole.tool
                } else {
                    call
                };
                let input = call.input.unwrap_or_default();
                println!("  {} (cut: {})", call.title, call.cut);
                println!("  {} bytes of input: {input}", input.len());
            }
            // Tries to allow something the way only rejecting works.
            "allow-unsigned" => {
                let ask = self.ask()?;
                let option = ask.options.iter().find(|option| option.allows);
                text(self.client.reject(
                    ask.thread,
                    ask.generation,
                    ask.request_id,
                    option.map(|option| option.id.clone()),
                ))?;
            }
            // Looks over what a merge brings in; `merge` then approves that.
            "review" => {
                let (swarm, handle, _) = self.merge().ok_or("nothing to merge")?;
                let review = text(self.client.merge_review(swarm.clone(), handle.clone()))?;
                for file in &review.files {
                    let work = review.work.clone();
                    let path = file.path.clone();
                    let lines =
                        text(
                            self.client
                                .merge_diff(swarm.clone(), handle.clone(), work, path),
                        )?;
                    println!("  {} {} ({} lines)", file.letter, file.path, lines.len());
                }
                self.review = Some(review);
            }
            "merge" | "decline" => self.answer_merge(word == "merge")?,
            "settings" => {
                for setting in self.view()?.settings {
                    let choices: Vec<_> = setting.choices.iter().map(|c| &c.value[..]).collect();
                    println!(
                        "  {} = {} [{}]{}",
                        setting.id,
                        setting.value,
                        choices.join(" "),
                        if setting.signed { " (Face ID)" } else { "" }
                    );
                }
            }
            "set" | "set-unsigned" => {
                let (id, value) = rest.split_once(' ').ok_or("set <setting> <value>")?;
                let signed = word == "set"
                    && self
                        .view()?
                        .settings
                        .iter()
                        .any(|setting| setting.id == id && setting.signed);
                text(
                    self.client
                        .set_setting(self.thread()?, id.into(), value.into(), signed),
                )?;
            }
            "changes" => {
                let changes = self.changes()?;
                println!(
                    "  {} (+{} -{}), staged tree {}",
                    changes.branch.as_deref().unwrap_or("no branch"),
                    changes.ahead,
                    changes.behind,
                    changes.tree.as_deref().unwrap_or("none"),
                );
                for file in changes.staged.iter().chain(&changes.unstaged) {
                    println!("  {:?} {} {}", file.side, file.letter, file.path);
                }
            }
            "diff" => {
                let changes = self.changes()?;
                let file = changes
                    .unstaged
                    .into_iter()
                    .chain(changes.staged)
                    .find(|file| file.path == rest)
                    .ok_or("no such change")?;
                for line in text(self.client.diff(self.folder()?, file.path, file.side))? {
                    println!("  {:?} {}", line.kind, line.text);
                }
            }
            "stage" => text(self.client.stage(self.folder()?, vec![rest.into()]))?,
            "unstage" => text(self.client.unstage(self.folder()?, vec![rest.into()]))?,
            "commit" => {
                let tree = self.changes()?.tree.unwrap_or_default();
                println!(
                    "  {}",
                    text(self.client.commit(self.folder()?, rest.into(), tree))?
                );
            }
            // As if something else was staged since the human looked.
            "commit-stale" => {
                let tree = "0".repeat(40);
                text(self.client.commit(self.folder()?, rest.into(), tree))?;
            }
            // Everything that isn't committed: `look` shows it, and
            // `commit-all` commits what it showed.
            "look" => {
                let review = text(self.client.folder_review(self.folder()?))?;
                for file in &review.files {
                    let (work, path) = (review.work.clone(), file.path.clone());
                    let lines = text(self.client.folder_diff(self.folder()?, work, path))?;
                    println!("  {} {} ({} lines)", file.letter, file.path, lines.len());
                }
                self.review = Some(review);
            }
            "commit-all" => {
                let work = self.review.clone().ok_or("look first")?.work;
                let folder = self.folder()?;
                let said = text(self.client.commit_all(folder, rest.into(), work))?;
                println!("  {said}");
            }
            "push" => {
                let changes = self.changes()?;
                println!(
                    "  {}",
                    text(self.client.push(
                        self.folder()?,
                        changes.branch.unwrap_or_default(),
                        changes.head.unwrap_or_default(),
                    ))?
                );
            }
            // The phone goes to sleep, and comes back.
            "sleep" => {
                self.client.stop();
                self.wait("the end", |phone| phone.client.link() == Link::Stopped)?;
            }
            "wake" => {
                self.client.start();
                self.wait("the connection", |phone| {
                    matches!(phone.client.link(), Link::Online { .. })
                })?;
            }
            // The first project's board, and one of its issues.
            "board" => {
                text(self.client.open_board(self.project()?))?;
                self.wait("the board", |phone| phone.board().is_ok())?;
                self.show_board()?;
            }
            "add" => {
                let (title, detail) = rest.split_once("::").unwrap_or((rest, ""));
                text(self.client.add_issue(IssueForm {
                    project: self.project()?,
                    title: title.trim().into(),
                    detail: detail.trim().into(),
                    later: false,
                    agent: None,
                }))?;
            }
            "issue" => self.show_issue(number(rest)?)?,
            "answer" => {
                let (issue, rest) = rest.split_once(' ').ok_or("answer <issue> <choice>")?;
                let issue = text(self.client.issue(self.project()?, number(issue)?))?;
                let question = issue.questions.first().ok_or("it asks nothing")?;
                let choice = rest.parse().ok();
                let said = if choice.is_some() { "" } else { rest };
                text(self.client.answer_question(
                    self.project()?,
                    issue.number,
                    question.id,
                    choice,
                    said.into(),
                ))?;
            }
            "step" => {
                let mut words = rest.splitn(3, ' ');
                let issue = number(words.next().unwrap_or_default())?;
                let step = match words.next().unwrap_or_default() {
                    "later" => IssueStep::Later,
                    "ready" => IssueStep::Ready,
                    "next" => IssueStep::Next,
                    "stop" => IssueStep::Stop,
                    "go-on" => IssueStep::GoOn,
                    "send-back" => IssueStep::SendBack,
                    "cancel" => IssueStep::Cancel,
                    other => return Err(format!("no such step: {other}")),
                };
                let said = words.next().unwrap_or_default().to_string();
                text(self.client.change_issue(self.project()?, issue, step, said))?;
            }
            "look-issue" => {
                let (project, issue) = (self.project()?, number(rest)?);
                let review = text(self.client.issue_review(project.clone(), issue))?;
                for file in &review.files {
                    let (work, path) = (review.work.clone(), file.path.clone());
                    let lines = text(self.client.issue_diff(project.clone(), issue, work, path))?;
                    println!("  {} {} ({} lines)", file.letter, file.path, lines.len());
                }
                self.review = Some(review);
            }
            "merge-issue" => {
                let work = self.review.clone().ok_or("look first")?.work;
                text(
                    self.client
                        .merge_issue(self.project()?, number(rest)?, work),
                )?;
            }
            "start-board" => text(self.client.start_board(self.project()?))?,
            "pause-board" => text(self.client.pause_board(self.project()?))?,
            "switch" => {
                let (what, on) = rest.split_once(' ').ok_or("switch <what> on|off")?;
                let project = self.project()?;
                let what = match what {
                    "auto" => Switch::Auto { project },
                    "board-delegate" => Switch::BoardDelegate { project },
                    _ => Switch::Delegate,
                };
                text(self.client.switch(what, on == "on"))?;
            }
            "allow-command" => text(self.client.allow_command(self.project()?, rest.into()))?,
            "remove-command" => text(self.client.remove_command(self.project()?, rest.into()))?,
            // What was decided for the human, and what that goes by.
            "rulings" => {
                println!("  {:?}", self.client.lists().delegate);
                for ruling in text(self.client.rulings())? {
                    println!(
                        "  {} T{} {:?}: {} → {} ({:?})",
                        ruling.id,
                        ruling.issue,
                        ruling.about,
                        ruling.text,
                        ruling.outcome,
                        ruling.change
                    );
                }
            }
            "overrule" => {
                let (id, choice) = rest.split_once(' ').unwrap_or((rest, ""));
                let ruling = text(self.client.rulings())?
                    .into_iter()
                    .find(|ruling| ruling.id.to_string() == id)
                    .ok_or("no such decision")?;
                let said = text(
                    self.client
                        .overrule(ruling, choice.parse().ok(), String::new()),
                )?;
                println!("  {}", said.unwrap_or("done".into()));
            }
            "records" => {
                for record in text(self.client.records(rest.into()))? {
                    println!("  R{} {}: {}", record.id, record.title, record.choice);
                }
            }
            "wait-board" => self.wait(rest, |phone| {
                let issues = phone.board().map(|board| board.issues).unwrap_or_default();
                issues.iter().any(|issue| {
                    format!("T{} {:?} {}", issue.number, issue.column, issue.line).contains(rest)
                })
            })?,
            "link" => println!("  {:?}", self.client.link()),
            "pause" => std::thread::sleep(Duration::from_millis(
                rest.parse().map_err(|_| "pause <ms>")?,
            )),
            "wait" => match rest {
                "ask" => self.wait("a request", |phone| {
                    phone.view().is_ok_and(|view| !view.asks.is_empty())
                })?,
                "quiet" => self.wait("the turn's end", |phone| {
                    phone.view().is_ok_and(|view| {
                        view.loaded
                            && view.turn_since.is_none()
                            && view.queued == 0
                            && view.row.is_some_and(|row| {
                                matches!(row.status, Status::Quiet | Status::Failed)
                            })
                    })
                })?,
                "merge" => self.wait("a merge request", |phone| phone.merge().is_some())?,
                "refused" => self.wait("the end", |phone| {
                    matches!(phone.client.link(), Link::Refused { .. })
                })?,
                words => {
                    self.wait(words, |phone| phone.words().contains(words))?;
                }
            },
            _ => return Err(format!("no such command: {word}")),
        }
        Ok(())
    }

    fn wait(&mut self, what: &str, done: impl Fn(&Self) -> bool) -> Result<(), String> {
        let end = Instant::now() + WAIT;
        while !done(self) {
            let left = end.saturating_duration_since(Instant::now());
            match self.changed.recv_timeout(left) {
                Ok(_) => {}
                Err(RecvTimeoutError::Timeout) => {
                    return Err(format!(
                        "waited too long for {what}; the link is {:?}",
                        self.client.link()
                    ));
                }
                Err(RecvTimeoutError::Disconnected) => return Err("the client is gone".into()),
            }
        }
        Ok(())
    }

    fn project(&self) -> Result<String, String> {
        let lists = self.client.lists();
        lists
            .projects
            .first()
            .map(|project| project.id.clone())
            .ok_or("no projects".into())
    }

    fn agent(&self) -> Result<AgentPick, String> {
        let harnesses = text(self.client.harnesses(self.project()?))?;
        let harness = harnesses
            .into_iter()
            .find(|harness| harness.is_default)
            .ok_or("no default agent")?;
        Ok(AgentPick {
            harness: harness.id,
            model: None,
            reasoning: None,
        })
    }

    fn board(&self) -> Result<BoardRow, String> {
        let project = self.project()?;
        let mut boards = self.client.lists().boards.into_iter();
        boards
            .find(|board| board.project == project)
            .ok_or("no board yet".into())
    }

    fn show_board(&self) -> Result<(), String> {
        let board = self.board()?;
        println!(
            "  {} · auto {} · delegating {:?} · allows {:?}",
            board.line, board.auto, board.delegating, board.commands
        );
        for issue in board.issues {
            println!(
                "  T{} {:?} · {} · {}{}",
                issue.number,
                issue.column,
                issue.title,
                issue.line,
                if issue.waits { " · waits" } else { "" }
            );
        }
        Ok(())
    }

    fn show_issue(&self, number: u32) -> Result<(), String> {
        let issue = text(self.client.issue(self.project()?, number))?;
        println!("  {}: {} {:?}", issue.title, issue.stands, issue.steps);
        for question in &issue.questions {
            let options: Vec<_> = question.options.iter().map(|o| &o.label[..]).collect();
            println!("  Asks: {} [{}]", question.text, options.join(" | "));
        }
        for (what, said) in [("Stuck", &issue.stuck), ("Not merged", &issue.merge_error)] {
            if let Some(said) = said {
                println!("  {what}: {said}");
            }
        }
        if !issue.summary.is_empty() {
            println!("  Did: {}", plain(&issue.summary));
        }
        for line in &issue.history {
            println!("  - {}: {}", line.by, line.text.replace('\n', " "));
        }
        Ok(())
    }

    fn open(&mut self, thread: String) {
        if let Some(last) = self.thread.replace(thread.clone()) {
            self.client.close_thread(last);
        }
        self.client.open_thread(thread);
    }

    fn thread(&self) -> Result<String, String> {
        self.thread.clone().ok_or("open a thread first".into())
    }

    fn view(&self) -> Result<ThreadView, String> {
        self.client
            .thread(self.thread()?)
            .ok_or("no such thread".into())
    }

    /// The open thread's folder, or the project's.
    fn folder(&self) -> Result<Folder, String> {
        Ok(match &self.thread {
            Some(thread) => Folder::Thread { id: thread.clone() },
            None => Folder::Project {
                id: self.project()?,
            },
        })
    }

    fn changes(&self) -> Result<Changes, String> {
        text(self.client.changes(self.folder()?))
    }

    fn ask(&self) -> Result<Ask, String> {
        self.view()?
            .asks
            .into_iter()
            .next()
            .ok_or("nothing asks".into())
    }

    fn answer(&self, allow: bool) -> Result<(), String> {
        let ask = self.ask()?;
        let option = ask
            .options
            .iter()
            .find(|option| option.allows == allow)
            .ok_or("no such answer")?
            .id
            .clone();
        text(async {
            if allow {
                self.client
                    .allow(
                        ask.thread,
                        ask.generation,
                        ask.request_id,
                        option,
                        ask.title,
                        ask.digest,
                    )
                    .await
            } else {
                self.client
                    .reject(ask.thread, ask.generation, ask.request_id, Some(option))
                    .await
            }
        })
    }

    fn merge(&self) -> Option<(String, String, u32)> {
        self.client
            .lists()
            .waiting
            .into_iter()
            .find_map(|waiting| match waiting {
                Waiting::Merge {
                    swarm,
                    handle,
                    task,
                    merging: false,
                    ..
                } => Some((swarm, handle, task)),
                _ => None,
            })
    }

    fn answer_merge(&self, merge: bool) -> Result<(), String> {
        let (swarm, handle, task) = self.merge().ok_or("nothing to merge")?;
        text(async {
            if merge {
                let work = match &self.review {
                    Some(review) => review.work.clone(),
                    None => {
                        let (swarm, handle) = (swarm.clone(), handle.clone());
                        self.client.merge_review(swarm, handle).await?.work
                    }
                };
                self.client.approve_merge(swarm, handle, task, work).await
            } else {
                self.client.decline_merge(swarm, handle).await
            }
        })
    }

    fn show_lists(&self) {
        let lists = self.client.lists();
        for project in lists.projects {
            println!("  {} ({})", project.name, project.path);
        }
        for thread in lists.threads {
            println!(
                "  - {} · {} · {}{}",
                thread.title,
                thread.harness,
                thread.doing.unwrap_or(thread.status_label),
                if thread.unread { " · new" } else { "" }
            );
        }
        for swarm in lists.swarms {
            println!(
                "  = {} · {} · {}/{}",
                swarm.title, swarm.state_label, swarm.done, swarm.total
            );
        }
        println!("  waiting: {}", lists.waiting.len());
    }

    fn show_thread(&self) -> Result<(), String> {
        let view = self.view()?;
        println!(
            "  [{} entries, {} earlier, {} asking, {} settings]",
            view.end - view.earlier,
            view.earlier,
            view.asks.len(),
            view.settings.len()
        );
        for line in self.words().lines() {
            println!("  {line}");
        }
        if let Some(step) = view.plan_step.map(|at| at as usize) {
            println!(
                "  On step {} of {}: {}",
                step + 1,
                view.plan.len(),
                view.plan[step].text
            );
        }
        Ok(())
    }

    /// The open thread as plain text.
    fn words(&self) -> String {
        let Ok(thread) = self.thread() else {
            return String::new();
        };
        let mut words = String::new();
        for entry in self.client.entries(thread, 0) {
            let line = match entry.body {
                EntryBody::Prompt { text, from, .. } => {
                    format!("{}: {text}", from.unwrap_or("You".into()))
                }
                EntryBody::Reply { blocks } => format!("Agent: {}", plain(&blocks)),
                EntryBody::Thought { text, .. } => format!("Thought: {text}"),
                EntryBody::Tool { tool } => format!(
                    "{}: {} ({:?}, +{} -{})",
                    tool.kind, tool.title, tool.state, tool.added, tool.removed
                ),
                EntryBody::Answered { title, answer, .. } => format!("{title}: {answer}"),
                EntryBody::Asking { title } => format!("Asks: {title}"),
                EntryBody::TurnEnd { label, error, plan } => {
                    let error = error.map_or(String::new(), |e| format!(": {e}"));
                    let steps: String = plan
                        .iter()
                        .map(|step| {
                            format!("\n  [{}] {}", if step.done { "x" } else { " " }, step.text)
                        })
                        .collect();
                    format!("{label}{error}{steps}")
                }
                EntryBody::Notice { text, .. } => format!("Note: {text}"),
            };
            words.push_str(&line);
            words.push('\n');
        }
        words
    }
}

fn text<T>(work: impl Future<Output = Result<T, ClientError>>) -> Result<T, String> {
    block_on(work).map_err(|error| error.to_string())
}

fn plain(blocks: &[Block]) -> String {
    blocks
        .iter()
        .map(|block| match block {
            Block::Text { spans, .. } => spans.iter().map(|span| &span.text[..]).collect(),
            Block::Code { text, .. } => text.clone(),
            Block::Table { rows, .. } => format!("(a table of {})", rows.len()),
            Block::Rule => "—".into(),
        })
        .collect::<Vec<_>>()
        .join(" / ")
}
