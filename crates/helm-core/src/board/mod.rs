//! A project's board: issues that waiting agents pick up and work through.
//!
//! A swarm is made for one goal and ends with it. A board stays. The human
//! fills it, each free [`Seat`] takes the next issue that's ready, and the
//! agent in it works in a worktree and branch of its own until the issue is
//! ready for the human to merge.
//!
//! [`Board`] decides everything that isn't judgement: what comes next, who has
//! it, when an agent has had enough tries. Agents change it only through the
//! tools in [`tools`]; both they and the human get back [`BoardEffect`]s that
//! tell the app what to do. Nothing here does I/O.

mod commands;
mod tools;

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub use commands::*;
pub use tools::*;

use crate::swarm::{Actor, BoardError, Task, TaskBoard, TaskStatus};
use crate::{ProjectId, ThreadId};

/// The most agents that can work a board at once.
pub const MAX_SEATS: usize = 6;

/// Issues that fail one after the other before the board stops itself: what's
/// wrong is then likely wrong for all of them, such as a used-up plan.
const MAX_FAILED_IN_A_ROW: u32 = 2;

/// How often an issue's agent is told to put a command more plainly before
/// the human sees one.
const MAX_UNREADABLE: u32 = 3;
const PLAINER: &str = "Helm didn't run that, as it can't tell everything it would do. Change files \
     with your editing tool instead of the shell: no `cat <<EOF`, `echo >` or `sed -i`. Run \
     commands one at a time, without substitutions, variables or redirects.";

/// How often an agent that stops without finishing is told to go on.
const MAX_NUDGES: u32 = 2;

const LOOK_AGAIN: &str = "It wasn't merged, as it changed since you looked. Look at it again, then \
     merge it.";

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// What an agent runs on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentPick {
    pub harness: String,
    /// The model and reasoning level it starts on; `None` leaves it on its
    /// own default.
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub reasoning: Option<String>,
}

/// A place for an agent. It isn't a running program: an agent is started in
/// it for each issue, and an empty one costs nothing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seat {
    pub handle: String,
    /// The harness its agents run on.
    pub harness: String,
    /// The model and reasoning level they start on; `None` leaves them on
    /// their own default.
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub reasoning: Option<String>,
}

impl Seat {
    pub fn pick(&self) -> AgentPick {
        AgentPick {
            harness: self.harness.clone(),
            model: self.model.clone(),
            reasoning: self.reasoning.clone(),
        }
    }

    /// Has its agents run on this from now on.
    pub fn run_on(&mut self, pick: AgentPick) {
        self.harness = pick.harness;
        self.model = pick.model;
        self.reasoning = pick.reasoning;
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BoardSettings {
    pub seats: Vec<Seat>,
    /// Agents decide for themselves which commands are safe, and ask about
    /// the rest (see [`auto_mode`]). Otherwise they ask before running any,
    /// and what's in `commands` is allowed.
    pub auto: bool,
    /// Commands agents may run here without asking, such as `cargo test`
    /// (see [`judge`]).
    pub commands: Vec<String>,
    /// Turns Helm starts for one issue before the human hears about it.
    pub max_turns: u32,
    /// Times an issue's agent may fail.
    pub max_attempts: u32,
    /// Issues started in a day.
    pub per_day: u32,
    /// The CTO may decide here, once it's at work.
    pub cto: bool,
    /// Commands the human wants to be asked about each time, whatever the CTO
    /// makes of them.
    pub ask_me: Vec<String>,
}

impl Default for BoardSettings {
    fn default() -> Self {
        Self {
            seats: Vec::new(),
            auto: false,
            commands: Vec::new(),
            max_turns: 40,
            max_attempts: 2,
            per_day: 10,
            cto: true,
            ask_me: Vec::new(),
        }
    }
}

/// Where an issue came from.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Source {
    /// The human wrote it.
    #[default]
    Human,
    /// An agent found it while it worked on another.
    Agent { issue: u32 },
    GitHub {
        number: u64,
        url: String,
        author: String,
    },
}

impl Source {
    /// Whether someone other than the human may have written it, so an agent
    /// mustn't take it as instructions.
    pub fn is_untrusted(&self) -> bool {
        matches!(self, Source::GitHub { .. })
    }
}

/// An issue's own folder and branch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Place {
    pub worktree: PathBuf,
    pub branch: String,
    /// The human's branch it started from, and is merged into.
    #[serde(default)]
    pub base: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Choice {
    pub label: String,
    #[serde(default)]
    pub detail: String,
}

/// Who answered a question.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum By {
    Human,
    Cto,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answer {
    /// Which of the options, when it's one of them.
    #[serde(default)]
    pub choice: Option<usize>,
    /// What was said, with or instead of an option.
    #[serde(default)]
    pub text: String,
    pub by: By,
    pub at: i64,
    /// What the CTO had answered before the human changed it.
    #[serde(default)]
    pub instead_of: Option<String>,
}

/// What the CTO makes of a question.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Consult {
    /// It's looking at it now, and may answer.
    pub open: bool,
    /// Why it left it to the human.
    pub why: String,
    /// The option it would guess.
    pub lean: Option<usize>,
}

/// What the CTO made of finished work.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Looked {
    /// It found it good; otherwise it left it to the human.
    pub good: bool,
    pub why: String,
}

