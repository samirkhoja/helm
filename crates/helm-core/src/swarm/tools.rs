//! The MCP tools swarm agents call, and what each one does to the swarm.
//!
//! Who is calling always comes from the caller's MCP token, never from the
//! arguments, so an agent can't act as another.

use serde_json::{Value, json};

use super::{Actor, MessageKind, Swarm, SwarmEffect, SwarmKind, SwarmRole, Task, TaskStatus};
use crate::ConfigChoice;

/// Every tool name, for recognizing Helm's tools in permission requests.
pub const TOOL_NAMES: &[&str] = &[
    "swarm_info",
    "task_list",
    "task_get",
    "task_create",
    "task_claim",
    "task_update",
    "task_complete",
    "message_send",
    "inbox_read",
    "summary_set",
    "worker_spawn",
    "worker_status",
    "worker_diff",
    "worker_request_changes",
    "worker_merge",
    "worker_stop",
    "swarm_finish",
    "harness_list",
];

/// Lead tools the app answers itself, because they need git or the list of
/// harnesses. The rules they follow are on [`Swarm`].
pub const APP_TOOLS: &[&str] = &["worker_diff", "worker_merge", "harness_list"];

/// A tool as MCP's `tools/list` describes it.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolDef {
    pub name: &'static str,
    pub description: &'static str,
    pub input_schema: Value,
}

/// The tools an agent in `role` can call.
pub fn tools_for(role: SwarmRole) -> Vec<ToolDef> {
    let mut tools = common_tools();
    if role == SwarmRole::Lead {
        tools.extend(lead_tools());
    }
    tools
}

fn worker(description: &str) -> Value {
    json!({ "type": "string", "description": description })
}

fn lead_tools() -> Vec<ToolDef> {
    vec![
        ToolDef {
            name: "worker_spawn",
            description: "Start a worker on a task: an existing one (task) or a new one (title, \
                          detail). It gets its own worktree and branch, takes the task as its \
                          brief, and works until it completes it. harness, model and reasoning \
                          pick its agent and that agent's model and reasoning level (see \
                          harness_list), unless the human chose what every worker runs on; \
                          left out, it runs on your agent's defaults.",
            input_schema: schema(
                json!({
                    "task": number("An existing task to work on."),
                    "title": { "type": "string", "description": "Title of a new task, instead of task." },
                    "detail": { "type": "string", "description": "What done looks like, for a new task." },
                    "brief": { "type": "string", "description": "Extra instructions for the worker." },
                    "harness": { "type": "string", "description": "A harness id from harness_list." },
                    "model": { "type": "string", "description": "A model id from harness_list, for the worker's harness." },
                    "reasoning": { "type": "string", "description": "A reasoning level id from harness_list, for the worker's harness and model." }
                }),
                &[],
            ),
        },
        ToolDef {
            name: "worker_status",
            description: "Every worker: active, queued, merged or stopped; its task; and whether \
                          a merge waits for the human.",
            input_schema: schema(json!({}), &[]),
        },
        ToolDef {
            name: "worker_diff",
            description: "What a worker changed: its branch compared with yours, plus anything \
                          it hasn't committed yet.",
            input_schema: schema(
                json!({ "worker": worker("The worker's handle.") }),
                &["worker"],
            ),
        },
        ToolDef {
            name: "worker_request_changes",
            description: "Send a worker's task back with feedback. It continues in the same \
                          session and worktree, and Helm tells you when it's done again.",
            input_schema: schema(
                json!({
                    "worker": worker("The worker's handle."),
                    "feedback": { "type": "string", "description": "What to change." }
                }),
                &["worker", "feedback"],
            ),
        },
        ToolDef {
            name: "worker_merge",
            description: "Merge a worker's finished task (in review) into your branch. Depending \
                          on the swarm's rules, the human approves it first. If the worker is \
                          still finishing its turn, Helm merges when the turn ends and tells you.",
            input_schema: schema(
                json!({
                    "worker": worker("The worker's handle."),
                    "squash": { "type": "boolean", "description": "Squash its commits into one." }
                }),
                &["worker"],
            ),
        },
        ToolDef {
            name: "worker_stop",
            description: "Stop a worker. Its task goes back on the board.",
            input_schema: schema(
                json!({ "worker": worker("The worker's handle.") }),
                &["worker"],
            ),
        },
        ToolDef {
            name: "swarm_finish",
            description: "Finish the swarm once every worker's work is merged, with a summary \
                          for the human.",
            input_schema: schema(
                json!({ "summary": { "type": "string", "description": "What the swarm did, and where." } }),
                &["summary"],
            ),
        },
        ToolDef {
            name: "harness_list",
            description: "The agent harnesses workers can run on, whether each is ready, and \
                          their models and reasoning levels. A model's own reasoning_levels, \
                          when listed, are the ones it offers.",
            input_schema: schema(json!({}), &[]),
        },
    ]
}

