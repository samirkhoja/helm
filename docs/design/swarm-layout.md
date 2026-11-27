# Swarm layout

The layout Helm uses for swarms (Phases 4 and 5), chosen on 2026-11-26 from a
design exploration of five options: nested threads, lanes, a task board, focus
with an activity rail, and a timeline. The chosen direction combines **nested
threads** with a **"Needs you" rail**. Lanes, Board and Timeline stay as
alternative views of the same swarm.

The design canvas is private to its owner; its frames "Chosen · lead in focus"
and "Chosen · worker in focus" show this layout.

## Principles

1. **A swarm is a thread with sub-threads.** Every agent in a swarm (the lead
   and each worker) is a full thread: it can be opened, messaged, stopped and
   resumed like a solo thread, and renders with the same transcript items.
2. **What needs you rises to the top.** Permission requests and merge approvals
   show in the agent's own thread, in its parent's worker card, and in one
   queue in the rail. Answering in any of those places resolves it everywhere.
3. **One status vocabulary.** A state is always an icon, a word and a color,
   never color alone, and every view uses the same set.
4. **You always know who you're talking to.** The composer names its recipient.

## Window

| Area | Contents |
|---|---|
| Title bar | Breadcrumb (project / swarm / agent) · view switch: Thread, Lanes, Board, Timeline · "N waiting on you" pill (hidden at 0; opens the rail's queue) · sidebar and rail toggles |
| Sidebar | Project → swarm parent row (title, progress bar split by task state, "x of y tasks done · n need you") → nested sub-thread rows: lead first, then workers by handle. Solo threads stay at project level. |
| Center | The focused thread, lead or worker, in the standard thread view |
| Rail | "Needs you" queue pinned on top, then tabs: **Agents**, **Tasks**, **Changes** |

### Center: lead in focus

- Worker **sub-thread cards** inline, one per active worker: state, task, latest
  activity, diffstat. A pending approval is answerable on the card.
- Completion, idle and failure pushes from workers render as **Incoming** cards
  (turns with `TurnOrigin::Messages`), not as user bubbles.
- Composer defaults to **To: lead**; `@handle` in the text switches recipient.

### Center: worker in focus

- Header has a **← lead** link back to the parent.
- The first item is the **Brief from lead**; messages from other agents render
  as Incoming cards.
- Composer defaults to **To: <worker>**, with the lead copied (a swarm setting).

### Rail

- **Needs you**: permission requests that the swarm's policy didn't decide
  automatically, plus merge approvals. Oldest first, each with its age, the
  asking agent, a primary action and an "Open" or "View diff" action.
- **Agents**: one card per other agent (state, one-line latest activity, latest
  tool call or command), then the log of messages between agents.
- **Tasks**: the swarm's tasks (id, title, owner, state) and its rules: worker
  limit, merge policy, which actions are auto-allowed.
- **Changes**: the Phase 3 git inspector for the focused thread's worktree.

## States

Colors come from the app's warm "Helm Ember" palette (`crates/helm-app/src/theme.rs`),
named by meaning rather than hue.

| State | Icon | Word | Color |
|---|---|---|---|
| Coordinating (lead) | users | Coordinating | running, dusty blue `#8fa9c4` |
| Running | spinner | Running · elapsed | running, dusty blue `#8fa9c4` |
| Needs approval | shield | Needs approval | attention, ochre `#d6a85c` |
| In review | eye | In review | review, muted lavender `#b3a6cf` |
| Queued | clock | Queued · after T*n* | subtle, warm gray `#9a9488` |
| Done | circle check | Done · merged | success, sage `#9bb68a` |
| Failed | circle x | Failed, with Restart | danger, terracotta `#d68a78` |

Icons are 16 px in lists, cards and toolbars.

## Recipients

The composer's **To:** chip offers the lead, any worker, **Everyone in the
swarm** (broadcast) and **Note on the board** (starts no turn). Messages are
delivered by the Mailroom: queued while the recipient is busy, starting its
next turn when it is idle. They are never typed into a running turn.

## What the runtime must provide

- A swarm snapshot from `SwarmCoordinator`: title, goal, kind, state, limits,
  merge policy; agents with thread id, handle, role, harness, model, state,
  current task, latest activity and diffstat; tasks with number, title, state,
  owner and dependencies; the message log; the approvals queue.
- `ThreadStatus` gains the swarm states above (queued, in review, done).
- One `ApprovalsQueue` entity owns pending permissions and merge approvals, so
  the card, the thread and the rail all act on the same request.
