# The board

How Helm has agents work through a project's issues without anyone watching. The
README says how to use it.

## What it's for

A swarm is made for one goal, and a lead decides what happens. A board stays, and
you decide what happens by what you put on it. So the board itself is plain rules:
which issue is next, who has it, when to stop trying. Models do the work.

## Parts

| Where | What |
|---|---|
| `helm_core::board` | The board: every rule, without any I/O |
| `helm_core::board::commands` | What an agent may run without asking |
| `helm-app/src/boards.rs` | Runs it: prompts, turns, tools, branches, merges |
| `helm-app/src/workspace/board.rs` | An issue's worktree and thread, and the board in the window |
| `helm-app/src/board_view.rs` | The page |
| `helm.db`, `boards` | One JSON document per project |

`Board` wraps the swarm's `TaskBoard` for numbers, dependencies, notes and who
holds what, and adds what each issue needs besides: its thread, branch, questions
and tries. Changes return `BoardEffect`s, which `Boards` carries out.

## An issue's way

```
To do ─▶ Working ─▶ Updating ─▶ Review ─▶ Merging ─▶ Done
            │ ▲          ├─ conflicts ─▶ back to its agent
            │ │          └─ with Delegate on, reviewed first ─▶ Review, or back
            ▼ │
       Asking, Stuck
```

- **Seats** are places, not processes. An issue holds one only while its agent is
  at work. One that waits for an answer gives it up, and goes on ahead of issues
  that haven't started.
- **An issue can say what it runs on** (`Work::agent`: harness, model, reasoning
  level). `fill` puts that in place of the seat's own, so any free seat takes it, the
  order and the limits stay as they are, and nothing waits for a certain seat. Only
  you choose it, not agents, and only until the issue starts (`set_agent`): from then
  on its session is on that harness, and the model is changed in its thread. An issue
  that follows up a merged one has the same.
- **An issue waits for others until they're closed**, merged or cancelled: one that
  was cancelled never will be merged. So cancelling can start what waited for it, and
  its button says which those are. The brief says that the work isn't there. What an
  issue waits for can change until it starts (`set_deps`), but not in a circle.
- **An agent goes on in its own session**, whichever seat is free, so it keeps
  what it knows.
- **`issue_ask` holds its call open for 45 seconds**, since agents give up on a
  tool after a minute. A later answer is sent into the turn if the agent takes
  messages while it works, else as its next prompt.
- **A turn that ends without a word** gets a reminder, twice, then it's yours.
- **You can talk to an agent** whose issue is parked. It's then yours, in no seat,
  until it finishes or you let it go on.

## Merging

`Updating` commits what's left in the worktree and merges your branch into the
issue's. What you look at is identified by git's own hashes, and the merge takes
exactly that commit into your checkout: not into another branch, not over
uncommitted changes, and not if the work changed since.

## Commands

`judge` reads a command the way a shell would: quotes, `&&`, `|`, `;`. What it
can't read in full (substitutions, variables, redirects to files, jobs in the
background) is the human's to allow. Then every part is checked: first against
what's always the human's, then against the project's list. `bash -lc "…"`, which
Codex wraps everything in, is read for what's inside.

All of this only counts if the agent asks. By default, Claude Code's `auto` and
Codex's `agent` mode decide by themselves, and not one command reaches Helm. So
when an issue's agent is ready, Helm sets the mode in which it asks
(`asking_mode`) and gives it nothing to do until the agent has confirmed that. If
it refuses, it isn't used. In `workspace-write`, Codex runs what fits in its own
sandbox and asks about the rest.

It decides what is asked. It isn't a sandbox itself.

An issue from GitHub is written by anyone. Its text is marked as a report, not
instructions, in a block it can't end, and web pages are asked about, as that's
how something an agent has read could leave.

All of this is about what an agent asks. In which mode it works, and so what it asks
about, is the board's `auto`: `asking_mode` or `auto_mode`. A mode is told by its
name and another that its agent has, since names alone mislead (goose's `auto` asks
about nothing). An agent that won't go on Auto, as with some models, asks first. When
the list, the mode or Delegate changes, `reconsider` looks again at what waits.

An agent may look in its own notes about the project (`notes_of`): Claude Code does
that at the start of nearly every issue.

A command Helm can't read in full is the human's to allow. With Delegate on nobody
may be there, so its agent is told to put it more plainly, three times at most
(`plainer`): refusing can do no harm.

## Delegate

In the code, what decides for the human is called the CTO, as it was at first.

`BoardEffect::NeedsHuman` means that something waits. With Delegate on, here and in
the board's settings, `Boards::refer` has it decided for the human if it may be, and
tells them once it's theirs. [How that works](delegate.md) has the rest.

- A question carries a `Consult`: whether it's being decided now, and if it was left
  to the human, why and what they'd likely pick. They can answer at any time, which
  ends it.
- Finished work is in `Checking` while it's reviewed. A verdict counts only if git's
  hashes are the ones that were looked at; otherwise it's reviewed again.
- `overrule` reaches the agent wherever the issue is: into its turn, with its next
  prompt, by taking finished work back, or as a new issue when it's merged.
- This happens 20 times at most for one issue (`MAX_CASES`).

## Not yet

Opening pull requests and writing to GitHub. From the iPhone app, a board's daily
limit and bringing issues in from GitHub.
