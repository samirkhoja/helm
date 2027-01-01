//! Runs each project's board.
//!
//! [`helm_core::board::Board`] decides; `Boards` does: it has the workspace
//! make a folder and a thread for each issue that starts, prompts its agent,
//! follows its turns, answers its tools, brings its branch up to date and
//! merges it. Only the human starts a board and only they merge.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui_kit::{App, Context, Entity, EventEmitter, Global, Subscription, Task};
use helm_core::board::{
    self, AgentPick, Board, BoardEffect, By, Looked, Place, Seat, Source, Stage, Start, Updated,
    Verdict, Work,
};
use helm_core::cto::{Decided, Decision, LogEntry, Logged, MAX_DIFF, Matter, Offered, Ruled, Seen};
use helm_core::swarm::{DEFAULT_HANDLES, MergeResult, Task as Issue, ToolReply, WorkSnapshot};
use helm_core::{Item, ProjectId, StopReason, ThreadId, ToolKind};
use helm_mcp::IssueSeat;
use helm_store::{Store, Switches, now_ms};
use serde_json::Value;

use crate::app_state::AppState;
use crate::cto::{Case, CaseClosed, Cto, Willing, cto};
use crate::notify::Moment;
use crate::swarms::{is_free, is_work, last_notice, merge_branch};
use crate::thread::{ThreadModel, ThreadModelEvent, ThreadStatus};
use crate::workspace::thread_activity;

/// How long a question holds the agent's call open. Agents give up on a tool
/// after a minute; an answer after this comes as a message.
const ANSWER_WAIT: Duration = Duration::from_secs(45);

/// Seats on a new board.
const FIRST_SEATS: usize = 2;

pub struct BoardsGlobal(pub Entity<Boards>);

impl Global for BoardsGlobal {}

pub fn boards(cx: &App) -> Option<Entity<Boards>> {
    cx.try_global::<BoardsGlobal>()
        .map(|global| global.0.clone())
}

/// An issue starts: the workspace makes its folder and thread, then calls
/// [`Boards::issue_ready`].
pub struct IssueWanted {
    pub project: ProjectId,
    pub start: Start,
    /// Where it worked before, if it did.
    pub place: Option<Place>,
}

/// Something about an issue the human may want to hear while away.
pub struct IssueNews {
    pub thread: ThreadId,
    pub moment: Moment,
}

/// A question an agent's call waits on.
struct Waiting {
    reply: async_channel::Sender<ToolReply>,
    _gives_up: Task<()>,
}

/// What an agent asks to do, for [`judge`].
pub struct Ask<'a> {
    pub kind: ToolKind,
    pub title: &'a str,
    pub command: Option<&'a str>,
    pub locations: &'a [PathBuf],
    pub worktree: &'a Path,
}

/// Whether an issue's agent may do something, and if it has to ask, what
/// to add to the project's list to have it allowed from then on, and whether
/// the CTO is to decide about it first.
pub fn judge(seat: IssueSeat, ask: &Ask<'_>, cx: &App) -> (Verdict, Vec<String>, bool) {
    let unknown = || {
        (
            Verdict::OnlyHuman("Its issue is no longer on the board.".into()),
            Vec::new(),
            false,
        )
    };
    let Some(boards) = boards(cx) else {
        return unknown();
    };
    let Some(board) = boards.read(cx).get(seat.project) else {
        return unknown();
    };
    let Some((_, work)) = board.issue(seat.number) else {
        return unknown();
    };
    let allowed = &board.settings.commands;
    // Not for an issue someone else wrote, who may be after what's in there.
    let notes = boards
        .read(cx)
        .folder(seat.project, cx)
        .filter(|_| !work.source.is_untrusted())
        .and_then(|folder| notes_of(&folder));
    let verdict = board::decide(&board::Request {
        kind: ask.kind,
        title: ask.title,
        command: ask.command,
        locations: ask.locations,
        worktree: ask.worktree,
        notes: notes.as_deref(),
        allowed,
        ask_me: &board.settings.ask_me,
        untrusted: work.source.is_untrusted(),
    });
    let rules = match (&verdict, ask.command) {
        (Verdict::Ask(_), Some(command)) => board::rules_for(command, ask.worktree, allowed),
        _ => Vec::new(),
    };
    // Not for an issue someone else wrote: they could have written it for
    // this. One Helm can't read isn't the CTO's to allow, but it's sent back
    // without anyone having to look.
    let theirs = match (&verdict, ask.command) {
        (Verdict::Ask(_), Some(_)) => true,
        (Verdict::OnlyHuman(_), Some(command)) => !board::is_readable(command),
        _ => false,
    };
    let refer = theirs
        && !work.source.is_untrusted()
        && board.may_consult(seat.number)
        && boards.read(cx).willing(seat.project, cx) == Willing::Decides;
    (verdict, rules, refer)
}

/// Whether an issue's agent decides by itself what's safe to run. Not when
/// someone else wrote the issue: they could have written it to get past that.
pub fn decides_itself(seat: IssueSeat, cx: &App) -> bool {
    let Some(boards) = boards(cx) else {
        return false;
    };
    boards.read(cx).get(seat.project).is_some_and(|board| {
        let ours = board
            .issue(seat.number)
            .is_some_and(|(_, work)| !work.source.is_untrusted());
        board.settings.auto && ours
    })
}

/// Where Claude Code keeps its notes about a project, which it looks at as it
/// starts on something.
fn notes_of(folder: &str) -> Option<PathBuf> {
    let home = std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .or_else(|| Some(dirs::home_dir()?.join(".claude")))?;
    let name: String = folder
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    Some(home.join("projects").join(name).join("memory"))
}

/// Keeps what an issue's agent does on this computer: git won't push from its
/// process, and the GitHub command line isn't signed in there. The human's
/// own settings aren't touched.
pub fn keep_local(env: &mut Vec<(String, String)>) {
    let mut set = |name: &str, value: String| {
        env.retain(|(known, _)| known != name);
        env.push((name.to_string(), value));
    };
    // An empty prefix fits every address, so all of them are pushed nowhere.
    set("GIT_CONFIG_COUNT", "1".into());
    set(
        "GIT_CONFIG_KEY_0",
        "url.helm-board-agents-do-not-push:.pushInsteadOf".into(),
    );
    set("GIT_CONFIG_VALUE_0", String::new());
    set("GIT_TERMINAL_PROMPT", "0".into());
    let nowhere = std::env::temp_dir().join("helm-board-no-github");
    set("GH_CONFIG_DIR", nowhere.to_string_lossy().into_owned());
    env.retain(|(name, _)| {
        !matches!(
            name.as_str(),
            "GH_TOKEN" | "GITHUB_TOKEN" | "GH_ENTERPRISE_TOKEN" | "GITHUB_ENTERPRISE_TOKEN"
        )
    });
}

pub struct Boards {
    boards: Vec<Board>,
    /// The threads issues are worked on in.
    threads: HashMap<ThreadId, (IssueSeat, Entity<ThreadModel>)>,
    /// Those whose agent was at work when last heard of.
    busy: HashSet<ThreadId>,
    waiting: HashMap<(ProjectId, u64), Waiting>,
    /// Issues whose folder and thread are being made.
    making: HashSet<(ProjectId, u32)>,
    /// Git work in flight, by issue.
    jobs: HashMap<(ProjectId, u32), Task<()>>,
    /// The work the CTO is looking at, to tell whether it changed meanwhile.
    checks: HashMap<(ProjectId, u32), WorkSnapshot>,
    /// Each project's folder, as the CTO's records name it.
    folders: RefCell<HashMap<ProjectId, String>>,
    /// What the log last said about each board's switches. `None` until
    /// everything from the last run is back.
    logged: Option<HashMap<ProjectId, Switches>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<IssueWanted> for Boards {}
impl EventEmitter<IssueNews> for Boards {}

impl Boards {
    pub fn new() -> Self {
        Self {
            boards: Vec::new(),
            threads: HashMap::new(),
            busy: HashSet::new(),
            waiting: HashMap::new(),
            making: HashSet::new(),
            jobs: HashMap::new(),
            checks: HashMap::new(),
            folders: RefCell::default(),
            logged: None,
            _subscriptions: Vec::new(),
        }
    }

    /// Has the CTO's decisions carried out here.
    pub fn follow_cto(&mut self, cto: &Entity<Cto>, cx: &mut Context<Self>) {
        self._subscriptions
            .push(cx.subscribe(cto, |this, _, event: &CaseClosed, cx| {
                this.case_closed(event.case.clone(), event.decision.clone(), cx)
            }));
        // It can also go on or off there, for every board.
        self._subscriptions
            .push(cx.observe(cto, |this, _, cx| this.log_switches(cx)));
    }

    /// Goes on with the log from what it `said` last. What was changed since
    /// without it is written down now.
    pub fn log_from(&mut self, said: HashMap<ProjectId, Switches>, cx: &mut Context<Self>) {
        self.logged = Some(said);
        self.log_switches(cx);
    }

    /// Writes down who decides on each board, when that's no longer what the
    /// log says.
    fn log_switches(&mut self, cx: &mut Context<Self>) {
        let (Some(said), Some(cto)) = (&self.logged, cto(cx)) else {
            return;
        };
        let mut news = Vec::new();
        for board in &self.boards {
            let now = Switches {
                delegating: self.is_delegating(board.project, cx),
                auto: board.settings.auto,
            };
            let before = said.get(&board.project).copied().unwrap_or_default();
            if now != before
                && let Some(folder) = self.folder(board.project, cx)
            {
                news.push((board.project, folder, before, now));
            }
        }
        for (board, project, before, now) in news {
            // Known first: writing it down comes back here.
            if let Some(said) = &mut self.logged {
                said.insert(board, now);
            }
            let changed = [
                (before.delegating != now.delegating)
                    .then_some(Logged::Delegating { on: now.delegating }),
                (before.auto != now.auto).then_some(Logged::Auto { on: now.auto }),
            ];
            for what in changed.into_iter().flatten() {
                let entry = LogEntry {
                    at: now_ms(),
                    board,
                    project: project.clone(),
                    what,
                };
                cto.update(cx, |cto, cx| cto.log(entry, Vec::new(), cx));
            }
        }
    }

    /// The boards saved in an earlier run. None goes on by itself.
    pub fn restore(&mut self, boards: Vec<Board>, cx: &mut Context<Self>) {
        self.boards = boards;
        for board in &mut self.boards {
            board.restore(now_ms());
        }
        cx.notify();
    }

    /// Connects a restored thread to the issue it's for, if it's for one.
    pub fn attach_thread(
        &mut self,
        thread: &Entity<ThreadModel>,
        cx: &mut Context<Self>,
    ) -> Option<IssueSeat> {
        let id = thread.read(cx).id;
        let seat = self.boards.iter().find_map(|board| {
            Some(IssueSeat {
                project: board.project,
                number: board.by_thread(id)?,
            })
        })?;
        self.threads.insert(id, (seat, thread.clone()));
        self._subscriptions.push(cx.subscribe(
            thread,
            |this, thread, event: &ThreadModelEvent, cx| match event {
                ThreadModelEvent::Status => this.thread_changed(&thread, cx),
                ThreadModelEvent::Referred(request) => this.refer_command(&thread, *request, cx),
                _ => {}
            },
        ));
        Some(seat)
    }

    /// Once every thread is back: finishes what a quit cut off.
    pub fn catch_up(&mut self, cx: &mut Context<Self>) {
        let unfinished: Vec<_> = self
            .boards
            .iter()
            .map(|board| (board.project, board.unfinished_updates()))
            .collect();
        for (project, effects) in unfinished {
            if !effects.is_empty() {
                self.run(project, effects, cx);
            }
        }
    }

    pub fn get(&self, project: ProjectId) -> Option<&Board> {
        self.boards.iter().find(|board| board.project == project)
    }

    pub fn all(&self) -> impl Iterator<Item = &Board> {
        self.boards.iter()
    }

    /// A project's board, made when it's first looked at.
    pub fn open(&mut self, project: ProjectId, cx: &mut Context<Self>) {
        if self.get(project).is_some() {
            return;
        }
        let mut board = Board::new(project);
        let harness = AppState::global(cx).default_harness().id;
        board.settings.seats = DEFAULT_HANDLES
            .iter()
            .take(FIRST_SEATS)
            .map(|handle| Seat {
                handle: handle.to_string(),
                harness: harness.clone(),
                model: None,
                reasoning: None,
            })
            .collect();
        self.boards.push(board);
        cx.notify();
    }

    /// Changes a board, saves it and does what follows from that.
    pub fn change<R>(
        &mut self,
        project: ProjectId,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut Board) -> (R, Vec<BoardEffect>),
    ) -> Option<R> {
        let board = self
            .boards
            .iter_mut()
            .find(|board| board.project == project)?;
        let before = board.settings.clone();
        let (result, effects) = change(board);
        let now = &board.settings;
        let mode = before.auto != now.auto;
        let rules =
            (&before.commands, &before.ask_me, before.cto) != (&now.commands, &now.ask_me, now.cto);
        self.run(project, effects, cx);
        if mode || rules {
            // The CTO may be what's going on right now.
            let boards = cx.entity();
            cx.defer(move |cx| boards.update(cx, |boards, cx| boards.log_switches(cx)));
        }
        if mode {
            self.each_thread(project, cx, |thread, cx| thread.follow_board(cx));
        }
        if rules {
            self.each_thread(project, cx, |thread, cx| thread.reconsider(cx));
        }
        Some(result)
    }