fn common_tools() -> Vec<ToolDef> {
    vec![
        ToolDef {
            name: "swarm_info",
            description: "The swarm's goal, its agents and what each is doing, how the task board \
                          stands, and who you are in it.",
            input_schema: schema(json!({}), &[]),
        },
        ToolDef {
            name: "task_list",
            description: "List the tasks on the board: number, title, status, owner, and the \
                          unfinished tasks each one waits on.",
            input_schema: schema(
                json!({
                    "status": {
                        "type": "string",
                        "enum": ["todo", "in_progress", "review", "done", "cancelled", "ready"],
                        "description": "Only tasks with this status; \"ready\" means to do, unowned and unblocked."
                    }
                }),
                &[],
            ),
        },
        ToolDef {
            name: "task_get",
            description: "One task in full: its detail, notes and summary.",
            input_schema: schema(
                json!({ "number": number("The task number (T3 is 3).") }),
                &["number"],
            ),
        },
        ToolDef {
            name: "task_create",
            description: "Add a task to the board. Keep tasks small enough for one agent, and \
                          list the tasks that must be done first in deps.",
            input_schema: schema(
                json!({
                    "title": { "type": "string", "description": "A short imperative title." },
                    "detail": { "type": "string", "description": "What done looks like, files involved, constraints." },
                    "deps": { "type": "array", "items": { "type": "integer", "minimum": 1 }, "description": "Numbers of tasks that must be done first." }
                }),
                &["title"],
            ),
        },
        ToolDef {
            name: "task_claim",
            description: "Take a task before working on it. Fails if someone owns it, it waits \
                          on unfinished tasks, or you already hold one.",
            input_schema: schema(
                json!({ "number": number("The task to claim.") }),
                &["number"],
            ),
        },
        ToolDef {
            name: "task_update",
            description: "Leave a progress note on a task, or give a task you own back to the \
                          board with release: true.",
            input_schema: schema(
                json!({
                    "number": number("The task."),
                    "note": { "type": "string", "description": "A short progress note." },
                    "release": { "type": "boolean", "description": "Give the task back so someone else can claim it." }
                }),
                &["number"],
            ),
        },
        ToolDef {
            name: "task_complete",
            description: "Finish a task you own, with a short summary of what you did and where \
                          (files, commits).",
            input_schema: schema(
                json!({
                    "number": number("The task you finished."),
                    "summary": { "type": "string", "description": "What you did, in a few sentences." }
                }),
                &["number", "summary"],
            ),
        },
        ToolDef {
            name: "message_send",
            description: "Write to another agent by handle, to \"all\" agents, or to \"human\" \
                          when you need a decision. It's delivered when they're next idle.",
            input_schema: schema(
                json!({
                    "to": { "type": "string", "description": "A handle, \"all\", \"lead\" or \"human\"." },
                    "body": { "type": "string", "description": "The message (16 KB at most)." }
                }),
                &["to", "body"],
            ),
        },
        ToolDef {
            name: "inbox_read",
            description: "Fetch messages waiting for you now, instead of at the start of your \
                          next turn.",
            input_schema: schema(json!({}), &[]),
        },
        ToolDef {
            name: "summary_set",
            description: "Set the one-line status the human and other agents see for you.",
            input_schema: schema(
                json!({ "summary": { "type": "string", "description": "Under 120 characters." } }),
                &["summary"],
            ),
        },
    ]
}

