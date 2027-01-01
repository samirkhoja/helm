//! Test support for Helm.
//!
//! The `fake-acp-agent` binary in this crate is a scripted ACP v1 agent. Its
//! behaviour is chosen by keywords in each prompt:
//!
//! - `plain`: reply with a streamed echo and end the turn.
//! - `slow`: stream slowly until cancelled (answers `cancelled`).
//! - `crash`: exit the process mid-turn.
//! - `think it over`: think in several numbered steps, some in a row and some
//!   between tool calls, then reply.
//! - `follow a plan`: work through five steps, marking each on its plan. With
//!   `half` too, stop to ask something after two; with `long`, there are
//!   sixteen, and quicker.
//! - `show commands`: run one, then reply with code blocks: commands of
//!   several kinds, one with a hidden character, and one that isn't a command.
//!   With `half` too, the turn ends three seconds into another command.
//! - `leave it running`: start a command (a backquoted one, else a dev server)
//!   and end the turn while it runs, `for 3 s` or until it's stopped. With `it
//!   fails` it ends badly. Then take a turn of its own to look at it, asking to
//!   run something with `then ask`. Only for a client that takes background
//!   tasks; for others, it just starts.
//! - `use the mail tool`: ask to use a connected tool the way Codex does, so
//!   that only the call says which tool, and only its input what for. With
//!   `long` too, that's a long message.
//! - `map it` (or Helm's own prompt to map a repository): record a small
//!   architecture map, diagrams and two decisions through Helm's MCP tools, asking
//!   permission for the first call the way Claude Code does.
//! - `show setup`: say which MCP servers and system prompt the session got.
//! - `Start the swarm` (a swarm kickoff): plan three tasks on the board through
//!   Helm's MCP tools, do the first one, and tell everyone. A lead's kickoff
//!   (it mentions `worker_spawn`) plans two tasks and starts a worker for each.
//! - `Your task from` (a worker's brief): write the task's file and complete it.
//! - `Work on T` (an issue from a board): run the tests (asking permission),
//!   write the issue's file and complete it. With `ask first` it asks for a
//!   decision and waits for the answer; with `give up` it says it's stuck; with
//!   `stop early` it has to be told to go on; and with `same file` it changes a
//!   file others change too, so that branches conflict. A backquoted command in
//!   the issue is asked for in place of `cargo test`.
//! - `moments from the project` (a run that learns for the CTO): record a
//!   principle for each message with "always" or "never" in it, and a decision
//!   for each option that was picked, or note that it was seen again.
//! - `An agent working on the project` (a question for the CTO): look it up,
//!   pick the option a record names, or leave it to the human with a guess.
//! - `It wants to run this` (a command for the CTO): allow `fmt`, refuse
//!   `install`, leave the rest to the human.
//! - `An agent finished this issue` (work for the CTO): find it good, but send
//!   it back once when the issue says `needs work`, and leave it to the human
//!   when it says `a matter of taste`.
//! - A lead's delivery saying a worker finished: diff and merge its work, then
//!   finish the swarm once every worker is merged.
//! - `Tasks ready to claim` (a Helm note): claim the first task it can, run
//!   the tests (asking permission), and complete it.
//! - any other `<helm-messages>` delivery: reply briefly.
//! - anything else: think, publish a plan, propose a file edit, ask for
//!   permission, and report whether the edit was applied.
//!
//! Before any of these it says `Linked <name> <<uri>>` for each file the
//! prompt links to (an ACP `resource_link`), `Saw <mime type>, <n> bytes` for
//! each picture in it, and `Reminded.` when Helm's reminder to record
//! architecture came with it.
//!
//! Environment switches: `FAKE_ACP_SKIP_TESTS=1` (peers don't ask to run
//! tests), `FAKE_ACP_AUTH=1` (sign-in required; also `key` for an API key in
//! `OPENAI_API_KEY`, or `file:<path>` for "signed in once the file exists"),
//! `FAKE_ACP_NO_LOAD=1`, `FAKE_ACP_RESUME=1`, `FAKE_ACP_SYSTEM_PROMPT=1`
//! (accepts a system prompt), `FAKE_ACP_LOGOUT=1` (offers signing out, which
//! removes a `file:` sign-in), `FAKE_ACP_WRITE=1` (swarm tasks write a file
//! in the session's folder), `FAKE_ACP_LINGER=<ms>` (a worker's turn goes on
//! that long after it completes its task), `FAKE_ACP_OPTIONS=full` (also offer
//! effort, mode and fast-mode settings; the smart model adds a Max effort,
//! and the fast one quietly stays out of Plan mode) and
//! `FAKE_ACP_WORKER_MODEL=<model>` and
//! `FAKE_ACP_WORKER_REASONING=<level>` (a lead lists the harnesses and starts
//! its last worker on them, or without them if Helm refuses) and
//! `FAKE_ACP_SLOW_START=<ms>` (a new session takes that long to open) and
//! `FAKE_ACP_COMMANDS=1` (a new session offers a few slash commands) and
//! `FAKE_ACP_IMAGES=1` (takes pictures in prompts; without it, a prompt with
//! one is refused) and
//! `FAKE_ACP_STEER=1` (takes messages while it works, the way Claude Code's
//! and Codex's adapters do: at its next step in `slow`, `keep busy` and
//! `follow a plan`; one with `refuse this` in it is turned down).
//!
//! The `helm-remote-cli` binary is a paired phone without the phone: the same
//! core as the iPhone app, driven by lines on its standard input, with keys
//! in memory in place of the Secure Enclave's.
//!
//! The `test-mcp-bridge` binary is `helm mcp-bridge` without the app, for tests.