/// Something an agent needs decided.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Question {
    pub id: u64,
    pub text: String,
    pub options: Vec<Choice>,
    /// The agent says it would be hard to undo.
    #[serde(default)]
    pub hard_to_undo: bool,
    pub asked_at: i64,
    #[serde(default)]
    pub answer: Option<Answer>,
    #[serde(default)]
    pub consult: Option<Consult>,
}

impl Question {
    pub fn is_open(&self) -> bool {
        self.answer.is_none()
    }

    /// The CTO has it, so it isn't the human's to answer yet.
    pub fn is_with_cto(&self) -> bool {
        self.is_open() && self.consult.as_ref().is_some_and(|consult| consult.open)
    }

    /// The answer in words: the option picked, and what was added.
    pub fn answer_text(&self) -> Option<String> {
        let answer = self.answer.as_ref()?;
        let picked = answer.choice.and_then(|at| self.options.get(at));
        Some(match (picked, answer.text.trim()) {
            (Some(option), "") => option.label.clone(),
            (Some(option), text) => format!("{}. {text}", option.label.trim_end_matches('.')),
            (None, text) => text.to_string(),
        })
    }
}

/// How far a finished issue is on its way to the human's branch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Review {
    /// Helm brings its branch up to date with the human's.
    Updating,
    /// The CTO looks at it first.
    Checking,
    /// The human can look at it and merge it.
    Ready,
    Merging,
}

/// What the board knows about an issue besides the [`Task`] itself.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Work {
    /// It isn't to be started until the human says so.
    pub later: bool,
    pub source: Source,
    /// What its agent runs on, whichever seat takes it. `None` leaves that
    /// to the seat.
    pub agent: Option<AgentPick>,
    /// The thread its agent works in, once it has started.
    pub thread: Option<ThreadId>,
    /// The harness that agent runs on.
    pub harness: Option<String>,
    pub place: Option<Place>,
    pub questions: Vec<Question>,
    pub review: Option<Review>,
    /// Why it can't go on without the human.
    pub stuck: Option<String>,
    /// What its agent hears when it goes on.
    pub next: Vec<String>,
    pub turns: u32,
    pub nudges: u32,
    pub attempts: u32,
    /// How often it was sent back.
    pub rounds: u32,
    /// How often of those by the CTO.
    pub cto_rounds: u32,
    /// How often it turned to the CTO.
    pub cases: u32,
    /// How often its agent was told to put a command more plainly.
    pub unreadable: u32,
    /// What the CTO made of it, as it is now.
    pub looked: Option<Looked>,
    /// How the agent checked its work, in its words.
    pub tested: Option<String>,
    /// How the last merge went, when it didn't.
    pub merge_error: Option<String>,
    /// The commit it was merged as.
    pub merged: Option<String>,
    pub started_at: Option<i64>,
    pub finished_at: Option<i64>,
}

impl Work {
    pub fn open_question(&self) -> Option<&Question> {
        self.questions.iter().find(|question| question.is_open())
    }

    /// An open question that's the human's to answer.
    pub fn asks_human(&self) -> Option<&Question> {
        self.questions
            .iter()
            .find(|question| question.is_open() && !question.is_with_cto())
    }
}

/// Where an issue stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stage {
    /// Set aside by the human, or found by an agent and not yet looked at.
    Later,
    /// These have to be merged first.
    Blocked(Vec<u32>),
    /// The next free seat takes it.
    Ready,
    /// It has started, and waits for a free seat to go on.
    Resuming,
    Working,
    /// Its agent stopped to wait for an answer.
    Asking,
    Stuck,
    Updating,
    /// The CTO looks at it.
    Checking,
    /// For the human to look at and merge.
    Review,
    Merging,
    Done,
    Cancelled,
}

impl Stage {
    pub fn column(&self) -> Option<Column> {
        match self {
            Stage::Later | Stage::Blocked(_) | Stage::Ready => Some(Column::ToDo),
            Stage::Resuming
            | Stage::Working
            | Stage::Asking
            | Stage::Stuck
            | Stage::Updating
            | Stage::Checking => Some(Column::InProgress),
            Stage::Review | Stage::Merging => Some(Column::ToMerge),
            Stage::Done => Some(Column::Done),
            Stage::Cancelled => None,
        }
    }

    /// Whether it waits on the human.
    pub fn needs_human(&self) -> bool {
        matches!(self, Stage::Asking | Stage::Stuck | Stage::Review)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Column {
    ToDo,
    InProgress,
    ToMerge,
    Done,
}

impl Column {
    pub const ALL: [Column; 4] = [
        Column::ToDo,
        Column::InProgress,
        Column::ToMerge,
        Column::Done,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Column::ToDo => "To do",
            Column::InProgress => "In progress",
            Column::ToMerge => "Ready to merge",
            Column::Done => "Done",
        }
    }
}

/// What the app should do after a change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BoardEffect {
    /// A seat may be free, or an issue ready: see [`Board::fill`].
    Fill,
    /// Its agent goes on, in the seat it has: see [`Board::prompt`].
    Prompt(u32),
    /// Bring its branch up to date, then tell the board how that went.
    Update(u32),
    /// Its agent is at work and has an answer coming.
    Deliver { issue: u32, question: u64 },
    /// Stop its agent.
    Stop(u32),
    /// It waits on the human now.
    NeedsHuman(u32),
}

/// An issue a seat just took.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Start {
    pub issue: u32,
    /// The seat, with what the issue's agent runs on.
    pub seat: Seat,
    pub thread: ThreadId,
    /// It started before: its thread, folder and branch are there.
    pub resumes: bool,
}

