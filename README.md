# Helm

Helm is a native desktop app for working with coding agents in chat threads, and
for running them as swarms. Each thread is bound to one agent session (Claude
Code, Codex, Gemini CLI, Google Antigravity, Copilot, opencode, goose, Cursor,
Kiro, or any agent
that speaks the [Agent Client Protocol](https://agentclientprotocol.com)). The
thread shows what the agent is doing: its reasoning, tool calls with their
inputs, outputs and diffs, plans, and permission requests.

Agents can also keep a map of your code as they work: its parts and how they
connect, interactive diagrams, and the decisions they made that you didn't ask
for. It shows in the [**Arch** tab](#architecture).

Helm 2 is a rewrite in Rust on [GPUI](https://gpui-kit.com). There is no web view,
JavaScript or HTML. The Go/Wails/React app it replaces is tagged
`legacy-go-v0.1.2`.

<p align="center">
  <img src="docs/screenshots/thread.png" alt="A Helm thread: the agent's reasoning, a proposed edit with its diff, the allowed permission request and the agent's plan, with the folder's uncommitted changes in the Changes tab on the right" width="1100" />
</p>

## Status

Pre-release (`0.2.4`), under active development.

| Phase | Scope | State |
|---|---|---|
| 0 | Rust workspace, GPUI window shell | Done |
| 1 | Chat threads over ACP: streaming replies, thinking, tool calls, diffs, plans, permissions, model/mode pickers | Done |
| 2 | Persistent threads and resume, ACP sign-in, the ACP agent registry with verified installs, custom agents | Done |
| 3 | Changes and Files inspector (stage, commit, push), command palette | Done |
| 4 | Swarms as a peer mesh with a shared task board (Helm MCP server) | Done |
| 5 | Orchestrator swarms: a lead thread that spawns, reviews and merges workers in git worktrees | Done |
| 6 | Packaging (a signed, notarized macOS app is done; Linux and Windows next), performance | In progress |
| 7 | Remote access: an iPhone app for the threads on your computer | In progress |

Threads are saved as you work and come back when Helm restarts. Sending a
message to a restored thread reconnects to the agent's own session when the
agent supports it (ACP `session/resume` or `session/load`); otherwise Helm
starts a new session and sends the agent the conversation.

Messages you send while an agent works wait over the message box, where you can
edit or remove them, and go together when it finishes. **Send now** gives them to
the agent in the middle of its turn: it reads them at its next step, without
stopping. ⌘⏎ does that with the message you're typing. Claude Code and Codex take
messages this way; with an agent that doesn't, there's **Interrupt**, which stops
the turn and sends them in its place. Stopping the agent keeps what was waiting
until you send it. An agent's slash command always gets a turn of its own.

Commands an agent shows in a thread have **Run** and **Copy**. **Run** opens
the rail on a terminal in that thread's folder and runs the command there, as
it's shown and only when you click.

Attach photos and files to a message with the paperclip, by dropping them on the
thread, or with ⌘V. A file stays where it is and the agent gets a link to it. An
image goes to the agent itself, scaled down if it's large and without a photo's
location, along with a link to your file, which still has it. An agent that
doesn't take images gets only the link, and the thread says so. Helm keeps its
copy of an image in its data folder until you delete the thread.

Right-click a thread in the sidebar to **Archive** or **Delete…** it; closing a
thread (⌘W) archives it too. Archiving stops its agent and moves it to the
project's **Archived** list at the bottom of the sidebar, where **Restore**
brings it back with its history. **Delete…** asks first, then removes the
thread and its history for good. (A swarm's threads are archived with the
swarm.)

Right-click a project for **New thread**, **New swarm…** and **Remove
project…**. Removing a project asks first, stops its agents, and deletes its
threads and swarms from Helm; the folder, its files, and any swarm worktrees
and branches stay on disk. Open the folder again to add it back.

## Swarms

A swarm is several agents working toward one goal, each in its own thread.
Start one with **New swarm** (⇧⌘N, or the people icon on a project): write the
goal, pick a mode, and choose each agent, its model and its reasoning level.
Helm gives each agent its own git worktree and branch when the project has a
commit.

- **Lead + workers.** A lead agent plans the goal as tasks, then starts a
  worker for each with `worker_spawn` (up to a limit you set, with the rest
  queued). Workers run on the lead's agent with its default model and
  reasoning level, or, if you tick **Choose what workers run on**, on the
  agent, model and reasoning level you pick there. Either way the lead can
  pass `worker_spawn` another `harness`, `model` or `reasoning` for a worker;
  `harness_list` tells it each harness's models and reasoning levels. Each
  worker branches from the lead's integration branch. When a worker finishes, its task goes to review
  and the lead is told; it reviews with `worker_diff`, then merges with
  `worker_merge` or sends the work back with `worker_request_changes`. By default you approve each merge
  from **Waiting on you**. When everything is merged the lead calls
  `swarm_finish`, and you can **Merge into** your branch and **Remove
  worktrees** from the swarm's Agents tab.
- **Peers.** Equal agents share the board: the first plans it, and the others
  are told when tasks are ready to claim. When the board is done, **Finish**
  the swarm, then **Combine branches**: Helm merges each peer's branch into
  the swarm's integration branch, committing anything a peer left
  uncommitted. A peer whose branch conflicts is undone and named, with the
  files; resolve it in the integration worktree and combine again. Then
  **Merge into** your branch.

The model and reasoning pickers list what each agent offered when it last
started, as a new thread's composer does; Helm starts an agent once to learn
them if it hasn't run before. The reasoning picker appears only for agents
that offer a reasoning level (Claude Code's effort, for example). An agent
left on its defaults starts on whatever it picks itself. The Agents tab shows
each agent's model and reasoning level.

**Finish** (any swarm) stops its agents and starts nothing new. **Merge into**
only merges into the branch the swarm started from, and says so if your
checkout is elsewhere. **Archive** hides a finished swarm and its threads,
keeping their history; **Remove worktrees** deletes the agents' worktrees and
keeps their branches. Right-click a swarm in the sidebar to **Archive** or
**Delete…** it: deleting asks first, stops its agents and removes the swarm
and its agents' conversations from Helm for good; its worktrees and branches
stay on disk.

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
  thread and under **Waiting on you**, along with merge approvals and
  messages agents write to you.
- **Outcomes come to the lead.** A worker that finishes, stops without
  finishing, or fails sends the lead a message; the lead never polls. Before a
  merge, Helm commits anything the worker left uncommitted. A merge asked for
  while the worker is still finishing its turn runs when the turn ends, and
  the lead is told how it went; a swarm's merges run one at a time.
- **Loop guard.** A swarm pauses itself if two agents keep messaging while no
  task moves, or if Helm starts too many turns on its own. Swarms also come
  back paused after a restart; **Resume** reminds agents of the tasks they hold.

A swarm thread's rail opens on **Agents** and **Tasks** tabs, which show each agent's state and the board;
you can message one agent or the whole swarm from there.

![A lead with two workers: both workers finished, the lead asked to merge their work, and the merges wait for your approval](docs/screenshots/swarm-lead.png)

Helm keeps its data in `helm.db` under `~/Library/Application Support/helm/`
on macOS (`~/.config/helm/` on Linux, `%AppData%\helm\` on Windows). Set
`HELM_DATA_DIR` to use another folder.

Logs are in that folder's `logs/`, which **Help → Reveal Logs in Finder**
opens: Helm's own in `helm.log`, and each thread's agent's stderr in
`agents/<thread id>.log`. Both are capped in size, and old ones are deleted.
Helm doesn't log prompts, replies, API keys or environment values (an agent's
log holds whatever that agent printed), so they're the thing to attach to a
bug report. `HELM_LOG` sets what Helm logs, as a `tracing` filter
(`HELM_LOG=helm=debug`).

## Remote access

Pick up your threads on an iPhone while the work stays on your computer. The
phone connects straight to Helm, from anywhere, without an account or a cloud
environment: your code, agents and keys don't move.

From the phone you can:

- follow and answer threads
- approve what agents ask for, and merges
- start threads and swarms
- review, commit and push changes

To pair a phone, open **Agents and settings → Remote access** and turn it on.
Choose **Pair an iPhone…**, scan the code with Helm on the iPhone, and confirm
that both show the same number.

- **Off until you turn it on.** Only paired phones get an answer. **Remove**
  cuts one off at once.
- **Face ID to approve.** Allowing, merging, committing, pushing and starting
  a swarm are signed with keys in the phone's Secure Enclave. If what you
  reviewed changes before you approve it, Helm asks again.
- **Encrypted end to end**, with post-quantum key exchange. When there's no
  direct path, packets go through a public relay that can't read them. You can
  use your own relay, or allow your own network only.
- **Helm has to be running.** While remote access is on, closing the window
  keeps Helm open and the computer stays awake. A laptop with its lid closed
  still sleeps.

The iPhone app isn't available yet, and there are no push notifications. [How
it works and what it protects against](docs/design/remote.md) has the details.

## Requirements

- Rust (installed with [rustup](https://rustup.rs); the toolchain is pinned in `rust-toolchain.toml`)
- macOS: Xcode with the Metal toolchain
- Node.js 18+ for agents that run through `npx` (Claude Code, Codex, Gemini CLI, Copilot)

Helm runs agents with your login-shell `PATH`, so agents installed for your
terminal are found even when Helm is started from Finder.

## Agents

**Agents** (⌘,, or **Agents and settings** at the bottom of the sidebar) lists the harnesses threads and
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
- **Your own Claude Code.** Helm reaches Claude Code through an adapter that
  brings its own copy, and npm can be set to hold back new releases
  (`min-release-age`). When the `claude` on your PATH is newer, and one the
  adapter works with, Helm uses that, so new models show up as soon as it has
  them. The agent's card says which version runs. To choose one yourself, set
  `CLAUDE_CODE_EXECUTABLE` in the agent's `env`.
- **Default and removal.** **Make default** picks the agent new threads start
  with; removing an agent only takes it out of the pickers, and threads that
  use it keep working.

Google Antigravity is published only as a binary: Helm downloads its pinned
build (about 100 MB) the first time you use it.

### Signing in

You sign in without leaving Helm. When an agent needs you to sign in, the
thread shows a sign-in card and it's listed under **Waiting on you**. Once
you're signed in, Helm sends your message again. The card offers whichever
of these the agent supports:

- **The agent's own sign-in** over ACP (Antigravity and Gemini CLI offer one).
- **Sign in with `<command>`**: runs the agent's login command (`claude`, then
  `/login`; `codex login`; `gemini`; `copilot`; `opencode auth login`; …) in
  a terminal sheet inside Helm. Links it prints show up as buttons, ⌘V pastes
  a code, and closing the sheet tries again. Helm offers this only when the
  command is installed.
- **Use an API key**: the key goes into the operating system's credential
  store (the macOS Keychain), never into Helm's database or files, and Helm
  passes it to the agent as an environment variable (`ANTHROPIC_API_KEY`,
  `OPENAI_API_KEY`, `GEMINI_API_KEY`, …) each time it starts. When the agent
  asks to sign in and offers a sign-in by API key, Helm uses the saved key
  without asking.

**Settings → Agents** has the same **Sign in** and **Add API key** buttons for
each agent, and **Remove** forgets a saved key. An agent that can sign out
over ACP, such as Antigravity, also gets a **Sign out** button there once Helm
has started it at least once: use it to sign in again, say with another
account. Its idle threads stop, and the next message asks you to sign in. In `harnesses.json`, `login`
sets an agent's login command and `api_key_env` sets the variable for its key:

```json
[{ "id": "my-agent", "command": "my-agent", "login": ["my-agent", "login"], "api_key_env": "MY_AGENT_KEY" }]
```

### Xcode's tools

On a Mac with Xcode 26.3 or later, an agent working in a folder with an Xcode
project, a workspace or a `Package.swift` (at the top or one folder down) also
gets Xcode's own tools: building, testing, build logs, SwiftUI previews and
documentation. Helm adds Xcode's tool server (`xcrun mcpbridge`) to the agent's
session, so this works with any agent. Xcode asks you to allow each agent the
first time it connects. The tools act on the project open in Xcode, so swarm
agents working in their own git worktrees don't get them. **Agents and
settings → Tools** turns it off for agents started afterwards.

## Running

```bash
cargo run -p helm-app -- /path/to/project
```

Without a path, Helm opens the current directory as a project. Every thread's
state shows in the sidebar: each thread has its agent's lettered tile, with a
dot while it runs (blue), needs you (amber), finished unread (clay) or failed
(red). Permission requests from all threads, sign-ins and merge approvals
collect in the **Waiting on you** tab, which the item at the top of the sidebar
opens and counts. While Helm is in the background, a notification tells you
when a thread finishes, fails or asks for approval (in a swarm: the lead, and
any agent's approvals; a burst becomes one notification), clicking it opens
the thread, and the Dock icon counts the threads waiting on an approval.
**Agents and settings → Notifications** turns both off. Notifications need the
app bundle; run with `cargo run`, only the Dock count shows. Pick the
agent from the tile under the composer. You can switch agents in the middle of a
thread too (when it isn't mid-turn): the new agent gets the conversation with
your next message, is told the folder already has the earlier agent's changes,
and carries on. That's every message in full, what commands and connected
tools returned, the changes made and the plan, as much as fits in a quarter of
the agent's context; when it doesn't, the oldest goes first. Switching only the
model keeps the agent's own session, so nothing has to be sent. The model and the agent's
other settings can be chosen before the first message too: Helm remembers what
each agent offered when it last started a session (the first time, it starts
the agent once just to ask), and the agent itself starts with your first
message. The
composer starts as one line and grows with the text, up to ten lines. The agent,
its model and its settings have a row of their own underneath.

Type `/` at the start of a message for the agent's slash commands, and `@` for
the project's files. The menu lists what the agent offers to apps like Helm;
some commands only work in the agent's own terminal. An agent lists them once it
runs, so until then Helm shows what it offered last time, in this folder if it
ran here before.

The rail on the right (⌥⌘B) is a row of tabs you open with **+** and close
with ×: **Changes** (the folder's diffs), **Arch** (its
[architecture](#architecture)), **Files** (its tree), a
**Terminal** (a login shell in the folder; open as many as you like), single
files (from Files or the palette's `/` search; Markdown files show rendered,
and **Source** shows the text), **Thread details**, on a Mac
with Xcode the **Simulator**, and for a swarm, **Agents** and **Tasks**. Each
project folder and worktree keeps its own tabs, so switching threads brings
back that folder's tabs and its terminals keep running. Drag the rail's left
edge to make it wider or narrower (double-click the edge to put it back); Helm
remembers the width. `HELM_HARNESS=<id>` sets the default agent (`claude-acp`,
`codex-acp`, `gemini`, `antigravity-acp`, `github-copilot-cli`, `opencode`,
`goose`, `cursor`, `kiro`, or `fake` for the scripted test agent).

### Architecture

Agents write most of the code, so the shape of the system, and the choices they
make along the way, are easy to lose. The **Arch** tab keeps both, recorded by
the agents as they work:

- **A map** of the repository's parts and how they connect. Drag or scroll to
  move, pinch or ⌘-scroll to zoom, click a part for what it does and its files,
  and double-click it to go inside. The button at the top right gives the tab the
  whole window, with the details beside the map or diagram; Esc puts it back.
- **Flows**, such as "Send a prompt", that light up on the map a step at a time,
  or play by themselves.
- **Diagrams** to try things in. Flip a switch, pick an option or drag a slider
  and see what changes; take one branch or the other as it plays; move a thread
  from state to state by its events; read a number off its chart. Ask an agent
  how something behaves (**Ask for a diagram…** starts the message), and it can
  answer with one.
- **Decisions** agents made that you didn't ask for. New ones are counted on
  the tab. **Looks good** clears one; **Push back** puts it in the composer of
  the thread that made it, so you can say what to change, and your choice is
  recorded in its place. Agents don't wait.

**Map this repository** starts a thread that reads the code and draws the first
map. Until you click it, Helm writes nothing. The map is small JSON files in
`.helm/arch/`, committed with your code, so every branch and worktree has the
map of what's in it, and teammates get it too. What you've looked at stays in
Helm's own data.

Agents write through four of Helm's tools (`arch_read`, `arch_update`,
`arch_decide` and `arch_diagram`), which refuse anything too long to take in at a
glance and can change only `.helm/arch/`, so Helm allows them without asking.
Diagrams are data that Helm draws: there's still no web view, and nothing an
agent writes is run as code. When a turn
changes files and records nothing, Helm reminds the agent along with your next
message. A swarm keeps the map if it's committed when the swarm starts. **Agents
and settings → Tools** turns all of this off for agents started afterwards.
[How it works](docs/design/arch.md) has the details.

### The iOS Simulator

On a Mac with Xcode, the **Simulator** tab shows an iOS Simulator right next
to the thread, so you can watch the app an agent is building without leaving
Helm. Pick a simulated iPhone or iPad from the header and start it there.

![A thread beside the Simulator tab, which shows a closed iPhone Duo live in a device frame, its hinge side straight, with a picker for its outer and inner screens](docs/screenshots/simulator.png)

- **Live.** The screen comes straight from Xcode's simulator frameworks, every
  frame, while the tab shows. If they can't be used, the tab falls back to
  screenshots a few times a second.
- **In a frame.** The screen sits in a simple device frame shaped like the
  screen itself, from Xcode's description of the device: a phone's rounded
  corners, an iPad's smaller ones. When the device turns (an iPad in
  landscape, a foldable opened flat), the picture turns with it.
- **Hands-on.** Click to tap and drag to swipe. Once you've clicked the screen,
  typing (and ⌘V) goes to the simulator, and the header has Home and Lock
  buttons.
- **Foldables.** The iPhone Duo shows its outer screen while closed, with its
  straight hinge side, and its wide inner screen once opened. The tab follows
  whichever screen is lit, and the header lets you pick one. Helm can't tap
  the inner screen yet.
- **One simulator.** There's one Simulator for the app; every folder's tab
  shows it, and it stops watching the device while no tab is in view.

Agents in an Xcode project also get [Xcode's own tools](#xcodes-tools), so they
can build and test the app you're watching.

| Shortcut | Action |
|---|---|
| ⌘N | New thread |
| ⌘O | Open project |
| ⌘W | Close (archive) the thread |
| ⌘⏎ | Send the message into the running turn |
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
| `helm-core` | Domain model: normalized thread events, the transcript reducer, swarm rules (task board, mail, loop guard, permission policy, MCP tool handlers), and the architecture map, its diagrams and the tools agents keep them with. No I/O. |
| `helm-acp` | ACP client: spawns agents, speaks ACP v1, normalizes sessions into thread events. |
| `helm-harness` | Built-in agents, the ACP registry, custom agents (`harnesses.json`), launch resolution, verified binary installs, login-shell environment. |
| `helm-store` | SQLite store for projects, threads, swarms and their event logs. |
| `helm-git` | Git through the CLI: status, diffs, staging, commits, pushes, worktrees, files and search. |
| `helm-arch` | Reads and writes a repository's architecture in `.helm/arch/`. |
| `helm-mcp` | Helm's MCP server, for agents in swarms and in repositories with an architecture map: the local-socket hub and the `helm mcp-bridge` pipe. |
| `helm-sim` | Xcode: the iOS Simulator (devices, live screen and input) and Xcode's tool server for agents. |
| `helm-remote-proto` | Remote access: the messages between a phone and the computer. No I/O. |
| `helm-remote` | Remote access: connections, pairing and signature checks, for both sides. |
| `helm-remote-client` | Remote access: the iPhone app's core, with Swift bindings. |
| `helm-app` | The GPUI desktop app. |
| `helm-testkit` | A scripted fake ACP agent, end-to-end client tests, and `helm-remote-cli`, a phone for scripts. |

Build with `--features dev-tools` to drive the app from the environment, for
example to render the window offscreen after sending a prompt:

```bash
cargo build -p helm-app -p helm-testkit --features helm-app/dev-tools
HELM_HARNESS=fake HELM_DEV_PROMPT="edit the greeting" HELM_DEV_ALLOW=1 \
  HELM_DEV_SNAPSHOT=target/snapshots HELM_DEV_SNAPSHOT_AT=2500 HELM_DEV_QUIT_AFTER=3000 \
  ./target/debug/helm .
```

To watch a swarm of scripted agents work in a scratch repository (a lead with
two workers; add `HELM_DEV_SWARM_KIND=peers` for peers,
`HELM_DEV_APPROVE_MERGES=1` to approve merges as they're asked for,
`FAKE_ACP_OPTIONS=full` for the fake agent to offer a reasoning level, and
`FAKE_ACP_WORKER_MODEL=smart` or `FAKE_ACP_WORKER_REASONING=low` for the lead
to start its second worker on them):

```bash
HELM_HARNESS=fake FAKE_ACP_WRITE=1 HELM_DEV_SWARM="Add a parser, with docs." \
  HELM_DEV_SWARM_AGENTS=2 ./target/debug/helm /path/to/a/scratch/repo
```

To try remote access without a phone, let a development build write a pairing
code to a file, and drive it with `helm-remote-cli`. `HELM_DATA_DIR` and
`HELM_SECRETS_IN_MEMORY` keep it away from your own threads and Keychain:

```bash
HELM_HARNESS=fake HELM_DATA_DIR=target/remote HELM_SECRETS_IN_MEMORY=1 \
  HELM_DEV_REMOTE=target/remote-code ./target/debug/helm /path/to/a/scratch/repo
```

```bash
printf 'new Fix it\nwait ask\nallow\nwait quiet\nshow\n' | ./target/debug/helm-remote-cli target/remote-code
```

See `crates/helm-app/src/dev.rs` for all options.

## License

Apache-2.0. See [LICENSE](LICENSE).