    /// Does something with every thread of a project's issues, once what's
    /// going on now is done: it may be one of them that started it.
    fn each_thread(
        &self,
        project: ProjectId,
        cx: &mut Context<Self>,
        act: impl Fn(&mut ThreadModel, &mut Context<ThreadModel>) + 'static,
    ) {
        let threads: Vec<_> = self
            .threads
            .values()
            .filter(|(seat, _)| seat.project == project)
            .map(|(_, thread)| thread.clone())
            .collect();
        cx.defer(move |cx| {
            for thread in threads {
                thread.update(cx, |thread, cx| act(thread, cx));
            }
        });
    }

    /// Whether what agents ask on a board is decided for the human first.
    pub fn is_delegating(&self, project: ProjectId, cx: &App) -> bool {
        self.get(project).is_some_and(|board| board.settings.cto)
            && self.willing(project, cx) == Willing::Decides
    }

    /// The human switches Delegate on or off for a board. On, it also goes on
    /// as a whole when it was off; the other boards then stay as they were.
    pub fn delegate(&mut self, project: ProjectId, on: bool, cx: &mut Context<Self>) {
        let starts = on && self.willing(project, cx) == Willing::Suggests;
        if starts {
            for board in &mut self.boards {
                board.settings.cto = false;
            }
        }
        self.change(project, cx, |board| {
            board.settings.cto = on;
            ((), Vec::new())
        });
        if starts {
            let others: Vec<ProjectId> = self.boards.iter().map(|board| board.project).collect();
            for other in others {
                self.save(other, cx);
            }
            if let Some(cto) = cto(cx) {
                cx.defer(move |cx| cto.update(cx, |cto, cx| cto.set_at_work(true, cx)));
            }
        } else if on {
            self.decide_waiting(project, cx);
        }
        cx.notify();
    }

    /// Delegate was switched on or off as a whole.
    pub fn delegate_changed(&mut self, cx: &mut Context<Self>) {
        let projects: Vec<ProjectId> = self.boards.iter().map(|board| board.project).collect();
        for project in projects {
            if self.is_delegating(project, cx) {
                self.decide_waiting(project, cx);
            }
        }
        cx.notify();
    }

    /// Has what waits for the human on a board decided for them, as far as it
    /// may be: it came in while Delegate was off.
    fn decide_waiting(&mut self, project: ProjectId, cx: &mut Context<Self>) {
        self.each_thread(project, cx, |thread, cx| thread.reconsider(cx));
        let again = self
            .board_mut(project)
            .map(|board| board.consult_again())
            .unwrap_or_default();
        // Working out what they'd likely pick is no use any more.
        if let Some(cto) = cto(cx).filter(|_| !again.is_empty()) {
            cto.update(cx, |cto, cx| {
                cto.withdraw(|case| case.board == project && case.suggests, cx)
            });
        }
        for number in again {
            self.refer(project, number, cx);
        }
        self.save(project, cx);
    }

    /// The project left Helm: its agents stop. Folders and branches stay.
    pub fn forget(&mut self, project: ProjectId, cx: &mut Context<Self>) {
        self.boards.retain(|board| board.project != project);
        self.threads.retain(|_, (seat, _)| seat.project != project);
        self.waiting.retain(|(waits, _), _| *waits != project);
        self.jobs.retain(|(works, _), _| *works != project);
        cx.notify();
    }

    pub fn thread(&self, project: ProjectId, number: u32) -> Option<Entity<ThreadModel>> {
        let id = self.get(project)?.issue(number)?.1.thread?;
        self.threads.get(&id).map(|(_, thread)| thread.clone())
    }

    /// What an issue's agent is told when its session starts.
    pub fn briefing(&self, thread: ThreadId) -> Option<(IssueSeat, String)> {
        let (seat, _) = self.threads.get(&thread)?;
        let text = self.get(seat.project)?.briefing(seat.number)?;
        Some((*seat, text))
    }

    fn board_mut(&mut self, project: ProjectId) -> Option<&mut Board> {
        self.boards
            .iter_mut()
            .find(|board| board.project == project)
    }

    fn save(&self, project: ProjectId, cx: &App) {
        if let (Some(store), Some(board)) = (store(cx), self.get(project)) {
            store.save_board(board);
        }
    }

    /// Does what follows from a change, then what follows from that.
    fn run(&mut self, project: ProjectId, effects: Vec<BoardEffect>, cx: &mut Context<Self>) {
        for effect in effects {
            match effect {
                BoardEffect::Fill => self.fill(project, cx),
                BoardEffect::Prompt(number) => self.prompt(project, number, cx),
                BoardEffect::Update(number) => self.update_branch(project, number, cx),
                BoardEffect::Deliver { issue, question } => {
                    self.deliver(project, issue, question, cx)
                }
                BoardEffect::Stop(number) => self.stop_agent(project, number, cx),
                BoardEffect::NeedsHuman(number) => self.refer(project, number, cx),
            }
        }
        self.save(project, cx);
        cx.notify();
    }

    fn fill(&mut self, project: ProjectId, cx: &mut Context<Self>) {
        let Some(board) = self.board_mut(project) else {
            return;
        };
        for start in board.fill(now_ms()) {
            let number = start.issue;
            let place = self
                .get(project)
                .and_then(|board| board.issue(number)?.1.place.clone());
            let ready = self.threads.contains_key(&start.thread)
                && place.as_ref().is_some_and(|place| place.worktree.is_dir());
            if ready {
                self.prompt(project, number, cx);
            } else if self.making.insert((project, number)) {
                cx.emit(IssueWanted {
                    project,
                    start,
                    place,
                });
            }
        }
    }

    /// The workspace made an issue's folder and thread, or couldn't.
    pub fn issue_ready(
        &mut self,
        project: ProjectId,
        number: u32,
        made: Result<(Entity<ThreadModel>, Place), String>,
        cx: &mut Context<Self>,
    ) {
        self.making.remove(&(project, number));
        match made {
            Ok((thread, place)) => {
                if let Some(board) = self.board_mut(project) {
                    board.placed(number, place);
                }
                self.attach_thread(&thread, cx);
                // It may have been stopped meanwhile.
                let still = self
                    .get(project)
                    .is_some_and(|board| board.stage(number) == Some(Stage::Working));
                if still {
                    self.prompt(project, number, cx);
                }
                self.save(project, cx);
                cx.notify();
            }
            Err(why) => {
                self.change(project, cx, |board| {
                    ((), board.cant_start(number, &why, now_ms()))
                });
            }
        }
    }

    fn prompt(&mut self, project: ProjectId, number: u32, cx: &mut Context<Self>) {
        let Some(thread) = self.thread(project, number) else {
            return;
        };
        let Some(board) = self.board_mut(project) else {
            return;
        };
        match board.prompt(number, now_ms()) {
            Some(text) => {
                thread.update(cx, |thread, cx| {
                    thread.send_with_origin(text, helm_core::TurnOrigin::System, cx)
                });
            }
            // It has had its turns.
            None => self.run(
                project,
                vec![BoardEffect::NeedsHuman(number), BoardEffect::Fill],
                cx,
            ),
        }
    }

    fn stop_agent(&mut self, project: ProjectId, number: u32, cx: &mut Context<Self>) {
        self.jobs.remove(&(project, number));
        self.withdraw(project, number, |_| true, cx);
        let Some(thread) = self.thread(project, number) else {
            return;
        };
        self.busy.remove(&thread.read(cx).id);
        thread.update(cx, |thread, cx| thread.stop(cx));
    }

    fn thread_changed(&mut self, thread: &Entity<ThreadModel>, cx: &mut Context<Self>) {
        let model = thread.read(cx);
        let id = model.id;
        let Some((seat, _)) = self.threads.get(&id) else {
            return;
        };
        let IssueSeat { project, number } = *seat;
        let ended = model
            .transcript
            .items()
            .iter()
            .rev()
            .find_map(|item| match item {
                Item::TurnEnd {
                    stop_reason, error, ..
                } => Some((stop_reason.clone(), error.clone())),
                _ => None,
            });
        let failed = match &ended {
            _ if model.status == ThreadStatus::Failed => Some(last_notice(model)),
            // The agent is there, but couldn't work: a model it can't use, or
            // a plan that's used up.
            Some((StopReason::Error, error)) => {
                Some(error.clone().unwrap_or_else(|| "it didn't say why".into()))
            }
            _ => None,
        };
        let stopped = matches!(ended, Some((StopReason::Cancelled, _)));
        let free = is_free(model);
        // Waiting for the human to sign in is neither.
        let busy = model.status.is_busy();
        if busy {
            if self.busy.insert(id) {
                self.change(project, cx, |board| {
                    board.taken_over(number, now_ms());
                    ((), Vec::new())
                });
            }
            return;
        }
        let gone = model.status == ThreadStatus::Failed;
        if !(free || gone) || !self.busy.remove(&id) {
            return;
        }
        self.change(project, cx, |board| {
            let now = now_ms();
            let effects = match failed {
                Some(error) => board.agent_failed(number, &error, now),
                None if stopped => board.interrupted(number, now),
                None => board.turn_ended(number, now),
            };
            ((), effects)
        });
    }