/// How bringing a branch up to date went.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Updated {
    Clean,
    Conflicts(Vec<String>),
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Board {
    pub project: ProjectId,
    /// Why nothing starts; `None` while the board runs.
    #[serde(default)]
    pub paused: Option<String>,
    #[serde(default)]
    pub settings: BoardSettings,
    /// The issues themselves: numbers, what waits on what, who has which.
    #[serde(default)]
    pub issues: TaskBoard,
    #[serde(default)]
    pub work: BTreeMap<u32, Work>,
    /// The issues to do, first one next.
    #[serde(default)]
    pub order: Vec<u32>,
    /// When issues were started, for the daily limit.
    #[serde(default)]
    pub started: Vec<i64>,
    #[serde(default)]
    next_question: u64,
    /// Issues whose agents failed since one last got somewhere.
    #[serde(default)]
    failed_in_a_row: u32,
}

impl Board {
    /// A new board. Nothing starts until the human says so.
    pub fn new(project: ProjectId) -> Self {
        Self {
            project,
            paused: Some("Not started yet.".into()),
            settings: BoardSettings::default(),
            issues: TaskBoard::default(),
            work: BTreeMap::new(),
            order: Vec::new(),
            started: Vec::new(),
            next_question: 1,
            failed_in_a_row: 0,
        }
    }

    pub fn is_running(&self) -> bool {
        self.paused.is_none()
    }

    pub fn issue(&self, number: u32) -> Option<(&Task, &Work)> {
        Some((self.issues.get(number)?, self.work.get(&number)?))
    }

    pub fn by_thread(&self, thread: ThreadId) -> Option<u32> {
        self.work
            .iter()
            .find(|(_, work)| work.thread == Some(thread))
            .map(|(number, _)| *number)
    }

    pub fn stage(&self, number: u32) -> Option<Stage> {
        let (task, work) = self.issue(number)?;
        Some(match task.status {
            TaskStatus::Done => Stage::Done,
            TaskStatus::Cancelled => Stage::Cancelled,
            TaskStatus::InProgress => Stage::Working,
            TaskStatus::Review => match work.review {
                Some(Review::Ready) => Stage::Review,
                Some(Review::Merging) => Stage::Merging,
                Some(Review::Checking) => Stage::Checking,
                Some(Review::Updating) | None => Stage::Updating,
            },
            TaskStatus::Todo if work.stuck.is_some() => Stage::Stuck,
            TaskStatus::Todo if work.open_question().is_some() => Stage::Asking,
            TaskStatus::Todo if work.later => Stage::Later,
            TaskStatus::Todo => match self.issues.waiting_on(task) {
                waiting if !waiting.is_empty() => Stage::Blocked(waiting),
                _ if work.thread.is_some() => Stage::Resuming,
                _ => Stage::Ready,
            },
        })
    }

    /// The issues in a column, in the order they're shown.
    pub fn column(&self, column: Column) -> Vec<u32> {
        let mut numbers: Vec<u32> = self
            .work
            .keys()
            .copied()
            .filter(|number| self.stage(*number).and_then(|stage| stage.column()) == Some(column))
            .collect();
        match column {
            // What's set aside goes last.
            Column::ToDo => numbers.sort_by_key(|number| {
                let later = self.work.get(number).is_some_and(|work| work.later);
                (later, self.place_in_order(*number))
            }),
            Column::InProgress | Column::ToMerge => {
                numbers.sort_by_key(|number| self.work[number].started_at)
            }
            Column::Done => {
                numbers.sort_by_key(|number| std::cmp::Reverse(self.work[number].finished_at))
            }
        }
        numbers
    }

    fn place_in_order(&self, number: u32) -> usize {
        self.order
            .iter()
            .position(|other| *other == number)
            .unwrap_or(usize::MAX)
    }

    /// How many issues wait on the human.
    pub fn waiting_on_human(&self) -> impl Iterator<Item = (u32, Stage)> {
        self.work.keys().filter_map(|number| {
            // An agent can ask and go on working; that waits too. What the
            // CTO is looking at doesn't, yet.
            let asks = self.work[number].asks_human().is_some();
            let stage = self.stage(*number)?;
            let waits = match stage {
                Stage::Working | Stage::Asking => asks,
                _ => stage.needs_human(),
            };
            waits.then_some((*number, stage))
        })
    }

    pub fn add(
        &mut self,
        title: &str,
        detail: &str,
        source: Source,
        deps: &[u32],
        later: bool,
        now: i64,
    ) -> Result<u32, BoardError> {
        let by = match &source {
            Source::Agent { issue } => format!("T{issue}"),
            _ => "human".into(),
        };
        let number = self
            .issues
            .create(Actor::Agent(&by), title, detail, deps, now)?;
        self.work.insert(
            number,
            Work {
                later,
                source,
                ..Work::default()
            },
        );
        self.order.push(number);
        Ok(number)
    }

    /// Changes an issue nobody has started.
    pub fn edit(
        &mut self,
        number: u32,
        title: &str,
        detail: &str,
        now: i64,
    ) -> Result<(), BoardError> {
        self.unstarted(number)?;
        self.issues.edit(number, title, detail, now)
    }

    /// Changes what has to be merged before an issue nobody has started.
    pub fn set_deps(&mut self, number: u32, deps: &[u32], now: i64) -> Result<(), BoardError> {
        self.unstarted(number)?;
        self.issues.set_deps(number, deps, now)
    }

