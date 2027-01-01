//! The task board a swarm shares.
//!
//! Every change goes through [`TaskBoard`], which enforces the rules: a task
//! is claimed only when it is `todo`, unowned and unblocked, an agent holds at
//! most one task at a time, and only the owner (or the human) moves a claimed
//! task on. Claims are decided one at a time by whoever owns the board, so two
//! agents racing for the same task get one winner and one clear refusal.

use std::fmt;

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Todo,
    InProgress,
    /// Finished by its owner, waiting for the lead or the human.
    Review,
    Done,
    Cancelled,
}

impl TaskStatus {
    pub const ALL: [TaskStatus; 5] = [
        TaskStatus::Todo,
        TaskStatus::InProgress,
        TaskStatus::Review,
        TaskStatus::Done,
        TaskStatus::Cancelled,
    ];

    pub fn label(self) -> &'static str {
        match self {
            TaskStatus::Todo => "To do",
            TaskStatus::InProgress => "In progress",
            TaskStatus::Review => "In review",
            TaskStatus::Done => "Done",
            TaskStatus::Cancelled => "Cancelled",
        }
    }

    /// The wire name agents use (`todo`, `in_progress`, …).
    pub fn key(self) -> &'static str {
        match self {
            TaskStatus::Todo => "todo",
            TaskStatus::InProgress => "in_progress",
            TaskStatus::Review => "review",
            TaskStatus::Done => "done",
            TaskStatus::Cancelled => "cancelled",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|status| status.key() == key)
    }

    /// Done or cancelled: nothing more happens to the task.
    pub fn is_closed(self) -> bool {
        matches!(self, TaskStatus::Done | TaskStatus::Cancelled)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskNote {
    pub by: String,
    pub text: String,
    pub at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Task {
    /// Shown as `T<number>`; unique within the swarm, never reused.
    pub number: u32,
    pub title: String,
    #[serde(default)]
    pub detail: String,
    pub status: TaskStatus,
    /// The handle working on it.
    #[serde(default)]
    pub owner: Option<String>,
    /// Tasks that must be done, or cancelled, before this one can be claimed.
    #[serde(default)]
    pub deps: Vec<u32>,
    pub created_by: String,
    /// What the owner reported when finishing.
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub notes: Vec<TaskNote>,
    pub created_at: i64,
    pub updated_at: i64,
    /// Bumped on every change.
    #[serde(default)]
    pub version: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BoardCounts {
    pub todo: usize,
    pub in_progress: usize,
    pub review: usize,
    pub done: usize,
    pub cancelled: usize,
}

impl BoardCounts {
    /// Tasks that count toward progress (everything but cancelled ones).
    pub fn total(&self) -> usize {
        self.todo + self.in_progress + self.review + self.done
    }
}

/// Why a board change was refused. The messages are written for the agent
/// that asked, so they say what to do instead.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BoardError {
    NotFound(u32),
    AlreadyClaimed { number: u32, owner: String },
    NotClaimable { number: u32, status: TaskStatus },
    Blocked { number: u32, waiting_on: Vec<u32> },
    Busy { current: u32 },
    NotOwner { number: u32, owner: Option<String> },
    BadDependency(u32),
    Invalid(String),
}

impl fmt::Display for BoardError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BoardError::NotFound(number) => write!(f, "There is no task T{number}."),
            BoardError::AlreadyClaimed { number, owner } => {
                write!(
                    f,
                    "T{number} is already claimed by {owner}. Pick another task."
                )
            }
            BoardError::NotClaimable { number, status } => write!(
                f,
                "T{number} is {}, so it can't be claimed. Only tasks to do can be.",
                status.label().to_lowercase()
            ),
            BoardError::Blocked { number, waiting_on } => write!(
                f,
                "T{number} is waiting on {} to be done first.",
                list(waiting_on)
            ),
            BoardError::Busy { current } => write!(
                f,
                "You're already working on T{current}. Complete or release it before claiming another."
            ),
            BoardError::NotOwner { number, owner } => match owner {
                Some(owner) => write!(f, "T{number} belongs to {owner}, not you."),
                None => write!(f, "T{number} isn't claimed; claim it first."),
            },
            BoardError::BadDependency(number) => {
                write!(f, "T{number} doesn't exist, so it can't be a dependency.")
            }
            BoardError::Invalid(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for BoardError {}

fn list(numbers: &[u32]) -> String {
    numbers
        .iter()
        .map(|number| format!("T{number}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Who is changing the board.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Actor<'a> {
    Human,
    Agent(&'a str),
}

impl Actor<'_> {
    fn name(&self) -> &str {
        match self {
            Actor::Human => "human",
            Actor::Agent(handle) => handle,
        }
    }
}

pub const MAX_TITLE: usize = 200;
pub const MAX_DETAIL: usize = 8 * 1024;
const MAX_NOTE: usize = 4 * 1024;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskBoard {
    pub tasks: Vec<Task>,
}

impl TaskBoard {
    pub fn get(&self, number: u32) -> Option<&Task> {
        self.tasks.iter().find(|task| task.number == number)
    }

    fn get_mut(&mut self, number: u32) -> Result<&mut Task, BoardError> {
        self.tasks
            .iter_mut()
            .find(|task| task.number == number)
            .ok_or(BoardError::NotFound(number))
    }

    /// The in-progress task `handle` owns, if any.
    pub fn current_task(&self, handle: &str) -> Option<&Task> {
        self.tasks.iter().find(|task| {
            task.status == TaskStatus::InProgress && task.owner.as_deref() == Some(handle)
        })
    }

    /// Dependencies of `task` that are still to be done. One that was
    /// cancelled never will be, so nothing waits for it.
    pub fn waiting_on(&self, task: &Task) -> Vec<u32> {
        task.deps
            .iter()
            .copied()
            .filter(|dep| self.get(*dep).is_some_and(|dep| !dep.status.is_closed()))
            .collect()
    }

    /// Whether `number` can't start before `other` is done, however many
    /// tasks are in between.
    pub fn waits_for(&self, number: u32, other: u32) -> bool {
        let mut seen = Vec::new();
        let mut next = vec![number];
        while let Some(number) = next.pop() {
            for dep in self
                .get(number)
                .map(|task| self.waiting_on(task))
                .unwrap_or_default()
            {
                if dep == other {
                    return true;
                }
                if !seen.contains(&dep) {
                    seen.push(dep);
                    next.push(dep);
                }
            }
        }
        false
    }

    /// Tasks that could be claimed right now.
    pub fn ready(&self) -> Vec<&Task> {
        self.tasks
            .iter()
            .filter(|task| task.status == TaskStatus::Todo && task.owner.is_none())
            .filter(|task| self.waiting_on(task).is_empty())
            .collect()
    }

    pub fn counts(&self) -> BoardCounts {
        let mut counts = BoardCounts::default();
        for task in &self.tasks {
            match task.status {
                TaskStatus::Todo => counts.todo += 1,
                TaskStatus::InProgress => counts.in_progress += 1,
                TaskStatus::Review => counts.review += 1,
                TaskStatus::Done => counts.done += 1,
                TaskStatus::Cancelled => counts.cancelled += 1,
            }
        }
        counts
    }

    pub fn create(
        &mut self,
        actor: Actor<'_>,
        title: &str,
        detail: &str,
        deps: &[u32],
        now: i64,
    ) -> Result<u32, BoardError> {
        let title = checked(title, detail)?;
        let deps = self.known(deps)?;
        let number = self.tasks.iter().map(|task| task.number).max().unwrap_or(0) + 1;
        self.tasks.push(Task {
            number,
            title: title.to_string(),
            detail: detail.trim().to_string(),
            status: TaskStatus::Todo,
            owner: None,
            deps,
            created_by: actor.name().to_string(),
            summary: None,
            notes: Vec::new(),
            created_at: now,
            updated_at: now,
            version: 1,
        });
        Ok(number)
    }

    /// Changes what a task to do says.
    pub fn edit(
        &mut self,
        number: u32,
        title: &str,
        detail: &str,
        now: i64,
    ) -> Result<(), BoardError> {
        let title = checked(title, detail)?.to_string();
        let task = self.get_mut(number)?;
        task.title = title;
        task.detail = detail.trim().to_string();
        touch(task, now);
        Ok(())
    }

    /// Changes what has to be done before a task.
    pub fn set_deps(&mut self, number: u32, deps: &[u32], now: i64) -> Result<(), BoardError> {
        let deps = self.known(deps)?;
        for dep in &deps {
            // A closed one holds nothing up, whatever it waited for.
            let open = self.get(*dep).is_some_and(|dep| !dep.status.is_closed());
            if *dep == number || (open && self.waits_for(*dep, number)) {
                return Err(BoardError::Invalid(format!(
                    "T{number} can't wait for T{dep}: neither would ever start."
                )));
            }
        }
        let task = self.get_mut(number)?;
        if task.deps != deps {
            task.deps = deps;
            touch(task, now);
        }
        Ok(())
    }

    /// `deps` in order, each once, if they all exist.
    fn known(&self, deps: &[u32]) -> Result<Vec<u32>, BoardError> {
        if let Some(missing) = deps.iter().find(|dep| self.get(**dep).is_none()) {
            return Err(BoardError::BadDependency(*missing));
        }
        let mut deps = deps.to_vec();
        deps.sort_unstable();
        deps.dedup();
        Ok(deps)
    }

    /// Takes a task for `handle`. Fails if it isn't free to take.
    pub fn claim(&mut self, number: u32, handle: &str, now: i64) -> Result<(), BoardError> {
        let task = self.get(number).ok_or(BoardError::NotFound(number))?;
        if let Some(owner) = &task.owner
            && task.status == TaskStatus::InProgress
        {
            return Err(if owner == handle {
                BoardError::Invalid(format!("You already own T{number}."))
            } else {
                BoardError::AlreadyClaimed {
                    number,
                    owner: owner.clone(),
                }
            });
        }
        if task.status != TaskStatus::Todo {
            return Err(BoardError::NotClaimable {
                number,
                status: task.status,
            });
        }
        if let Some(owner) = &task.owner
            && owner != handle
        {
            // Assigned by the human but not started: reserved for that agent.
            return Err(BoardError::AlreadyClaimed {
                number,
                owner: owner.clone(),
            });
        }
        let waiting_on = self.waiting_on(task);
        if !waiting_on.is_empty() {
            return Err(BoardError::Blocked { number, waiting_on });
        }
        if let Some(current) = self.current_task(handle) {
            return Err(BoardError::Busy {
                current: current.number,
            });
        }
        let task = self.get_mut(number)?;
        task.status = TaskStatus::InProgress;
        task.owner = Some(handle.to_string());
        touch(task, now);
        Ok(())
    }

    /// Gives a claimed task back to the board.
    pub fn release(&mut self, number: u32, actor: Actor<'_>, now: i64) -> Result<(), BoardError> {
        let task = self.get_mut(number)?;
        check_owner(task, actor)?;
        if task.status != TaskStatus::InProgress {
            return Err(BoardError::Invalid(format!(
                "T{number} is {}, not in progress.",
                task.status.label().to_lowercase()
            )));
        }
        task.status = TaskStatus::Todo;
        task.owner = None;
        touch(task, now);
        Ok(())
    }

    pub fn note(
        &mut self,
        number: u32,
        actor: Actor<'_>,
        text: &str,
        now: i64,
    ) -> Result<(), BoardError> {
        let text = text.trim();
        if text.is_empty() {
            return Err(BoardError::Invalid("The note is empty.".into()));
        }
        if text.len() > MAX_NOTE {
            return Err(BoardError::Invalid("Keep notes under 4 KB.".into()));
        }
        let task = self.get_mut(number)?;
        if task.status.is_closed() {
            return Err(BoardError::Invalid(format!(
                "T{number} is {}.",
                task.status.label().to_lowercase()
            )));
        }
        task.notes.push(TaskNote {
            by: actor.name().to_string(),
            text: text.to_string(),
            at: now,
        });
        touch(task, now);
        Ok(())
    }

    /// The owner finishes a task: it goes to review when `review` is set
    /// (orchestrated swarms), else straight to done.
    pub fn complete(
        &mut self,
        number: u32,
        actor: Actor<'_>,
        summary: &str,
        review: bool,
        now: i64,
    ) -> Result<TaskStatus, BoardError> {
        let task = self.get_mut(number)?;
        check_owner(task, actor)?;
        if task.status != TaskStatus::InProgress {
            return Err(BoardError::Invalid(format!(
                "T{number} is {}, not in progress.",
                task.status.label().to_lowercase()
            )));
        }
        let summary = summary.trim();
        if summary.is_empty() {
            return Err(BoardError::Invalid(
                "Say briefly what you did in the summary.".into(),
            ));
        }
        task.status = if review {
            TaskStatus::Review
        } else {
            TaskStatus::Done
        };
        task.summary = Some(summary.chars().take(MAX_NOTE).collect());
        touch(task, now);
        Ok(task.status)
    }

    /// Accepts a task in review.
    pub fn approve(&mut self, number: u32, now: i64) -> Result<(), BoardError> {
        let task = self.get_mut(number)?;
        if task.status != TaskStatus::Review {
            return Err(BoardError::Invalid(format!("T{number} isn't in review.")));
        }
        task.status = TaskStatus::Done;
        touch(task, now);
        Ok(())
    }

    /// Sends a task in review back to its owner.
    pub fn reopen(&mut self, number: u32, now: i64) -> Result<(), BoardError> {
        let task = self.get_mut(number)?;
        if task.status != TaskStatus::Review {
            return Err(BoardError::Invalid(format!("T{number} isn't in review.")));
        }
        task.status = TaskStatus::InProgress;
        touch(task, now);
        Ok(())
    }

    pub fn cancel(&mut self, number: u32, now: i64) -> Result<(), BoardError> {
        let task = self.get_mut(number)?;
        if task.status.is_closed() {
            return Err(BoardError::Invalid(format!(
                "T{number} is already {}.",
                task.status.label().to_lowercase()
            )));
        }
        task.status = TaskStatus::Cancelled;
        touch(task, now);
        Ok(())
    }

    /// The human reserves a task for an agent, or frees it.
    pub fn assign(&mut self, number: u32, owner: Option<&str>, now: i64) -> Result<(), BoardError> {
        let task = self.get_mut(number)?;
        if task.status != TaskStatus::Todo {
            return Err(BoardError::Invalid(format!(
                "Only tasks to do can be assigned; T{number} is {}.",
                task.status.label().to_lowercase()
            )));
        }
        task.owner = owner.map(str::to_string);
        touch(task, now);
        Ok(())
    }
}

/// The title without space around it, if both can be used.
fn checked<'a>(title: &'a str, detail: &str) -> Result<&'a str, BoardError> {
    let title = title.trim();
    if title.is_empty() {
        return Err(BoardError::Invalid("A task needs a title.".into()));
    }
    if title.chars().count() > MAX_TITLE {
        return Err(BoardError::Invalid(format!(
            "Keep the title under {MAX_TITLE} characters; put the rest in the detail."
        )));
    }
    if detail.len() > MAX_DETAIL {
        return Err(BoardError::Invalid(format!(
            "The detail is too long (over {} KB).",
            MAX_DETAIL / 1024
        )));
    }
    Ok(title)
}

fn check_owner(task: &Task, actor: Actor<'_>) -> Result<(), BoardError> {
    match actor {
        Actor::Human => Ok(()),
        Actor::Agent(handle) if task.owner.as_deref() == Some(handle) => Ok(()),
        Actor::Agent(_) => Err(BoardError::NotOwner {
            number: task.number,
            owner: task.owner.clone(),
        }),
    }
}

fn touch(task: &mut Task, now: i64) {
    task.updated_at = now;
    task.version += 1;
}