    /// Runs a tool for an issue's agent.
    pub fn call_tool(
        &mut self,
        seat: IssueSeat,
        tool: &str,
        arguments: &Value,
        reply: async_channel::Sender<ToolReply>,
        cx: &mut Context<Self>,
    ) {
        let IssueSeat { project, number } = seat;
        let answer = self.change(project, cx, |board| {
            let (answer, effects) = board.call_tool(number, tool, arguments, now_ms());
            (answer, effects)
        });
        let Some(answer) = answer else {
            let _ = reply.try_send(ToolReply::error("This project's board is gone."));
            return;
        };
        let asked = (tool == board::ASK && !answer.is_error)
            .then(|| self.get(project)?.last_question(number))
            .flatten();
        let Some(question) = asked else {
            let _ = reply.try_send(answer);
            return;
        };
        // It may be answered right away.
        let gives_up = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(ANSWER_WAIT).await;
            let _ = this.update(cx, |this, _| {
                if let Some(waiting) = this.waiting.remove(&(project, question)) {
                    let _ = waiting.reply.try_send(answer);
                }
            });
        });
        self.waiting.insert(
            (project, question),
            Waiting {
                reply,
                _gives_up: gives_up,
            },
        );
    }

    /// The human answers a question.
    pub fn answer(
        &mut self,
        project: ProjectId,
        number: u32,
        question: u64,
        choice: Option<usize>,
        text: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.change(project, cx, |board| {
            match board.answer(number, question, choice, text, By::Human, now_ms()) {
                Ok(effects) => (Ok(()), effects),
                Err(error) => (Err(error), Vec::new()),
            }
        })
        .unwrap_or_else(|| Err("This project's board is gone.".into()))?;
        // The CTO needn't go on with it, and learns from it.
        self.withdraw(
            project,
            number,
            move |matter| matches!(matter, Matter::Question { id, .. } if *id == question),
            cx,
        );
        self.teach(project, cx);
        Ok(())
    }

    /// The human sends finished work back.
    pub fn send_back(
        &mut self,
        project: ProjectId,
        number: u32,
        points: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.change(project, cx, |board| {
            match board.send_back(number, points, now_ms()) {
                Ok(effects) => (Ok(()), effects),
                Err(error) => (Err(error), Vec::new()),
            }
        })
        .unwrap_or_else(|| Err("This project's board is gone.".into()))?;
        self.teach(project, cx);
        Ok(())
    }

    /// A project's folder, as the CTO's records name it.
    fn folder(&self, project: ProjectId, cx: &App) -> Option<String> {
        if let Some(folder) = self.folders.borrow().get(&project) {
            return Some(folder.clone());
        }
        let projects = store(cx)?.load_projects().ok()?;
        let root = projects.into_iter().find(|known| known.id == project)?.root;
        let folder =
            helm_history::project_of(&root).unwrap_or_else(|| root.to_string_lossy().into_owned());
        self.folders.borrow_mut().insert(project, folder.clone());
        Some(folder)
    }

    /// What the CTO does about a project's questions.
    pub fn willing(&self, project: ProjectId, cx: &App) -> Willing {
        let (Some(cto), Some(folder)) = (cto(cx), self.folder(project, cx)) else {
            return Willing::No;
        };
        cto.read(cx).willing(&folder)
    }

    /// Something waits: for the CTO first, if it's one of its, else for the
    /// human.
    fn refer(&mut self, project: ProjectId, number: u32, cx: &mut Context<Self>) {
        let willing = self.willing(project, cx);
        let may = self
            .get(project)
            .is_some_and(|board| board.may_consult(number));
        if willing != Willing::No && may {
            let suggests = willing == Willing::Suggests;
            let question = self.get(project).and_then(|board| {
                let (_, work) = board.issue(number)?;
                let mut open = work.questions.iter().filter(|asked| asked.is_open());
                open.find(|asked| asked.consult.is_none()).cloned()
            });
            if let Some(asked) = question {
                let matter = Matter::Question {
                    id: asked.id,
                    text: asked.text,
                    options: asked
                        .options
                        .into_iter()
                        .map(|option| Offered {
                            label: option.label,
                            about: option.detail,
                        })
                        .collect(),
                    hard_to_undo: asked.hard_to_undo,
                };
                let case = self.case(project, number, matter, suggests, cx);
                let taken = self
                    .board_mut(project)
                    .is_some_and(|board| board.consult(number, asked.id, suggests));
                if let (Some(case), Some(cto), true) = (case, cto(cx), taken) {
                    // The board may be in the middle of something.
                    cx.defer(move |cx| cto.update(cx, |cto, cx| cto.consult(case, cx)));
                }
            } else if willing == Willing::Decides
                && self
                    .board_mut(project)
                    .is_some_and(|board| board.begin_check(number))
            {
                self.look_at_work(project, number, cx);
            }
        }
        let theirs = self.get(project).is_some_and(|board| {
            board
                .waiting_on_human()
                .any(|(waiting, _)| waiting == number)
        });
        if theirs {
            self.tell_human(project, number, cx);
        }
    }

    fn case(
        &self,
        project: ProjectId,
        number: u32,
        matter: Matter,
        suggests: bool,
        cx: &App,
    ) -> Option<Case> {
        let (issue, work) = self.get(project)?.issue(number)?;
        Some(Case {
            board: project,
            folder: self.folder(project, cx)?,
            issue: number,
            title: issue.title.clone(),
            detail: issue.detail.clone(),
            matter,
            reason: String::new(),
            changes: String::new(),
            asked: work
                .questions
                .iter()
                .filter_map(|asked| {
                    let by = match asked.answer.as_ref()?.by {
                        By::Human => "the person",
                        By::Cto => "you",
                    };
                    let answer = asked.answer_text()?;
                    Some(format!("{}\nAnswered by {by}: {answer}", asked.text))
                })
                .collect::<Vec<_>>()
                .join("\n\n"),
            worktree: work.place.as_ref().map(|place| place.worktree.clone()),
            rounds: work.cto_rounds,
            suggests,
            seen: Seen::default(),
            by: None,
        })
    }

    /// Has the CTO look at finished work: what it changed, as it is now.
    fn look_at_work(&mut self, project: ProjectId, number: u32, cx: &mut Context<Self>) {
        let place = self
            .get(project)
            .and_then(|board| board.issue(number)?.1.place.clone());
        let task = cx.spawn(async move |this, cx| {
            let read = match place {
                Some(place) => {
                    cx.background_executor()
                        .spawn(async move { changes_in(&place) })
                        .await
                }
                None => Err("Its folder is missing.".into()),
            };
            let _ = this.update(cx, |this, cx| {
                this.jobs.remove(&(project, number));
                let found = this.get(project).and_then(|board| {
                    let (issue, work) = board.issue(number)?;
                    (board.stage(number) == Some(Stage::Checking)).then(|| Matter::Review {
                        summary: issue.summary.clone().unwrap_or_default(),
                        tested: work.tested.clone().unwrap_or_default(),
                    })
                });
                let Some(matter) = found else {
                    return;
                };
                let case = this.case(project, number, matter, false, cx);
                match (read, case, cto(cx)) {
                    (Ok((snapshot, commit, changes)), Some(case), Some(cto)) => {
                        let seen = Seen {
                            commit: Some(commit),
                            tree: Some(snapshot.tree.clone()),
                        };
                        this.checks.insert((project, number), snapshot);
                        let case = Case {
                            changes,
                            seen,
                            ..case
                        };
                        cto.update(cx, |cto, cx| cto.consult(case, cx));
                    }
                    (read, ..) => {
                        let why = read.err().unwrap_or_default();
                        this.left_unlooked(project, number, &why, cx);
                    }
                }
            });
        });
        self.jobs.insert((project, number), task);
    }

    fn left_unlooked(
        &mut self,
        project: ProjectId,
        number: u32,
        why: &str,
        cx: &mut Context<Self>,
    ) {
        let looked = Looked {
            good: false,
            why: why.to_string(),
        };
        self.change(project, cx, |board| ((), board.checked(number, looked)));
    }

    /// An issue's agent wants to run something that the CTO decides about
    /// first.
    fn refer_command(
        &mut self,
        thread: &Entity<ThreadModel>,
        request: u64,
        cx: &mut Context<Self>,
    ) {
        let Some((seat, _)) = self.threads.get(&thread.read(cx).id) else {
            return;
        };
        let IssueSeat { project, number } = *seat;
        let asked = thread
            .read(cx)
            .referred(request)
            .map(|(command, why)| (command.to_string(), why.to_string()));
        let Some((command, reason)) = asked else {
            return;
        };
        if !board::is_readable(&command) {
            let said = self
                .change(project, cx, |board| (board.plainer(number), Vec::new()))
                .flatten();
            match said {
                Some(said) => {
                    let settled =
                        thread.update(cx, |thread, cx| thread.settle_referred(request, false, cx));
                    if settled {
                        self.remark(project, number, said, cx);
                    }
                }
                None => thread.update(cx, |thread, cx| {
                    let why = "Its agent keeps trying commands Helm can't read in full.";
                    thread.leave_referred(request, why, cx)
                }),
            }
            return;
        }
        let matter = Matter::Command { request, command };
        let case = self.case(project, number, matter, false, cx);
        let (Some(case), Some(cto)) = (case, cto(cx)) else {
            thread.update(cx, |thread, cx| {
                thread.leave_referred(request, "It isn't there.", cx)
            });
            return;
        };
        if let Some(work) = self
            .board_mut(project)
            .and_then(|board| board.work.get_mut(&number))
        {
            work.cases += 1;
        }
        let case = Case { reason, ..case };
        cx.defer(move |cx| cto.update(cx, |cto, cx| cto.consult(case, cx)));
    }

    /// The CTO is through with a case.
    fn case_closed(&mut self, case: Case, decision: Decision, cx: &mut Context<Self>) {
        let (project, number) = (case.board, case.issue);
        let used = match &case.matter {
            Matter::Question { id, .. } => self.question_closed(&case, *id, &decision, cx),
            Matter::Command { request, command } => {
                self.command_closed(&case, *request, command, &decision, cx)
            }
            Matter::Review { .. } => return self.review_closed(case, decision, cx),
        };
        if used {
            self.file(&case, &decision, cx);
        }
        self.save(project, cx);
        tracing::debug!(number, used, "the CTO closed a case");
        cx.notify();
    }

    fn file(&self, case: &Case, decision: &Decision, cx: &mut Context<Self>) {
        if let Some(cto) = cto(cx) {
            cto.update(cx, |cto, cx| {
                cto.file(case, decision, cx);
            });
        }
    }

    /// False when it came too late to be of use.
    fn question_closed(
        &mut self,
        case: &Case,
        question: u64,
        decision: &Decision,
        cx: &mut Context<Self>,
    ) -> bool {
        let (project, number) = (case.board, case.issue);
        let open = self.get(project).is_some_and(|board| {
            board.issue(number).is_some_and(|(_, work)| {
                let mut asked = work.questions.iter();
                asked.any(|asked| asked.id == question && asked.is_open())
            })
        });
        if !open {
            return false;
        }
        match &decision.decided {
            Decided::Picked { option } if !case.suggests => {
                let say = cto(cx)
                    .map(|cto| cto.read(cx).reason_for_agent(decision, &case.folder))
                    .unwrap_or_default();
                let option = *option;
                self.change(project, cx, |board| {
                    let answer =
                        board.answer(number, question, Some(option), &say, By::Cto, now_ms());
                    ((), answer.unwrap_or_default())
                });
            }
            decided => {
                // Beside the human, an answer is only a lean.
                let lean = match decided {
                    Decided::Picked { option } => Some(*option),
                    _ => decision.lean,
                };
                self.change(project, cx, |board| {
                    ((), board.left_open(number, question, &decision.why, lean))
                });
            }
        }
        true
    }

    fn command_closed(
        &mut self,
        case: &Case,
        request: u64,
        command: &str,
        decision: &Decision,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(thread) = self.thread(case.board, case.issue) else {
            return false;
        };
        let allowed = match decision.decided {
            Decided::Allowed => true,
            Decided::Refused => false,
            _ => {
                let waits = thread.read(cx).referred(request).is_some();
                thread.update(cx, |thread, cx| {
                    thread.leave_referred(request, &decision.why, cx)
                });
                return waits;
            }
        };
        let settled = thread.update(cx, |thread, cx| {
            thread.settle_referred(request, allowed, cx)
        });
        if settled && !allowed {
            let instead = cto(cx)
                .map(|cto| cto.read(cx).reason_for_agent(decision, &case.folder))
                .unwrap_or_default();
            let told = format!(
                "This isn't allowed: {command}\n{instead}\nGo on without it, or ask with issue_ask if \
                 you can't."
            );
            self.remark(case.board, case.issue, &told, cx);
        }
        settled
    }

    /// Tells an issue's agent something in the middle of its turn, or else
    /// with whatever it hears next: it may get by without, so it isn't worth
    /// a turn of its own.
    fn remark(&mut self, project: ProjectId, number: u32, text: &str, cx: &mut Context<Self>) {
        let Some(thread) = self.thread(project, number) else {
            return;
        };
        if thread.read(cx).hears_meanwhile() {
            let text = text.to_string();
            thread.update(cx, |thread, cx| thread.send_from_helm(text, cx));
        } else {
            self.change(project, cx, |board| {
                board.mention(number, text);
                ((), Vec::new())
            });
        }
    }

    /// A verdict counts only for the work it's about, so that's compared
    /// first.
    fn review_closed(&mut self, case: Case, decision: Decision, cx: &mut Context<Self>) {
        let (project, number) = (case.board, case.issue);
        let seen = self.checks.remove(&(project, number));
        let place = self
            .get(project)
            .filter(|board| board.stage(number) == Some(Stage::Checking))
            .and_then(|board| board.issue(number)?.1.place.clone());
        let (Some(seen), Some(place)) = (seen, place) else {
            return;
        };
        let task = cx.spawn(async move |this, cx| {
            let same = cx
                .background_executor()
                .spawn(async move { work_in(&place).is_ok_and(|now| now == seen) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.jobs.remove(&(project, number));
                let checking = this
                    .get(project)
                    .is_some_and(|board| board.stage(number) == Some(Stage::Checking));
                if !checking {
                    return;
                }
                if !same {
                    // Someone changed it: it's looked at again, as it is now.
                    this.change(project, cx, |board| {
                        ((), board.turn_ended(number, now_ms()))
                    });
                    return;
                }
                this.file(&case, &decision, cx);
                match &decision.decided {
                    Decided::SentBack { points } => {
                        let (points, now) = (points.clone(), now_ms());
                        this.change(project, cx, |board| {
                            ((), board.send_back_by_cto(number, &points, now))
                        });
                    }
                    decided => {
                        let looked = Looked {
                            good: *decided == Decided::Approved,
                            why: decision.why.clone(),
                        };
                        this.change(project, cx, |board| ((), board.checked(number, looked)));
                    }
                }
            });
        });
        self.jobs.insert((project, number), task);
    }

    /// The human changes what the CTO decided. Returns what came of it, when
    /// that isn't plain: an issue made to follow it up, say.
    pub fn overrule(
        &mut self,
        ruled: &Ruled,
        choice: Option<usize>,
        text: &str,
        cx: &mut Context<Self>,
    ) -> Result<Option<String>, String> {
        let (project, number) = (ruled.board, ruled.issue);
        if self.get(project).is_none() {
            return Err("This project's board is gone.".into());
        }
        let now = now_ms();
        let (to, note) = match (&ruled.matter, &ruled.decision.decided) {
            (Matter::Question { id, options, .. }, Decided::Picked { .. }) => {
                let follow = self
                    .change(project, cx, |board| {
                        match board.overrule(number, *id, choice, text, now) {
                            Ok((follow, effects)) => (Ok(follow), effects),
                            Err(error) => (Err(error), Vec::new()),
                        }
                    })
                    .unwrap_or_else(|| Err("This project's board is gone.".into()))?;
                let picked = choice.and_then(|choice| options.get(choice));
                let to = [
                    picked.map_or(String::new(), |option| option.label.clone()),
                    text.trim().to_string(),
                ];
                let to: Vec<String> = to.into_iter().filter(|part| !part.is_empty()).collect();
                (
                    to.join(". "),
                    follow.map(|follow| format!("T{number} is merged, so T{follow} changes it.")),
                )
            }
            (Matter::Command { command, .. }, decided) => {
                let worktree = self
                    .get(project)
                    .and_then(|board| board.issue(number)?.1.place.clone())
                    .map(|place| place.worktree)
                    .unwrap_or_default();
                let allowed = self
                    .get(project)
                    .map(|board| board.settings.commands.clone())
                    .unwrap_or_default();
                let names = board::names_of(command, &allowed, &worktree);
                if names.is_empty() {
                    return Err("There's no short name for that command. Change what agents may run in the board's settings.".into());
                }
                let named = names.join(", ");
                let refused = *decided == Decided::Refused;
                self.change(project, cx, |board| {
                    for name in &names {
                        if refused {
                            board.allow_command(name);
                        } else {
                            board.always_ask_me(name);
                        }
                    }
                    ((), Vec::new())
                });
                if refused {
                    let at_work = self
                        .get(project)
                        .is_some_and(|board| board.stage(number) == Some(Stage::Working));
                    if let Some(thread) = self.thread(project, number).filter(|_| at_work) {
                        let told = format!("The human allows this after all: {command}");
                        thread.update(cx, |thread, cx| thread.send_from_helm(told, cx));
                    }
                    (format!("Always allow {named}"), None)
                } else {
                    (format!("Ask me about {named} each time"), None)
                }
            }
            (Matter::Review { .. }, Decided::SentBack { .. }) => {
                self.change(project, cx, |board| match board.take_as_is(number, now) {
                    Ok(effects) => (Ok(()), effects),
                    Err(error) => (Err(error), Vec::new()),
                })
                .unwrap_or_else(|| Err("This project's board is gone.".into()))?;
                ("Took it as it was".into(), None)
            }
            _ => return Err("There's nothing to change about that.".into()),
        };
        if let Some(cto) = cto(cx) {
            cto.update(cx, |cto, cx| cto.overruled(ruled.id, &to, cx));
        }
        self.teach(project, cx);
        Ok(note)
    }

    /// Tells the CTO what the human decided here.
    fn teach(&mut self, project: ProjectId, cx: &mut Context<Self>) {
        let (Some(cto), Some(folder)) = (cto(cx), self.folder(project, cx)) else {
            return;
        };
        if let Some(board) = self.get(project) {
            cto.update(cx, |cto, cx| cto.hear(board, &folder, cx));
        }
    }

    /// The CTO needn't go on with what matches.
    fn withdraw(
        &mut self,
        project: ProjectId,
        number: u32,
        which: impl Fn(&Matter) -> bool + 'static,
        cx: &mut Context<Self>,
    ) {
        if let Some(cto) = cto(cx) {
            cx.defer(move |cx| {
                cto.update(cx, |cto, cx| {
                    cto.withdraw(
                        |case| case.board == project && case.issue == number && which(&case.matter),
                        cx,
                    )
                })
            });
        }
    }

    fn deliver(&mut self, project: ProjectId, number: u32, question: u64, cx: &mut Context<Self>) {
        let answer = self
            .get(project)
            .and_then(|board| board.answer_for_agent(number, question));
        let Some(answer) = answer else {
            return;
        };
        if let Some(waiting) = self.waiting.remove(&(project, question))
            && waiting
                .reply
                .try_send(ToolReply::ok(answer.clone()))
                .is_ok()
        {
            return;
        }
        if let Some(thread) = self.thread(project, number) {
            thread.update(cx, |thread, cx| thread.send_from_helm(answer, cx));
        }
    }

    fn tell_human(&mut self, project: ProjectId, number: u32, cx: &mut Context<Self>) {
        let Some(board) = self.get(project) else {
            return;
        };
        let Some((_, work)) = board.issue(number) else {
            return;
        };
        let news = match board.stage(number) {
            Some(Stage::Stuck) => work.stuck.clone().map(|why| format!("Stuck: {why}")),
            Some(Stage::Review) => Some("Ready to merge".into()),
            _ => work
                .asks_human()
                .map(|question| format!("Asks: {}", question.text)),
        };
        if let (Some(news), Some(thread)) = (news, work.thread) {
            cx.emit(IssueNews {
                thread,
                moment: Moment::Issue(news),
            });
        }
    }

    /// Commits what's left in an issue's folder and merges the human's branch
    /// into its own, so that what they look at is what they'd get.
    fn update_branch(&mut self, project: ProjectId, number: u32, cx: &mut Context<Self>) {
        let place = self
            .get(project)
            .and_then(|board| board.issue(number)?.1.place.clone());
        let task = cx.spawn(async move |this, cx| {
            let updated = match place {
                Some(place) => {
                    cx.background_executor()
                        .spawn(async move { bring_up_to_date(&place, number) })
                        .await
                }
                None => Updated::Failed("its folder is missing".into()),
            };
            let _ = this.update(cx, |this, cx| {
                this.jobs.remove(&(project, number));
                this.change(project, cx, |board| {
                    ((), board.updated(number, updated, now_ms()))
                });
            });
        });
        self.jobs.insert((project, number), task);
    }

    /// Merges a finished issue into the human's checkout at `root`: what they
    /// `reviewed`, or nothing.
    pub fn merge(
        &mut self,
        project: ProjectId,
        number: u32,
        root: PathBuf,
        reviewed: WorkSnapshot,
        cx: &mut Context<Self>,
    ) {
        let begun = self
            .board_mut(project)
            .is_some_and(|board| board.begin_merge(number));
        let Some(board) = self.get(project).filter(|_| begun) else {
            return;
        };
        let Some((task, work)) = board.issue(number) else {
            return;
        };
        let (title, place) = (task.title.clone(), work.place.clone());
        cx.notify();
        let task = cx.spawn(async move |this, cx| {
            let merged = cx
                .background_executor()
                .spawn(async move {
                    let place = place.ok_or(NotMerged::why("Its folder is missing."))?;
                    merge_issue(&root, &place, number, &title, &reviewed)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.jobs.remove(&(project, number));
                let cleared = this
                    .get(project)
                    .and_then(|board| board.issue(number)?.1.place.clone())
                    .filter(|_| merged.is_ok());
                this.change(project, cx, |board| {
                    let effects = match merged {
                        Ok(commit) => board.merged(number, &commit, now_ms()),
                        Err(NotMerged { why, again }) => board.not_merged(number, &why, again),
                    };
                    ((), effects)
                });
                // The branch stays; its folder isn't needed any more.
                if let Some(place) = cleared {
                    this.clear_away(project, number, place, cx);
                }
            });
        });
        self.jobs.insert((project, number), task);
    }

    fn clear_away(
        &mut self,
        project: ProjectId,
        number: u32,
        place: Place,
        cx: &mut Context<Self>,
    ) {
        let task = cx.background_executor().spawn(async move {
            let removed = helm_git::Repo::discover(&place.worktree)
                .and_then(|repo| repo.main_worktree().ok())
                .and_then(|root| helm_git::Repo::discover(&root))
                .map(|repo| repo.remove_worktree(&place.worktree, false));
            if let Some(Err(error)) = removed {
                tracing::info!(%error, number, "left a merged issue's folder in place");
            }
        });
        self.jobs.insert((project, number), task);
    }

    /// Adds an issue the human wrote, or one from elsewhere. With an `agent`
    /// it runs on that, whichever seat takes it.
    #[allow(clippy::too_many_arguments)]
    pub fn add(
        &mut self,
        project: ProjectId,
        title: &str,
        detail: &str,
        source: Source,
        deps: &[u32],
        later: bool,
        agent: Option<AgentPick>,
        cx: &mut Context<Self>,
    ) -> Result<u32, String> {
        self.open(project, cx);
        self.change(project, cx, |board| {
            // Both at once: a free seat may take it right away.
            let added = board
                .add(title, detail, source, deps, later, now_ms())
                .and_then(|number| board.set_agent(number, agent).map(|()| number));
            match added {
                Ok(number) => (Ok(number), vec![BoardEffect::Fill]),
                Err(error) => (Err(error.to_string()), Vec::new()),
            }
        })
        .unwrap_or_else(|| Err("This project's board is gone.".into()))
    }
}