fn schema(properties: Value, required: &[&str]) -> Value {
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false,
    })
}

fn number(description: &str) -> Value {
    json!({ "type": "integer", "minimum": 1, "description": description })
}

/// A tool's result: JSON text on success, a sentence on error.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolReply {
    pub is_error: bool,
    pub text: String,
}

impl ToolReply {
    pub fn ok(text: impl Into<String>) -> Self {
        Self {
            is_error: false,
            text: text.into(),
        }
    }

    pub fn error(text: impl Into<String>) -> Self {
        Self {
            is_error: true,
            text: text.into(),
        }
    }
}

type Outcome = Result<(Value, Vec<SwarmEffect>), String>;

impl Swarm {
    /// Runs one tool call from `caller` (a handle in this swarm).
    pub fn call_tool(
        &mut self,
        caller: &str,
        tool: &str,
        args: &Value,
        now: i64,
    ) -> (ToolReply, Vec<SwarmEffect>) {
        let Some(me) = self.agent(caller) else {
            return (ToolReply::error("You aren't in this swarm."), Vec::new());
        };
        let role = me.role;
        if !tools_for(role).iter().any(|def| def.name == tool) {
            return (
                ToolReply::error(format!("There's no tool called {tool} for you.")),
                Vec::new(),
            );
        }
        let empty = json!({});
        let args = if args.is_null() { &empty } else { args };
        let outcome = match tool {
            "swarm_info" => Ok((self.info(caller), Vec::new())),
            "task_list" => self.task_list(args),
            "task_get" => self.task_get(args),
            "task_create" => self.task_create(caller, args, now),
            "task_claim" => self.task_claim(caller, args, now),
            "task_update" => self.task_update(caller, args, now),
            "task_complete" => self.task_complete(caller, args, now),
            "message_send" => self.message_send(caller, args, now),
            "inbox_read" => Ok((self.inbox_read(caller), Vec::new())),
            "summary_set" => self.summary_set(caller, args, now),
            "worker_spawn" => self
                .worker_agent(caller, args)
                .and_then(|setup| self.spawn_worker(caller, args, setup, now)),
            "worker_status" => Ok((self.worker_status(), Vec::new())),
            "worker_request_changes" => self.lead_request_changes(caller, args, now),
            "worker_stop" => self.lead_stop(args, now),
            "swarm_finish" => self.lead_finish(caller, args, now),
            _ => Err(format!("There's no tool called {tool}.")),
        };
        let pending = self.mail.pending_count(caller);
        match outcome {
            Ok((mut value, effects)) => {
                if let Value::Object(map) = &mut value {
                    map.insert("pending_messages".into(), json!(pending));
                }
                let text = serde_json::to_string_pretty(&value).unwrap_or_default();
                (
                    ToolReply {
                        is_error: false,
                        text,
                    },
                    effects,
                )
            }
            Err(message) => {
                let text = if pending > 0 {
                    format!("{message}\n({pending} messages are waiting; inbox_read fetches them.)")
                } else {
                    message
                };
                (ToolReply::error(text), Vec::new())
            }
        }
    }