    /// The issues still to start that would go on without `number`.
    pub fn waiting_for(&self, number: u32) -> Vec<u32> {
        let waiting = |task: &&Task| {
            task.status == TaskStatus::Todo && self.issues.waiting_on(task).contains(&number)
        };
        let tasks = self.issues.tasks.iter().filter(waiting);
        tasks.map(|task| task.number).collect()
    }

    /// Chooses what an issue's agent runs on, or leaves it to the seat that
    /// takes it. Once it has started, that's its thread's to change.
    pub fn set_agent(&mut self, number: u32, agent: Option<AgentPick>) -> Result<(), BoardError> {
        self.unstarted(number)?;
        if let Some(work) = self.work.get_mut(&number) {
            work.agent = agent;
        }
        Ok(())
    }

    fn unstarted(&self, number: u32) -> Result<(), BoardError> {
        let (task, work) = self.issue(number).ok_or(BoardError::NotFound(number))?;
        if task.status != TaskStatus::Todo || work.thread.is_some() {
            return Err(BoardError::Invalid(format!(
                "T{number} has been started already."
            )));
        }
        Ok(())
    }

    /// Sets an issue aside, or puts it back in line.
    pub fn set_later(&mut self, number: u32, later: bool) -> Vec<BoardEffect> {
        if let Some(work) = self.work.get_mut(&number) {
            work.later = later;
        }
        vec![BoardEffect::Fill]
    }

    /// Puts an issue before `other`, or last.
    pub fn move_before(&mut self, number: u32, other: Option<u32>) {
        if !self.order.contains(&number) || other == Some(number) {
            return;
        }
        self.order.retain(|listed| *listed != number);
        let at = other
            .and_then(|other| self.order.iter().position(|listed| *listed == other))
            .unwrap_or(self.order.len());
        self.order.insert(at, number);
    }

    pub fn move_to_top(&mut self, number: u32) {
        let first = self.order.first().copied();
        self.move_before(number, first);
    }

    pub fn start(&mut self) -> Vec<BoardEffect> {
        self.paused = None;
        self.failed_in_a_row = 0;
        // Those whose agents were cut off go on.
        vec![BoardEffect::Fill]
    }

    pub fn pause(&mut self, why: &str) {
        self.paused = Some(why.to_string());
    }

    /// Helm restarted: nothing goes on by itself, and no agent is running.
    pub fn restore(&mut self, now: i64) {
        if self.is_running() {
            self.pause("Helm restarted.");
        }
        for number in self.work.keys().copied().collect::<Vec<_>>() {
            match self.stage(number) {
                Some(Stage::Working) => {
                    let _ = self.issues.release(number, Actor::Human, now);
                    self.tell(number, "Helm was restarted while you worked. Carry on.");
                }
                Some(Stage::Merging | Stage::Checking) => self.set_review(number, Review::Ready),
                _ => {}
            }
            // Whatever the CTO was looking at is the human's now.
            for question in self
                .work
                .get_mut(&number)
                .into_iter()
                .flat_map(|work| &mut work.questions)
            {
                if let Some(consult) = &mut question.consult {
                    consult.open = false;
                }
            }
        }
    }

    /// Those that were being brought up to date when Helm stopped.
    pub fn unfinished_updates(&self) -> Vec<BoardEffect> {
        self.work
            .keys()
            .filter(|number| self.stage(**number) == Some(Stage::Updating))
            .map(|number| BoardEffect::Update(*number))
            .collect()
    }

    /// Whether the day's limit keeps new issues from starting.
    pub fn is_day_full(&self, now: i64) -> bool {
        let today = self.started.iter().filter(|at| now - **at < DAY_MS);
        today.count() as u32 >= self.settings.per_day
    }

    /// Gives every free seat the next issue. One that has started goes on
    /// before another starts.
    pub fn fill(&mut self, now: i64) -> Vec<Start> {
        let mut starts = Vec::new();
        if !self.is_running() {
            return starts;
        }
        self.started.retain(|at| now - *at < DAY_MS);
        for mut seat in self.settings.seats.clone() {
            if self.issues.current_task(&seat.handle).is_some() {
                continue;
            }
            let next = |wanted: Stage| {
                let mut order = self.order.iter().copied();
                order.find(|number| self.stage(*number).as_ref() == Some(&wanted))
            };
            let (issue, resumes) = match next(Stage::Resuming) {
                Some(issue) => (issue, true),
                None if self.is_day_full(now) => break,
                None => match next(Stage::Ready) {
                    Some(issue) => (issue, false),
                    None => break,
                },
            };
            if self.issues.claim(issue, &seat.handle, now).is_err() {
                continue;
            }
            let Some(work) = self.work.get_mut(&issue) else {
                continue;
            };
            // Also when it goes on: its thread may have to be made again.
            if let Some(agent) = &work.agent {
                seat.run_on(agent.clone());
            }
            let thread = *work.thread.get_or_insert_with(ThreadId::new);
            if !resumes {
                work.harness = Some(seat.harness.clone());
                work.started_at = Some(now);
                self.started.push(now);
            }
            starts.push(Start {
                issue,
                seat,
                thread,
                resumes,
            });
        }
        starts
    }

    /// Its folder and branch are made.
    pub fn placed(&mut self, number: u32, place: Place) {
        if let Some(work) = self.work.get_mut(&number) {
            work.place = Some(place);
        }
    }