/// Why a merge didn't happen, and whether to bring the branch up to date and
/// have it looked at again.
struct NotMerged {
    why: String,
    again: bool,
}

impl NotMerged {
    fn why(why: impl Into<String>) -> Self {
        Self {
            why: why.into(),
            again: false,
        }
    }
}

/// Finished work as it is now, by git's own hashes.
fn work_in(place: &Place) -> Result<WorkSnapshot, String> {
    let (repo, worktree) = repos_of(place)?;
    let incoming = repo
        .incoming(&place.branch, Some(&worktree))
        .map_err(|error| error.to_string())?;
    Ok(WorkSnapshot {
        base: incoming.base,
        tree: incoming.tree,
    })
}

/// The same, with the last commit on its branch and what it changed.
fn changes_in(place: &Place) -> Result<(WorkSnapshot, String, String), String> {
    let (repo, worktree) = repos_of(place)?;
    let read = || {
        let commit = repo.branch_commit(&place.branch)?;
        let incoming = repo.incoming(&place.branch, Some(&worktree))?;
        let files = repo.incoming_files(&incoming)?;
        // Every file is named, even when not all of the changes fit.
        let mut text: String = files
            .iter()
            .map(|file| format!("{}\n", file.path))
            .collect();
        for file in &files {
            if text.len() > MAX_DIFF {
                break;
            }
            text.push('\n');
            text.push_str(&repo.incoming_diff(&incoming, file)?);
        }
        let snapshot = WorkSnapshot {
            base: incoming.base,
            tree: incoming.tree,
        };
        Ok::<_, helm_git::Error>((snapshot, commit, text))
    };
    read().map_err(|error| error.to_string())
}

fn repos_of(place: &Place) -> Result<(helm_git::Repo, helm_git::Repo), String> {
    let missing = || "Its folder is missing.".to_string();
    let worktree = helm_git::Repo::discover(&place.worktree).ok_or_else(missing)?;
    let root = worktree
        .main_worktree()
        .map_err(|error| error.to_string())?;
    let repo = helm_git::Repo::discover(&root).ok_or_else(missing)?;
    Ok((repo, worktree))
}

fn bring_up_to_date(place: &Place, number: u32) -> Updated {
    let Some(repo) = helm_git::Repo::discover(&place.worktree) else {
        return Updated::Failed("its folder is missing".into());
    };
    if let Err(error) = repo.commit_all(&format!("Uncommitted work on T{number}")) {
        return Updated::Failed(format!("committing what was left: {error}"));
    }
    // Started from no branch: there's none to follow.
    let Some(base) = &place.base else {
        return Updated::Clean;
    };
    let _still = helm_arch::hold_still();
    match merge_branch(&repo, base, &format!("Merge {base} into T{number}"), false) {
        MergeResult::Merged { .. } | MergeResult::UpToDate => Updated::Clean,
        MergeResult::Conflicts(files) => Updated::Conflicts(files),
        MergeResult::Changed => Updated::Failed("it changed meanwhile".into()),
        MergeResult::Failed(error) => Updated::Failed(error),
    }
}

/// Merges an issue's branch into the checkout at `root`, which has to be on
/// the branch the issue started from.
fn merge_issue(
    root: &Path,
    place: &Place,
    number: u32,
    title: &str,
    reviewed: &WorkSnapshot,
) -> Result<String, NotMerged> {
    let main = helm_git::Repo::discover(root)
        .ok_or_else(|| NotMerged::why("The project's folder isn't a git repository any more."))?;
    let failed = |error: helm_git::Error| NotMerged::why(error.to_string());
    let current = main.status().map_err(failed)?.branch;
    if let Some(base) = &place.base
        && current.as_deref() != Some(base.as_str())
    {
        return Err(NotMerged::why(match current {
            Some(current) => {
                format!(
                    "Your checkout is on {current}, not {base}. Switch to {base} to merge this."
                )
            }
            None => format!("Your checkout isn't on a branch. Switch to {base} to merge this."),
        }));
    }
    let worktree = helm_git::Repo::discover(&place.worktree);
    let now = main
        .incoming(&place.branch, worktree.as_ref())
        .map_err(failed)?;
    // By its commit, as the branch could still move.
    let commit = main.branch_commit(&place.branch).map_err(failed)?;
    let committed = main.incoming_commit(&commit).map_err(failed)?;
    if !is_work(&now, reviewed) || !is_work(&committed, reviewed) {
        return Err(NotMerged {
            why: "It changed since you looked at it.".into(),
            again: true,
        });
    }
    let _still = helm_arch::hold_still();
    match merge_branch(&main, &commit, &format!("T{number}: {title}"), false) {
        MergeResult::Merged { commit, .. } => Ok(commit),
        MergeResult::UpToDate => Ok(commit.chars().take(7).collect()),
        MergeResult::Conflicts(_) => Err(NotMerged {
            why: "It conflicts with what's on your branch now.".into(),
            again: true,
        }),
        MergeResult::Changed => Err(NotMerged::why("It changed meanwhile.")),
        MergeResult::Failed(error) => Err(NotMerged::why(error)),
    }
}

fn store(cx: &App) -> Option<Store> {
    AppState::global(cx).store().cloned()
}

/// Why agents can't work in a folder, if they can't. Reads the disk.
pub fn cant_run(root: &Path) -> Option<&'static str> {
    match helm_git::Repo::discover(root) {
        None => Some("Agents work in git worktrees, and this folder isn't a git repository."),
        Some(repo) if !repo.has_commits() => {
            Some("Agents branch from a commit, and this repository has none yet.")
        }
        Some(_) => None,
    }
}

/// What an issue's line is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Quiet,
    Busy,
    /// It waits for the human's answer.
    Waits,
    /// Something is wrong that only the human can put right.
    Trouble,
    /// Finished, for the human to look at.
    ToMerge,
}