    fn info(&self, caller: &str) -> Value {
        let counts = self.board.counts();
        json!({
            "swarm": {
                "title": self.title,
                "goal": self.goal,
                "kind": match self.kind { SwarmKind::Mesh => "mesh", SwarmKind::Orchestrated => "orchestrated" },
                "state": self.state.label().to_lowercase(),
            },
            "you": {
                "handle": caller,
                "role": self.agent(caller).map(|agent| agent.role.key()),
                "current_task": self.board.current_task(caller).map(|task| task.number),
                "worktree": self.agent(caller).and_then(|agent| agent.worktree.as_ref()).map(|path| path.display().to_string()),
                "branch": self.agent(caller).and_then(|agent| agent.branch.clone()),
            },
            "agents": self.agents.iter().map(|agent| json!({
                "handle": agent.handle,
                "role": agent.role.key(),
                "harness": agent.harness,
                "model": agent.model,
                "reasoning": agent.reasoning,
                "summary": agent.summary,
                "current_task": self.board.current_task(&agent.handle).map(|task| task.number),
            })).collect::<Vec<_>>(),
            "board": {
                "todo": counts.todo,
                "in_progress": counts.in_progress,
                "review": counts.review,
                "done": counts.done,
                "cancelled": counts.cancelled,
                "ready": self.board.ready().iter().map(|task| task.number).collect::<Vec<_>>(),
            },
        })
    }

    fn task_brief(&self, task: &Task) -> Value {
        json!({
            "number": task.number,
            "title": task.title,
            "status": task.status.key(),
            "owner": task.owner,
            "deps": task.deps,
            "waiting_on": self.board.waiting_on(task),
        })
    }

    fn task_full(&self, task: &Task) -> Value {
        let mut value = self.task_brief(task);
        if let Value::Object(map) = &mut value {
            map.insert("detail".into(), json!(task.detail));
            map.insert("created_by".into(), json!(task.created_by));
            map.insert("summary".into(), json!(task.summary));
            map.insert(
                "notes".into(),
                json!(
                    task.notes
                        .iter()
                        .map(|note| json!({ "by": note.by, "text": note.text }))
                        .collect::<Vec<_>>()
                ),
            );
        }
        value
    }

    fn task_list(&self, args: &Value) -> Outcome {
        let filter = optional_str(args, "status")?;
        let tasks: Vec<Value> = match filter.as_deref() {
            None => self
                .board
                .tasks
                .iter()
                .map(|task| self.task_brief(task))
                .collect(),
            Some("ready") => self
                .board
                .ready()
                .into_iter()
                .map(|task| self.task_brief(task))
                .collect(),
            Some(key) => {
                let status = TaskStatus::from_key(key)
                    .ok_or_else(|| format!("\"{key}\" isn't a task status."))?;
                self.board
                    .tasks
                    .iter()
                    .filter(|task| task.status == status)
                    .map(|task| self.task_brief(task))
                    .collect()
            }
        };
        Ok((json!({ "tasks": tasks }), Vec::new()))
    }

    fn task_get(&self, args: &Value) -> Outcome {
        let number = required_number(args, "number")?;
        let task = self
            .board
            .get(number)
            .ok_or_else(|| format!("There is no task T{number}."))?;
        Ok((json!({ "task": self.task_full(task) }), Vec::new()))
    }

    fn task_create(&mut self, caller: &str, args: &Value, now: i64) -> Outcome {
        let title = required_str(args, "title")?;
        let detail = optional_str(args, "detail")?.unwrap_or_default();
        let deps = optional_numbers(args, "deps")?;
        let number = self
            .board
            .create(Actor::Agent(caller), &title, &detail, &deps, now)
            .map_err(|error| error.to_string())?;
        self.updated_at = now;
        let mut effects = Vec::new();
        self.after_board_change(&mut effects, vec![number]);
        let task = self.board.get(number).map(|task| self.task_brief(task));
        Ok((json!({ "created": number, "task": task }), effects))
    }

    fn task_claim(&mut self, caller: &str, args: &Value, now: i64) -> Outcome {
        let number = required_number(args, "number")?;
        self.board
            .claim(number, caller, now)
            .map_err(|error| error.to_string())?;
        self.guard.note_progress();
        self.updated_at = now;
        let mut effects = Vec::new();
        self.after_board_change(&mut effects, Vec::new());
        let task = self.board.get(number).map(|task| self.task_full(task));
        Ok((json!({ "claimed": number, "task": task }), effects))
    }