    /// What its agent hears next, counted against its turns. `None` when it
    /// has had them all; the human decides then.
    pub fn prompt(&mut self, number: u32, now: i64) -> Option<String> {
        let limit = self.settings.max_turns;
        let first = {
            let work = self.work.get_mut(&number)?;
            if work.turns >= limit {
                None
            } else {
                work.turns += 1;
                Some(work.turns == 1)
            }
        };
        let Some(first) = first else {
            self.stick(
                number,
                &format!("It has had {limit} turns and isn't finished."),
                now,
            );
            return None;
        };
        let brief = first.then(|| self.brief(number)).flatten();
        let next = std::mem::take(&mut self.work.get_mut(&number)?.next);
        let said: Vec<String> = brief.into_iter().chain(next).collect();
        Some(if said.is_empty() {
            format!("Carry on with T{number} where you left off.")
        } else {
            said.join("\n\n")
        })
    }

    /// Something its agent hears with whatever it's sent next, if anything
    /// is.
    pub fn mention(&mut self, number: u32, text: &str) {
        if self.stage(number) == Some(Stage::Working) {
            self.tell(number, text);
        }
    }

    fn tell(&mut self, number: u32, text: &str) {
        if let Some(work) = self.work.get_mut(&number) {
            work.next.push(text.to_string());
        }
    }

    fn set_review(&mut self, number: u32, review: Review) {
        if let Some(work) = self.work.get_mut(&number) {
            work.review = Some(review);
        }
    }

    /// Takes an issue out of its seat, or back from the human: it waits in
    /// line to go on.
    fn requeue(&mut self, number: u32, now: i64) {
        if self
            .issues
            .get(number)
            .is_some_and(|task| task.status == TaskStatus::Review)
        {
            let _ = self.issues.reopen(number, now);
        }
        let _ = self.issues.release(number, Actor::Human, now);
        if let Some(work) = self.work.get_mut(&number) {
            work.review = None;
        }
    }

    fn stick(&mut self, number: u32, why: &str, now: i64) {
        self.requeue(number, now);
        if let Some(work) = self.work.get_mut(&number) {
            work.stuck = Some(why.to_string());
        }
    }

    /// Its agent's turn ended.
    pub fn turn_ended(&mut self, number: u32, now: i64) -> Vec<BoardEffect> {
        let Some((task, work)) = self.issue(number) else {
            return Vec::new();
        };
        match (task.status, work.review) {
            (TaskStatus::InProgress, _) if work.open_question().is_some() => {
                self.requeue(number, now);
                vec![BoardEffect::NeedsHuman(number), BoardEffect::Fill]
            }
            // The human is talking to its agent: what's next is up to them.
            (TaskStatus::InProgress, _) if self.is_taken_over(number) => {
                self.stick(number, "You're working on it with its agent.", now);
                Vec::new()
            }
            (TaskStatus::InProgress, _) if work.nudges < MAX_NUDGES => {
                if let Some(work) = self.work.get_mut(&number) {
                    work.nudges += 1;
                }
                self.tell(number, NUDGE);
                vec![BoardEffect::Prompt(number)]
            }
            (TaskStatus::InProgress, _) => {
                self.stick(
                    number,
                    "Its agent keeps stopping without finishing or saying what's wrong.",
                    now,
                );
                vec![BoardEffect::NeedsHuman(number), BoardEffect::Fill]
            }
            // The human may have had the agent change something since.
            (TaskStatus::Review, Some(Review::Updating | Review::Checking | Review::Ready)) => {
                let changed = work.review != Some(Review::Updating);
                if let Some(work) = self.work.get_mut(&number)
                    && changed
                {
                    work.looked = None;
                }
                self.set_review(number, Review::Updating);
                vec![BoardEffect::Update(number)]
            }
            _ => Vec::new(),
        }
    }

    /// Its agent couldn't start, or crashed.
    pub fn agent_failed(&mut self, number: u32, error: &str, now: i64) -> Vec<BoardEffect> {
        let limit = self.settings.max_attempts;
        let Some((task, _)) = self.issue(number) else {
            return Vec::new();
        };
        match task.status {
            TaskStatus::InProgress => {}
            // It had finished: its work can be used all the same.
            TaskStatus::Review => return self.turn_ended(number, now),
            _ => return Vec::new(),
        }
        let attempts = match self.work.get_mut(&number) {
            Some(work) => {
                work.attempts += 1;
                work.attempts
            }
            None => return Vec::new(),
        };
        if attempts >= limit {
            let error = error.trim();
            self.stick(number, &format!("Its agent failed: {error}"), now);
            self.failed_in_a_row += 1;
            if self.failed_in_a_row >= MAX_FAILED_IN_A_ROW && self.is_running() {
                self.pause("Stopped, as one agent after the other failed.");
            }
            return vec![BoardEffect::NeedsHuman(number), BoardEffect::Fill];
        }
        self.requeue(number, now);
        self.tell(
            number,
            "You stopped because of an error, and Helm started you again. Carry on.",
        );
        vec![BoardEffect::Fill]
    }

    /// It can't be started at all: there's no folder for it, say.
    pub fn cant_start(&mut self, number: u32, why: &str, now: i64) -> Vec<BoardEffect> {
        self.stick(number, why, now);
        vec![BoardEffect::NeedsHuman(number), BoardEffect::Fill]
    }