/// Where an issue stands, in a line. `None` when its column says it all.
/// `thread` is the one its agent works in, for what that's doing.
pub fn standing(
    issue: &Issue,
    work: &Work,
    stage: &Stage,
    thread: Option<&ThreadModel>,
) -> Option<(Tone, String)> {
    let busy = |text: &str| (Tone::Busy, text.to_string());
    Some(match stage {
        Stage::Later => (Tone::Quiet, "Set aside".into()),
        Stage::Blocked(numbers) => (Tone::Quiet, format!("Waits for {}", listed(numbers))),
        Stage::Ready | Stage::Cancelled => return None,
        Stage::Resuming => (Tone::Quiet, "Goes on when an agent is free".into()),
        Stage::Asking | Stage::Working if work.asks_human().is_some() => {
            (Tone::Waits, format!("Asks: {}", work.asks_human()?.text))
        }
        Stage::Asking => busy("Checking what you'd decide"),
        Stage::Working => match thread {
            Some(thread) if !thread.pending_requests().is_empty() => {
                (Tone::Waits, "Needs your approval".into())
            }
            Some(thread) if thread.needs_sign_in() => (Tone::Waits, "Needs you to sign in".into()),
            thread => thread
                .and_then(thread_activity)
                .map_or_else(|| busy("Working"), |doing| busy(&doing)),
        },
        Stage::Stuck => (Tone::Trouble, work.stuck.clone()?),
        Stage::Updating => busy("Checking it against your branch"),
        Stage::Checking => busy("Reviewing it for you"),
        Stage::Review => match &work.merge_error {
            Some(error) => (Tone::Trouble, error.clone()),
            None => (Tone::ToMerge, issue.summary.clone()?),
        },
        Stage::Merging => busy("Merging"),
        Stage::Done => (Tone::Quiet, "Merged".into()),
    })
}

/// The same, as the title of all there is about it.
pub fn stands(work: &Work, stage: &Stage, cx: &App) -> String {
    let agent = work
        .harness
        .as_deref()
        .map(|id| AppState::global(cx).harness_name(id))
        .unwrap_or_else(|| "An agent".into());
    match stage {
        Stage::Later => "Set aside".into(),
        Stage::Blocked(numbers) => format!("Waits for {} to be merged", listed(numbers)),
        Stage::Ready => "Next free agent takes it".into(),
        Stage::Resuming => "Goes on when an agent is free".into(),
        Stage::Working => format!("{agent} is working on it"),
        Stage::Asking if work.asks_human().is_none() => {
            format!("{agent} waits for an answer")
        }
        Stage::Asking => format!("{agent} waits for your answer"),
        Stage::Stuck => "Needs you".into(),
        Stage::Updating => "Checking it against your branch".into(),
        Stage::Checking => "Reviewing it for you".into(),
        Stage::Review => "Ready to merge".into(),
        Stage::Merging => "Merging…".into(),
        Stage::Done => match &work.merged {
            Some(commit) => format!("Merged as {commit}"),
            None => "Merged".into(),
        },
        Stage::Cancelled => "Cancelled".into(),
    }
}

/// The model that was chosen, by name; `None` when it's left to the agent.
pub fn model_name(pick: &AgentPick, cx: &App) -> Option<String> {
    let model = pick.model.as_deref()?;
    let setting = AppState::global(cx).model_setting(&pick.harness);
    Some(setting.map_or_else(|| model.to_string(), |setting| setting.choice_label(model)))
}

/// What an agent runs on, in a line, such as "Claude Code · Opus · High".
pub fn runs_on(pick: &AgentPick, cx: &App) -> String {
    let state = AppState::global(cx);
    let level = pick.reasoning.as_deref().map(|level| {
        let setting = state.reasoning_for_model(&pick.harness, pick.model.as_deref());
        setting.map_or_else(|| level.to_string(), |setting| setting.choice_label(level))
    });
    let parts = [
        Some(state.harness_name(&pick.harness)),
        model_name(pick, cx),
        level,
    ];
    parts.into_iter().flatten().collect::<Vec<_>>().join(" · ")
}

/// What happened with an issue so far, in order: when, who, and what.
pub fn history(issue: &Issue, work: &Work) -> Vec<(i64, &'static str, String)> {
    let notes = issue.notes.iter().map(|note| {
        let by = match note.by.as_str() {
            "human" => "You",
            "cto" => "Reviewed for you",
            _ => "Agent",
        };
        (note.at, by, note.text.clone())
    });
    let answers = work.questions.iter().filter_map(|question| {
        let answer = question.answer.as_ref()?;
        let text = format!("{}\n→ {}", question.text, question.answer_text()?);
        let by = match answer.by {
            By::Human => "Asked, and you answered",
            By::Cto => "Asked, and answered for you",
        };
        Some((answer.at, by, text))
    });
    let mut lines: Vec<_> = notes.chain(answers).collect();
    lines.sort_by_key(|(at, _, _)| *at);
    lines
}

/// Issues by number, such as "T3, T4".
pub fn listed(numbers: &[u32]) -> String {
    let numbers: Vec<String> = numbers.iter().map(|number| format!("T{number}")).collect();
    numbers.join(", ")
}

/// Commands worth allowing in a project, from the files that say how it's
/// built. The human picks.
pub fn suggested_commands(root: &Path) -> Vec<String> {
    let has = |name: &str| root.join(name).is_file();
    let mut commands: Vec<String> = Vec::new();
    let mut add = |list: &[&str]| commands.extend(list.iter().map(|command| command.to_string()));
    if has("Cargo.toml") {
        add(&[
            "cargo build",
            "cargo check",
            "cargo clippy",
            "cargo fmt",
            "cargo test",
        ]);
    }
    if has("go.mod") {
        add(&["go build", "go test", "go vet"]);
    }
    if has("Package.swift") {
        add(&["swift build", "swift test"]);
    }
    if has("pyproject.toml") || has("pytest.ini") || has("requirements.txt") {
        add(&["pytest"]);
    }
    if has("package.json") {
        let manager = match () {
            _ if has("pnpm-lock.yaml") => "pnpm",
            _ if has("yarn.lock") => "yarn",
            _ if has("bun.lock") || has("bun.lockb") => "bun",
            _ => "npm",
        };
        let scripts = std::fs::read_to_string(root.join("package.json"))
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .and_then(|package| Some(package.get("scripts")?.as_object()?.clone()))
            .unwrap_or_default();
        for script in ["build", "check", "format", "lint", "test", "typecheck"] {
            if scripts.contains_key(script) {
                commands.push(format!("{manager} run {script}"));
            }
        }
        if scripts.contains_key("test") {
            commands.push(format!("{manager} test"));
        }
    }
    commands
}

#[cfg(test)]
mod tests {
    use helm_core::cto::{LogEntry, Logged};
    use helm_store::Store;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use async_channel::Receiver;
    use gpui_kit::{AppContext as _, Entity, TestAppContext};
    use helm_acp::{AgentCommand, AgentHandle, AgentOutput, Steered};
    use helm_core::board::{BoardEffect, Place, Source, Stage, Updated};
    use helm_core::swarm::{ToolReply, WorkSnapshot};
    use helm_core::{ProjectId, StopReason, ThreadEvent};
    use helm_harness::Harness;
    use helm_mcp::IssueSeat;
    use serde_json::json;

    use super::{
        ANSWER_WAIT, Boards, BoardsGlobal, bring_up_to_date, keep_local, merge_issue,
        suggested_commands,
    };
    use crate::cto::{Cto, CtoGlobal};
    use crate::thread::{ThreadModel, ThreadStatus};