    fn task_update(&mut self, caller: &str, args: &Value, now: i64) -> Outcome {
        let number = required_number(args, "number")?;
        let note = optional_str(args, "note")?;
        let release = args
            .get("release")
            .map(|value| {
                value
                    .as_bool()
                    .ok_or_else(|| "release must be true or false.".to_string())
            })
            .transpose()?
            .unwrap_or(false);
        if note.is_none() && !release {
            return Err("Give a note, or release: true.".into());
        }
        if let Some(note) = &note {
            self.board
                .note(number, Actor::Agent(caller), note, now)
                .map_err(|error| error.to_string())?;
        }
        if release {
            self.board
                .release(number, Actor::Agent(caller), now)
                .map_err(|error| error.to_string())?;
            self.forget_nudges(number);
            self.clear_summary(caller);
        }
        self.updated_at = now;
        let mut effects = Vec::new();
        self.after_board_change(&mut effects, Vec::new());
        let task = self.board.get(number).map(|task| self.task_brief(task));
        Ok((json!({ "task": task }), effects))
    }

    fn task_complete(&mut self, caller: &str, args: &Value, now: i64) -> Outcome {
        let number = required_number(args, "number")?;
        let summary = required_str(args, "summary")?;
        // A worker's task goes to its lead for review; anyone else's is done.
        let review = self.kind == SwarmKind::Orchestrated
            && self
                .agent(caller)
                .is_some_and(|agent| agent.role == SwarmRole::Worker);
        let status = self
            .board
            .complete(number, Actor::Agent(caller), &summary, review, now)
            .map_err(|error| error.to_string())?;
        self.guard.note_progress();
        self.clear_summary(caller);
        self.updated_at = now;
        let mut effects = vec![SwarmEffect::Agents];
        self.after_board_change(&mut effects, Vec::new());
        if review {
            effects.extend(self.report_completion(caller, number, &summary, now));
        }
        Ok((
            json!({ "completed": number, "status": status.key() }),
            effects,
        ))
    }

    fn message_send(&mut self, caller: &str, args: &Value, now: i64) -> Outcome {
        let to = required_str(args, "to")?;
        let body = required_str(args, "body")?;
        let recipient = self.parse_recipient(caller, &to)?;
        let label = recipient.label();
        let (seq, effects) = self.send(caller, recipient, &body, MessageKind::Message, now)?;
        let paused = effects.iter().find_map(|effect| match effect {
            SwarmEffect::Paused(reason) => Some(reason.clone()),
            _ => None,
        });
        let mut value = json!({ "sent": seq, "to": label });
        if let (Some(reason), Value::Object(map)) = (paused, &mut value) {
            map.insert(
                "note".into(),
                json!(format!("The swarm paused for the human: {reason}")),
            );
        }
        Ok((value, effects))
    }

    fn inbox_read(&mut self, caller: &str) -> Value {
        let messages: Vec<Value> = self
            .mail
            .take_for(caller)
            .into_iter()
            .map(|message| {
                json!({
                    "from": message.from,
                    "kind": message.kind.key(),
                    "body": message.body,
                    "to_all": matches!(message.to, super::Recipient::All),
                })
            })
            .collect();
        json!({ "messages": messages })
    }

    fn lead_request_changes(&mut self, caller: &str, args: &Value, now: i64) -> Outcome {
        let handle = required_str(args, "worker")?;
        let feedback = required_str(args, "feedback")?;
        self.request_changes(caller, handle.trim_start_matches('@'), &feedback, now)
    }

    fn lead_stop(&mut self, args: &Value, now: i64) -> Outcome {
        let handle = required_str(args, "worker")?;
        self.stop_worker(handle.trim_start_matches('@'), now)
    }

    fn lead_finish(&mut self, caller: &str, args: &Value, now: i64) -> Outcome {
        let summary = required_str(args, "summary")?;
        self.finish(caller, &summary, now)
    }

    /// A status line describes the task in hand; it ends with the task.
    fn clear_summary(&mut self, caller: &str) {
        if let Some(agent) = self.agents.iter_mut().find(|agent| agent.handle == caller) {
            agent.summary = None;
        }
    }

