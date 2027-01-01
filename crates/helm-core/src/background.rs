//! What an agent left running when it went on, or ended its turn: a dev
//! server, a long build, a watcher.
//!
//! It lives as long as the agent's process, so it's kept beside a thread's
//! transcript and never saved.

use std::collections::VecDeque;
use std::path::PathBuf;

/// The end of a task's output that's kept, in bytes.
pub const OUTPUT_KEPT: usize = 8 * 1024;

/// How many running calls' output is kept in case one turns out to be a task:
/// agents say so only after it has printed something.
const EARLY_KEPT: usize = 8;

/// What kind of thing runs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TaskKind {
    #[default]
    Command,
    /// Watches something, and tells the agent what it sees.
    Monitor,
    /// Several steps or agents that the agent started as one.
    Workflow,
    /// The agent itself, at work without having been asked: to read what came
    /// of a task, say. It isn't a turn of the human's.
    Turn,
    Other,
}

/// How a task ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskEnd {
    Completed,
    Failed,
    Stopped,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BackgroundTask {
    pub id: String,
    pub name: String,
    pub kind: TaskKind,
    /// What it's doing now, or why it runs, in the agent's words.
    pub detail: Option<String>,
    /// The call that started it.
    pub tool_call: Option<String>,
    /// Where the agent has its output written.
    pub output_file: Option<PathBuf>,
    /// The end of its output, from an agent that sends that instead.
    pub output: String,
    pub can_stop: bool,
    pub paused: bool,
    /// The human asked for it to be stopped, and the agent hasn't yet.
    pub stopping: bool,
    /// How it ended. One that failed stays listed until the human has had a
    /// chance to see that.
    pub end: Option<TaskEnd>,
    pub started_at: i64,
    pub ended_at: Option<i64>,
}

impl BackgroundTask {
    pub fn is_running(&self) -> bool {
        self.end.is_none()
    }

    /// How long it has run, or did, in milliseconds.
    pub fn ran_ms(&self, now: i64) -> i64 {
        (self.ended_at.unwrap_or(now) - self.started_at).max(0)
    }
}

/// What an agent says about its tasks. Fields that are `None` haven't changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BackgroundEvent {
    Started(BackgroundTask),
    Changed {
        id: String,
        detail: Option<String>,
        tool_call: Option<String>,
        output_file: Option<PathBuf>,
        /// It was paused, or goes on.
        paused: Option<bool>,
    },
    Ended {
        id: String,
        end: TaskEnd,
        /// What came of it, in the agent's words.
        summary: Option<String>,
    },
    /// A call that's under way printed something. It may be a task's.
    Output {
        tool_call: String,
        text: String,
    },
    /// The agent didn't stop it.
    NotStopped {
        id: String,
    },
}

/// An agent's tasks, in the order it started them.
#[derive(Clone, Debug, Default)]
pub struct Background {
    tasks: Vec<BackgroundTask>,
    /// What calls that aren't tasks have printed, the latest last.
    early: VecDeque<(String, String)>,
    /// The calls of those that the human stopped, the latest last.
    stopped: VecDeque<String>,
}