    fn git(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .args(["-c", "user.name=T", "-c", "user.email=t@example.com"])
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    /// A repository on `main`, and an issue's worktree beside it.
    fn repo(dir: &Path) -> (PathBuf, Place) {
        let root = dir.join("main");
        std::fs::create_dir(&root).unwrap();
        git(&root, &["init", "-q", "-b", "main"]);
        git(&root, &["config", "user.name", "T"]);
        git(&root, &["config", "user.email", "t@example.com"]);
        std::fs::write(root.join("a.txt"), "one\n").unwrap();
        git(&root, &["add", "-A"]);
        git(&root, &["commit", "-qm", "First"]);
        let worktree = dir.join("t1");
        let path = worktree.to_string_lossy().into_owned();
        git(
            &root,
            &["worktree", "add", "-q", "-b", "helm/board/t1", &path],
        );
        let place = Place {
            worktree,
            branch: "helm/board/t1".into(),
            base: Some("main".into()),
        };
        (root, place)
    }

    fn look(root: &Path, place: &Place) -> WorkSnapshot {
        let repo = helm_git::Repo::discover(root).unwrap();
        let worktree = helm_git::Repo::discover(&place.worktree);
        let incoming = repo.incoming(&place.branch, worktree.as_ref()).unwrap();
        WorkSnapshot {
            base: incoming.base,
            tree: incoming.tree,
        }
    }

    #[test]
    fn what_was_looked_at_is_what_gets_merged() {
        let dir = tempfile::tempdir().unwrap();
        let (root, place) = repo(dir.path());
        std::fs::write(place.worktree.join("b.txt"), "new\n").unwrap();
        // What the agent left uncommitted counts.
        assert_eq!(bring_up_to_date(&place, 1), Updated::Clean);
        let seen = look(&root, &place);
        // The agent, or the human in its thread, changes something after.
        std::fs::write(place.worktree.join("c.txt"), "later\n").unwrap();
        let refused = merge_issue(&root, &place, 1, "Add b", &seen).err().unwrap();
        assert!(refused.again, "{}", refused.why);
        assert!(!root.join("b.txt").exists());

        assert_eq!(bring_up_to_date(&place, 1), Updated::Clean);
        let seen = look(&root, &place);
        // Not into whatever else is checked out, nor over unsaved work.
        git(&root, &["switch", "-qc", "other"]);
        let refused = merge_issue(&root, &place, 1, "Add b", &seen).err().unwrap();
        assert!(!refused.again && refused.why.contains("Switch to main"));
        git(&root, &["switch", "-q", "main"]);
        std::fs::write(root.join("a.txt"), "mine\n").unwrap();
        let refused = merge_issue(&root, &place, 1, "Add b", &seen).err().unwrap();
        assert!(!refused.again && refused.why.contains("uncommitted"));
        git(&root, &["checkout", "-q", "a.txt"]);

        assert!(merge_issue(&root, &place, 1, "Add b", &seen).is_ok());
        assert!(root.join("b.txt").exists() && root.join("c.txt").exists());
        assert_eq!(git(&root, &["log", "-1", "--format=%s"]), "T1: Add b");
    }

    #[test]
    fn a_branch_follows_the_humans_or_says_what_conflicts() {
        let dir = tempfile::tempdir().unwrap();
        let (root, place) = repo(dir.path());
        std::fs::write(place.worktree.join("a.txt"), "theirs\n").unwrap();
        std::fs::write(root.join("c.txt"), "mine\n").unwrap();
        git(&root, &["add", "-A"]);
        git(&root, &["commit", "-qm", "Mine"]);
        assert_eq!(bring_up_to_date(&place, 1), Updated::Clean);
        assert!(place.worktree.join("c.txt").exists());
        let seen = look(&root, &place);

        std::fs::write(root.join("a.txt"), "mine\n").unwrap();
        git(&root, &["commit", "-qam", "Mine too"]);
        assert_eq!(
            bring_up_to_date(&place, 1),
            Updated::Conflicts(vec!["a.txt".into()])
        );
        // The same when it's found while merging, and nothing is left behind.
        let refused = merge_issue(&root, &place, 1, "Change a", &seen)
            .err()
            .unwrap();
        assert!(refused.again);
        assert_eq!(git(&root, &["status", "--porcelain"]), "");
    }

    #[test]
    fn an_agent_on_a_board_cannot_push() {
        let dir = tempfile::tempdir().unwrap();
        let (root, _) = repo(dir.path());
        let remote = dir.path().join("remote.git");
        let path = remote.to_string_lossy().into_owned();
        git(dir.path(), &["init", "-q", "--bare", &path]);
        git(&root, &["remote", "add", "origin", &path]);
        let mut env: Vec<(String, String)> = std::env::vars().collect();
        env.push(("GH_TOKEN".into(), "secret".into()));
        keep_local(&mut env);
        assert!(!env.iter().any(|(name, _)| name == "GH_TOKEN"));
        let push = |env: Vec<(String, String)>| {
            Command::new("git")
                .args(["push", "-q", "origin", "main"])
                .current_dir(&root)
                .env_clear()
                .envs(env)
                // It would look the made-up address up otherwise.
                .env("GIT_SSH_COMMAND", "false")
                .output()
                .unwrap()
                .status
                .success()
        };
        assert!(!push(env));
        assert!(push(std::env::vars().collect()), "the human still can");
    }

    #[test]
    fn suggests_commands_from_what_is_there() {
        let dir = tempfile::tempdir().unwrap();
        assert!(suggested_commands(dir.path()).is_empty());
        std::fs::write(
            dir.path().join("package.json"),
            r#"{"scripts":{"test":"vitest","build":"vite","deploy":"x"}}"#,
        )
        .unwrap();
        std::fs::write(dir.path().join("pnpm-lock.yaml"), "").unwrap();
        assert_eq!(
            suggested_commands(dir.path()),
            ["pnpm run build", "pnpm run test", "pnpm test"]
        );
        std::fs::write(dir.path().join("Cargo.toml"), "").unwrap();
        assert!(suggested_commands(dir.path()).contains(&"cargo test".to_string()));
    }

    struct Setup {
        boards: Entity<Boards>,
        thread: Entity<ThreadModel>,
        seat: IssueSeat,
        sent: Receiver<AgentCommand>,
        worktree: PathBuf,
        _dir: tempfile::TempDir,
    }

    /// A running board with one issue, which its agent works on.
    fn setup(cx: &mut TestAppContext) -> Setup {
        cx.update(crate::app_state::init_for_tests);
        let dir = tempfile::tempdir().unwrap();
        let (_, place) = repo(dir.path());
        let project = ProjectId::new();
        let boards = cx.new(|_| Boards::new());
        cx.update(|cx| cx.set_global(BoardsGlobal(boards.clone())));
        let start = boards.update(cx, |boards, cx| {
            boards.open(project, cx);
            boards
                .add(project, "Fix it", "", Source::Human, &[], false, None, cx)
                .unwrap();
            let board = boards.board_mut(project).unwrap();
            board.start();
            board.fill(0).remove(0)
        });
        let seat = IssueSeat { project, number: 1 };
        let (handle, sent) = AgentHandle::channel(0);
        let (worktree, kept) = (place.worktree.clone(), place.worktree.clone());
        let thread = cx.new(|_| {
            let harness = Harness::unknown("Fake");
            let mut thread = ThreadModel::new(project, "demo".into(), worktree, harness);
            thread.id = start.thread;
            thread.issue = Some(seat);
            thread
        });
        thread.update(cx, |thread, cx| thread.connect_for_tests(handle, cx));
        boards.update(cx, |boards, cx| {
            boards.issue_ready(project, 1, Ok((thread.clone(), place)), cx)
        });
        cx.run_until_parked();
        Setup {
            boards,
            thread,
            seat,
            sent,
            worktree: kept,
            _dir: dir,
        }
    }

    impl Setup {
        /// What the agent was told by a prompt.
        fn told(&self) -> String {
            match self.sent.try_recv() {
                Ok(AgentCommand::Prompt { messages, .. }) => messages[0].text.clone(),
                other => panic!("expected a prompt: {other:?}"),
            }
        }

        /// What it was told during its turn, which it takes.
        fn told_meanwhile(&self, cx: &mut TestAppContext) -> String {
            match self.sent.try_recv() {
                Ok(AgentCommand::Steer { ids, messages }) => {
                    let outcome = Steered::Joined;
                    self.thread.update(cx, |thread, cx| {
                        thread.output_for_tests(AgentOutput::Steered { ids, outcome }, cx)
                    });
                    messages[0].text.clone()
                }
                other => panic!("expected a message for its turn: {other:?}"),
            }
        }

        fn call(
            &self,
            tool: &str,
            args: serde_json::Value,
            cx: &mut TestAppContext,
        ) -> Receiver<ToolReply> {
            let (reply, answer) = async_channel::bounded(1);
            self.boards.update(cx, |boards, cx| {
                boards.call_tool(self.seat, tool, &args, reply, cx)
            });
            answer
        }

        fn ask(&self, cx: &mut TestAppContext) -> Receiver<ToolReply> {
            let args = json!({
                "question": "Which?",
                "options": [{ "label": "A" }, { "label": "B" }],
                "hard_to_undo": false,
            });
            self.call("issue_ask", args, cx)
        }

        fn answer(&self, cx: &mut TestAppContext) {
            self.boards.update(cx, |boards, cx| {
                let board = boards.get(self.seat.project).unwrap();
                let question = board.work[&1].open_question().unwrap().id;
                boards
                    .answer(self.seat.project, 1, question, Some(1), "", cx)
                    .unwrap()
            });
        }

        fn turn_ends(&self, stop_reason: StopReason, cx: &mut TestAppContext) {
            self.thread.update(cx, |thread, cx| {
                let turn = thread.transcript.open_turn().expect("a turn under way");
                let ended = ThreadEvent::TurnEnded {
                    turn,
                    stop_reason,
                    error: None,
                };
                thread.output_for_tests(AgentOutput::Events(vec![ended]), cx)
            });
            cx.run_until_parked();
        }

        fn stage(&self, cx: &mut TestAppContext) -> Stage {
            self.boards.read_with(cx, |boards, _| {
                boards.get(self.seat.project).unwrap().stage(1).unwrap()
            })
        }
    }

    #[gpui_kit::test]
    fn a_question_answered_soon_is_answered_in_the_call(cx: &mut TestAppContext) {
        let setup = setup(cx);
        assert!(setup.told().starts_with("Work on T1: Fix it"));
        let reply = setup.ask(cx);
        assert!(reply.is_empty(), "it waits");
        setup.answer(cx);
        let reply = reply.try_recv().unwrap();
        assert!(reply.text.ends_with("“Which?”: B") && !reply.is_error);
        assert!(setup.sent.is_empty(), "and it isn't told twice");
    }

    #[gpui_kit::test]
    fn a_question_answered_later_comes_as_a_message(cx: &mut TestAppContext) {
        let setup = setup(cx);
        setup.told();
        let reply = setup.ask(cx);
        cx.executor().advance_clock(ANSWER_WAIT * 2);
        cx.run_until_parked();
        assert!(reply.try_recv().unwrap().text.contains("no answer yet"));
        // While it works on, or once it has stopped for the answer.
        setup.answer(cx);
        assert!(setup.told_meanwhile(cx).ends_with(": B"));
        setup.ask(cx);
        setup.turn_ends(StopReason::EndTurn, cx);
        assert_eq!(setup.stage(cx), Stage::Asking);
        setup.answer(cx);
        assert_eq!(setup.stage(cx), Stage::Working);
        assert!(setup.told().ends_with(": B"));
    }

    #[gpui_kit::test]
    fn an_agent_that_stops_is_told_to_go_on_but_not_when_the_human_stopped_it(
        cx: &mut TestAppContext,
    ) {
        let setup = setup(cx);
        setup.told();
        setup.turn_ends(StopReason::EndTurn, cx);
        assert!(setup.told().contains("isn't finished"));
        setup.thread.update(cx, |thread, cx| thread.cancel(cx));
        assert!(matches!(setup.sent.try_recv(), Ok(AgentCommand::Cancel)));
        setup.turn_ends(StopReason::Cancelled, cx);
        assert_eq!(setup.stage(cx), Stage::Stuck);
        assert!(setup.sent.is_empty());
        // The human talks to it, and then has the board take it again.
        setup
            .thread
            .update(cx, |thread, cx| thread.send_prompt("try b".into(), cx));
        cx.run_until_parked();
        assert_eq!(setup.told(), "try b");
        assert_eq!(setup.stage(cx), Stage::Working);
        setup.turn_ends(StopReason::EndTurn, cx);
        assert_eq!(setup.stage(cx), Stage::Stuck);
        setup.boards.update(cx, |boards, cx| {
            boards.change(setup.seat.project, cx, |board| ((), board.unstick(1, "")))
        });
        assert!(setup.told().starts_with("Carry on with T1"));
    }

    #[gpui_kit::test]
    fn an_agent_that_cannot_work_says_why(cx: &mut TestAppContext) {
        let setup = setup(cx);
        for tell in ["Work on T1", "You stopped because of an error"] {
            assert!(setup.told().starts_with(tell));
            setup.thread.update(cx, |thread, cx| {
                let turn = thread.transcript.open_turn().unwrap();
                let ended = ThreadEvent::TurnEnded {
                    turn,
                    stop_reason: StopReason::Error,
                    error: Some("That model isn't in your plan.".into()),
                };
                thread.output_for_tests(AgentOutput::Events(vec![ended]), cx)
            });
            cx.run_until_parked();
        }
        assert!(setup.sent.is_empty());
        setup.boards.read_with(cx, |boards, _| {
            let board = boards.get(setup.seat.project).unwrap();
            assert_eq!(
                board.work[&1].stuck.as_deref(),
                Some("Its agent failed: That model isn't in your plan.")
            );
        });
    }

    #[gpui_kit::test]
    fn an_agent_that_crashes_is_started_again_once(cx: &mut TestAppContext) {
        let setup = setup(cx);
        setup.told();
        let crash = |cx: &mut TestAppContext| {
            setup.thread.update(cx, |thread, cx| {
                let failed = AgentOutput::Failed {
                    message: "it broke".into(),
                    stderr_tail: String::new(),
                };
                thread.output_for_tests(failed, cx)
            });
        };
        crash(cx);
        setup.boards.read_with(cx, |boards, _| {
            let board = boards.get(setup.seat.project).unwrap();
            assert_eq!(board.work[&1].attempts, 1);
        });
        // It starts again by itself, which can't work here.
        setup.thread.read_with(cx, |thread, _| {
            assert_ne!(thread.status, ThreadStatus::Idle)
        });
    }

    #[gpui_kit::test]
    fn an_allowed_command_runs_and_another_waits_with_a_way_to_allow_it(cx: &mut TestAppContext) {
        let setup = setup(cx);
        setup.told();
        let judged = |command: &str, cx: &mut TestAppContext| {
            let ask = super::Ask {
                kind: helm_core::ToolKind::Execute,
                title: command,
                command: Some(command),
                locations: &[],
                worktree: Path::new("/work/t1"),
            };
            cx.update(|cx| super::judge(setup.seat, &ask, cx))
        };
        let (verdict, rules, _) = judged("cargo test -p x", cx);
        assert!(matches!(verdict, super::Verdict::Ask(_)));
        assert_eq!(rules, ["cargo test"]);
        setup.boards.update(cx, |boards, cx| {
            boards.change(setup.seat.project, cx, |board| {
                board.allow_command(&rules[0]);
                ((), Vec::<BoardEffect>::new())
            })
        });
        assert_eq!(judged("cargo test -p x", cx).0, super::Verdict::Allow);
        let (verdict, rules, _) = judged("git push", cx);
        assert!(matches!(verdict, super::Verdict::OnlyHuman(_)));
        assert!(rules.is_empty());
    }

    /// The CTO beside the board, knowing that they like it dark.
    fn with_cto(setup: &Setup, at_work: bool, cx: &mut TestAppContext) -> Entity<Cto> {
        let cto = cx.new(|_| Cto::knowing_for_tests("Always start dark", at_work));
        cx.update(|cx| cx.set_global(CtoGlobal(cto.clone())));
        setup.boards.update(cx, |boards, cx| {
            boards
                .folders
                .borrow_mut()
                .insert(setup.seat.project, "/code/app".into());
            boards.follow_cto(&cto, cx);
        });
        cto
    }

    /// Ends the one case that's being looked at with this.
    fn cto_says(
        cto: &Entity<Cto>,
        tool: &str,
        args: serde_json::Value,
        cx: &mut TestAppContext,
    ) -> crate::cto::Case {
        let cases = cto.read_with(cx, |cto, _| cto.cases_for_tests());
        assert_eq!(cases.len(), 1, "one case is being looked at");
        let (run, thread, case) = cases.into_iter().next().unwrap();
        let (reply, answer) = async_channel::bounded(1);
        cto.update(cx, |cto, cx| cto.call_tool(run, tool, &args, reply, cx));
        let answer = answer.try_recv().unwrap();
        assert!(!answer.is_error, "{}", answer.text);
        thread.update(cx, |thread, cx| {
            let ended = ThreadEvent::TurnEnded {
                turn: thread.transcript.open_turn().expect("a turn under way"),
                stop_reason: StopReason::EndTurn,
                error: None,
            };
            thread.output_for_tests(AgentOutput::Events(vec![ended]), cx)
        });
        cx.run_until_parked();
        case
    }

    fn waits_on_human(setup: &Setup, cx: &mut TestAppContext) -> bool {
        setup.boards.read_with(cx, |boards, _| {
            let board = boards.get(setup.seat.project).unwrap();
            board.waiting_on_human().count() > 0
        })
    }

    #[gpui_kit::test]
    fn the_cto_answers_in_the_call_and_can_be_overruled(cx: &mut TestAppContext) {
        let setup = setup(cx);
        let cto = with_cto(&setup, true, cx);
        setup.told();
        let answer = setup.ask(cx);
        cx.run_until_parked();
        assert!(!waits_on_human(&setup, cx), "it's with the CTO");
        let says = json!({
            "option": 1, "why": "R1 says so.", "say": "It fits the rest.", "records": [1],
            "hard_to_undo": false, "touches": []
        });
        cto_says(&cto, "cto_answer", says, cx);
        let heard = answer.try_recv().unwrap();
        assert!(
            heard.text.contains("A. It fits the rest."),
            "{}",
            heard.text
        );
        assert!(!heard.text.contains("R1"));
        assert!(!waits_on_human(&setup, cx));

        let ruled = cto.read_with(cx, |cto, _| cto.rulings()[0].clone());
        assert_eq!(
            (ruled.outcome().as_str(), ruled.decision.why.as_str()),
            ("A", "R1 says so.")
        );
        assert!(ruled.can_be_overruled());
        setup
            .boards
            .update(cx, |boards, cx| {
                boards.overrule(&ruled, Some(1), "Always B", cx)
            })
            .unwrap();
        cx.run_until_parked();
        let told = setup.told_meanwhile(cx);
        assert!(
            told.contains("changed the answer") && told.contains("B. Always B"),
            "{told}"
        );
        cto.read_with(cx, |cto, _| {
            assert_eq!(
                cto.rulings()[0].overruled.as_ref().unwrap().to,
                "B. Always B"
            );
            // It counts from here on, and isn't learned from twice.
            let learned = cto.known().records().last().unwrap();
            assert!(
                learned.by_human && learned.choice.contains("not: A"),
                "{learned:?}"
            );
            assert_eq!(learned.topics, ["looks"]);
            assert_eq!(cto.stage(), crate::cto::Stage::Ready);
        });
        let again = setup
            .boards
            .update(cx, |boards, cx| boards.overrule(&ruled, Some(0), "", cx));
        assert!(again.is_err());
    }

    /// Somewhere to save things, with the board's project in it.
    fn with_store(setup: &Setup, cx: &mut TestAppContext) -> Store {
        let store = Store::open(&setup._dir.path().join("helm.db")).unwrap();
        store.save_project(helm_store::ProjectRecord {
            id: setup.seat.project,
            name: "app".into(),
            root: "/code/app".into(),
            collapsed: false,
            created_at: 1,
            last_opened_at: 1,
        });
        let kept = store.clone();
        cx.update(|cx| crate::app_state::init_with_store_for_tests(kept, cx));
        store
    }

    fn log_of(store: &Store) -> Vec<(i64, LogEntry)> {
        store.flush();
        store.decision_log().unwrap()
    }

    #[gpui_kit::test]
    fn the_log_keeps_a_decision_as_it_was(cx: &mut TestAppContext) {
        let setup = setup(cx);
        let store = with_store(&setup, cx);
        let cto = with_cto(&setup, true, cx);
        let said = "Dark, always";
        cto.update(cx, |cto, _| cto.remember_for_tests("m", said));
        setup.told();
        let _answer = setup.ask(cx);
        cx.run_until_parked();
        let says = json!({
            "option": 1, "why": "R1 says so.", "say": "It fits.", "records": [1],
            "hard_to_undo": false, "touches": []
        });
        cto_says(&cto, "cto_answer", says.clone(), cx);

        let head = helm_git::Repo::discover(&setup.worktree).unwrap().head();
        let log = log_of(&store);
        let [(first, entry)] = &log[..] else {
            panic!("one entry: {log:?}");
        };
        let Logged::Decision {
            ruled,
            by,
            seen,
            records,
        } = &entry.what
        else {
            panic!("{entry:?}");
        };
        assert_eq!((ruled.id, ruled.outcome().as_str()), (1, "A"));
        assert_eq!(records[0].choice, "Always start dark");
        assert!(by.is_some());
        assert!(head.is_some());
        assert_eq!((&seen.commit, &seen.tree), (&head, &None));
        let quotes = store.log_quotes().unwrap();
        assert_eq!(quotes.len(), 1);
        assert!(serde_json::to_string(&quotes[0]).unwrap().contains(said));

        // It's changed, and what it rested on too: that's news, not a new past.
        let first = (*first, entry.clone());
        let ruled = (**ruled).clone();
        setup
            .boards
            .update(cx, |boards, cx| boards.overrule(&ruled, Some(1), "", cx))
            .unwrap();
        cto.update(cx, |cto, cx| cto.edit(1, "Light", "Light", "", cx).unwrap());
        let log = log_of(&store);
        assert_eq!(log[0], first);
        let Logged::Changed {
            ruling, was, to, ..
        } = &log[1].1.what
        else {
            panic!("{log:?}");
        };
        assert_eq!((*ruling, was.as_str(), to.as_str()), (1, "A", "B"));
        assert_eq!(
            (log.len(), cto.read_with(cx, |cto, _| cto.logged())),
            (2, 2)
        );

        // Forgetting takes their words along, and nothing else.
        cto.update(cx, |cto, cx| cto.forget(cx));
        cx.run_until_parked();
        assert_eq!(log_of(&store), log);
        assert!(store.log_quotes().unwrap().is_empty());
        cto.read_with(cx, |cto, _| {
            assert!(cto.rulings().is_empty());
            assert_eq!((cto.logged(), cto.settings.last_ruling), (2, 1));
        });
        cto.update(cx, |cto, cx| cto.clear_log(cx));
        assert!(log_of(&store).is_empty());
    }

    #[gpui_kit::test]
    fn the_log_says_from_when_to_when_it_decided(cx: &mut TestAppContext) {
        let setup = setup(cx);
        let store = with_store(&setup, cx);
        let cto = with_cto(&setup, false, cx);
        let project = setup.seat.project;
        let news = |store: &Store, from: usize| -> Vec<Logged> {
            let log = log_of(store).into_iter().skip(from);
            log.map(|(_, entry)| {
                assert_eq!(
                    (entry.board, entry.project.as_str()),
                    (project, "/code/app")
                );
                entry.what
            })
            .collect()
        };
        let from_the_log = |cx: &mut TestAppContext| {
            store.flush();
            let said = store.logged_switches().unwrap();
            setup
                .boards
                .update(cx, |boards, cx| boards.log_from(said, cx));
            cx.run_until_parked();
        };
        from_the_log(cx);
        assert!(news(&store, 0).is_empty(), "it's off, as ever");

        setup
            .boards
            .update(cx, |boards, cx| boards.delegate(project, true, cx));
        cx.run_until_parked();
        assert_eq!(news(&store, 0), [Logged::Delegating { on: true }]);
        let auto = |on: bool, cx: &mut TestAppContext| {
            setup.boards.update(cx, |boards, cx| {
                boards.change(project, cx, |board| {
                    board.settings.auto = on;
                    ((), Vec::new())
                })
            });
            cx.run_until_parked();
        };
        auto(true, cx);
        auto(true, cx);
        assert_eq!(news(&store, 1), [Logged::Auto { on: true }]);
        // Helm starts again: nothing changed.
        from_the_log(cx);
        assert_eq!(news(&store, 2), []);
        // Off for every board, on the CTO's own page.
        cto.update(cx, |cto, cx| cto.set_at_work(false, cx));
        cx.run_until_parked();
        auto(false, cx);
        assert_eq!(
            news(&store, 2),
            [Logged::Delegating { on: false }, Logged::Auto { on: false }]
        );
    }

    #[gpui_kit::test]
    fn what_the_cto_leaves_comes_to_the_human_with_a_guess(cx: &mut TestAppContext) {
        let setup = setup(cx);
        let cto = with_cto(&setup, true, cx);
        setup.told();
        let answer = setup.ask(cx);
        cx.run_until_parked();
        let says = json!({ "why": "No precedent.", "lean": 2, "records": [], "hard_to_undo": false, "touches": [] });
        cto_says(&cto, "cto_answer", says, cx);
        assert!(waits_on_human(&setup, cx) && answer.is_empty());
        setup.boards.read_with(cx, |boards, _| {
            let board = boards.get(setup.seat.project).unwrap();
            let asked = board.work[&1].asks_human().unwrap();
            let consult = asked.consult.as_ref().unwrap();
            assert_eq!(
                (consult.why.as_str(), consult.lean),
                ("No precedent.", Some(1))
            );
        });
        // Their answer is a precedent for the next one.
        setup.answer(cx);
        cto.read_with(cx, |cto, _| {
            let learned = cto.known().records().last().unwrap();
            assert_eq!(learned.choice, "B, over: A");
            assert_eq!(learned.project.as_deref(), Some("/code/app"));
        });
    }

    #[gpui_kit::test]
    fn until_its_at_work_it_only_suggests(cx: &mut TestAppContext) {
        let setup = setup(cx);
        let cto = with_cto(&setup, false, cx);
        setup.told();
        let answer = setup.ask(cx);
        cx.run_until_parked();
        assert!(waits_on_human(&setup, cx), "they're asked at once");
        let says = json!({
            "option": 1, "why": "R1.", "records": [1], "hard_to_undo": false, "touches": []
        });
        cto_says(&cto, "cto_answer", says, cx);
        assert!(
            waits_on_human(&setup, cx) && answer.is_empty(),
            "it's still theirs"
        );
        cto.read_with(cx, |cto, _| assert!(!cto.rulings()[0].can_be_overruled()));
        setup.answer(cx);
        assert!(answer.try_recv().unwrap().text.contains('B'));
    }

    #[gpui_kit::test]
    fn an_answer_from_the_human_ends_the_ctos_look(cx: &mut TestAppContext) {
        let setup = setup(cx);
        let cto = with_cto(&setup, true, cx);
        setup.told();
        setup.ask(cx);
        cx.run_until_parked();
        setup.answer(cx);
        cx.run_until_parked();
        cto.read_with(cx, |cto, _| {
            assert!(cto.cases_for_tests().is_empty() && cto.rulings().is_empty())
        });
    }

    /// The issue's agent asks to run something; what it's told arrives.
    fn wants(setup: &Setup, command: &str, cx: &mut TestAppContext) -> Receiver<Option<String>> {
        wants_as(setup, command, helm_core::ToolKind::Execute, cx)
    }

    /// The same with the kind that its request gives.
    fn wants_as(
        setup: &Setup,
        command: &str,
        tool_kind: helm_core::ToolKind,
        cx: &mut TestAppContext,
    ) -> Receiver<Option<String>> {
        use helm_core::{
            PermissionChoice, PermissionKind, PermissionRequest, ToolCall, ToolKind, ToolStatus,
        };
        let id = format!("call {command}");
        let call = ToolCall {
            id: id.clone(),
            title: format!("`{command}`"),
            kind: ToolKind::Execute,
            status: ToolStatus::Pending,
            raw_input: Some(json!({ "command": command })),
            ..ToolCall::default()
        };
        let choice = |id: &str, kind| PermissionChoice {
            id: id.into(),
            name: id.into(),
            kind,
        };
        let request = PermissionRequest {
            request_id: 7,
            tool_call_id: Some(id),
            title: format!("`{command}`"),
            tool_kind,
            options: vec![
                choice("yes", PermissionKind::AllowOnce),
                choice("no", PermissionKind::RejectOnce),
            ],
        };
        let (said, heard) = async_channel::bounded(1);
        let pending = helm_acp::PendingPermission::new(request, move |option| {
            let _ = said.try_send(option);
        });
        setup.thread.update(cx, |thread, cx| {
            thread.output_for_tests(AgentOutput::Events(vec![ThreadEvent::ToolCall(call)]), cx);
            thread.output_for_tests(AgentOutput::Permission(pending), cx);
        });
        cx.run_until_parked();
        heard
    }

    fn pending(setup: &Setup, cx: &mut TestAppContext) -> usize {
        setup
            .thread
            .read_with(cx, |thread, _| thread.pending_requests().len())
    }

    /// The adapters for Claude Code and Codex leave the kind out of a request
    /// to a client that takes their background tasks: the call has it.
    #[gpui_kit::test]
    fn a_request_that_doesnt_say_its_kind_is_judged_by_its_call(cx: &mut TestAppContext) {
        let setup = setup(cx);
        setup.told();
        let project = setup.seat.project;
        setup.boards.update(cx, |boards, cx| {
            boards.change(project, cx, |board| {
                board.settings.commands = vec!["npm test".into()];
                ((), Vec::new())
            })
        });
        let other = helm_core::ToolKind::Other;
        let heard = wants_as(&setup, "npm test", other, cx);
        assert_eq!(heard.try_recv(), Ok(Some("yes".into())), "it's on the list");
        for command in ["git push", "npm publish", "rm -rf ../elsewhere"] {
            let heard = wants_as(&setup, command, other, cx);
            assert!(heard.is_empty(), "{command} is the human's");
            assert_eq!(pending(&setup, cx), 1);
            setup.thread.update(cx, |thread, cx| {
                assert!(thread.ask_note(7).is_some(), "{command} was judged");
                thread.respond_permission(7, Some("no".into()), cx);
            });
        }
    }

    #[gpui_kit::test]
    fn a_command_waits_with_the_cto_before_the_human(cx: &mut TestAppContext) {
        let verdict = |allow: &str| {
            json!({
                "allow": allow, "stays_inside": true, "can_be_undone": true, "why": "Because.",
                "say": "Use the linter.", "records": []
            })
        };
        let setup = setup(cx);
        let cto = with_cto(&setup, true, cx);
        setup.told();
        let heard = wants(&setup, "npm run format", cx);
        assert_eq!(pending(&setup, cx), 0);
        let case = cto_says(&cto, "cto_command", verdict("yes"), cx);
        assert_eq!(case.reason, "It isn't on this project's list.");
        assert_eq!(heard.try_recv(), Ok(Some("yes".into())));

        // No, and what to do instead.
        let heard = wants(&setup, "npm install left-pad", cx);
        cto_says(&cto, "cto_command", verdict("no"), cx);
        assert_eq!(heard.try_recv(), Ok(Some("no".into())));
        assert!(setup.told_meanwhile(cx).contains("Use the linter."));

        // Left to the human, with why.
        let heard = wants(&setup, "npm run seed", cx);
        cto_says(&cto, "cto_command", verdict("ask"), cx);
        assert!(heard.is_empty());
        assert_eq!(pending(&setup, cx), 1);
        setup.thread.update(cx, |thread, cx| {
            let (note, rules) = thread.ask_note(7).unwrap();
            assert!(note.contains("Left to you: Because."), "{note}");
            assert_eq!(rules, ["npm run seed"]);
            thread.respond_permission(7, Some("yes".into()), cx);
        });
        assert_eq!(heard.try_recv(), Ok(Some("yes".into())));

        // One Helm can't read is sent back at once, a few times.
        for _ in 0..3 {
            let heard = wants(&setup, "cat > a.txt <<'EOF'\nx\nEOF", cx);
            assert_eq!(heard.try_recv(), Ok(Some("no".into())));
            assert!(setup.told_meanwhile(cx).contains("editing tool"));
        }
        wants(&setup, "echo $(whoami)", cx);
        assert_eq!(pending(&setup, cx), 1);
        setup.thread.update(cx, |thread, cx| {
            assert!(thread.ask_note(7).unwrap().0.contains("keeps trying"));
            thread.respond_permission(7, Some("no".into()), cx);
        });

        // What's always the human's never gets there.
        wants(&setup, "git push", cx);
        assert_eq!(pending(&setup, cx), 1);
        cto.read_with(cx, |cto, _| {
            assert!(cto.cases_for_tests().is_empty());
            assert_eq!(cto.rulings().len(), 3);
        });

        // "Ask me each time" holds from then on.
        let allowed = cto.read_with(cx, |cto, _| cto.rulings()[0].clone());
        setup
            .boards
            .update(cx, |boards, cx| boards.overrule(&allowed, None, "", cx))
            .unwrap();
        wants(&setup, "npm run format", cx);
        cto.read_with(cx, |cto, _| assert!(cto.cases_for_tests().is_empty()));
        // And a refusal can be lifted, which its agent hears.
        let refused = cto.read_with(cx, |cto, _| cto.rulings()[1].clone());
        setup
            .boards
            .update(cx, |boards, cx| boards.overrule(&refused, None, "", cx))
            .unwrap();
        cx.run_until_parked();
        assert!(setup.told_meanwhile(cx).contains("allows this after all"));
        assert_eq!(
            wants(&setup, "npm install left-pad", cx).try_recv(),
            Ok(Some("yes".into()))
        );
    }

    #[gpui_kit::test]
    fn delegate_on_a_board_goes_on_and_takes_what_waits(cx: &mut TestAppContext) {
        let setup = setup(cx);
        let cto = with_cto(&setup, false, cx);
        let project = setup.seat.project;
        let other = ProjectId::new();
        setup.boards.update(cx, |boards, cx| {
            boards
                .folders
                .borrow_mut()
                .insert(other, "/code/other".into());
            boards.open(other, cx);
            // The board's own switch is on from the start, but that alone
            // decides nothing.
            assert!(boards.get(project).unwrap().settings.cto);
            assert!(!boards.is_delegating(project, cx));
        });
        setup.told();
        let answer = setup.ask(cx);
        let heard = wants(&setup, "npm run format", cx);
        assert_eq!(pending(&setup, cx), 1);

        setup
            .boards
            .update(cx, |boards, cx| boards.delegate(project, true, cx));
        cx.run_until_parked();
        setup.boards.read_with(cx, |boards, cx| {
            assert!(boards.is_delegating(project, cx));
            assert!(!boards.is_delegating(other, cx), "they only said this one");
        });
        assert!(cto.read_with(cx, |cto, _| cto.settings.at_work));
        // The command and the question that were theirs are looked at now.
        assert_eq!(pending(&setup, cx), 0);
        assert!(heard.is_empty() && answer.is_empty());
        cto.read_with(cx, |cto, _| assert_eq!(cto.cases_for_tests().len(), 2));

        // Off again on this one, it's theirs. Nothing else changes.
        setup
            .boards
            .update(cx, |boards, cx| boards.delegate(project, false, cx));
        cx.run_until_parked();
        setup
            .boards
            .read_with(cx, |boards, cx| assert!(!boards.is_delegating(project, cx)));
        assert!(cto.read_with(cx, |cto, _| cto.settings.at_work));
    }

    #[gpui_kit::test]
    fn an_agent_that_goes_on_without_an_answer_no_longer_asks(cx: &mut TestAppContext) {
        let setup = setup(cx);
        setup.told();
        let heard = wants(&setup, "npm run format", cx);
        assert_eq!(pending(&setup, cx), 1);
        let update = |id: &str, status, cx: &mut TestAppContext| {
            let patch = helm_core::ToolCallPatch {
                id: id.into(),
                status: Some(status),
                ..helm_core::ToolCallPatch::default()
            };
            setup.thread.update(cx, |thread, cx| {
                let events = vec![ThreadEvent::ToolCallUpdate(patch)];
                thread.output_for_tests(AgentOutput::Events(events), cx)
            });
        };
        use helm_core::ToolStatus::{Completed, InProgress};
        update("call npm run format", InProgress, cx);
        update("another call", Completed, cx);
        assert_eq!(pending(&setup, cx), 1);
        update("call npm run format", Completed, cx);
        assert_eq!(pending(&setup, cx), 0);
        assert_eq!(heard.try_recv(), Ok(None), "it's told nothing was chosen");
        setup.thread.read_with(cx, |thread, _| {
            assert_eq!(thread.status, ThreadStatus::Running)
        });
    }

    #[gpui_kit::test]
    fn allowing_a_command_lets_one_that_waits_go_on(cx: &mut TestAppContext) {
        let setup = setup(cx);
        setup.told();
        let heard = wants(&setup, "npm run format", cx);
        assert_eq!(pending(&setup, cx), 1);
        let allow = |rule: &'static str, cx: &mut TestAppContext| {
            setup.boards.update(cx, |boards, cx| {
                boards.change(setup.seat.project, cx, |board| {
                    board.allow_command(rule);
                    ((), Vec::new())
                })
            });
            cx.run_until_parked();
        };
        allow("npm test", cx);
        assert!(heard.is_empty(), "that's another one");
        allow("npm run format", cx);
        assert_eq!(heard.try_recv(), Ok(Some("yes".into())));
        setup.thread.read_with(cx, |thread, _| {
            assert_eq!(thread.status, ThreadStatus::Running)
        });
    }