    fn summary_set(&mut self, caller: &str, args: &Value, now: i64) -> Outcome {
        let summary = required_str(args, "summary")?;
        let summary: String = summary.trim().chars().take(160).collect();
        if let Some(agent) = self.agents.iter_mut().find(|agent| agent.handle == caller) {
            agent.summary = (!summary.is_empty()).then_some(summary);
        }
        self.updated_at = now;
        Ok((json!({ "ok": true }), vec![SwarmEffect::Agents]))
    }
}

/// A setting a lead can pick for a new worker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkerSetting {
    Model,
    Reasoning,
}

impl WorkerSetting {
    /// Its `worker_spawn` argument.
    pub fn key(self) -> &'static str {
        match self {
            WorkerSetting::Model => "model",
            WorkerSetting::Reasoning => "reasoning",
        }
    }

    fn noun(self) -> &'static str {
        match self {
            WorkerSetting::Model => "model",
            WorkerSetting::Reasoning => "reasoning level",
        }
    }
}

/// What Helm knows a harness offers for a [`WorkerSetting`].
#[derive(Clone, Copy, Debug)]
pub enum Offered<'a> {
    /// Helm hasn't seen the harness run yet.
    Unknown,
    /// It ran, and has no such setting.
    Nothing,
    Choices(&'a [ConfigChoice]),
}

/// Finds the model or reasoning level a lead asked for among the ones a
/// harness offers, by id or by name, ignoring case. Returns its id, or why
/// it can't be used.
pub fn find_choice(
    setting: WorkerSetting,
    asked: &str,
    harness: &str,
    offered: Offered,
) -> Result<String, String> {
    let (asked, noun, key) = (asked.trim(), setting.noun(), setting.key());
    let choices = match offered {
        Offered::Unknown => {
            return Err(format!(
                "Helm doesn't know which {noun}s {harness} offers yet; it learns them the first \
                 time the agent runs. Leave {key} out to use its default."
            ));
        }
        Offered::Nothing => {
            return Err(format!("{harness} has no {noun} setting. Leave {key} out."));
        }
        Offered::Choices(choices) => choices,
    };
    choices
        .iter()
        .find(|choice| choice.value.eq_ignore_ascii_case(asked))
        .or_else(|| {
            choices
                .iter()
                .find(|choice| choice.name.eq_ignore_ascii_case(asked))
        })
        .map(|choice| choice.value.clone())
        .ok_or_else(|| {
            let offered: Vec<String> = choices
                .iter()
                .map(|choice| format!("{} ({})", choice.value, choice.name))
                .collect();
            format!(
                "{harness} has no {noun} \"{asked}\". It offers: {}.",
                offered.join(", ")
            )
        })
}

fn required_str(args: &Value, key: &str) -> Result<String, String> {
    optional_str(args, key)?.ok_or_else(|| format!("{key} is required."))
}

pub(crate) fn optional_str(args: &Value, key: &str) -> Result<Option<String>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(format!("{key} must be a string.")),
    }
}

fn required_number(args: &Value, key: &str) -> Result<u32, String> {
    match args.get(key) {
        Some(value) => {
            as_number(value).ok_or_else(|| format!("{key} must be a task number like 3."))
        }
        None => Err(format!("{key} is required.")),
    }
}

/// Accepts 3, 3.0, "3" and "T3": models write numbers in all of these ways.
pub(crate) fn as_number(value: &Value) -> Option<u32> {
    match value {
        Value::Number(number) => number
            .as_u64()
            .or_else(|| {
                number
                    .as_f64()
                    .filter(|f| f.fract() == 0.0 && *f >= 0.0)
                    .map(|f| f as u64)
            })
            .and_then(|n| u32::try_from(n).ok()),
        Value::String(text) => text.trim().trim_start_matches(['T', 't']).parse().ok(),
        _ => None,
    }
}

fn optional_numbers(args: &Value, key: &str) -> Result<Vec<u32>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| as_number(item).ok_or_else(|| format!("{key} must list task numbers.")))
            .collect(),
        Some(_) => Err(format!("{key} must be a list of task numbers.")),
    }
}