impl Background {
    /// Takes in an event. Returns the task that ended by it, if one did.
    pub fn apply(&mut self, event: BackgroundEvent, now: i64) -> Option<BackgroundTask> {
        match event {
            BackgroundEvent::Started(mut task) => {
                task.started_at = now;
                let early = self
                    .early
                    .iter()
                    .position(|(call, _)| Some(call) == task.tool_call.as_ref());
                if let Some((_, output)) = early.and_then(|at| self.early.remove(at)) {
                    task.output = output;
                }
                match self.tasks.iter_mut().find(|known| known.id == task.id) {
                    // Told twice: it has been running since the first time.
                    Some(known) => {
                        task.started_at = known.started_at;
                        *known = task;
                    }
                    None => self.tasks.push(task),
                }
                None
            }
            BackgroundEvent::Changed {
                id,
                detail,
                tool_call,
                output_file,
                paused,
            } => {
                let task = self.tasks.iter_mut().find(|task| task.id == id)?;
                task.detail = detail.or(task.detail.take());
                task.tool_call = tool_call.or(task.tool_call.take());
                task.output_file = output_file.or(task.output_file.take());
                task.paused = paused.unwrap_or(task.paused);
                None
            }
            BackgroundEvent::Ended { id, end, summary } => {
                let at = self.tasks.iter().position(|task| task.id == id)?;
                let task = &mut self.tasks[at];
                let news = task.is_running();
                if end == TaskEnd::Stopped && task.stopping {
                    self.stopped.extend(task.tool_call.clone());
                    if self.stopped.len() > EARLY_KEPT {
                        self.stopped.pop_front();
                    }
                }
                task.ended_at.get_or_insert(now);
                task.end = Some(end);
                task.stopping = false;
                task.detail = summary.or(task.detail.take());
                // An agent's own turn says in the thread what went wrong.
                let stays = end == TaskEnd::Failed && task.kind != TaskKind::Turn;
                let ended = if stays {
                    task.clone()
                } else {
                    self.tasks.remove(at)
                };
                news.then_some(ended)
            }
            BackgroundEvent::Output { tool_call, text } => {
                let task = self
                    .tasks
                    .iter_mut()
                    .find(|task| task.tool_call.as_ref() == Some(&tool_call));
                let output = match task {
                    Some(task) => &mut task.output,
                    None => {
                        let known = self.early.iter().position(|(call, _)| *call == tool_call);
                        let kept = known
                            .and_then(|at| self.early.remove(at))
                            .unwrap_or_else(|| (tool_call, String::new()));
                        self.early.push_back(kept);
                        if self.early.len() > EARLY_KEPT {
                            self.early.pop_front();
                        }
                        &mut self.early.back_mut()?.1
                    }
                };
                output.push_str(&text);
                keep_end(output, OUTPUT_KEPT);
                None
            }
            BackgroundEvent::NotStopped { id } => {
                let task = self.tasks.iter_mut().find(|task| task.id == id)?;
                task.stopping = false;
                None
            }
        }
    }

    pub fn tasks(&self) -> &[BackgroundTask] {
        &self.tasks
    }

    pub fn get(&self, id: &str) -> Option<&BackgroundTask> {
        self.tasks.iter().find(|task| task.id == id)
    }

    /// Those that run, without the agent's own turns.
    pub fn running(&self) -> impl Iterator<Item = &BackgroundTask> {
        self.tasks
            .iter()
            .filter(|task| task.is_running() && task.kind != TaskKind::Turn)
    }

    /// The agent is at work without having been asked.
    pub fn own_turn(&self) -> Option<&BackgroundTask> {
        self.tasks
            .iter()
            .find(|task| task.is_running() && task.kind == TaskKind::Turn)
    }

    /// Whether the call with this id goes on in the background.
    pub fn runs(&self, tool_call: &str) -> bool {
        self.running()
            .any(|task| task.tool_call.as_deref() == Some(tool_call))
    }

    /// Whether the human stopped what this call left running. Some agents say
    /// that the call failed then.
    pub fn was_stopped(&self, tool_call: &str) -> bool {
        self.stopped.iter().any(|call| call == tool_call)
    }

    /// Marks a task as being stopped. False when there's none to stop.
    pub fn stop(&mut self, id: &str) -> bool {
        let task = self.tasks.iter_mut().find(|task| task.id == id);
        match task.filter(|task| task.is_running() && task.can_stop && !task.stopping) {
            Some(task) => {
                task.stopping = true;
                true
            }
            None => false,
        }
    }

    /// Takes one that failed off the list.
    pub fn dismiss(&mut self, id: &str) {
        self.tasks.retain(|task| task.id != id || task.is_running());
    }

    /// The human goes on: what failed before has been seen.
    pub fn seen(&mut self) {
        self.tasks.retain(BackgroundTask::is_running);
        self.early.clear();
    }

    /// The agent is gone, and everything it ran with it.
    pub fn clear(&mut self) {
        self.tasks.clear();
        self.early.clear();
    }
}