    #[gpui_kit::test]
    fn on_auto_an_agent_decides_itself_unless_someone_else_wrote_the_issue(
        cx: &mut TestAppContext,
    ) {
        use helm_core::{ConfigCategory, ConfigChoice, ConfigKind, ConfigOption};
        let setup = setup(cx);
        setup.told();
        let options = |current: &str| {
            vec![ConfigOption {
                id: "mode".into(),
                name: "Mode".into(),
                description: None,
                category: Some(ConfigCategory::Mode),
                kind: ConfigKind::Select {
                    current: current.into(),
                    choices: ["default", "auto", "bypassPermissions"]
                        .map(|mode| ConfigChoice {
                            value: mode.into(),
                            name: mode.into(),
                            description: None,
                            group: None,
                        })
                        .to_vec(),
                },
            }]
        };
        let starts = |current: &str, cx: &mut TestAppContext| {
            setup.thread.update(cx, |thread, cx| {
                let ready = helm_acp::SessionReady {
                    session_id: "s".into(),
                    agent: helm_acp::AgentInfo::default(),
                    config: options(current),
                    system_prompt_applied: true,
                    origin: helm_acp::SessionOrigin::New,
                };
                thread.output_for_tests(AgentOutput::Ready(ready), cx)
            });
            cx.run_until_parked();
        };
        let says = |event, cx: &mut TestAppContext| {
            setup.thread.update(cx, |thread, cx| {
                thread.output_for_tests(AgentOutput::Events(vec![event]), cx)
            });
            cx.run_until_parked();
        };
        // The board also tells one that looks idle to go on.
        let mode_sent = || loop {
            match setup.sent.try_recv() {
                Ok(AgentCommand::SetConfig { value, .. }) => break Some(value),
                Ok(AgentCommand::Prompt { .. }) => {}
                Err(_) => break None,
                other => panic!("expected a mode: {other:?}"),
            }
        };
        let set_auto = |auto: bool, cx: &mut TestAppContext| {
            setup.boards.update(cx, |boards, cx| {
                boards.change(setup.seat.project, cx, |board| {
                    board.settings.auto = auto;
                    ((), Vec::new())
                })
            });
            cx.run_until_parked();
        };
        let is = |current: &str| ThreadEvent::ConfigOptions {
            options: options(current),
        };

        starts("auto", cx);
        assert_eq!(mode_sent().as_deref(), Some("default"), "it asks first");
        says(is("default"), cx);
        // One that's at work already changes over, and back.
        set_auto(true, cx);
        assert_eq!(mode_sent().as_deref(), Some("auto"));
        says(is("auto"), cx);
        set_auto(false, cx);
        assert_eq!(mode_sent().as_deref(), Some("default"));
        says(is("default"), cx);
        set_auto(true, cx);
        mode_sent();

        // It starts that way too. Where it can't, it asks first, and works.
        starts("default", cx);
        assert_eq!(mode_sent().as_deref(), Some("auto"));
        says(
            ThreadEvent::Notice {
                severity: helm_core::NoticeSeverity::Warning,
                text: "Mode: the agent set Manual instead of Auto.".into(),
            },
            cx,
        );
        assert_eq!(mode_sent(), None);
        setup.thread.read_with(cx, |thread, _| {
            assert_ne!(thread.status, ThreadStatus::Failed)
        });

        setup.boards.update(cx, |boards, _| {
            let board = boards.board_mut(setup.seat.project).unwrap();
            board.work.get_mut(&1).unwrap().source = Source::GitHub {
                number: 1,
                url: String::new(),
                author: "someone".into(),
            };
        });
        starts("auto", cx);
        assert_eq!(mode_sent().as_deref(), Some("default"));
    }

