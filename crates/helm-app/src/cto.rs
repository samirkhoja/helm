//! Teaches the CTO how the human decides, and tries it out.
//!
//! What's looked for, what a record has to have and which answers count is in
//! [`helm_core::cto`]; finding it in past sessions is `helm_history`'s. `Cto`
//! does the rest: it reads the sessions in the background, runs the agents
//! that learn from them, puts the questions it held back to it, and keeps
//! what comes of that.
//!
//! Nothing goes to a model before the human presses Start, having seen which
//! projects it's about. The agents it runs are off the record: their threads
//! aren't saved, they work in an empty folder, and they may use nothing but
//! the CTO's own tools.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gpui_kit::{App, AppContext as _, Context, Entity, EventEmitter, Global, Subscription, Task};
use helm_core::board::Board;
use helm_core::cto::{
    self, Asked, Changed, DecidedBy, Decision, Finished, Issue, Job, Knowledge, LogEntry, Logged,
    Matter, Moment, Overruled, Reading, Record, Ruled, Ruling, Score, Seen, Trial, What,
};
use helm_core::swarm::ToolReply;
use helm_core::{Item, ProjectId, StopReason, ThreadId, TurnOrigin};
use helm_history::{Mark, Places};
use helm_store::{SavedCto, Store, now_ms};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::app_state::AppState;
use crate::swarms::{is_free, last_notice};
use crate::thread::{ThreadModel, ThreadModelEvent, ThreadStatus};

/// How many agents learn, or are tried, at once.
const AT_ONCE: usize = 3;
/// How many cases from the boards are looked at at once, besides.
const CASES_AT_ONCE: usize = 3;
/// Tries for each piece of work before it all stops.
const MAX_TRIES: u32 = 2;
/// A run that takes longer has got lost.
const RUN_LIMIT: Duration = Duration::from_secs(15 * 60);
/// An agent waits for these.
const CASE_LIMIT: Duration = Duration::from_secs(4 * 60);
/// How often new sessions are looked for, and how often Helm checks whether
/// it's time.
const READ_EVERY_MS: i64 = 24 * 60 * 60 * 1000;
const CHECK_EVERY: Duration = Duration::from_secs(30 * 60);

const SETTINGS: &str = "cto";
const TOO_LONG: &str = "It took too long.";

const NUDGE_LEARN: &str = "You stopped before you were done. Go through the moments you haven't \
     looked at, then call cto_done.";
const NUDGE_DECIDE: &str = "You stopped without answering. Call cto_answer now: pick an option, \
     or leave it out to pass the question on.";

const NUDGE_COMMAND: &str = "You stopped without saying. Call cto_command now: yes, no or ask.";
const NUDGE_REVIEW: &str = "You stopped without a verdict. Call cto_review now: good, send_back \
     or ask.";

/// Something for the CTO to decide, from a board.
#[derive(Clone)]
pub struct Case {
    pub board: ProjectId,
    /// The project's folder, as the records name it.
    pub folder: String,
    pub issue: u32,
    pub title: String,
    pub detail: String,
    pub matter: Matter,
    /// Why Helm didn't allow a command itself.
    pub reason: String,
    /// What finished work changed, and where it is.
    pub changes: String,
    pub worktree: Option<PathBuf>,
    /// What its agent asked while it worked, with the answers.
    pub asked: String,
    /// How often the CTO sent it back already.
    pub rounds: u32,
    /// The human decides at the same time; this is to help them.
    pub suggests: bool,
    /// Its branch when it was looked at, and who did: for the log.
    pub seen: Seen,
    pub by: Option<DecidedBy>,
}

impl Case {
    fn job(&self) -> Job {
        match self.matter {
            Matter::Question { .. } => Job::Decide,
            Matter::Command { .. } => Job::Command,
            Matter::Review { .. } => Job::Review,
        }
    }

    fn key(&self) -> String {
        let which = match &self.matter {
            Matter::Question { id, .. } => format!("question {id}"),
            Matter::Command { request, .. } => format!("command {request}"),
            Matter::Review { .. } => format!("review {}", self.rounds),
        };
        format!("{} T{} {which}", self.board, self.issue)
    }

    /// The question, as the rules for answers want it.
    fn asked<'a>(&'a self, name: &'a str) -> Option<Asked<'a>> {
        let Matter::Question {
            text,
            options,
            hard_to_undo,
            ..
        } = &self.matter
        else {
            return None;
        };
        Some(Asked {
            question: text,
            options,
            project: &self.folder,
            project_name: name,
            hard_to_undo: *hard_to_undo,
            issue: Some(Issue {
                title: &self.title,
                detail: &self.detail,
            }),
        })
    }
}

/// The CTO is through with a case. Its board does what follows.
pub struct CaseClosed {
    pub case: Case,
    pub decision: Decision,
}

impl EventEmitter<CaseClosed> for Cto {}

/// What the CTO does about a project's questions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Willing {
    /// It knows nothing yet, or isn't to look at this project.
    No,
    /// It says what it would do, beside the human.
    Suggests,
    /// It decides what it may.
    Decides,
}

pub struct CtoGlobal(pub Entity<Cto>);

impl Global for CtoGlobal {}

pub fn cto(cx: &App) -> Option<Entity<Cto>> {
    cx.try_global::<CtoGlobal>().map(|global| global.0.clone())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CtoSettings {
    /// The harness its agents run on; `None` for the one new threads use.
    pub harness: Option<String>,
    pub model: Option<String>,
    pub reasoning: Option<String>,
    /// Folders of projects it isn't to learn from.
    pub excluded: BTreeSet<String>,
    /// The human pressed Start.
    pub started: bool,
    /// Why nothing goes on; `None` while it does.
    pub paused: Option<String>,
    /// Questions from here on are held back for the check.
    pub cut: Option<i64>,
    /// The check is over, or there was too little for one.
    pub checked: bool,
    /// Look for new sessions once a day.
    pub daily: bool,
    pub read_at: i64,
    pub last_record: u32,
    /// The human put it to work: it decides on the boards what it may.
    pub at_work: bool,
    pub last_ruling: u64,
    /// How the check before this one went: the same, asked, different.
    pub before: Option<[usize; 3]>,
}

impl Default for CtoSettings {
    fn default() -> Self {
        Self {
            harness: None,
            model: None,
            reasoning: None,
            excluded: BTreeSet::new(),
            started: false,
            paused: None,
            cut: None,
            checked: false,
            daily: true,
            read_at: 0,
            last_record: 0,
            at_work: false,
            last_ruling: 0,
            before: None,
        }
    }
}

/// A project's part in what was found, for the human to look over.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Source {
    pub folder: String,
    pub name: String,
    /// Questions answered, and plans approved or sent back.
    pub answers: usize,
    /// Messages typed.
    pub messages: usize,
    /// How much there is to read, in tokens, more or less.
    pub tokens: usize,
    pub included: bool,
}

/// What it's doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// Nothing was started yet.
    New,
    Learning {
        done: usize,
        of: usize,
    },
    Checking {
        done: usize,
        of: usize,
    },
    /// It knows all there is to know for now.
    Ready,
}

#[derive(Clone)]
enum Work {
    Learn(Reading),
    /// A question they've answered already, for the check.
    Decide(Box<Moment>),
    Case(Box<Case>),
}

impl Work {
    fn job(&self) -> Job {
        match self {
            Work::Learn(_) => Job::Learn,
            Work::Decide(_) => Job::Decide,
            Work::Case(case) => case.job(),
        }
    }

    fn is_case(&self) -> bool {
        matches!(self, Work::Case(_))
    }

    fn project(&self) -> &str {
        match self {
            Work::Learn(reading) => reading.moments.first().map_or("", |first| &first.project),
            Work::Decide(moment) => &moment.project,
            Work::Case(case) => &case.folder,
        }
    }

    /// Tells one piece of work from another when it's tried again.
    fn key(&self) -> String {
        match self {
            Work::Learn(reading) => reading
                .moments
                .first()
                .map_or(String::new(), |first| first.id.clone()),
            Work::Decide(moment) => moment.id.clone(),
            Work::Case(case) => case.key(),
        }
    }
}

struct Run {
    work: Work,
    thread: Entity<ThreadModel>,
    /// It said it was through, or gave its answer.
    finished: bool,
    ruling: Option<Ruling>,
    decision: Option<Decision>,
    nudged: bool,
    /// Its agent has been at work since it was last sent something.
    busy: bool,
    _watch: Subscription,
    _limit: Task<()>,
}

/// What the sessions held, still only in memory.
struct Gathered {
    moments: Vec<Moment>,
    files: Vec<(PathBuf, u64, i64)>,
    failed: usize,
}