/// What a command printed, as it would read in a terminal: without the codes
/// for colors and the like, and with each line as it was last drawn.
pub fn plain_output(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => match chars.next() {
                // Up to the letter that says what it is.
                Some('[') => {
                    chars.by_ref().find(|c| ('\u{40}'..='\u{7e}').contains(c));
                }
                // A title or a link, up to the bell or `ESC \`.
                Some(']') => {
                    while let Some(c) = chars.next() {
                        if c == '\u{7}' || (c == '\u{1b}' && chars.next_if_eq(&'\\').is_some()) {
                            break;
                        }
                    }
                }
                _ => {}
            },
            '\r' if chars.peek() == Some(&'\n') => {}
            // Drawn over: a progress bar.
            '\r' => plain.truncate(plain.rfind('\n').map_or(0, |at| at + 1)),
            '\n' | '\t' => plain.push(c),
            c if c.is_control() => {}
            c => plain.push(c),
        }
    }
    plain
}

/// Cuts `text` to its last `max` bytes, at a line's start if there's one.
pub fn keep_end(text: &mut String, max: usize) {
    if text.len() <= max {
        return;
    }
    let mut from = text.len() - max;
    while !text.is_char_boundary(from) {
        from += 1;
    }
    if let Some(line) = text[from..].find('\n')
        && from + line + 1 < text.len()
    {
        from += line + 1;
    }
    text.drain(..from);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(id: &str) -> BackgroundTask {
        BackgroundTask {
            id: id.into(),
            name: format!("npm run {id}"),
            tool_call: Some(format!("call-{id}")),
            can_stop: true,
            ..BackgroundTask::default()
        }
    }

    fn ended(id: &str, end: TaskEnd) -> BackgroundEvent {
        BackgroundEvent::Ended {
            id: id.into(),
            end,
            summary: None,
        }
    }

    fn printed(call: &str, text: &str) -> BackgroundEvent {
        BackgroundEvent::Output {
            tool_call: call.into(),
            text: text.into(),
        }
    }

    #[test]
    fn a_task_is_listed_while_it_runs() {
        let mut background = Background::default();
        background.apply(BackgroundEvent::Started(task("dev")), 1_000);
        background.apply(BackgroundEvent::Started(task("build")), 2_000);
        assert!(background.runs("call-dev"));
        assert_eq!(background.get("dev").unwrap().ran_ms(61_000), 60_000);

        // Told again, it has run as long.
        background.apply(BackgroundEvent::Started(task("dev")), 9_000);
        assert_eq!(background.get("dev").unwrap().started_at, 1_000);
        assert_eq!(background.tasks().len(), 2);

        let done = background.apply(ended("build", TaskEnd::Completed), 5_000);
        assert_eq!(done.unwrap().ran_ms(99_000), 3_000);
        assert!(!background.runs("call-build"));
        assert_eq!(background.running().count(), 1);
        // One it never heard of.
        assert_eq!(
            background.apply(ended("build", TaskEnd::Completed), 1),
            None
        );
    }

    #[test]
    fn one_that_failed_stays_until_it_was_seen() {
        let mut background = Background::default();
        background.apply(BackgroundEvent::Started(task("dev")), 0);
        background.apply(BackgroundEvent::Started(task("build")), 0);
        let failed = background.apply(ended("build", TaskEnd::Failed), 7);
        assert_eq!(failed.unwrap().end, Some(TaskEnd::Failed));
        assert_eq!(
            (background.tasks().len(), background.running().count()),
            (2, 1)
        );
        // The end is news once.
        assert_eq!(background.apply(ended("build", TaskEnd::Failed), 8), None);
        // It can't be stopped, and one that runs can't be dismissed.
        assert!(!background.stop("build"));
        background.dismiss("dev");
        background.seen();
        assert_eq!(background.tasks().len(), 1);
        assert_eq!(background.tasks()[0].id, "dev");
    }

    #[test]
    fn what_it_printed_before_it_was_a_task_counts() {
        let mut background = Background::default();
        background.apply(printed("call-dev", "listening\n"), 0);
        background.apply(printed("call-other", "noise\n"), 0);
        background.apply(BackgroundEvent::Started(task("dev")), 0);
        background.apply(printed("call-dev", "GET /\n"), 0);
        assert_eq!(background.get("dev").unwrap().output, "listening\nGET /\n");

        // Only the end is kept, from the start of a line.
        for line in 0..2_000 {
            background.apply(printed("call-dev", &format!("line {line}\n")), 0);
        }
        let output = &background.get("dev").unwrap().output;
        assert!(output.len() <= OUTPUT_KEPT, "{}", output.len());
        assert!(output.starts_with("line ") && output.ends_with("line 1999\n"));

        // And of only so many calls.
        for call in 0..100 {
            background.apply(printed(&format!("call {call}"), "x"), 0);
        }
        assert_eq!(background.early.len(), EARLY_KEPT);
    }

    #[test]
    fn the_end_is_cut_between_characters() {
        let mut text = "é".repeat(10);
        keep_end(&mut text, 5);
        assert_eq!(text, "éé");
        let mut text = "one\ntwo\n".to_string();
        keep_end(&mut text, 6);
        assert_eq!(text, "two\n");
    }

    #[test]
    fn output_reads_as_in_a_terminal() {
        let printed = "\u{1b}[32m✓\u{1b}[0m built\r\n 10%\r 55%\r100%\n\
                       \u{1b}]8;;http://x\u{1b}\\link\u{1b}]8;;\u{7} ok\u{8}\tdone";
        assert_eq!(plain_output(printed), "✓ built\n100%\nlink ok\tdone");
        assert_eq!(plain_output("cut \u{1b}["), "cut ");
    }

    #[test]
    fn stopping_is_asked_for_once() {
        let mut background = Background::default();
        let fixed = BackgroundTask {
            can_stop: false,
            ..task("fixed")
        };
        background.apply(BackgroundEvent::Started(fixed), 0);
        background.apply(BackgroundEvent::Started(task("dev")), 0);
        assert!(!background.stop("fixed") && !background.stop("none"));
        assert!(background.stop("dev"));
        assert!(!background.stop("dev"), "it's on its way");
        background.apply(BackgroundEvent::NotStopped { id: "dev".into() }, 0);
        assert!(background.stop("dev"), "it can be tried again");
        assert!(!background.was_stopped("call-dev"));
        background.apply(ended("dev", TaskEnd::Stopped), 0);
        assert!(background.get("dev").is_none());
        assert!(background.was_stopped("call-dev"));
        // By the agent, or by itself: that's for the agent to say.
        background.apply(BackgroundEvent::Started(task("build")), 0);
        background.apply(ended("build", TaskEnd::Stopped), 0);
        assert!(!background.was_stopped("call-build"));
    }

    #[test]
    fn the_agents_own_turn_isnt_something_it_left_running() {
        let mut background = Background::default();
        let turn = BackgroundTask {
            kind: TaskKind::Turn,
            ..task("turn")
        };
        background.apply(BackgroundEvent::Started(turn), 0);
        assert!(background.own_turn().is_some());
        assert_eq!(background.running().count(), 0);
        // One that failed has said so in the thread.
        let over = background.apply(ended("turn", TaskEnd::Failed), 0);
        assert_eq!(over.unwrap().kind, TaskKind::Turn);
        assert!(background.tasks().is_empty());
    }

    #[test]
    fn changes_keep_what_they_dont_mention() {
        let mut background = Background::default();
        background.apply(BackgroundEvent::Started(task("dev")), 0);
        let changed = |detail: Option<&str>, file: Option<&str>, paused| BackgroundEvent::Changed {
            id: "dev".into(),
            detail: detail.map(Into::into),
            tool_call: None,
            output_file: file.map(Into::into),
            paused,
        };
        background.apply(changed(None, Some("/tmp/dev.output"), None), 0);
        background.apply(changed(Some("2 of 3"), None, Some(true)), 0);
        let dev = background.get("dev").unwrap();
        assert_eq!(dev.tool_call.as_deref(), Some("call-dev"));
        assert_eq!(dev.output_file, Some("/tmp/dev.output".into()));
        assert_eq!((dev.detail.as_deref(), dev.paused), (Some("2 of 3"), true));
    }
}