/// Keywords understood by the fake agent.
pub mod keywords {
    pub const PLAIN: &str = "plain";
    /// A reply streamed while subagents read files, as Antigravity does.
    pub const REVIEW: &str = "review it";
    /// Thinking in numbered steps, in a row and between tool calls, as
    /// Antigravity does.
    pub const THINK: &str = "think it over";
    /// Five steps, a couple of seconds each, on a plan that keeps up.
    pub const PLAN: &str = "follow a plan";
    pub const CONNECTED_TOOL: &str = "use the mail tool";
    /// A command that goes on after the turn.
    pub const BACKGROUND: &str = "leave it running";
    /// A command that needs the human's word, asked for the way Claude Code
    /// asks for one.
    pub const COMMAND: &str = "run a command";
    /// A reply with code blocks to run and copy.
    pub const SHOW_COMMANDS: &str = "show commands";
    /// Two minutes of steps, with a word on them now and then.
    pub const BUSY: &str = "keep busy";
    pub const SLOW: &str = "slow";
    /// In a message sent while it works: it doesn't take it.
    pub const REFUSE: &str = "refuse this";
    pub const CRASH: &str = "crash";
    pub const MAP: &str = "map it";
    /// How Helm's own prompt to map a repository starts.
    pub const MAP_REPOSITORY: &str = "Map this repository";
    pub const REMINDER: &str = "<helm-reminder>";
    pub const SETUP: &str = "show setup";
    pub const SWARM_KICKOFF: &str = "Start the swarm";
    pub const TASKS_READY: &str = "Tasks ready to claim";
    pub const DELIVERY: &str = "<helm-messages>";
    pub const LEAD_KICKOFF: &str = "worker_spawn";
    pub const WORKER_BRIEF: &str = "Your task from";
    /// How the prompt for an issue on a board starts.
    pub const ISSUE_BRIEF: &str = "Work on T";
    /// In an issue: ask for a decision before doing it.
    pub const ISSUE_ASK: &str = "ask first";
    pub const ISSUE_STUCK: &str = "give up";
    /// In an issue: end the turn without finishing, until told to go on.
    pub const ISSUE_STOP: &str = "stop early";
    /// In an issue: change the file every such issue changes.
    pub const ISSUE_CLASH: &str = "same file";
    pub const ISSUE_ANSWER: &str = "The answer to your question";
    pub const ISSUE_NUDGE: &str = "the issue isn't finished";
    pub const ISSUE_BACK: &str = "wants changes";
    pub const ISSUE_CONFLICT: &str = "Your work conflicts with";
    pub const ISSUE_ON: &str = "Carry on";
    /// In the prompt of a run that learns how the human decides.
    pub const LEARN: &str = " moments from the project ";
    /// In the prompt of a run that decides like them.
    pub const DECIDE: &str = "An agent working on the project ";
    /// In the prompt of a run that judges a command.
    pub const JUDGE: &str = "It wants to run this in the issue's own folder:";
    /// In the prompt of a run that looks at finished work.
    pub const LOOK: &str = "An agent finished this issue in the project ";
    /// In an issue that asks first: its question would be hard to undo.
    pub const ISSUE_HARD: &str = "for good";
    /// In an issue: its work is sent back once.
    pub const ISSUE_NEEDS_WORK: &str = "needs work";
    /// In an issue: its work is left to the human.
    pub const ISSUE_UNSURE: &str = "a matter of taste";
    pub const ISSUE_CHANGED: &str = "changed the answer to your question";
}

