# Delegate

How Helm learns the way you decide, from choices you've already made, and decides for
you when you delegate. The README says how to use it.

In the code and in the runs' own instructions, what decides is called the CTO, as it
was at first (`cto` modules, `cto_*` tools, `By::Cto`). People and the agents on a
board never see that name.

## The idea

A long chat with a model that "knows you" can't be looked at, corrected or trusted.
So what was learned is kept as records you can read, each with the moments it
came from, and models get only two jobs: turning moments into records, and
answering one question from them. What counts as a record, or as an answer, is
decided by plain rules.

```
past sessions ─▶ moments ─▶ records and links ─▶ an answer, or "ask them"
              no model    a model, checked      a model, checked
```

## Parts

| Where | What |
|---|---|
| `helm-history` | Finds moments in sessions, and takes out secrets. No model |
| `helm_core::cto` | Records, links, the rules for both, the tools and prompts, the check, what the log says |
| `helm-store/src/cto.rs` | Saves it all in `helm.db` and searches it |
| `helm-app/src/cto.rs` | Runs the agents that learn, are tried and decide |
| `helm-app/src/cto_view.rs`, `ruling_view.rs` | The page, and its rulings there and on the board |

## Moments

A moment is a place where you decided something: an option picked (with the ones
passed over), a plan approved or sent back, a message typed, a decision overruled
in the Arch tab. Each keeps what it answers, cut short.

- **Who wrote a message** comes from the session's own marks, not from guessing.
  Text the apps add, pastes, summaries, commands and "continue" are left out.
- **Not from agents talking to each other.** Subagents, swarms, board issues and
  Delegate's own runs are passed over, and so is anything in a temporary folder.
- **Sessions Helm started** are read from Helm, not a second time from the agent.
- **Secrets go before the text is cut short,** since half a key no longer looks
  like one. It goes by what things look like, so it isn't perfect.
- **Files are read a line at a time,** four at once, and only when their size or
  date changed.

A project is the repository a session's folder is in. A worktree counts as the
repository it was made from.

## Records and links

| Record | |
|---|---|
| Decision | What was chosen once. Holds in its own project |
| Principle | How you like things done. Holds everywhere |

Links are *follows from*, *replaces*, *conflicts with* and *similar to*. Topics
aren't records: they're words that records share.

`Knowledge` keeps these rules, whatever a model says:

- A record needs evidence, from the moments that run was given.
- A decision belongs to one project, and links only to records that hold there.
- Newer replaces older. The other way round is a conflict.
- What you wrote is never replaced by a model.
- Projects are learned from side by side, so a run is told, before its record
  counts, of any on the same subject that others made since it last looked. One that
  says nearly the same as another is sent back.
- A removed record's number isn't used again, and its moments aren't learned from
  twice.

Conflicts are yours to settle: one, the other, or both in their own case.

## Runs

Each run is a short session of the agent you chose, off the record: its thread
isn't saved. It works in an empty folder, in the agent's reading mode ("Read-only"
in Codex, "Manual" in Claude Code), and Helm refuses whatever it asks for besides
its own tools. An agent can still do what its mode allows without asking, such as
reading files.

Up to three run at once. One learns from at most 40 moments of one project, so what
came later is always learned later. A run that fails is tried once more; if that
fails too, everything stops and says why.

Cases from the boards have three runs of their own, and don't wait for learning. One
that reviews works in the issue's folder and may read there. A case that fails, or
takes more than four minutes (15 for a review), goes to the human.

## Deciding

A run gets how the human likes things done, what they chose in the project, and the
issue. It can look up more. It ends with one tool: `cto_answer`, `cto_command` or
`cto_review`. A model proposes; `ruling`, `on_command` and `on_review` decide
whether that counts.

| | Goes to the human when |
|---|---|
| Question | No record that holds is named, or two of them conflict. It's hard to undo, by the agent's word or the run's. It's about money, publishing, security, deleting data or dropping something, by its words (`off_limits`) or the run's |
| Command | It reaches out of the folder or can't be undone, by the run's word. Helm's own rules come first: what they keep for the human never gets here |
| Review | It was sent back three times, or the run says so |

What it would have picked goes along as a guess.

**What agents hear.** `say` is a reason written for them. If it names another
project or a record, it's left out (`for_agent`).

**The log** (`cto/log.rs`, `decision_log`) is what stays. A ruling is changed when
it's overruled and goes when Delegate forgets; an entry is written once, and a trigger
refuses to change it. It holds copies: the ruling, the records it rests on as they
were, the agent with its model and what that model's name stood for, and the branch's
last commit. For finished work it also has the hash of all files that were looked at.
Overruling is an entry of its own, and so is a board going on or off Delegate or Auto
(`log_switches`), which says who was deciding at any time. A verdict that came too
late to count isn't in it.

The human's own words are in `decision_log_quotes`, by moment. Leaving a project out
or forgetting everything deletes those and leaves the entries. Only **Clear log**
deletes entries, all of them. There's no page for the log yet.

**Rulings** are kept with why and the records behind them. What the human answers,
overrules or sends back is a moment. Answers are plain enough to be records as they
are (`told`), so the next question like it has a precedent at once. An overruled
answer is one in the human's own words, which no model replaces.

With Delegate off the human is asked right away, and sees what they'd likely pick
when that's there.

## The check

The newest fifth of your answered questions is held back, at most 30. What came
before them is learned first. Then each question is put to a run of its own, which
can look things up as it will when it decides for real, and has to follow the same
rules (`ruling`). Only then is the rest learned.

So nothing it's tried on, or that came after, is in what it knew.

The score is shown beside what "always take the first option" would have got.
Agents put what they recommend first, so that's what it has to beat.

**Check again** asks the same questions once more, say of another model. By then
the answers have been learned from, so it gets `as_of`: records from moments before
the first of those questions, and nothing the human wrote since.

## Limits

- **Search is by words.** `porter` stemming finds "tested" for "tests", not
  "verified". The runs are told to try more than one way.
- **Your sessions keep growing.** The agents delete their old ones after a while.
  Moments already found stay.
- **The check stays with the same questions.** Newer answers are learned from, not
  held back. Starting over makes another check possible.
- **`off_limits` goes by words,** so it takes too much ("published" in a harmless
  question) and could miss one that's put differently. The run is asked to say, too.