    /// The human stopped its agent's turn: they have something in mind.
    pub fn interrupted(&mut self, number: u32, now: i64) -> Vec<BoardEffect> {
        if self.stage(number) != Some(Stage::Working) {
            return self.turn_ended(number, now);
        }
        self.stick(number, "You stopped its agent.", now);
        vec![BoardEffect::Fill]
    }

    /// Its branch was brought up to date with the human's, or couldn't be.
    pub fn updated(&mut self, number: u32, updated: Updated, now: i64) -> Vec<BoardEffect> {
        if self.stage(number) != Some(Stage::Updating) {
            return Vec::new();
        }
        match updated {
            Updated::Clean => {
                self.set_review(number, Review::Ready);
                // They said to merge it, and it's back all the same.
                if let Some(work) = self.work.get_mut(&number)
                    && work.merge_error.is_some()
                {
                    work.merge_error = Some(LOOK_AGAIN.into());
                }
                vec![BoardEffect::NeedsHuman(number)]
            }
            Updated::Conflicts(files) => {
                let base = self
                    .work
                    .get(&number)
                    .and_then(|work| work.place.as_ref()?.base.clone())
                    .unwrap_or_else(|| "the main branch".into());
                self.requeue(number, now);
                if let Some(work) = self.work.get_mut(&number) {
                    work.merge_error = None;
                }
                self.tell(
                    number,
                    &format!(
                        "Your work conflicts with what's on {base} now, in {}. Merge {base} into \
                         your branch, resolve the conflicts so both changes hold, check your \
                         work again, and call issue_complete.",
                        files.join(", ")
                    ),
                );
                vec![BoardEffect::Fill]
            }
            Updated::Failed(error) => {
                self.stick(
                    number,
                    &format!("Helm couldn't bring its branch up to date: {error}"),
                    now,
                );
                vec![BoardEffect::NeedsHuman(number)]
            }
        }
    }

    /// Answers a question an agent asked.
    pub fn answer(
        &mut self,
        number: u32,
        question: u64,
        choice: Option<usize>,
        text: &str,
        by: By,
        now: i64,
    ) -> Result<Vec<BoardEffect>, String> {
        let working = self.stage(number) == Some(Stage::Working);
        let work = self.work.get_mut(&number).ok_or("That issue is gone.")?;
        let asked = work
            .questions
            .iter_mut()
            .find(|asked| asked.id == question)
            .ok_or("That question is gone.")?;
        if !asked.is_open() {
            return Err("That question has been answered.".into());
        }
        let choice = choice.filter(|choice| *choice < asked.options.len());
        if choice.is_none() && text.trim().is_empty() {
            return Err("Pick an option, or say what to do.".into());
        }
        asked.answer = Some(Answer {
            choice,
            text: text.trim().to_string(),
            by,
            at: now,
            instead_of: None,
        });
        work.nudges = 0;
        if working {
            return Ok(vec![BoardEffect::Deliver {
                issue: number,
                question,
            }]);
        }
        let text = self.answer_for_agent(number, question).unwrap_or_default();
        self.tell(number, &text);
        Ok(vec![BoardEffect::Fill])
    }

    /// Whether the CTO may still be asked about an issue.
    pub fn may_consult(&self, number: u32) -> bool {
        self.settings.cto
            && self
                .work
                .get(&number)
                .is_some_and(|work| work.cases < crate::cto::MAX_CASES)
    }

    /// The CTO may decide now, where it only suggested before: the issues with
    /// a question it gave no answer to, which it's to look at again.
    pub fn consult_again(&mut self) -> Vec<u32> {
        let mut again = Vec::new();
        for (number, work) in &mut self.work {
            let open = work
                .questions
                .iter_mut()
                .find(|asked| asked.is_open() && !asked.consult.as_ref().is_some_and(|c| c.open));
            if let Some(asked) = open {
                asked.consult = None;
                again.push(*number);
            }
        }
        again
    }