pub mod mcp {
    //! A small blocking MCP client for stdio servers.

    use std::io::{self, BufRead, BufReader, Write};
    use std::path::Path;
    use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

    use serde_json::{Value, json};

    pub struct StdioMcpClient {
        child: Child,
        stdin: ChildStdin,
        stdout: BufReader<ChildStdout>,
        next_id: u64,
    }

    impl StdioMcpClient {
        /// Starts the server and completes MCP's `initialize` handshake.
        pub fn spawn(
            command: &Path,
            args: &[String],
            env: &[(String, String)],
        ) -> io::Result<Self> {
            let mut child = Command::new(command)
                .args(args)
                .envs(env.iter().map(|(key, value)| (key, value)))
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::inherit())
                .spawn()?;
            let stdin = child.stdin.take().expect("piped stdin");
            let stdout = BufReader::new(child.stdout.take().expect("piped stdout"));
            let mut client = Self {
                child,
                stdin,
                stdout,
                next_id: 1,
            };
            client.request(
                "initialize",
                json!({
                    "protocolVersion": "2025-06-18",
                    "capabilities": {},
                    "clientInfo": { "name": "fake-acp-agent", "version": "0" },
                }),
            )?;
            client.send(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))?;
            Ok(client)
        }

        /// Calls a tool; returns whether it succeeded and its text.
        pub fn call(&mut self, tool: &str, arguments: Value) -> io::Result<(bool, String)> {
            let reply = self.request(
                "tools/call",
                json!({ "name": tool, "arguments": arguments }),
            )?;
            if let Some(error) = reply.get("error") {
                return Ok((
                    false,
                    error["message"].as_str().unwrap_or("error").to_string(),
                ));
            }
            let result = &reply["result"];
            let text = result["content"][0]["text"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            Ok((!result["isError"].as_bool().unwrap_or(false), text))
        }

        fn request(&mut self, method: &str, params: Value) -> io::Result<Value> {
            let id = self.next_id;
            self.next_id += 1;
            self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }))?;
            let mut line = String::new();
            loop {
                line.clear();
                if self.stdout.read_line(&mut line)? == 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "MCP server closed",
                    ));
                }
                let Ok(message) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                if message.get("id") == Some(&json!(id)) {
                    return Ok(message);
                }
            }
        }

        fn send(&mut self, message: &Value) -> io::Result<()> {
            writeln!(self.stdin, "{message}")?;
            self.stdin.flush()
        }
    }

    impl Drop for StdioMcpClient {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}
