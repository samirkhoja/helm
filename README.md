# Helm

Helm is a native desktop app for working with coding agents in chat threads, and
for running them as swarms. Each thread is bound to one agent session (Claude
Code, Codex, Gemini CLI, Google Antigravity, Copilot, opencode, goose, Cursor,
Kiro, or any agent
that speaks the [Agent Client Protocol](https://agentclientprotocol.com)). The
thread shows what the agent is doing: its reasoning, tool calls with their
inputs, outputs and diffs, plans, and permission requests.

Helm 2 is a rewrite in Rust on [GPUI](https://gpui-kit.com). There is no web view,
JavaScript or HTML. The Go/Wails/React app it replaces is tagged
`legacy-go-v0.1.2`.

<p align="center">
  <img src="docs/screenshots/thread.png" alt="A Helm thread showing an agent's reasoning, a proposed edit with its diff, an approved permission request, and the agent's plan" width="1100" />
</p>

## Status

Pre-release (`0.2.0`), under active development.

| Phase | Scope | State |
|---|---|---|
| 0 | Rust workspace, GPUI window shell | Done |
| 1 | Chat threads over ACP: streaming replies, thinking, tool calls, diffs, plans, permissions, model/mode pickers | Done |
| 2 | Persistent threads and resume, ACP sign-in, the ACP agent registry with verified installs, custom agents | Done |
| 3 | Changes and Files inspector (stage, commit, push), command palette | Done |
| 4 | Swarms as a peer mesh with a shared task board (Helm MCP server) | Done |
| 5 | Orchestrator swarms: a lead thread that spawns, reviews and merges workers in git worktrees | Done |
| 6 | Packaging (signed macOS app, Linux, Windows), performance | Planned |

Threads are saved as you work and come back when Helm restarts. Sending a
message to a restored thread reconnects to the agent's own session when the
agent supports it (ACP `session/resume` or `session/load`); otherwise Helm
starts a new session and sends the agent a summary of the thread. Closing a
thread (⌘W) archives it.

## Swarms

A swarm is several agents working toward one goal, each in its own thread.
Start one with **New swarm** (⇧⌘N, or the people icon on a project): write the
goal and pick a mode. Helm gives each agent its own git worktree and branch
when the project has a commit.

- **Lead + workers.** A lead agent plans the goal as tasks, then starts a
  worker for each with `worker_spawn` (on any harness; up to a limit you set,
  with the rest queued). Each worker branches from the lead's integration
  branch. When a worker finishes, its task goes to review and the lead is told;
  it reviews with `worker_diff`, then merges with `worker_merge` or sends the
  work back with `worker_request_changes`. By default you approve each merge
  from **Needs you**. When everything is merged the lead calls
  `swarm_finish`, and you can **Merge into** your branch and **Remove
  worktrees** from the swarm's Agents tab.
- **Peers.** Equal agents share the board: the first plans it, and the others
  are told when tasks are ready to claim. When the board is done, **Finish**
  the swarm, then **Combine branches**: Helm merges each peer's branch into
  the swarm's integration branch, committing anything a peer left
  uncommitted. A peer whose branch conflicts is undone and named, with the
  files; resolve it in the integration worktree and combine again. Then
  **Merge into** your branch.

**Finish** (any swarm) stops its agents and starts nothing new. **Merge into**
only merges into the branch the swarm started from, and says so if your
checkout is elsewhere. **Archive** hides a finished swarm and its threads,
keeping their history; **Remove worktrees** deletes the agents' worktrees and
keeps their branches.

- **Shared task board.** An agent holds one task at a time, and a task is
  claimed by exactly one agent.
- **Helm's MCP server.** Every agent gets Helm's swarm tools (`task_list`,
  `task_claim`, `task_complete`, `message_send`, `swarm_info`, …) through
  `helm mcp-bridge`, which its harness starts for it. Each agent has its own
  token, so it can only act as itself.
- **The Mailroom.** Messages between agents (and from you) wait until the
  recipient is idle, then start its next turn as an *Incoming messages* card.
  Helm never types into a running turn.
- **What needs you.** Routine requests are answered by the swarm's policy:
  reads and searches, edits inside the agent's own worktree, and Helm's tools.
  Running commands and anything outside the worktree ask you, in the agent's
  thread and in the rail's **Needs you** queue, along with merge approvals and
  messages agents write to you.
- **Outcomes come to the lead.** A worker that finishes, stops without
  finishing, or fails sends the lead a message; the lead never polls. Before a
  merge, Helm commits anything the worker left uncommitted.
- **Loop guard.** A swarm pauses itself if two agents keep messaging while no
  task moves, or if Helm starts too many turns on its own. Swarms also come
  back paused after a restart; **Resume** reminds agents of the tasks they hold.

The rail's **Agents** and **Tasks** tabs show each agent's state and the board;
you can message one agent or the whole swarm from there.

![A lead with two workers: the lead asked to merge both, and the merges wait for your approval in Needs you](docs/screenshots/swarm-lead.png)

Helm keeps its data in `helm.db` under `~/Library/Application Support/helm/`
on macOS (`~/.config/helm/` on Linux, `%AppData%\helm\` on Windows). Set
`HELM_DATA_DIR` to use another folder.

## Requirements

- Rust (installed with [rustup](https://rustup.rs); the toolchain is pinned in `rust-toolchain.toml`)
- macOS: Xcode with the Metal toolchain
- Node.js 18+ for agents that run through `npx` (Claude Code, Codex, Gemini CLI, Copilot)

Helm runs agents with your login-shell `PATH`, so agents installed for your
terminal are found even when Helm is started from Finder.

## Agents

**Agents** (⌘,, or the gear in the sidebar) lists the harnesses threads and
swarms can run, and what each will actually run. For every agent Helm tries
your own install first (a program on your `PATH`), then a build it downloads
and verifies, then the pinned `npx` or `uvx` package.

- **The ACP registry.** Helm keeps a copy of the
  [ACP agent registry](https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json)
  and checks it for updates in the background. Its pinned versions apply to the
  built-in agents, and **Add from the registry** puts any of its agents in your
  pickers. Binaries are downloaded only from https, checked against the
  registry's SHA-256, and kept under Helm's data folder; agents published
  without a checksum are listed but not installed. When the registry moves an
  agent to a new version, **Update** downloads it. `HELM_OFFLINE=1` skips the
  check.
- **Custom agents.** `harnesses.json` in Helm's data folder (**Open
  harnesses.json** creates it) adds any program that speaks ACP:

  ```json
  [
    { "id": "my-agent", "name": "My agent", "command": "my-agent", "args": ["--acp"] },
    { "id": "codex-acp", "env": { "OPENAI_API_KEY": "…" } },
    { "id": "kiro", "disabled": true }
  ]
  ```

  An entry with a `command` adds an agent, or replaces the one with that id;
  one with only `env` adds environment variables to an existing agent;
  `disabled` hides it.
- **Default and removal.** **Make default** picks the agent new threads start
  with; removing an agent only takes it out of the pickers, and threads that
  use it keep working.

Google Antigravity is published only as a binary: Helm downloads its pinned
build (about 100 MB) the first time you use it.

When an agent asks you to sign in over ACP (Antigravity and Gemini CLI do), the
thread shows a sign-in card and the rail lists it under "Needs you"; your
message is sent once you're signed in. Agents that sign in through their own CLI
say so in the thread (for example run `claude` and then `/login`, or
`codex login`).

## Running

```bash
cargo run -p helm-app -- /path/to/project
```

Without a path, Helm opens the current directory as a project. Every thread's
state shows in the sidebar, and permission requests from all threads collect in
the rail's "Needs you" queue, counted in the title bar. Pick the agent in
the composer before sending the first message. `HELM_HARNESS=<id>` sets the
default agent (`claude-acp`, `codex-acp`, `gemini`, `antigravity-acp`, `github-copilot-cli`,
`opencode`, `goose`, `cursor`, `kiro`, or `fake` for the scripted test agent).

| Shortcut | Action |
|---|---|
| ⌘N | New thread |
| ⌘O | Open project |
| ⌘W | Close thread |
| ⌘. | Stop the running turn |
| ⌘⇧[ / ⌘⇧] | Previous / next thread |
| ⌘B / ⌥⌘B | Toggle sidebar / rail |
| ⌘L | Focus the composer |
| ⌘K / ⌘P | Command palette |
| ⇧⌘N | New swarm |
| ⌘, | Agents |

## Development

```bash
cargo test --workspace
cargo clippy --workspace --all-targets
cargo clippy --workspace --all-targets --features helm-app/dev-tools
```

CI (`.github/workflows/ci.yml`) runs these on macOS, where the desktop app
builds, with warnings as errors. It also tests and lints every crate except
the app on Linux, and on Windows without blocking until Windows support lands
in Phase 6.

The workspace is split by responsibility:

| Crate | Role |
|---|---|
| `helm-core` | Domain model: normalized thread events, the transcript reducer, and swarm rules (task board, mail, loop guard, permission policy, MCP tool handlers). No I/O. |
| `helm-acp` | ACP client: spawns agents, speaks ACP v1, normalizes sessions into thread events. |
| `helm-harness` | Built-in agents, the ACP registry, custom agents (`harnesses.json`), launch resolution, verified binary installs, login-shell environment. |
| `helm-store` | SQLite store for projects, threads, swarms and their event logs. |
| `helm-git` | Git through the CLI: status, diffs, staging, commits, pushes, worktrees, files and search. |
| `helm-mcp` | Helm's swarm MCP server: the local-socket hub and the `helm mcp-bridge` pipe. |
| `helm-app` | The GPUI desktop app. |
| `helm-testkit` | A scripted fake ACP agent and end-to-end client tests. |

Build with `--features dev-tools` to drive the app from the environment, for
example to render the window offscreen after sending a prompt:

```bash
cargo build -p helm-app -p helm-testkit --features helm-app/dev-tools
HELM_HARNESS=fake HELM_DEV_PROMPT="edit the greeting" HELM_DEV_ALLOW=1 \
  HELM_DEV_SNAPSHOT=target/snapshots HELM_DEV_SNAPSHOT_AT=2500 HELM_DEV_QUIT_AFTER=3000 \
  ./target/debug/helm .
```

To watch a swarm of scripted agents work in a scratch repository (a lead with
two workers; add `HELM_DEV_SWARM_KIND=peers` for peers, and
`HELM_DEV_APPROVE_MERGES=1` to approve merges as they're asked for):

```bash
HELM_HARNESS=fake FAKE_ACP_WRITE=1 HELM_DEV_SWARM="Add a parser, with docs." \
  HELM_DEV_SWARM_AGENTS=2 ./target/debug/helm /path/to/a/scratch/repo
```

See `crates/helm-app/src/dev.rs` for all options.

## License

Apache-2.0. See [LICENSE](LICENSE).