pub struct Cto {
    pub settings: CtoSettings,
    known: Knowledge,
    /// Everything found, oldest first, and whether it was learned from.
    moments: Vec<(Moment, bool)>,
    trials: Vec<Trial>,
    /// What it decided on the boards, oldest first.
    rulings: Vec<Ruled>,
    /// Cases that wait for a run.
    cases: VecDeque<Case>,
    files: HashMap<PathBuf, (u64, i64)>,
    /// Found before the human pressed Start, and saved nowhere.
    found: Option<Gathered>,
    reading: Option<Task<()>>,
    stop_reading: Arc<AtomicBool>,
    /// Session files that couldn't be read last time.
    pub unread_files: usize,
    /// How many entries the log of its decisions has.
    logged: usize,
    runs: HashMap<ThreadId, Run>,
    tries: HashMap<String, u32>,
    _clock: Option<Task<()>>,
    /// What each run's agent is sent, in place of an agent.
    #[cfg(test)]
    sent: HashMap<ThreadId, async_channel::Receiver<helm_acp::AgentCommand>>,
}

impl Cto {
    pub fn new() -> Self {
        Self {
            settings: CtoSettings::default(),
            known: Knowledge::default(),
            moments: Vec::new(),
            trials: Vec::new(),
            rulings: Vec::new(),
            cases: VecDeque::new(),
            files: HashMap::new(),
            found: None,
            reading: None,
            stop_reading: Arc::default(),
            unread_files: 0,
            logged: 0,
            runs: HashMap::new(),
            tries: HashMap::new(),
            _clock: None,
            #[cfg(test)]
            sent: HashMap::new(),
        }
    }

