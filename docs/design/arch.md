# Architecture maps

How Helm keeps a repository's architecture, and the decisions agents make, with
the agents doing the recording. The README says how to use it.

## What it's for

You direct agents, but you don't dictate every choice. The Arch tab answers two
questions without reading transcripts: *how does this fit together now?* and
*what was decided that I didn't ask for?* It has to be true, and it has to be
short.

## Files

```
.helm/arch/arch.json              { "version": 1 }: the repository is tracked
.helm/arch/components/<id>.json   name, kind, summary, parent, paths, connections
.helm/arch/flows/<id>.json        title, steps
.helm/arch/diagrams/<id>.json     controls, values, nodes, edges, steps or a start, notes
.helm/arch/decisions/<id>.json    title, choice, why, alternatives, components, supersedes
```

- **In the repository**, at the top of the checkout, so a map belongs to a
  branch and is reviewed, merged and reverted with its code.
- **One item to a file**, always written the same way, so branches that touch
  different parts merge cleanly.
- **`arch.json` is the switch.** Helm writes nothing before the human asks for a
  map, and a checkout without that file has no tools for one. A newer version
  than this Helm knows is shown but not changed.
- **What's private stays out.** Which thread made a decision, and whether you've
  looked at it, are in `helm.db` (`arch_decisions`). Only decisions recorded
  through your Helm wait for you.

## Tools

| Tool | Does |
|---|---|
| `arch_read` | The whole map, briefly, or one component in full; and what needs fixing |
| `arch_update` | Adds, edits and removes components and flows; all of it is saved, or none |
| `arch_decide` | Records a choice the human didn't ask for |
| `arch_diagram` | Makes, replaces or removes an interactive diagram |

Every text has a limit (a summary is 140 characters, a decision's reason 240), a
level of the map holds 12 components, and a flow 10 steps. A call over a limit is
refused with everything that's wrong with it, so one more call can fix it. This
is what keeps the tab from filling with prose; the agent's instructions alone
don't.

Any thread in a tracked checkout gets the tools through `helm mcp-bridge`. The
token says which checkout, so an agent can't name another. They're allowed
without asking, in solo threads too, because they can write only these files:
ids can't contain a path, and nothing follows a link out of the repository.

## Diagrams

A diagram answers one question by letting you try it. An agent describes it as
data and Helm draws it, so it looks like the rest of the app, works on every
platform, and can be checked. The alternative was agents writing web pages, as
Claude artifacts are. Those can be anything, but they'd need a web view, would run
code that came with a repository, and would go stale without anyone knowing.

The pieces, which combine:

| Piece | For |
|---|---|
| Controls: a switch, a choice, a slider | What-ifs |
| `when` on a node, edge, step or note | What applies, for how things are set; the rest is dimmed |
| `values`, and `over` a slider | Numbers worked out live, and their chart |
| `steps` with `next` | A walk that plays, and branches by setting or by your choice |
| `start`, with edges as events | States you move between; an event can change the controls |
| `{formula}` in any text | Labels that say what's true now |

Conditions and numbers are written in a small language of their own
(`helm_core::arch::expr`): arithmetic, comparisons, and a few functions over the
diagram's own controls. It has no loops and reaches nothing outside.

**A diagram that doesn't work isn't saved.** `Program::new` checks every name and
type, then tries it with its controls set each way: every number has to be one,
every walk needs a beginning, and every step and state has to be reachable. A
control that changes nothing is refused too. The agent gets everything that's
wrong at once.

A node can be a component on the map. It takes its name from there, a click goes
there, and the component can't be removed while a diagram shows it.

The format is taught by `arch_read` with `guide: true`, so sessions that don't
make a diagram don't pay for it. The guide's examples are run by the tests.

`Run` is someone trying a diagram. It has no UI, so what a click does is tested
without one. Every box is laid out whether or not it applies, so nothing moves as
controls change.

## Keeping it true

- Agents are told to record as they work, when their session starts. The words
  are in `helm_core::arch::tools`: `BRIEFING`, with a line more for a swarm's
  lead or its other agents, and `INSTRUCTIONS`, a shorter version from the MCP
  server for agents that can't be given a system prompt.
- A turn that used an editing tool and recorded nothing gets a reminder
  (`REMINDER`) ahead of the next prompt. It isn't in the transcript. Edits made
  only by running commands aren't noticed.
- Changing a component names the diagrams that show it, so the agent looks at
  whether they still hold.
- When you overrule a decision, the agent records yours in its place
  (`supersedes`, `overruled`). It isn't counted for you to review: it's marked as
  your choice.
- Paths that no longer exist, links to things that are gone, and files with
  merge conflicts are listed for agents in `arch_read`, and for you as "to fix".

## Swarms

Each agent keeps the map in its own worktree, and it merges with the work. The
map never holds up the code:

- What a lead recorded is committed before a worker's branch is merged, since a
  merge needs a clean worktree.
- When the only conflicts are in `.helm/arch/`, the incoming version is kept and
  the result says which files. Any other conflict stops the merge as before.

Worktrees start from a commit, so a swarm started before the map is committed
doesn't have one.

## Drawing

`helm_core::arch` decides what shows and where, without any UI:

- `view` picks one level. Connections further in are drawn between the boxes you
  can see, and parts elsewhere that this level uses stand at its edge.
- `layout` puts boxes in rows with arrows pointing down, as many to a row as the
  rail is wide. Arrows that pass a row get a lane through it, so they never
  cross a box, and arrows to the same box share a lane. Without that, a real map
  of 12 parts and 20 connections was a tangle at the rail's default width. The
  same map always looks the same.

A level with more than ten arrows captions only those of the box you select.

## Not yet

The iPhone app doesn't show it, diagrams aren't derived from the code, and the
files aren't watched: the tab reads them again when it's shown, when a turn ends
and when an agent records something.