    #[gpui_kit::test]
    fn a_command_the_human_answers_first_is_answered(cx: &mut TestAppContext) {
        let setup = setup(cx);
        let cto = with_cto(&setup, true, cx);
        setup.told();
        let heard = wants(&setup, "npm run format", cx);
        setup.thread.update(cx, |thread, cx| {
            thread.respond_permission(7, Some("no".into()), cx)
        });
        let yes = json!({
            "allow": "yes", "stays_inside": true, "can_be_undone": true, "why": "x", "records": []
        });
        cto_says(&cto, "cto_command", yes, cx);
        assert_eq!(heard.try_recv(), Ok(Some("no".into())));
        cto.read_with(cx, |cto, _| assert!(cto.rulings().is_empty()));
    }

    #[gpui_kit::test]
    fn a_verdict_counts_only_for_the_work_it_saw(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let setup = setup(cx);
        let store = with_store(&setup, cx);
        let cto = with_cto(&setup, true, cx);
        setup.told();
        let folder = setup.thread.read_with(cx, |thread, _| thread.root.clone());
        std::fs::write(folder.join("b.txt"), "new\n").unwrap();
        let done = json!({ "summary": "Added b.", "tested": "Looked at it." });
        setup.call("issue_complete", done, cx);
        setup.turn_ends(StopReason::EndTurn, cx);
        assert_eq!(setup.stage(cx), Stage::Checking);
        assert!(!waits_on_human(&setup, cx));

        // Someone changes it meanwhile: it's looked at again.
        std::fs::write(folder.join("b.txt"), "newer\n").unwrap();
        let good = json!({ "verdict": "good", "why": "Fine.", "records": [] });
        let case = cto_says(&cto, "cto_review", good.clone(), cx);
        assert!(case.changes.contains("b.txt") && case.changes.contains("+new"));
        assert_eq!(setup.stage(cx), Stage::Checking);
        cto.read_with(cx, |cto, _| assert!(cto.rulings().is_empty()));
        assert!(log_of(&store).is_empty(), "it counted for nothing");

        let case = cto_says(&cto, "cto_review", good, cx);
        assert!(case.changes.contains("+newer"));
        let log = log_of(&store);
        let [(_, entry)] = &log[..] else {
            panic!("one entry: {log:?}");
        };
        let Logged::Decision { seen, .. } = &entry.what else {
            panic!("{entry:?}");
        };
        let repo = helm_git::Repo::discover(&folder).unwrap();
        assert_eq!(seen.commit, repo.head());
        let work = repo.incoming_commit(seen.commit.as_ref().unwrap()).unwrap();
        assert_eq!(
            seen.tree.as_ref(),
            Some(&work.tree),
            "all of it is committed"
        );
        assert_eq!(setup.stage(cx), Stage::Review);
        assert!(waits_on_human(&setup, cx), "to merge it");
        setup.boards.read_with(cx, |boards, _| {
            let board = boards.get(setup.seat.project).unwrap();
            assert!(board.work[&1].looked.as_ref().unwrap().good);
        });
    }
}