    /// Takes up what was saved in an earlier run. Learning that a quit cut
    /// off waits for the human: it costs something.
    pub fn restore(&mut self, saved: SavedCto, settings: CtoSettings, cx: &mut Context<Self>) {
        self.known = Knowledge::restore(saved.records, saved.links, settings.last_record);
        self.moments = saved.moments;
        self.trials = saved.trials;
        self.rulings = saved.rulings;
        self.files = saved.files;
        self.logged = saved.logged;
        self.settings = settings;
        if self.settings.started && self.settings.paused.is_none() && self.has_work() {
            self.settings.paused = Some("Helm quit before it was through.".into());
        }
        self._clock = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(CHECK_EVERY).await;
                if this.update(cx, |this, cx| this.look_daily(cx)).is_err() {
                    return;
                }
            }
        }));
        cx.notify();
    }

    pub fn known(&self) -> &Knowledge {
        &self.known
    }

    pub fn trials(&self) -> &[Trial] {
        &self.trials
    }

    pub fn moment(&self, id: &str) -> Option<&Moment> {
        self.moments
            .iter()
            .map(|(moment, _)| moment)
            .find(|moment| moment.id == id)
    }

    /// How the check went, once anything was tried.
    pub fn score(&self) -> Option<Score> {
        (!self.trials.is_empty()).then(|| Score::of(&self.trials, |id| self.moment(id)))
    }

    pub fn is_reading(&self) -> bool {
        self.reading.is_some()
    }

    /// Whether agents are learning, or being tried, now.
    pub fn is_working(&self) -> bool {
        self.runs.values().any(|run| !run.work.is_case())
    }

    /// Whether it's looking at something from a board.
    pub fn is_deciding(&self) -> bool {
        self.runs.values().any(|run| run.work.is_case()) || !self.cases.is_empty()
    }

    pub fn rulings(&self) -> &[Ruled] {
        &self.rulings
    }

    /// What it does about questions in a project, by its folder.
    pub fn willing(&self, folder: &str) -> Willing {
        if !self.settings.started
            || self.known.is_empty()
            || self.settings.excluded.contains(folder)
        {
            Willing::No
        } else if self.settings.at_work {
            Willing::Decides
        } else {
            Willing::Suggests
        }
    }

    /// The human puts it to work, or has it only suggest again.
    pub fn set_at_work(&mut self, at_work: bool, cx: &mut Context<Self>) {
        self.settings.at_work = at_work;
        self.save(cx);
        // What waits on the boards may be its to decide now.
        cx.defer(|cx| {
            if let Some(boards) = crate::boards::boards(cx) {
                boards.update(cx, |boards, cx| boards.delegate_changed(cx));
            }
        });
        cx.notify();
    }

    /// Tries it again on the questions it was tried on, from what it knew
    /// then: with another model, or after Helm asks it better.
    pub fn check_again(&mut self, cx: &mut Context<Self>) {
        let Some(score) = self.score().filter(|_| self.settings.checked) else {
            return;
        };
        self.settings.before = Some([score.agreed, score.asked, score.wrong]);
        self.settings.checked = false;
        self.settings.paused = None;
        self.trials.clear();
        self.tries.clear();
        if let Some(store) = store(cx) {
            store.clear_trials();
        }
        self.save(cx);
        self.step(cx);
        cx.notify();
    }

    /// What it goes by when it's tried: only what came before the questions
    /// it's tried on.
    fn known_then(&self) -> Knowledge {
        let cut = self.settings.cut.unwrap_or(i64::MAX);
        let when: HashMap<&str, i64> = self
            .moments
            .iter()
            .map(|(moment, _)| (moment.id.as_str(), moment.at))
            .collect();
        self.known.as_of(cut, |id| when.get(id).copied())
    }

    /// Whether the sessions were looked through, so there's a list to show.
    pub fn has_looked(&self) -> bool {
        self.settings.started || self.found.is_some()
    }

    pub fn stage(&self) -> Stage {
        if !self.settings.started {
            return Stage::New;
        }
        if !self.settings.checked
            && let Some(cut) = self.settings.cut
            && self.next_batch(cut, true).is_none()
        {
            return Stage::Checking {
                done: self.trials.len(),
                of: self.held_back().len().max(self.trials.len()),
            };
        }
        let done = self.moments.iter().filter(|(_, learned)| *learned).count();
        let of = self.moments.len();
        if done == of {
            Stage::Ready
        } else {
            Stage::Learning { done, of }
        }
    }

    /// The projects there's something from, the one with the most first.
    pub fn sources(&self) -> Vec<Source> {
        let mut sources: BTreeMap<&str, Source> = BTreeMap::new();
        let found = self.found.iter().flat_map(|found| &found.moments);
        for moment in self.moments.iter().map(|(moment, _)| moment).chain(found) {
            let source = sources.entry(&moment.project).or_insert_with(|| Source {
                folder: moment.project.clone(),
                name: name_of(&moment.project),
                answers: 0,
                messages: 0,
                tokens: 0,
                included: !self.settings.excluded.contains(&moment.project),
            });
            match moment.what {
                What::Said { .. } => source.messages += 1,
                _ => source.answers += 1,
            }
            source.tokens += tokens(moment);
        }
        // One that's excluded has nothing left to count, but can come back.
        for folder in &self.settings.excluded {
            sources.entry(folder).or_insert_with(|| Source {
                folder: folder.clone(),
                name: name_of(folder),
                answers: 0,
                messages: 0,
                tokens: 0,
                included: false,
            });
        }
        let mut sources: Vec<Source> = sources.into_values().collect();
        sources.sort_by(|a, b| b.tokens.cmp(&a.tokens).then_with(|| a.name.cmp(&b.name)));
        sources
    }

    /// How many agents it takes to learn from what's included, and how many
    /// questions would be held back to try it on.
    pub fn plan(&self) -> (usize, usize) {
        let moments: Vec<Moment> = self
            .found
            .iter()
            .flat_map(|found| &found.moments)
            .filter(|moment| self.includes(moment))
            .cloned()
            .collect();
        let held = cto::cut(&moments).map_or(0, |cut| cto::held_back(&moments, cut).len());
        let batches = cto::batches(moments, cto::BATCH_CHARS, cto::BATCH_MOMENTS).len();
        (batches, held)
    }

    fn includes(&self, moment: &Moment) -> bool {
        !self.settings.excluded.contains(&moment.project)
    }

    /// Looks through the sessions, on this computer and with no model.
    pub fn look(&mut self, cx: &mut Context<Self>) {
        if self.reading.is_some() {
            return;
        }
        let Some(store) = store(cx) else {
            return;
        };
        let Some(places) = places() else {
            return;
        };
        self.stop_reading = Arc::default();
        let stop = self.stop_reading.clone();
        // Before Start nothing is kept, so there's nothing to pass over.
        let marks = self
            .files
            .iter()
            .map(|(path, (size, modified))| {
                (
                    path.clone(),
                    Mark {
                        size: *size,
                        modified: *modified,
                    },
                )
            })
            .collect();
        self.reading = Some(cx.spawn(async move |this, cx| {
            let gathered = cx
                .background_executor()
                .spawn(async move { gather(&store, &places, &marks, &stop) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.reading = None;
                this.unread_files = gathered.failed;
                if this.settings.started {
                    this.take_in(gathered, cx);
                    this.step(cx);
                } else {
                    this.found = Some(gathered);
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn look_daily(&mut self, cx: &mut Context<Self>) {
        let settings = &self.settings;
        let due = now_ms() - settings.read_at >= READ_EVERY_MS;
        if settings.started && settings.daily && settings.paused.is_none() && due {
            self.look(cx);
        }
    }

    /// Keeps what was found in the projects that are included.
    fn take_in(&mut self, gathered: Gathered, cx: &mut Context<Self>) {
        let known: HashSet<String> = self
            .moments
            .iter()
            .map(|(moment, _)| moment.id.clone())
            .collect();
        let new: Vec<Moment> = gathered
            .moments
            .into_iter()
            .filter(|moment| self.includes(moment) && !known.contains(&moment.id))
            .collect();
        self.files.extend(
            gathered
                .files
                .iter()
                .map(|(path, size, modified)| (path.clone(), (*size, *modified))),
        );
        if let Some(store) = store(cx) {
            store.save_moments(gathered.files, new.clone());
        }
        self.moments
            .extend(new.into_iter().map(|moment| (moment, false)));
        self.moments
            .sort_by(|(a, _), (b, _)| (a.at, &a.id).cmp(&(b.at, &b.id)));
        self.settings.read_at = now_ms();
        self.save(cx);
    }

    /// The human has seen what it's about, and says go.
    pub fn start(&mut self, cx: &mut Context<Self>) {
        let Some(found) = self.found.take() else {
            return;
        };
        self.settings.started = true;
        self.settings.paused = None;
        self.take_in(found, cx);
        let moments: Vec<Moment> = self
            .moments
            .iter()
            .map(|(moment, _)| moment.clone())
            .collect();
        self.settings.cut = cto::cut(&moments);
        self.settings.checked = self.settings.cut.is_none();
        self.save(cx);
        self.step(cx);
        cx.notify();
    }

    pub fn pause(&mut self, why: &str, cx: &mut Context<Self>) {
        self.settings.paused = Some(why.to_string());
        self.stop_reading.store(true, Ordering::Relaxed);
        // Agents on the boards wait for the rest.
        self.stop_runs(|run| !run.work.is_case(), cx);
        self.save(cx);
        cx.notify();
    }

    pub fn resume(&mut self, cx: &mut Context<Self>) {
        self.settings.paused = None;
        self.tries.clear();
        self.save(cx);
        self.step(cx);
        cx.notify();
    }

    pub fn set_daily(&mut self, daily: bool, cx: &mut Context<Self>) {
        self.settings.daily = daily;
        self.save(cx);
        cx.notify();
    }

    /// The agent and model it runs on, from the next piece of work on.
    pub fn choose_agent(
        &mut self,
        harness: &str,
        model: Option<String>,
        reasoning: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.settings.harness = Some(harness.to_string());
        self.settings.model = model;
        self.settings.reasoning = reasoning;
        self.save(cx);
        cx.notify();
    }

    /// Leaves a project out, along with everything only it taught, or lets it
    /// back in.
    pub fn include(&mut self, folder: &str, include: bool, cx: &mut Context<Self>) {
        let changed = if include {
            self.settings.excluded.remove(folder)
        } else {
            self.settings.excluded.insert(folder.to_string())
        };
        if !changed {
            return;
        }
        if self.settings.started {
            if include {
                // Its sessions were passed over, so they're read again.
                self.files.clear();
                if let Some(store) = store(cx) {
                    store.read_sessions_again();
                }
                self.look(cx);
            } else {
                self.stop_runs(|run| run.work.project() == folder, cx);
                let (gone, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.moments)
                    .into_iter()
                    .partition(|(moment, _)| moment.project == folder);
                self.moments = kept;
                let gone: BTreeSet<String> =
                    gone.into_iter().map(|(moment, _)| moment.id).collect();
                self.trials.retain(|trial| !gone.contains(&trial.moment));
                self.rulings.retain(|ruled| ruled.project != folder);
                let changed = self.known.unlearn(&gone);
                if let Some(store) = store(cx) {
                    store.drop_moments_of(folder);
                }
                self.keep(changed, cx);
                self.step(cx);
            }
        }
        self.save(cx);
        cx.notify();
    }

    /// Everything it knows is gone, and so is where it came from. The
    /// sessions themselves stay with the apps they're from, and the log keeps
    /// what was decided, without the human's own words.
    pub fn forget(&mut self, cx: &mut Context<Self>) {
        self.stop_reading.store(true, Ordering::Relaxed);
        self.reading = None;
        for run in self.runs.values() {
            let thread = run.thread.clone();
            cx.defer(move |cx| thread.update(cx, |thread, cx| thread.stop(cx)));
        }
        let settings = CtoSettings {
            harness: self.settings.harness.take(),
            model: self.settings.model.take(),
            reasoning: self.settings.reasoning.take(),
            excluded: std::mem::take(&mut self.settings.excluded),
            // The log goes on, and tells them apart by their numbers.
            last_ruling: self.settings.last_ruling,
            ..CtoSettings::default()
        };
        let clock = self._clock.take();
        // What it was looking at is the human's.
        let looked_at = std::mem::take(&mut self.runs)
            .into_values()
            .filter_map(|run| match run.work {
                Work::Case(case) => Some(*case),
                _ => None,
            });
        let cases: Vec<Case> = looked_at.chain(std::mem::take(&mut self.cases)).collect();
        for case in cases {
            self.close(case, Decision::passed("Everything was forgotten."), cx);
        }
        *self = Self {
            settings,
            logged: self.logged,
            _clock: clock,
            ..Self::new()
        };
        if let Some(store) = store(cx) {
            store.forget_cto();
        }
        self.save(cx);
        cx.notify();
    }

    /// The human's own wording. No model may replace it from then on.
    pub fn edit(
        &mut self,
        id: u32,
        title: &str,
        choice: &str,
        why: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let changed = self.known.edit(id, title, choice, why, now_ms())?;
        self.keep(changed, cx);
        cx.notify();
        Ok(())
    }

    pub fn remove(&mut self, id: u32, cx: &mut Context<Self>) {
        let changed = self.known.remove(id);
        self.keep(changed, cx);
        cx.notify();
    }

    pub fn settle(&mut self, keep: u32, drop: u32, cx: &mut Context<Self>) {
        let changed = self.known.settle(keep, drop);
        self.keep(changed, cx);
        cx.notify();
    }

    pub fn both_hold(&mut self, a: u32, b: u32, cx: &mut Context<Self>) {
        let changed = self.known.both_hold(a, b);
        self.keep(changed, cx);
        cx.notify();
    }

    fn keep(&mut self, changed: Changed, cx: &App) {
        if let Some(store) = store(cx) {
            store.save_knowledge(&self.known, &changed);
        }
        self.settings.last_record = self.known.last_id();
        self.save(cx);
    }

    fn save(&self, cx: &App) {
        if let Some(store) = store(cx) {
            match serde_json::to_string(&self.settings) {
                Ok(settings) => store.set_setting(SETTINGS, &settings),
                Err(error) => tracing::error!(%error, "could not save the CTO's settings"),
            }
        }
    }

    fn held_back(&self) -> Vec<&Moment> {
        let Some(cut) = self.settings.cut else {
            return Vec::new();
        };
        cto::held_back(self.moments.iter().map(|(moment, _)| moment), cut)
    }

    fn has_work(&self) -> bool {
        self.stage() != Stage::Ready && self.settings.started
    }

    /// What's next to learn from before `until`, from a project nobody is at
    /// work on. With `any`, whether or not somebody is.
    fn next_batch(&self, until: i64, any: bool) -> Option<Vec<Moment>> {
        let taken: HashSet<&str> = self
            .runs
            .values()
            .filter(|run| !run.work.is_case())
            .map(|run| run.work.project())
            .collect();
        let new = self
            .moments
            .iter()
            .filter(|(moment, learned)| {
                !learned && moment.at < until && (any || !taken.contains(moment.project.as_str()))
            })
            .map(|(moment, _)| moment.clone())
            .collect();
        cto::batches(new, cto::BATCH_CHARS, cto::BATCH_MOMENTS)
            .into_iter()
            .next()
    }

    /// Learning before the check, the check, then learning the rest.
    fn next_work(&mut self) -> Option<Work> {
        if !self.settings.checked
            && let Some(cut) = self.settings.cut
        {
            if let Some(batch) = self.next_batch(cut, false) {
                return Some(Work::Learn(Reading::new(batch)));
            }
            // Every record from before has to be there first.
            if self.next_batch(cut, true).is_some() {
                return None;
            }
            let taken: HashSet<String> = self.runs.values().map(|run| run.work.key()).collect();
            let next = self
                .held_back()
                .into_iter()
                .find(|moment| {
                    !taken.contains(&moment.id)
                        && !self.trials.iter().any(|trial| trial.moment == moment.id)
                })
                .cloned();
            if let Some(moment) = next {
                return Some(Work::Decide(Box::new(moment)));
            }
            if self.is_working() {
                return None;
            }
            self.settings.checked = true;
        }
        self.next_batch(i64::MAX, false)
            .map(|batch| Work::Learn(Reading::new(batch)))
    }

    /// Starts whatever can be started now.
    fn step(&mut self, cx: &mut Context<Self>) {
        if !self.settings.started || self.settings.paused.is_some() || self.reading.is_some() {
            return;
        }
        while self.count_runs(false) < AT_ONCE {
            let Some(work) = self.next_work() else {
                break;
            };
            self.launch(work, cx);
        }
        self.save(cx);
        cx.notify();
    }

    fn count_runs(&self, cases: bool) -> usize {
        let runs = self.runs.values();
        runs.filter(|run| run.work.is_case() == cases).count()
    }

    /// Takes a case from a board. Whatever comes of it, [`CaseClosed`] does.
    pub fn consult(&mut self, case: Case, cx: &mut Context<Self>) {
        if case.seen.commit.is_none()
            && let Some(worktree) = case.worktree.clone()
        {
            // Its agent waits, so the branch stays where it is meanwhile.
            let key = case.key();
            cx.spawn(async move |this, cx| {
                let commit = cx
                    .background_executor()
                    .spawn(async move { helm_git::Repo::discover(&worktree)?.head() })
                    .await;
                let _ = this.update(cx, |this, _| {
                    let looked_at = this
                        .runs
                        .values_mut()
                        .filter_map(|run| match &mut run.work {
                            Work::Case(case) => Some(&mut **case),
                            _ => None,
                        });
                    for case in looked_at.chain(&mut this.cases) {
                        if case.key() == key {
                            case.seen.commit.clone_from(&commit);
                        }
                    }
                });
            })
            .detach();
        }
        self.cases.push_back(case);
        self.take_cases(cx);
        cx.notify();
    }

    /// These go ahead whether or not it's learning: an agent waits.
    fn take_cases(&mut self, cx: &mut Context<Self>) {
        while self.count_runs(true) < CASES_AT_ONCE {
            let Some(case) = self.cases.pop_front() else {
                break;
            };
            self.launch(Work::Case(Box::new(case)), cx);
        }
    }

    /// The board no longer needs an answer: the human gave one, or the issue
    /// was stopped.
    pub fn withdraw(&mut self, which: impl Fn(&Case) -> bool, cx: &mut Context<Self>) {
        self.cases.retain(|case| !which(case));
        self.stop_runs(
            |run| matches!(&run.work, Work::Case(case) if which(case)),
            cx,
        );
        self.take_cases(cx);
    }

    fn close(&mut self, case: Case, decision: Decision, cx: &mut Context<Self>) {
        cx.emit(CaseClosed { case, decision });
    }

    /// Keeps what it decided, for the human to look over.
    pub fn file(&mut self, case: &Case, decision: &Decision, cx: &mut Context<Self>) -> u64 {
        self.settings.last_ruling += 1;
        let ruled = Ruled {
            id: self.settings.last_ruling,
            at: now_ms(),
            board: case.board,
            project: case.folder.clone(),
            issue: case.issue,
            issue_title: case.title.clone(),
            matter: case.matter.clone(),
            decision: decision.clone(),
            only_suggested: case.suggests,
            overruled: None,
        };
        if let Some(store) = store(cx) {
            store.save_ruling(&ruled);
        }
        let records: Vec<Record> = decision
            .records
            .iter()
            .filter_map(|id| self.known.get(*id).cloned())
            .collect();
        let quotes = records
            .iter()
            .flat_map(|record| &record.evidence)
            .filter_map(|id| self.moment(id).cloned())
            .collect();
        let entry = LogEntry {
            at: ruled.at,
            board: ruled.board,
            project: ruled.project.clone(),
            what: Logged::Decision {
                ruled: Box::new(ruled.clone()),
                by: case.by.clone(),
                seen: case.seen.clone(),
                records,
            },
        };
        self.log(entry, quotes, cx);
        let id = ruled.id;
        self.rulings.push(ruled);
        self.save(cx);
        cx.notify();
        id
    }

    /// The human wanted something else than a ruling said.
    pub fn overruled(&mut self, id: u64, to: &str, cx: &mut Context<Self>) {
        let Some(ruled) = self.rulings.iter_mut().find(|ruled| ruled.id == id) else {
            return;
        };
        let at = now_ms();
        ruled.overruled = Some(Overruled {
            at,
            to: to.to_string(),
        });
        if let Some(store) = store(cx) {
            store.save_ruling(ruled);
        }
        let entry = LogEntry {
            at,
            board: ruled.board,
            project: ruled.project.clone(),
            what: Logged::Changed {
                ruling: id,
                issue: ruled.issue,
                was: ruled.outcome(),
                to: to.to_string(),
            },
        };
        self.log(entry, Vec::new(), cx);
        cx.notify();
    }

    /// Writes down what happened, for good: nothing changes it afterwards.
    pub fn log(&mut self, entry: LogEntry, quotes: Vec<Moment>, cx: &mut Context<Self>) {
        if let Some(store) = store(cx) {
            store.log_decision(entry, quotes);
            self.logged += 1;
            cx.notify();
        }
    }

    /// How many entries the log has.
    pub fn logged(&self) -> usize {
        self.logged
    }

    /// Deletes the log. What it knows, and the decisions the boards show,
    /// stay.
    pub fn clear_log(&mut self, cx: &mut Context<Self>) {
        if let Some(store) = store(cx) {
            store.clear_log();
        }
        self.logged = 0;
        cx.notify();
    }

    /// Takes in what the human decided on a board. Answers are plain enough
    /// to be records as they are, so the next question like it has a
    /// precedent; the rest is learned from with new sessions.
    pub fn hear(&mut self, board: &Board, folder: &str, cx: &mut Context<Self>) {
        if self.willing(folder) == Willing::No {
            return;
        }
        let known: HashSet<&str> = self
            .moments
            .iter()
            .map(|(moment, _)| moment.id.as_str())
            .collect();
        let new: Vec<Moment> = helm_history::from_board(board, folder)
            .into_iter()
            .filter(|moment| !known.contains(moment.id.as_str()))
            .collect();
        if new.is_empty() {
            return;
        }
        let mut changed = Changed::default();
        let mut learned = Vec::new();
        for moment in &new {
            let Some((title, choice, by_human)) = plainly(moment) else {
                continue;
            };
            let topics = self.topics_of(moment);
            let (_, more) = self
                .known
                .told(&title, &choice, "", &topics, moment, by_human);
            changed.records.extend(more.records);
            changed.links |= more.links;
            learned.push(moment.id.clone());
        }
        if let Some(store) = store(cx) {
            store.save_moments(Vec::new(), new.clone());
            store.mark_learned(learned.clone());
        }
        self.moments.extend(new.into_iter().map(|moment| {
            let done = learned.contains(&moment.id);
            (moment, done)
        }));
        self.moments
            .sort_by(|(a, _), (b, _)| (a.at, &a.id).cmp(&(b.at, &b.id)));
        self.keep(changed, cx);
        cx.notify();
    }

    /// What a question on a board is about, going by the records the CTO
    /// looked at for it.
    fn topics_of(&self, moment: &Moment) -> Vec<String> {
        let (What::Picked { question, .. }
        | What::Overruled {
            title: question, ..
        }) = &moment.what
        else {
            return Vec::new();
        };
        self.rulings
            .iter()
            .rev()
            .find(
                |ruled| matches!(&ruled.matter, Matter::Question { text, .. } if text == question),
            )
            .into_iter()
            .flat_map(|ruled| &ruled.decision.records)
            .filter_map(|id| self.known.get(*id))
            .flat_map(|record| record.topics.clone())
            .collect()
    }

    /// What the agent that asked may hear of the reasons.
    pub fn reason_for_agent(&self, decision: &Decision, folder: &str) -> String {
        cto::for_agent(&decision.say, &other_names(&self.moments, folder)).unwrap_or_default()
    }

    fn launch(&mut self, work: Work, cx: &mut Context<Self>) {
        let state = AppState::global(cx);
        let harness = match &self.settings.harness {
            Some(id) => state.harness_or_unknown(id),
            None => state.default_harness(),
        };
        let folder = match run_folder() {
            Ok(folder) => folder,
            Err(why) => match work {
                Work::Case(case) => {
                    return self.close(*case, Decision::passed(why), cx);
                }
                _ => return self.pause(&why, cx),
            },
        };
        let name = name_of(work.project());
        let prompt = match &work {
            Work::Learn(reading) => cto::learn_prompt(&reading.moments, &name, &self.known),
            Work::Decide(moment) => match asked_then(moment, &name) {
                Some(asked) => cto::decide_prompt(&asked, &self.known_then()),
                None => return,
            },
            Work::Case(case) => case_prompt(case, &name, &self.known),
        };
        // Finished work is looked at where it is.
        let folder = match &work {
            Work::Case(case) if case.job() == Job::Review => {
                case.worktree.clone().unwrap_or(folder)
            }
            _ => folder,
        };
        let limit = match work.job() {
            Job::Decide | Job::Command if work.is_case() => CASE_LIMIT,
            _ => RUN_LIMIT,
        };
        let job = work.job();
        let thread = cx.new(|_| {
            let mut thread = ThreadModel::new(ProjectId::new(), "Delegate".into(), folder, harness);
            thread.cto = Some(job);
            thread
        });
        let id = thread.read(cx).id;
        let watch = cx.subscribe(&thread, |this, thread, event: &ThreadModelEvent, cx| {
            if matches!(event, ThreadModelEvent::Status) {
                this.thread_changed(&thread, cx);
            }
        });
        let limit = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(limit).await;
            let _ = this.update(cx, |this, cx| {
                this.run_failed(id, TOO_LONG, cx);
            });
        });
        #[cfg(test)]
        {
            let (handle, sent) = helm_acp::AgentHandle::channel(0);
            self.sent.insert(id, sent);
            thread.update(cx, |thread, cx| thread.connect_for_tests(handle, cx));
        }
        // Known before it starts: that asks what to tell it.
        self.runs.insert(
            id,
            Run {
                work,
                thread: thread.clone(),
                finished: false,
                ruling: None,
                decision: None,
                nudged: false,
                busy: false,
                _watch: watch,
                _limit: limit,
            },
        );
        let (model, reasoning) = (self.settings.model.clone(), self.settings.reasoning.clone());
        // Starting it reports back here, which has to wait until this is done.
        cx.defer(move |cx| {
            thread.update(cx, |thread, cx| {
                thread.choose_model_and_reasoning(model.as_deref(), reasoning.as_deref(), cx);
                thread.send_with_origin(prompt, TurnOrigin::System, cx);
            });
        });
    }

    /// What a run's agent is told when its session starts.
    pub fn briefing(&self, thread: ThreadId) -> Option<(Job, String)> {
        let job = self.runs.get(&thread)?.work.job();
        Some((job, cto::briefing(job).to_string()))
    }

    fn thread_changed(&mut self, thread: &Entity<ThreadModel>, cx: &mut Context<Self>) {
        let model = thread.read(cx);
        let id = model.id;
        let Some(run) = self.runs.get_mut(&id) else {
            return;
        };
        if model.status.is_busy() {
            run.busy = true;
            return;
        }
        if model.status == ThreadStatus::NeedsSignIn {
            let why = format!(
                "{} needs you to sign in. Do that in a thread with it, then go on here.",
                model.harness.name
            );
            if run.work.is_case() {
                return self.give_up(id, &why, cx);
            }
            return self.pause(&why, cx);
        }
        if model.status == ThreadStatus::Failed {
            let why = last_notice(model);
            return self.run_failed(id, &why, cx);
        }
        if !is_free(model) || !std::mem::take(&mut run.busy) {
            return;
        }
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
        if let Some((StopReason::Error, error)) = ended {
            let why = error.unwrap_or_else(|| "it didn't say why".into());
            return self.run_failed(id, &why, cx);
        }
        if run.finished {
            return self.run_finished(id, cx);
        }
        if run.nudged {
            return match run.work {
                Work::Learn(_) => self.run_failed(id, "It stopped before it was done.", cx),
                // Saying nothing is no answer, so the human would be asked.
                Work::Decide(_) => {
                    run.ruling = Some(Ruling::Human {
                        lean: None,
                        why: "No answer came.".into(),
                    });
                    self.run_finished(id, cx)
                }
                Work::Case(_) => self.give_up(id, "No answer came.", cx),
            };
        }
        run.nudged = true;
        let nudge = match run.work {
            Work::Learn(_) => NUDGE_LEARN,
            Work::Decide(_) => NUDGE_DECIDE,
            Work::Case(ref case) => match case.job() {
                Job::Command => NUDGE_COMMAND,
                Job::Review => NUDGE_REVIEW,
                Job::Learn | Job::Decide => NUDGE_DECIDE,
            },
        };
        let thread = thread.clone();
        cx.defer(move |cx| {
            thread.update(cx, |thread, cx| {
                thread.send_with_origin(nudge.into(), TurnOrigin::System, cx)
            });
        });
    }

    /// Runs a tool for one of its agents.
    pub fn call_tool(
        &mut self,
        thread: ThreadId,
        tool: &str,
        arguments: &Value,
        reply: async_channel::Sender<ToolReply>,
        cx: &mut Context<Self>,
    ) {
        let Some(run) = self.runs.get_mut(&thread) else {
            let _ = reply.try_send(ToolReply::error("This run is over. Stop here."));
            return;
        };
        let answer = match (tool, &mut run.work) {
            (cto::LOOKUP, _) => return self.look_up(thread, arguments, reply, cx),
            (cto::DONE, Work::Learn(_)) => {
                run.finished = true;
                ToolReply::ok("Thank you. Stop here.")
            }
            (cto::RECORD | cto::SEEN_AGAIN, Work::Learn(reading)) => {
                let (answer, changed) = cto::learn_tool(&mut self.known, reading, tool, arguments);
                self.keep(changed, cx);
                cx.notify();
                answer
            }
            (cto::ANSWER | cto::COMMAND | cto::REVIEW, _) if run.finished => {
                ToolReply::error("You have answered already. Stop here.")
            }
            (cto::ANSWER | cto::COMMAND | cto::REVIEW, Work::Case(case)) => {
                let others = other_names(&self.moments, &case.folder);
                let decision = decided(&self.known, tool, arguments, case)
                    .and_then(|decision| cto::fit_for_agent(decision, &others));
                match decision {
                    Ok(decision) => {
                        run.finished = true;
                        run.decision = Some(decision);
                        ToolReply::ok("Thank you. Stop here.")
                    }
                    Err(why) => ToolReply::error(why),
                }
            }
            (cto::ANSWER, Work::Decide(moment)) => {
                let moment = moment.clone();
                let known = self.known_then();
                let Some(run) = self.runs.get_mut(&thread) else {
                    return;
                };
                let name = name_of(&moment.project);
                let ruling = asked_then(&moment, &name)
                    .ok_or_else(|| "There's no question.".to_string())
                    .and_then(|asked| cto::ruling(&known, arguments, &asked));
                match ruling {
                    Ok(ruling) => {
                        run.finished = true;
                        run.ruling = Some(ruling);
                        ToolReply::ok("Thank you. Stop here.")
                    }
                    Err(why) => ToolReply::error(why),
                }
            }
            _ => ToolReply::error(format!("There is no tool {tool} here.")),
        };
        let _ = reply.try_send(answer);
    }

    fn look_up(
        &mut self,
        thread: ThreadId,
        arguments: &Value,
        reply: async_channel::Sender<ToolReply>,
        cx: &mut Context<Self>,
    ) {
        let query = arguments
            .get("query")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string();
        let Some(store) = store(cx).filter(|_| !query.is_empty()) else {
            let _ = reply.try_send(ToolReply::error("Say what to look for."));
            return;
        };
        cx.spawn(async move |this, cx| {
            let hits = cx
                .background_executor()
                .spawn(async move {
                    // What was recorded a moment ago has to be found too.
                    store.flush();
                    // More than it's shown: some may not hold where it asks.
                    store.search_records(&query, 8 * cto::MAX_FOUND)
                })
                .await;
            let answer = match hits {
                Ok(hits) => this
                    .update(cx, |this, _| {
                        let run = this.runs.get_mut(&thread)?;
                        if let Work::Learn(reading) = &mut run.work {
                            reading.looked(&this.known);
                        }
                        let project = run.work.project().to_string();
                        let tried = matches!(run.work, Work::Decide(_));
                        let then = tried.then(|| this.known_then());
                        let known = then.as_ref().unwrap_or(&this.known);
                        let found = known.follow(&hits, Some(&project));
                        Some(ToolReply::ok(cto::found_text(&found)))
                    })
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| ToolReply::error("This run is over. Stop here.")),
                Err(error) => {
                    tracing::warn!(%error, "could not search what the CTO knows");
                    ToolReply::error("The search didn't work. Try other words.")
                }
            };
            let _ = reply.try_send(answer);
        })
        .detach();
    }

    fn run_finished(&mut self, id: ThreadId, cx: &mut Context<Self>) {
        let Some(run) = self.end_run(id, cx) else {
            return;
        };
        self.tries.remove(&run.work.key());
        match run.work {
            Work::Learn(reading) => {
                let learned: HashSet<String> = reading
                    .moments
                    .into_iter()
                    .map(|moment| moment.id)
                    .collect();
                for (moment, done) in &mut self.moments {
                    *done |= learned.contains(&moment.id);
                }
                if let Some(store) = store(cx) {
                    store.mark_learned(learned.into_iter().collect());
                }
            }
            Work::Decide(moment) => {
                if let Some(ruling) = run.ruling {
                    let trial = Trial::new(&moment, &ruling);
                    if let Some(store) = store(cx) {
                        store.save_trial(&trial);
                    }
                    self.trials.push(trial);
                }
            }
            Work::Case(mut case) => {
                let decision = run
                    .decision
                    .unwrap_or_else(|| Decision::passed("No answer came."));
                case.by = Some(decided_by(&run.thread, cx));
                self.close(*case, decision, cx);
                self.take_cases(cx);
                cx.notify();
                return;
            }
        }
        self.step(cx);
    }

    /// Hands a case to the human without an answer.
    fn give_up(&mut self, id: ThreadId, why: &str, cx: &mut Context<Self>) {
        if let Some(run) = self.end_run(id, cx)
            && let Work::Case(mut case) = run.work
        {
            self.tries.remove(&case.key());
            case.by = Some(decided_by(&run.thread, cx));
            let why = format!("This couldn't be looked at: {}", why.trim());
            self.close(*case, Decision::passed(why), cx);
        }
        self.take_cases(cx);
        cx.notify();
    }

    /// Tries it again, once. If that fails too, the rest would as well.
    fn run_failed(&mut self, id: ThreadId, why: &str, cx: &mut Context<Self>) {
        if let Some(run) = self.runs.get(&id)
            && let Work::Case(case) = &run.work
        {
            let (key, again) = (case.key(), case.clone());
            let tries = self.tries.entry(key).or_default();
            *tries += 1;
            // Time is what an agent's question doesn't have twice.
            if *tries >= MAX_TRIES || why == TOO_LONG {
                return self.give_up(id, why, cx);
            }
            self.end_run(id, cx);
            self.cases.push_front(*again);
            return self.take_cases(cx);
        }
        let Some(run) = self.end_run(id, cx) else {
            return;
        };
        let tries = self.tries.entry(run.work.key()).or_default();
        *tries += 1;
        if *tries >= MAX_TRIES {
            self.pause(&format!("Its agent failed: {}", why.trim()), cx);
        } else {
            self.step(cx);
        }
    }

    fn end_run(&mut self, id: ThreadId, cx: &mut Context<Self>) -> Option<Run> {
        let run = self.runs.remove(&id)?;
        let thread = run.thread.clone();
        // It may be what's reporting back right now.
        cx.defer(move |cx| thread.update(cx, |thread, cx| thread.stop(cx)));
        Some(run)
    }

    fn stop_runs(&mut self, which: impl Fn(&Run) -> bool, cx: &mut Context<Self>) {
        let ids: Vec<ThreadId> = self
            .runs
            .iter()
            .filter(|(_, run)| which(run))
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            self.end_run(id, cx);
        }
    }

    /// Records with any of the words, best first; all of them, newest first,
    /// without any.
    pub fn search(&self, query: &str, cx: &App) -> Vec<&Record> {
        if query.trim().is_empty() {
            let mut records: Vec<&Record> = self.known.records().collect();
            records.sort_by_key(|record| std::cmp::Reverse((record.at, record.id)));
            return records;
        }
        let hits = store(cx)
            .and_then(|store| store.search_records(query, 200).ok())
            .unwrap_or_default();
        hits.into_iter()
            .filter_map(|id| self.known.get(id))
            .collect()
    }
}

/// What the other projects are called, which an agent in `folder` isn't to
/// hear.
fn other_names(moments: &[(Moment, bool)], folder: &str) -> Vec<String> {
    let own = name_of(folder);
    let names: BTreeSet<String> = moments
        .iter()
        .map(|(moment, _)| moment.project.as_str())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(name_of)
        .filter(|name| *name != own)
        .collect();
    names.into_iter().collect()
}

/// A question they've answered already, as if it were asked now.
fn asked_then<'a>(moment: &'a Moment, name: &'a str) -> Option<Asked<'a>> {
    let What::Picked {
        question, options, ..
    } = &moment.what
    else {
        return None;
    };
    Some(Asked {
        question,
        options,
        project: &moment.project,
        project_name: name,
        hard_to_undo: false,
        issue: None,
    })
}

fn case_prompt(case: &Case, name: &str, known: &Knowledge) -> String {
    let issue = Issue {
        title: &case.title,
        detail: &case.detail,
    };
    match &case.matter {
        Matter::Question { .. } => case
            .asked(name)
            .map(|asked| cto::decide_prompt(&asked, known))
            .unwrap_or_default(),
        Matter::Command { command, .. } => {
            cto::command_prompt(command, &case.reason, issue, &case.folder, name, known)
        }
        Matter::Review { summary, tested } => {
            let work = Finished {
                summary,
                tested,
                asked: &case.asked,
                diff: &case.changes,
            };
            cto::review_prompt(work, issue, &case.folder, name, known)
        }
    }
}

/// Reads what a run says about a case, by the tool that fits it.
fn decided(
    known: &Knowledge,
    tool: &str,
    arguments: &Value,
    case: &Case,
) -> Result<Decision, String> {
    let name = name_of(&case.folder);
    match (tool, &case.matter) {
        (cto::ANSWER, Matter::Question { .. }) => {
            let asked = case.asked(&name).ok_or("There's no question.")?;
            cto::ruling(known, arguments, &asked).map(Decision::from)
        }
        (cto::COMMAND, Matter::Command { .. }) => cto::on_command(known, arguments, &case.folder),
        (cto::REVIEW, Matter::Review { .. }) => {
            cto::on_review(known, arguments, &case.folder, case.rounds)
        }
        _ => Err(format!("There is no tool {tool} here.")),
    }
}

/// What the human chose, when it takes no reading between the lines: the
/// question, the answer, and whether the words are theirs.
fn plainly(moment: &Moment) -> Option<(String, String, bool)> {
    match &moment.what {
        What::Picked {
            question,
            options,
            chosen,
            said,
        } => {
            let passed: Vec<&str> = options
                .iter()
                .enumerate()
                .filter(|(at, _)| !chosen.contains(at))
                .map(|(_, option)| option.label.as_str())
                .collect();
            let mut choice = moment.picked().join(", ");
            if !choice.is_empty() && !passed.is_empty() {
                choice = format!("{choice}, over: {}", passed.join("; "));
            }
            if !said.is_empty() {
                choice = [choice.as_str(), said.as_str()]
                    .into_iter()
                    .filter(|part| !part.is_empty())
                    .collect::<Vec<_>>()
                    .join(". ");
            }
            Some((question.clone(), choice, false))
        }
        What::Overruled {
            title, was, now, ..
        } => Some((title.clone(), format!("{now}, not: {was}"), true)),
        _ => None,
    }
}

#[cfg(test)]
impl Cto {
    /// One that was started and knows one principle, R1.
    pub fn knowing_for_tests(choice: &str, at_work: bool) -> Self {
        let mut cto = Self::new();
        cto.settings.started = true;
        cto.settings.checked = true;
        cto.settings.at_work = at_work;
        let record = Record {
            id: 1,
            kind: cto::Kind::Principle,
            title: choice.into(),
            choice: choice.into(),
            why: String::new(),
            project: None,
            topics: vec!["looks".into()],
            evidence: vec!["m".into()],
            at: 1,
            by_human: false,
        };
        cto.known = Knowledge::restore(vec![record], Vec::new(), 1);
        cto
    }

    /// Something the human said once, which a record can come from.
    pub fn remember_for_tests(&mut self, id: &str, said: &str) {
        let moment = Moment {
            id: id.into(),
            from: cto::Origin::Codex,
            session: "s".into(),
            project: "/code/app".into(),
            at: 1,
            what: What::Said {
                text: said.into(),
                before: String::new(),
            },
        };
        self.moments.push((moment, true));
    }

    /// Something it decided.
    pub fn rule_for_tests(&mut self, ruled: Ruled) {
        self.rulings.push(ruled);
    }

    /// The cases being looked at.
    pub fn cases_for_tests(&self) -> Vec<(ThreadId, Entity<ThreadModel>, Case)> {
        self.runs
            .iter()
            .filter_map(|(id, run)| match &run.work {
                Work::Case(case) => Some((*id, run.thread.clone(), (**case).clone())),
                _ => None,
            })
            .collect()
    }
}

/// The agent of a run, for the log.
fn decided_by(thread: &Entity<ThreadModel>, cx: &App) -> DecidedBy {
    let thread = thread.read(cx);
    DecidedBy::new(&thread.harness.id, &thread.transcript.config)
}

/// What was saved in an earlier run of Helm.
pub fn saved_settings(store: &Store) -> CtoSettings {
    store
        .setting(SETTINGS)
        .ok()
        .flatten()
        .and_then(|saved| serde_json::from_str(&saved).ok())
        .unwrap_or_default()
}

/// Reads every place there's something to learn from. Blocks.
fn gather(
    store: &Store,
    places: &Places,
    marks: &HashMap<PathBuf, Mark>,
    stop: &AtomicBool,
) -> Gathered {
    let threads: Vec<_> = store
        .load_threads()
        .unwrap_or_default()
        .into_iter()
        .chain(
            store
                .load_archived_threads()
                .unwrap_or_default()
                .into_iter()
                .map(|(thread, _)| thread),
        )
        .collect();
    let ours: HashSet<String> = threads
        .iter()
        .filter_map(|thread| thread.acp_session_id.clone())
        .collect();
    let read = helm_history::read(places, marks, &ours, stop);
    let mut moments = read.moments;

    let boards = store.load_boards().unwrap_or_default();
    let on_boards: HashSet<ThreadId> = boards
        .iter()
        .flat_map(|board| board.work.values().filter_map(|work| work.thread))
        .collect();
    for thread in &threads {
        // The human in these was another agent, or Helm.
        if thread.swarm_id.is_some() || on_boards.contains(&thread.id) {
            continue;
        }
        if let Some(project) = helm_history::project_of(&thread.root)
            && let Ok(events) = store.load_dated_events(thread.id)
        {
            moments.extend(helm_history::from_thread(thread.id, &project, events));
        }
    }
    for project in store.load_projects().unwrap_or_default() {
        let Some(folder) = helm_history::project_of(&project.root) else {
            continue;
        };
        if let Some(board) = boards.iter().find(|board| board.project == project.id) {
            moments.extend(helm_history::from_board(board, &folder));
        }
        if let Some(arch) = helm_arch::load(&project.root) {
            moments.extend(helm_history::from_decisions(&arch.map.decisions, &folder));
        }
    }
    Gathered {
        moments,
        files: read
            .marks
            .into_iter()
            .map(|(path, mark)| (path, mark.size, mark.modified))
            .collect(),
        failed: read.failed,
    }
}

/// Where the agents keep their sessions, and the folder Helm runs its own in.
fn places() -> Option<Places> {
    let mut places = match std::env::var_os("HELM_DEV_HISTORY") {
        // Made-up sessions, to try this without anyone's own.
        Some(folder) if cfg!(feature = "dev-tools") => {
            let folder = PathBuf::from(folder);
            Places {
                claude: folder.join("claude"),
                codex: folder.join("codex"),
                skip: None,
            }
        }
        _ => Places::new(&dirs::home_dir()?),
    };
    places.skip = run_folder_path();
    Some(places)
}

fn run_folder_path() -> Option<PathBuf> {
    if cfg!(test) {
        return Some(std::env::temp_dir().join("helm-cto-tests"));
    }
    Some(helm_store::default_path()?.parent()?.join("cto"))
}

/// An empty folder for its agents to be in.
fn run_folder() -> Result<PathBuf, String> {
    let folder = run_folder_path().ok_or("Helm has no folder to work in.")?;
    std::fs::create_dir_all(&folder)
        .map_err(|error| format!("Helm couldn't make {}: {error}", folder.display()))?;
    Ok(folder)
}

/// What a project is called: its folder's name.
pub fn name_of(folder: &str) -> String {
    Path::new(folder)
        .file_name()
        .map_or_else(|| folder.to_string(), |name| name.to_string_lossy().into())
}

/// How much a moment is to read, in tokens, more or less.
fn tokens(moment: &Moment) -> usize {
    moment.for_reading("M99").chars().count().div_ceil(4)
}

fn store(cx: &App) -> Option<Store> {
    AppState::global(cx).store().cloned()
}

#[cfg(test)]
mod tests {
    use gpui_kit::{AppContext as _, Entity, TestAppContext};
    use helm_acp::{AgentCommand, AgentOutput};
    use helm_core::cto::{Job, Moment, Offered, Origin, Outcome, Score, What};
    use helm_core::{StopReason, ThreadEvent, ThreadId};
    use serde_json::{Value, json};

    use super::{Cto, Gathered, Stage};

    const APP: &str = "/code/app";
    const SITE: &str = "/code/site";

    fn moment(id: String, project: &str, at: i64, what: What) -> Moment {
        Moment {
            id,
            from: Origin::ClaudeCode,
            session: "s".into(),
            project: project.into(),
            at,
            what,
        }
    }

    fn said(project: &str, at: i64) -> Moment {
        let text = format!("Said at {at}");
        let before = String::new();
        moment(format!("s{at}"), project, at, What::Said { text, before })
    }

    fn answered(at: i64) -> Moment {
        let option = |label: &str| Offered {
            label: label.into(),
            about: String::new(),
        };
        moment(
            format!("q{at}"),
            APP,
            at,
            What::Picked {
                question: format!("Asked at {at}?"),
                options: vec![option("Yes"), option("No")],
                chosen: vec![1],
                said: String::new(),
            },
        )
    }

    /// A CTO that found these, and hasn't been told to start.
    fn found(moments: Vec<Moment>, cx: &mut TestAppContext) -> Entity<Cto> {
        cx.update(crate::app_state::init_for_tests);
        cx.new(|_| {
            let mut cto = Cto::new();
            cto.found = Some(Gathered {
                moments,
                files: Vec::new(),
                failed: 0,
            });
            cto
        })
    }

    fn start(cto: &Entity<Cto>, cx: &mut TestAppContext) {
        cto.update(cx, |cto, cx| cto.start(cx));
        cx.run_until_parked();
    }

    /// The runs under way, each with what it's for and its project.
    fn runs(cto: &Entity<Cto>, cx: &mut TestAppContext) -> Vec<(ThreadId, Job, String)> {
        let mut runs = cto.read_with(cx, |cto, _| {
            cto.runs
                .iter()
                .map(|(id, run)| (*id, run.work.job(), run.work.project().to_string()))
                .collect::<Vec<_>>()
        });
        runs.sort_by(|a, b| a.2.cmp(&b.2));
        runs
    }

    /// What a run's agent was told last.
    fn told(cto: &Entity<Cto>, run: ThreadId, cx: &mut TestAppContext) -> String {
        cto.read_with(cx, |cto, _| match cto.sent[&run].try_recv() {
            Ok(AgentCommand::Prompt { messages, .. }) => messages[0].text.clone(),
            other => panic!("expected a prompt: {other:?}"),
        })
    }

    fn call(cto: &Entity<Cto>, run: ThreadId, tool: &str, args: Value, cx: &mut TestAppContext) {
        let (reply, answer) = async_channel::bounded(1);
        cto.update(cx, |cto, cx| cto.call_tool(run, tool, &args, reply, cx));
        let answer = answer.try_recv().unwrap();
        assert!(!answer.is_error, "{}", answer.text);
    }

    fn turn_ends(
        cto: &Entity<Cto>,
        run: ThreadId,
        stop_reason: StopReason,
        cx: &mut TestAppContext,
    ) {
        let thread = cto.read_with(cx, |cto, _| cto.runs[&run].thread.clone());
        thread.update(cx, |thread, cx| {
            let ended = ThreadEvent::TurnEnded {
                turn: thread.transcript.open_turn().expect("a turn under way"),
                stop_reason,
                error: None,
            };
            thread.output_for_tests(AgentOutput::Events(vec![ended]), cx)
        });
        cx.run_until_parked();
    }

    fn finish(cto: &Entity<Cto>, run: ThreadId, cx: &mut TestAppContext) {
        call(cto, run, "cto_done", json!({}), cx);
        turn_ends(cto, run, StopReason::EndTurn, cx);
    }

    fn stage(cto: &Entity<Cto>, cx: &mut TestAppContext) -> Stage {
        cto.read_with(cx, |cto, _| cto.stage())
    }

    #[gpui_kit::test]
    fn learns_then_is_tried_then_learns_the_rest(cx: &mut TestAppContext) {
        // Twenty answers, so the last four are held back.
        let mut moments: Vec<Moment> = (1..=20).map(|at| answered(at * 10)).collect();
        moments.push(said(SITE, 5));
        moments.push(said(APP, 175));
        let cto = found(moments, cx);
        assert_eq!(stage(&cto, cx), Stage::New);
        assert!(runs(&cto, cx).is_empty());
        cto.read_with(cx, |cto, _| assert_eq!(cto.plan(), (2, 4)));

        start(&cto, cx);
        assert_eq!(stage(&cto, cx), Stage::Learning { done: 0, of: 22 });
        // One project each, and nothing from the check on.
        let under_way = runs(&cto, cx);
        assert_eq!(under_way.len(), 2);
        let (app, site) = (under_way[0].0, under_way[1].0);
        let prompt = told(&cto, app, cx);
        assert!(prompt.contains("Asked at 160?"));
        assert!(!prompt.contains("Asked at 170?") && !prompt.contains("Said at 175"));
        assert!(told(&cto, site, cx).contains("Said at 5"));

        let record = json!({
            "kind": "decision", "title": "Answers", "choice": "No", "why": "",
            "topics": ["answers"], "moments": ["M1"],
        });
        call(&cto, app, "cto_record", record, cx);
        finish(&cto, app, cx);
        // The check waits for the other project.
        assert_eq!(runs(&cto, cx).len(), 1);
        finish(&cto, site, cx);

        assert_eq!(stage(&cto, cx), Stage::Checking { done: 0, of: 4 });
        let trying = runs(&cto, cx);
        assert_eq!(trying.len(), 3);
        for (at, (run, job, _)) in trying.into_iter().enumerate() {
            assert_eq!(job, Job::Decide);
            assert!(told(&cto, run, cx).contains("Asked at"));
            // The right one, the wrong one, and one it leaves to them.
            let answer = match at {
                0 => {
                    json!({ "option": 2, "why": "x", "records": [1], "hard_to_undo": false, "touches": [] })
                }
                1 => {
                    json!({ "option": 1, "why": "x", "records": [1], "hard_to_undo": false, "touches": [] })
                }
                _ => json!({ "why": "x", "records": [], "hard_to_undo": false }),
            };
            call(&cto, run, "cto_answer", answer, cx);
            turn_ends(&cto, run, StopReason::EndTurn, cx);
        }
        let last = runs(&cto, cx);
        assert_eq!(last.len(), 1);
        // One that says nothing is told once, then counts as asking them.
        turn_ends(&cto, last[0].0, StopReason::EndTurn, cx);
        assert_eq!(runs(&cto, cx).len(), 1);
        turn_ends(&cto, last[0].0, StopReason::EndTurn, cx);
        cto.read_with(cx, |cto, _| {
            let score = Score {
                agreed: 1,
                asked: 2,
                wrong: 1,
                first_option: 0,
                ..Score::default()
            };
            assert_eq!(cto.score(), Some(score));
            assert_eq!(cto.trials().last().unwrap().outcome, Outcome::Asked);
        });

        // Now it may see those too.
        assert_eq!(stage(&cto, cx), Stage::Learning { done: 17, of: 22 });
        let rest = runs(&cto, cx);
        assert_eq!(rest.len(), 1);
        let prompt = told(&cto, rest[0].0, cx);
        assert!(prompt.contains("Asked at 200?") && prompt.contains("Said at 175"));
        finish(&cto, rest[0].0, cx);
        assert_eq!(stage(&cto, cx), Stage::Ready);
        assert!(runs(&cto, cx).is_empty());
    }

    #[gpui_kit::test]
    fn an_agent_that_keeps_failing_stops_it_all(cx: &mut TestAppContext) {
        let cto = found(vec![said(APP, 1)], cx);
        start(&cto, cx);
        for paused in [false, true] {
            let run = runs(&cto, cx)[0].0;
            turn_ends(&cto, run, StopReason::Error, cx);
            cto.read_with(cx, |cto, _| {
                assert_eq!(cto.settings.paused.is_some(), paused)
            });
        }
        assert!(runs(&cto, cx).is_empty());
        assert_eq!(stage(&cto, cx), Stage::Learning { done: 0, of: 1 });
        // It's the human who has it go on.
        cto.update(cx, |cto, cx| cto.resume(cx));
        cx.run_until_parked();
        assert_eq!(runs(&cto, cx).len(), 1);
    }

    #[gpui_kit::test]
    fn an_excluded_project_is_not_read_or_kept(cx: &mut TestAppContext) {
        let cto = found(vec![said(APP, 1), said(SITE, 2)], cx);
        cto.update(cx, |cto, cx| cto.include(SITE, false, cx));
        start(&cto, cx);
        let under_way = runs(&cto, cx);
        assert_eq!(under_way.len(), 1);
        assert_eq!(under_way[0].2, APP);
        cto.read_with(cx, |cto, _| assert_eq!(cto.moments.len(), 1));

        // Later on, what it taught goes too, and its agent stops.
        let record = json!({
            "kind": "decision", "title": "x", "choice": "x", "why": "",
            "topics": ["x"], "moments": ["M1"],
        });
        call(&cto, under_way[0].0, "cto_record", record, cx);
        cto.update(cx, |cto, cx| cto.include(APP, false, cx));
        cx.run_until_parked();
        assert!(runs(&cto, cx).is_empty());
        cto.read_with(cx, |cto, _| {
            assert!(cto.known().is_empty() && cto.moments.is_empty());
            // Both are still there to be let back in.
            assert!(cto.sources().iter().all(|source| !source.included));
            assert_eq!(cto.sources().len(), 2);
        });
    }

    #[gpui_kit::test]
    fn a_run_that_is_over_changes_nothing(cx: &mut TestAppContext) {
        let cto = found(vec![said(APP, 1)], cx);
        start(&cto, cx);
        let run = runs(&cto, cx)[0].0;
        cto.update(cx, |cto, cx| cto.forget(cx));
        cx.run_until_parked();
        let (reply, answer) = async_channel::bounded(1);
        cto.update(cx, |cto, cx| {
            cto.call_tool(run, "cto_done", &json!({}), reply, cx)
        });
        assert!(answer.try_recv().unwrap().is_error);
        assert_eq!(stage(&cto, cx), Stage::New);
        cto.read_with(cx, |cto, _| assert!(!cto.has_looked()));
    }

    #[gpui_kit::test]
    fn it_is_tried_again_from_what_it_knew_before(cx: &mut TestAppContext) {
        let moments: Vec<Moment> = (1..=20).map(|at| answered(at * 10)).collect();
        let cto = found(moments, cx);
        start(&cto, cx);
        let record = |title: &str, choice: &str| {
            json!({
                "kind": "decision", "title": title, "choice": choice, "why": "",
                "topics": [title], "moments": ["M1"],
            })
        };
        let run = runs(&cto, cx)[0].0;
        call(
            &cto,
            run,
            "cto_record",
            record("before", "Known before"),
            cx,
        );
        finish(&cto, run, cx);
        let answer_all = |option: u32, cx: &mut TestAppContext| {
            for _ in 0..4 {
                let run = runs(&cto, cx)[0].0;
                let prompt = told(&cto, run, cx);
                assert!(prompt.contains("Known before") && !prompt.contains("Known after"));
                let answer = json!({
                    "option": option, "why": "x", "records": [1],
                    "hard_to_undo": false, "touches": []
                });
                call(&cto, run, "cto_answer", answer, cx);
                turn_ends(&cto, run, StopReason::EndTurn, cx);
            }
        };
        answer_all(1, cx);
        let run = runs(&cto, cx)[0].0;
        call(&cto, run, "cto_record", record("after", "Known after"), cx);
        finish(&cto, run, cx);
        assert_eq!(stage(&cto, cx), Stage::Ready);

        cto.update(cx, |cto, cx| cto.check_again(cx));
        cx.run_until_parked();
        assert_eq!(stage(&cto, cx), Stage::Checking { done: 0, of: 4 });
        cto.read_with(cx, |cto, _| {
            assert_eq!(cto.settings.before, Some([0, 0, 4]))
        });
        answer_all(2, cx);
        assert_eq!(stage(&cto, cx), Stage::Ready);
        cto.read_with(cx, |cto, _| {
            assert_eq!(cto.score().unwrap().agreed, 4);
            assert_eq!(cto.known().len(), 2);
        });
    }
}