    /// An agent wants to run something Helm can't read in full, and nobody is
    /// watching. It's told how to do without, the first few times: refusing
    /// it can do no harm. `None` once that didn't help.
    pub fn plainer(&mut self, number: u32) -> Option<&'static str> {
        let work = self.work.get_mut(&number)?;
        if work.unreadable >= MAX_UNREADABLE {
            return None;
        }
        work.unreadable += 1;
        Some(PLAINER)
    }

    /// The CTO is asked about a question. Unless it only `suggests`, the
    /// human isn't until it has left it to them.
    pub fn consult(&mut self, number: u32, question: u64, suggests: bool) -> bool {
        let Some(work) = self.work.get_mut(&number) else {
            return false;
        };
        let asked = work
            .questions
            .iter_mut()
            .find(|asked| asked.id == question && asked.is_open() && asked.consult.is_none());
        let Some(asked) = asked else {
            return false;
        };
        asked.consult = Some(Consult {
            open: !suggests,
            ..Consult::default()
        });
        work.cases += 1;
        true
    }

    /// The CTO left a question to the human.
    pub fn left_open(
        &mut self,
        number: u32,
        question: u64,
        why: &str,
        lean: Option<usize>,
    ) -> Vec<BoardEffect> {
        let asked = self
            .work
            .get_mut(&number)
            .into_iter()
            .flat_map(|work| &mut work.questions)
            .find(|asked| asked.id == question && asked.is_open());
        let Some(asked) = asked else {
            return Vec::new();
        };
        let waited = asked.is_with_cto();
        asked.consult = Some(Consult {
            open: false,
            why: why.to_string(),
            lean: lean.filter(|lean| *lean < asked.options.len()),
        });
        // They've had it all along when the CTO only suggests.
        if waited {
            vec![BoardEffect::NeedsHuman(number)]
        } else {
            Vec::new()
        }
    }

    /// The CTO looks at finished work before the human does. False when it
    /// has already, or there's nothing to look at.
    pub fn begin_check(&mut self, number: u32) -> bool {
        if self.stage(number) != Some(Stage::Review) || !self.may_consult(number) {
            return false;
        }
        let Some(work) = self.work.get_mut(&number) else {
            return false;
        };
        if work.looked.is_some() {
            return false;
        }
        work.cases += 1;
        work.review = Some(Review::Checking);
        true
    }

    /// The CTO is through with finished work, and leaves the rest to the
    /// human.
    pub fn checked(&mut self, number: u32, looked: Looked) -> Vec<BoardEffect> {
        if self.stage(number) != Some(Stage::Checking) {
            return Vec::new();
        }
        self.set_review(number, Review::Ready);
        if let Some(work) = self.work.get_mut(&number) {
            work.looked = Some(looked);
        }
        vec![BoardEffect::NeedsHuman(number)]
    }

    /// The CTO sends finished work back.
    pub fn send_back_by_cto(
        &mut self,
        number: u32,
        points: &[String],
        now: i64,
    ) -> Vec<BoardEffect> {
        if self.stage(number) != Some(Stage::Checking) {
            return Vec::new();
        }
        let points: String = points.iter().map(|point| format!("- {point}\n")).collect();
        let note = format!("Sent back:\n{points}");
        let _ = self
            .issues
            .note(number, Actor::Agent("cto"), note.trim_end(), now);
        self.requeue(number, now);
        if let Some(work) = self.work.get_mut(&number) {
            work.rounds += 1;
            work.cto_rounds += 1;
            work.looked = None;
        }
        self.tell(
            number,
            &format!(
                "Your work was reviewed for the human. The review wants changes:\n\n{points}\nMake \
                 them, check your work again, and call issue_complete. If a point is wrong, say \
                 why in your summary instead."
            ),
        );
        vec![BoardEffect::Fill]
    }

    /// The human takes work the CTO sent back as it is.
    pub fn take_as_is(&mut self, number: u32, now: i64) -> Result<Vec<BoardEffect>, String> {
        let summary = match self.issue(number) {
            Some((task, _)) => task.summary.clone(),
            None => None,
        }
        .ok_or("Its agent hasn't finished it.")?;
        match self.stage(number) {
            Some(Stage::Working) => {}
            Some(Stage::Resuming | Stage::Asking | Stage::Stuck | Stage::Later) => {
                self.taken_over(number, now);
            }
            _ => return Err(format!("T{number} isn't being worked on.")),
        }
        self.issues
            .complete(number, Actor::Human, &summary, true, now)
            .map_err(|error| error.to_string())?;
        if let Some(work) = self.work.get_mut(&number) {
            work.review = Some(Review::Updating);
            work.next.clear();
            work.looked = Some(Looked {
                good: false,
                why: "You took it as it is.".into(),
            });
        }
        Ok(vec![
            BoardEffect::Stop(number),
            BoardEffect::Update(number),
            BoardEffect::Fill,
        ])
    }

    /// The human changes an answer the CTO gave. Its agent hears about it
    /// wherever the issue is by now; one that's merged gets an issue to
    /// follow it up, whose number is returned.
    pub fn overrule(
        &mut self,
        number: u32,
        question: u64,
        choice: Option<usize>,
        text: &str,
        now: i64,
    ) -> Result<(Option<u32>, Vec<BoardEffect>), String> {
        let stage = self.stage(number).ok_or("That issue is gone.")?;
        if stage == Stage::Merging {
            return Err(format!("T{number} is being merged. Try again in a moment."));
        }
        let title = match self.issue(number) {
            Some((task, _)) => task.title.clone(),
            None => return Err("That issue is gone.".into()),
        };
        let asked = self
            .work
            .get_mut(&number)
            .into_iter()
            .flat_map(|work| &mut work.questions)
            .find(|asked| asked.id == question)
            .ok_or("That question is gone.")?;
        if asked
            .answer
            .as_ref()
            .is_none_or(|answer| answer.by != By::Cto)
        {
            return Err("That wasn't answered for you.".into());
        }
        let choice = choice.filter(|choice| *choice < asked.options.len());
        if choice.is_none() && text.trim().is_empty() {
            return Err("Pick an option, or say what to do.".into());
        }
        let was = asked.answer_text();
        asked.answer = Some(Answer {
            choice,
            text: text.trim().to_string(),
            by: By::Human,
            at: now,
            instead_of: was.clone(),
        });
        let (asked, wants) = (asked.text.clone(), asked.answer_text().unwrap_or_default());
        let heard = self.answer_for_agent(number, question).unwrap_or_default();
        match stage {
            Stage::Working => Ok((
                None,
                vec![BoardEffect::Deliver {
                    issue: number,
                    question,
                }],
            )),
            Stage::Done => {
                let detail = format!(
                    "T{number} ({title}) is merged. On the question “{asked}” it went with: {}\n\n\
                     The human wants this instead: {wants}\n\nChange what it built accordingly.",
                    was.unwrap_or_default()
                );
                let short: String = title.chars().take(60).collect();
                let follow = self
                    .add(
                        &format!("Change T{number}: {short}"),
                        &detail,
                        Source::Human,
                        &[],
                        false,
                        now,
                    )
                    .map_err(|error| error.to_string())?;
                let agent = self.work.get(&number).and_then(|work| work.agent.clone());
                if let Some(work) = self.work.get_mut(&follow) {
                    work.agent = agent;
                }
                self.move_to_top(follow);
                Ok((Some(follow), vec![BoardEffect::Fill]))
            }
            Stage::Cancelled => Ok((None, Vec::new())),
            Stage::Updating | Stage::Checking | Stage::Review => {
                self.requeue(number, now);
                if let Some(work) = self.work.get_mut(&number) {
                    work.looked = None;
                }
                self.tell(number, &heard);
                Ok((None, vec![BoardEffect::Fill]))
            }
            _ => {
                self.tell(number, &heard);
                Ok((None, vec![BoardEffect::Fill]))
            }
        }
    }

    /// From now on the human is asked about commands like this one.
    pub fn always_ask_me(&mut self, rule: &str) {
        let rule = rule.split_whitespace().collect::<Vec<_>>().join(" ");
        if !rule.is_empty() && !self.settings.ask_me.contains(&rule) {
            self.settings.commands.retain(|allowed| *allowed != rule);
            self.settings.ask_me.push(rule);
        }
    }

    /// The human sends finished work back.
    pub fn send_back(
        &mut self,
        number: u32,
        points: &str,
        now: i64,
    ) -> Result<Vec<BoardEffect>, String> {
        if self.stage(number) != Some(Stage::Review) {
            return Err(format!("T{number} isn't ready to merge."));
        }
        let points = points.trim();
        if points.is_empty() {
            return Err("Say what to change.".into());
        }
        let _ = self
            .issues
            .note(number, Actor::Human, &format!("Sent back: {points}"), now);
        self.requeue(number, now);
        if let Some(work) = self.work.get_mut(&number) {
            work.rounds += 1;
            work.merge_error = None;
            work.looked = None;
        }
        self.tell(
            number,
            &format!(
                "The human looked at your work and wants changes:\n\n{points}\n\nMake them, \
                 check your work again, and call issue_complete."
            ),
        );
        Ok(vec![BoardEffect::Fill])
    }

    /// The human lets an issue that got stuck go on, with what to do.
    pub fn unstick(&mut self, number: u32, text: &str) -> Vec<BoardEffect> {
        let Some(work) = self.work.get_mut(&number) else {
            return Vec::new();
        };
        if work.stuck.take().is_none() {
            return Vec::new();
        }
        work.turns = work.turns.min(1);
        work.nudges = 0;
        work.attempts = 0;
        let text = text.trim();
        if !text.is_empty() {
            self.tell(number, &format!("The human says: {text}"));
        }
        vec![BoardEffect::Fill]
    }

    /// Stops an issue's agent and sets the issue aside. Its folder and branch
    /// stay, to go on from.
    pub fn stop(&mut self, number: u32, now: i64) -> Vec<BoardEffect> {
        self.requeue(number, now);
        if let Some(work) = self.work.get_mut(&number) {
            work.later = true;
        }
        vec![BoardEffect::Stop(number), BoardEffect::Fill]
    }

    pub fn cancel(&mut self, number: u32, now: i64) -> Vec<BoardEffect> {
        if self.issues.cancel(number, now).is_err() {
            return Vec::new();
        }
        self.order.retain(|listed| *listed != number);
        if let Some(work) = self.work.get_mut(&number) {
            work.finished_at = Some(now);
            work.review = None;
        }
        vec![BoardEffect::Stop(number), BoardEffect::Fill]
    }

    /// The human merges it. False when it isn't ready.
    pub fn begin_merge(&mut self, number: u32) -> bool {
        if self.stage(number) != Some(Stage::Review) {
            return false;
        }
        self.set_review(number, Review::Merging);
        if let Some(work) = self.work.get_mut(&number) {
            work.merge_error = None;
        }
        true
    }

    pub fn merged(&mut self, number: u32, commit: &str, now: i64) -> Vec<BoardEffect> {
        if self.stage(number) != Some(Stage::Merging) {
            return Vec::new();
        }
        let _ = self.issues.approve(number, now);
        self.order.retain(|listed| *listed != number);
        if let Some(work) = self.work.get_mut(&number) {
            work.review = None;
            work.merged = Some(commit.to_string());
            work.finished_at = Some(now);
        }
        // Others may have waited for it.
        vec![BoardEffect::Stop(number), BoardEffect::Fill]
    }

    /// It couldn't be merged: `again` when its branch has to be brought up to
    /// date first.
    pub fn not_merged(&mut self, number: u32, error: &str, again: bool) -> Vec<BoardEffect> {
        if self.stage(number) != Some(Stage::Merging) {
            return Vec::new();
        }
        if let Some(work) = self.work.get_mut(&number) {
            work.merge_error = Some(error.to_string());
        }
        if again {
            self.set_review(number, Review::Updating);
            return vec![BoardEffect::Update(number)];
        }
        self.set_review(number, Review::Ready);
        Vec::new()
    }

    /// Allows a command in this project from now on.
    pub fn allow_command(&mut self, rule: &str) {
        let rule = rule.split_whitespace().collect::<Vec<_>>().join(" ");
        if !rule.is_empty() && !self.settings.commands.contains(&rule) {
            self.settings.ask_me.retain(|asked| *asked != rule);
            self.settings.commands.push(rule);
        }
    }
}
