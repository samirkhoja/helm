//! The boards and Delegate, for a paired phone.
//!
//! As in [`super::remote`], a phone does what the human can do here, through
//! the same calls. What lets agents go on without them comes as a signed
//! [`Action`]; the way back doesn't have to be.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash as _, Hasher as _};

use helm_core::board::{AgentPick, Board, Column, Place, Seat, Source, Stage, Work};
use helm_core::cto::{Decided, Knowledge, Matter, Record, Ruled};
use helm_core::swarm::{Task as Issue, TaskStatus, WorkSnapshot};
use helm_remote_proto::{
    self as proto, Action, AgentChoice, BoardInfo, DelegateInfo, ErrorCode, HistoryLine,
    IssueColumn, IssueDetail, IssueInfo, IssueStep, IssueTone, LookedInfo, OptionInfo,
    QuestionInfo, RecordDetail, RecordInfo, RecordRef, RemoteError, Request, Response, RulingAbout,
    RulingChange, RulingInfo, ScoreInfo, SeatInfo, SeatPick, Settled, Switch,
};

use super::remote::{Reply, done, git_error, invalid, review, review_diff, stale};
use super::*;
use crate::boards::{self, Tone};
use crate::cto::{Stage as Learning, Willing, name_of};
use crate::swarms::is_work;

/// Merged issues a board's list has; the rest are a count.
const DONE_SENT: usize = 20;
/// Decisions, records and pieces of evidence sent at once.
const MAX_RULINGS: usize = 100;
const MAX_RECORDS: usize = 200;
const MAX_EVIDENCE: usize = 8;
/// The longest text of an issue or a decision that's sent whole.
const MAX_TEXT: usize = 32 * 1024;
/// The longest line in a list.
const MAX_LINE: usize = 300;

fn clip(text: &str) -> String {
    proto::clip(text, MAX_TEXT)
}

fn no_board() -> RemoteError {
    RemoteError::gone("That board")
}

fn no_issue() -> RemoteError {
    RemoteError::gone("That issue")
}

/// What a board or Delegate says no with.
fn refused(why: String) -> RemoteError {
    RemoteError::new(ErrorCode::Stale, why)
}

fn tone(tone: Tone) -> IssueTone {
    match tone {
        Tone::Quiet => IssueTone::Quiet,
        Tone::Busy => IssueTone::Working,
        Tone::Waits | Tone::Trouble => IssueTone::NeedsYou,
        Tone::ToMerge => IssueTone::ToMerge,
    }
}

/// A number for all there is about an issue: another one once any of it
/// changed.
fn version(issue: &Issue, work: &Work, rulings: &[&Ruled]) -> u64 {
    let mut hasher = DefaultHasher::new();
    // Read back never, so how it's written doesn't matter.
    for part in [
        serde_json::to_vec(issue),
        serde_json::to_vec(work),
        serde_json::to_vec(rulings),
    ] {
        part.unwrap_or_default().hash(&mut hasher);
    }
    hasher.finish()
}

/// What can be done about an issue now, besides answering and merging.
fn steps(board: &Board, number: u32, stage: &Stage) -> Vec<IssueStep> {
    let mut steps = match stage {
        Stage::Later => vec![IssueStep::Ready],
        Stage::Ready | Stage::Blocked(_) => {
            let first = board.column(Column::ToDo).first() == Some(&number);
            let next = (!first).then_some(IssueStep::Next);
            next.into_iter().chain([IssueStep::Later]).collect()
        }
        Stage::Working | Stage::Resuming | Stage::Asking | Stage::Updating | Stage::Checking => {
            vec![IssueStep::Stop]
        }
        Stage::Stuck => vec![IssueStep::GoOn],
        Stage::Review => vec![IssueStep::SendBack],
        Stage::Merging | Stage::Done | Stage::Cancelled => return Vec::new(),
    };
    steps.push(IssueStep::Cancel);
    steps
}

fn can_edit(issue: &Issue, work: &Work) -> bool {
    issue.status == TaskStatus::Todo && work.thread.is_none()
}

fn options<'a>(offered: impl Iterator<Item = (&'a String, &'a String)>) -> Vec<OptionInfo> {
    offered
        .map(|(label, detail)| OptionInfo {
            label: clip(label),
            detail: clip(detail),
        })
        .collect()
}

fn ruling_info(ruled: &Ruled, known: &Knowledge) -> RulingInfo {
    let decided = &ruled.decision.decided;
    let (about, text, offered) = match &ruled.matter {
        Matter::Question { text, options, .. } => {
            (RulingAbout::Question, text.clone(), options.as_slice())
        }
        Matter::Command { command, .. } => (RulingAbout::Command, command.clone(), &[][..]),
        Matter::Review { .. } => (RulingAbout::Review, ruled.issue_title.clone(), &[][..]),
    };
    let change = match (about, decided) {
        _ if !ruled.can_be_overruled() => None,
        (RulingAbout::Question, _) => Some(RulingChange::Answer),
        (_, Decided::Allowed) => Some(RulingChange::AskMe),
        (_, Decided::Refused) => Some(RulingChange::Allow),
        (_, Decided::SentBack { .. }) => Some(RulingChange::TakeAsItWas),
        _ => None,
    };
    RulingInfo {
        id: ruled.id,
        at: ruled.at,
        project: ruled.board,
        place: name_of(&ruled.project),
        issue: ruled.issue,
        issue_title: ruled.issue_title.clone(),
        about,
        text: clip(&text),
        options: options(offered.iter().map(|option| (&option.label, &option.about))),
        picked: match decided {
            Decided::Picked { option } => Some(*option as u32),
            _ => None,
        },
        outcome: ruled.outcome(),
        points: match decided {
            Decided::SentBack { points } => points.iter().map(|point| clip(point)).collect(),
            _ => Vec::new(),
        },
        why: clip(&ruled.decision.why),
        passed: ruled.decision.is_passed(),
        only_suggested: ruled.only_suggested,
        changed_to: ruled
            .overruled
            .as_ref()
            .map(|overruled| overruled.to.clone()),
        change,
        records: ruled
            .decision
            .records
            .iter()
            .filter_map(|id| {
                Some(RecordRef {
                    id: *id,
                    title: known.get(*id)?.title.clone(),
                })
            })
            .collect(),
    }
}

fn record_info(record: &Record, known: &Knowledge) -> RecordInfo {
    let conflicts = known.conflicts();
    RecordInfo {
        id: record.id,
        title: record.title.clone(),
        choice: record.choice.clone(),
        why: record.why.clone(),
        principle: record.kind == helm_core::cto::Kind::Principle,
        place: record.project.as_deref().map(name_of),
        at: record.at,
        by_human: record.by_human,
        times: record.evidence.len() as u32,
        conflicts: conflicts
            .iter()
            .any(|(one, other)| [*one, *other].contains(&record.id)),
    }
}

/// A finished issue's repository and changes as they are now.
fn incoming(
    root: &Path,
    place: Option<&Place>,
) -> Result<(helm_git::Repo, helm_git::Incoming), RemoteError> {
    let repo = helm_git::Repo::discover(root).ok_or_else(|| {
        RemoteError::failed("The project's folder isn't a git repository any more.")
    })?;
    let place = place.ok_or_else(|| RemoteError::failed("Its folder is missing."))?;
    let worktree = helm_git::Repo::discover(&place.worktree);
    let incoming = repo
        .incoming(&place.branch, worktree.as_ref())
        .map_err(git_error)?;
    Ok((repo, incoming))
}

/// The same, if it's still what the phone was shown.
fn seen(
    root: &Path,
    place: Option<&Place>,
    work: &WorkSnapshot,
) -> Result<(helm_git::Repo, helm_git::Incoming), RemoteError> {
    let (repo, incoming) = incoming(root, place)?;
    if !is_work(&incoming, work) {
        return Err(stale(super::remote::WORK_CHANGED));
    }
    Ok((repo, incoming))
}

impl Workspace {
    /// The boards, for a phone's lists.
    pub(super) fn remote_boards(&self, cx: &App) -> Vec<BoardInfo> {
        let boards = self.boards.read(cx);
        // Of one issue each, the latest first.
        let mut rulings: HashMap<(ProjectId, u32), Vec<&Ruled>> = HashMap::new();
        for ruled in self.cto.read(cx).rulings().iter().rev() {
            let of_issue = rulings.entry((ruled.board, ruled.issue)).or_default();
            of_issue.push(ruled);
        }
        self.projects
            .iter()
            .filter_map(|project| boards.get(project.id))
            .map(|board| {
                let mut omitted = 0;
                let mut issues = Vec::new();
                for (column, sent) in [
                    (Column::ToDo, IssueColumn::ToDo),
                    (Column::InProgress, IssueColumn::InProgress),
                    (Column::ToMerge, IssueColumn::ToMerge),
                    (Column::Done, IssueColumn::Done),
                ] {
                    let mut numbers = board.column(column);
                    if column == Column::Done {
                        omitted = numbers.len().saturating_sub(DONE_SENT) as u32;
                        numbers.truncate(DONE_SENT);
                    }
                    issues.extend(numbers.into_iter().filter_map(|number| {
                        let of_issue = rulings.get(&(board.project, number));
                        self.issue_info(board, number, sent, of_issue.map_or(&[], |r| r), cx)
                    }));
                }
                let state = AppState::global(cx);
                BoardInfo {
                    project: board.project,
                    paused: board.paused.clone(),
                    agents: board
                        .settings
                        .seats
                        .iter()
                        .map(|seat| SeatInfo {
                            handle: seat.handle.clone(),
                            harness: seat.harness.clone(),
                            harness_name: state.harness_name(&seat.harness),
                            model: seat.model.clone(),
                            reasoning: seat.reasoning.clone(),
                            issue: board
                                .issues
                                .current_task(&seat.handle)
                                .map(|task| task.number),
                        })
                        .collect(),
                    auto: board.settings.auto,
                    commands: board.settings.commands.clone(),
                    delegating: (boards.willing(board.project, cx) != Willing::No)
                        .then(|| boards.is_delegating(board.project, cx)),
                    issues,
                    omitted,
                }
            })
            .collect()
    }

    fn issue_info(
        &self,
        board: &Board,
        number: u32,
        column: IssueColumn,
        rulings: &[&Ruled],
        cx: &App,
    ) -> Option<IssueInfo> {
        let (issue, work) = board.issue(number)?;
        let stage = board.stage(number)?;
        let thread = self.boards.read(cx).thread(board.project, number);
        // What the thread is doing comes with the threads, and would have
        // this sent all over again each time.
        let asking = thread
            .as_ref()
            .map(|thread| thread.read(cx))
            .filter(|thread| !thread.pending_requests().is_empty() || thread.needs_sign_in());
        let stands = boards::standing(issue, work, &stage, asking);
        let (tones, line) = match stage {
            // The phone says when.
            Stage::Done => (IssueTone::Quiet, String::new()),
            _ => stands.map_or((IssueTone::Quiet, String::new()), |(tones, line)| {
                (tone(tones), proto::clip(&line, MAX_LINE))
            }),
        };
        Some(IssueInfo {
            number,
            title: issue.title.clone(),
            column,
            tone: tones,
            line,
            waits: board
                .waiting_on_human()
                .any(|(waiting, _)| waiting == number),
            thread: thread.map(|thread| thread.read(cx).id),
            finished_at: work.finished_at,
            version: version(issue, work, rulings),
        })
    }

    pub(super) fn remote_delegate(&self, cx: &App) -> DelegateInfo {
        let cto = self.cto.read(cx);
        let known = cto.known();
        let mut hasher = DefaultHasher::new();
        for ruled in cto.rulings() {
            (ruled.id, ruled.overruled.is_some()).hash(&mut hasher);
        }
        for record in known.records() {
            (record.id, record.at, record.evidence.len()).hash(&mut hasher);
            (&record.title, &record.choice, &record.why).hash(&mut hasher);
        }
        let conflicts = known.conflicts();
        conflicts.hash(&mut hasher);
        let busy = match cto.stage() {
            Learning::New | Learning::Ready => None,
            _ if cto.settings.paused.is_some() => Some("Learning is paused".to_string()),
            Learning::Learning { done, of } => Some(format!("Learning: {done} of {of} moments")),
            Learning::Checking { done, of } => Some(format!(
                "Checking against questions you've answered: {done} of {of}"
            )),
        };
        DelegateInfo {
            on: cto.settings.at_work,
            records: known.len() as u32,
            conflicts: conflicts.len() as u32,
            busy,
            score: cto.score().map(|score| ScoreInfo {
                agreed: score.agreed as u32,
                asked: score.asked as u32,
                wrong: score.wrong as u32,
            }),
            version: hasher.finish(),
        }
    }

    fn issue_detail(&self, project: ProjectId, number: u32, cx: &App) -> Option<IssueDetail> {
        let board = self.boards.read(cx).get(project)?;
        let (issue, work) = board.issue(number)?;
        let stage = board.stage(number)?;
        let cto = self.cto.read(cx);
        let rulings: Vec<&Ruled> = cto
            .rulings()
            .iter()
            .rev()
            .filter(|ruled| (ruled.board, ruled.issue) == (project, number))
            .collect();
        let thread = self.boards.read(cx).thread(project, number);
        let stands = boards::standing(issue, work, &stage, None);
        let finished = matches!(stage, Stage::Review | Stage::Merging | Stage::Done);
        Some(IssueDetail {
            project,
            number,
            version: version(issue, work, &rulings),
            title: issue.title.clone(),
            detail: clip(&issue.detail),
            author: match &work.source {
                Source::GitHub { author, .. } => Some(author.clone()),
                _ => None,
            },
            agent: work.agent.as_ref().map(|pick| AgentChoice {
                harness: pick.harness.clone(),
                model: pick.model.clone(),
                reasoning: pick.reasoning.clone(),
            }),
            runs_on: work.agent.as_ref().map(|pick| boards::runs_on(pick, cx)),
            stands: boards::stands(work, &stage, cx),
            tone: stands.map_or(IssueTone::Quiet, |(tones, _)| tone(tones)),
            thread: thread.map(|thread| thread.read(cx).id),
            steps: steps(board, number, &stage),
            can_edit: can_edit(issue, work),
            can_merge: stage == Stage::Review,
            questions: work
                .questions
                .iter()
                .filter(|question| question.is_open())
                .map(|question| {
                    let consult = question.consult.as_ref();
                    // Said once is enough when its agent says so, too.
                    let left = consult.map(|consult| consult.why.clone()).filter(|why| {
                        !why.is_empty()
                            && !(question.hard_to_undo && why == helm_core::cto::HARD_TO_UNDO)
                    });
                    QuestionInfo {
                        id: question.id,
                        text: clip(&question.text),
                        options: options(
                            question
                                .options
                                .iter()
                                .map(|option| (&option.label, &option.detail)),
                        ),
                        hard_to_undo: question.hard_to_undo,
                        being_decided: question.is_with_cto(),
                        left,
                        likely: consult
                            .and_then(|consult| consult.lean)
                            .map(|lean| lean as u32),
                    }
                })
                .collect(),
            stuck: work.stuck.clone().filter(|_| stage == Stage::Stuck),
            summary: issue.summary.as_deref().filter(|_| finished).map(clip),
            tested: work.tested.as_deref().filter(|_| finished).map(clip),
            looked: work
                .looked
                .as_ref()
                .filter(|_| stage != Stage::Done)
                .map(|looked| LookedInfo {
                    good: looked.good,
                    why: clip(&looked.why),
                }),
            merge_error: work.merge_error.clone(),
            into: work.place.as_ref().and_then(|place| place.base.clone()),
            rulings: rulings
                .into_iter()
                // What it left to them is with the question itself.
                .filter(|ruled| !ruled.decision.is_passed() && !ruled.only_suggested)
                .take(MAX_RULINGS)
                .map(|ruled| ruling_info(ruled, cto.known()))
                .collect(),
            history: boards::history(issue, work)
                .into_iter()
                .map(|(at, by, text)| HistoryLine {
                    at,
                    by: by.into(),
                    text: clip(&text),
                })
                .collect(),
        })
    }

    fn found_project(&self, project: ProjectId) -> Result<PathBuf, RemoteError> {
        self.projects
            .iter()
            .find(|found| found.id == project)
            .map(|found| found.root.clone())
            .ok_or_else(|| RemoteError::gone("That project"))
    }

    fn found_issue(
        &self,
        project: ProjectId,
        number: u32,
        cx: &App,
    ) -> Result<(Stage, Option<Place>), RemoteError> {
        let board = self.boards.read(cx).get(project).ok_or_else(no_board)?;
        let (_, work) = board.issue(number).ok_or_else(no_issue)?;
        let stage = board.stage(number).ok_or_else(no_issue)?;
        Ok((stage, work.place.clone()))
    }

    /// Changes a board, which has to be there.
    fn change_board<R>(
        &mut self,
        project: ProjectId,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut Board) -> (R, Vec<helm_core::board::BoardEffect>),
    ) -> Result<R, RemoteError> {
        self.boards
            .update(cx, |boards, cx| boards.change(project, cx, change))
            .ok_or_else(no_board)
    }

    /// What a phone asks for about a board or Delegate.
    pub(super) fn remote_board_request(
        &mut self,
        request: Request,
        cx: &mut Context<Self>,
    ) -> Result<Task<Reply>, RemoteError> {
        Ok(Task::ready(match request {
            Request::OpenBoard { project } => {
                self.found_project(project)?;
                self.boards
                    .update(cx, |boards, cx| boards.open(project, cx));
                done()
            }
            Request::Issue { project, number } => self
                .issue_detail(project, number, cx)
                .map(|issue| Response::Issue {
                    issue: Box::new(issue),
                })
                .ok_or_else(no_issue),
            Request::IssueReview { project, number } => {
                let (root, place) = self.to_merge(project, number, cx)?;
                return Ok(cx.background_executor().spawn(async move {
                    let (repo, incoming) = incoming(&root, place.as_ref())?;
                    review(&repo, incoming)
                }));
            }
            Request::IssueDiff {
                project,
                number,
                work,
                path,
            } => {
                let (root, place) = self.to_merge(project, number, cx)?;
                return Ok(cx.background_executor().spawn(async move {
                    // Only hashes this computer comes to itself reach git.
                    let (repo, incoming) = seen(&root, place.as_ref(), &work)?;
                    review_diff(&repo, &incoming, &path)
                }));
            }
            Request::AddIssue(new) => {
                self.found_project(new.project)?;
                if new.title.len() + new.detail.len() > MAX_TEXT {
                    return Err(invalid("That's too long for an issue."));
                }
                let agent = self.issue_agent(new.project, None, new.agent, cx)?;
                self.boards
                    .update(cx, |boards, cx| {
                        boards.add(
                            new.project,
                            &new.title,
                            &new.detail,
                            Source::Human,
                            &new.after,
                            new.later,
                            agent,
                            cx,
                        )
                    })
                    .map(|_| Response::Done)
                    .map_err(|error| invalid(&error))
            }
            Request::EditIssue {
                project,
                number,
                title,
                detail,
                agent,
            } => {
                if title.len() + detail.len() > MAX_TEXT {
                    return Err(invalid("That's too long for an issue."));
                }
                let agent = self.issue_agent(project, Some(number), agent, cx)?;
                self.change_board(project, cx, |board| {
                    let edited = board
                        .edit(number, &title, &detail, now_ms())
                        .and_then(|()| board.set_agent(number, agent));
                    (edited, Vec::new())
                })?
                .map(|()| Response::Done)
                .map_err(|error| refused(error.to_string()))
            }
            Request::ChangeIssue {
                project,
                number,
                step,
                text,
            } => {
                self.change_issue(project, number, step, &text, cx)?;
                done()
            }
            Request::AnswerQuestion {
                project,
                number,
                question,
                choice,
                text,
            } => self
                .boards
                .update(cx, |boards, cx| {
                    let choice = choice.map(|choice| choice as usize);
                    boards.answer(project, number, question, choice, &text, cx)
                })
                .map(|()| Response::Done)
                .map_err(refused),
            Request::StartBoard { project } => return self.start_board(project, cx),
            Request::PauseBoard { project } => {
                self.change_board(project, cx, |board| {
                    board.pause("Paused.");
                    ((), Vec::new())
                })?;
                done()
            }
            Request::SetSeats { project, agents } => {
                self.set_seats(project, agents, cx)?;
                done()
            }
            Request::RemoveCommand { project, command } => {
                self.change_board(project, cx, |board| {
                    let commands = &mut board.settings.commands;
                    commands.retain(|allowed| *allowed != command);
                    ((), Vec::new())
                })?;
                done()
            }
            Request::SwitchOff { what } => {
                self.switch(what, false, cx)?;
                done()
            }
            Request::Rulings => {
                let cto = self.cto.read(cx);
                let rulings = cto.rulings().iter().rev().take(MAX_RULINGS);
                Ok(Response::Rulings {
                    rulings: rulings
                        .map(|ruled| ruling_info(ruled, cto.known()))
                        .collect(),
                })
            }
            Request::Overrule {
                ruling,
                choice,
                text,
            } => {
                let ruled = self.found_ruling(ruling, cx)?;
                // On the list, it would run without asking from now on.
                if ruling_info(&ruled, self.cto.read(cx).known()).change
                    == Some(RulingChange::Allow)
                {
                    return Err(RemoteError::new(
                        ErrorCode::Signature,
                        "Allowing that command needs Face ID.",
                    ));
                }
                self.overrule(&ruled, choice, &text, cx)
            }
            Request::Records { query } => {
                let cto = self.cto.read(cx);
                let found = cto.search(&query, cx);
                Ok(Response::Records {
                    records: found
                        .into_iter()
                        .take(MAX_RECORDS)
                        .map(|record| record_info(record, cto.known()))
                        .collect(),
                })
            }
            Request::Record { id } => self
                .record_detail(id, cx)
                .map(|record| Response::Record {
                    record: Box::new(record),
                })
                .ok_or_else(|| RemoteError::gone("That record")),
            _ => Err(invalid("Helm can't do that here.")),
        }))
    }

    /// The same, for what the human signed.
    pub(super) fn remote_board_action(
        &mut self,
        action: Action,
        cx: &mut Context<Self>,
    ) -> Result<Task<Reply>, RemoteError> {
        Ok(Task::ready(match action {
            Action::MergeIssue {
                project,
                number,
                work,
            } => return self.merge_issue(project, number, work, cx),
            Action::SwitchOn { what } => {
                self.switch(what, true, cx)?;
                done()
            }
            Action::AllowCommand { project, command } => {
                if command.trim().is_empty() || command.len() > MAX_LINE {
                    return Err(invalid("Write the start of a command, such as cargo test."));
                }
                self.change_board(project, cx, |board| {
                    board.allow_command(&command);
                    ((), Vec::new())
                })?;
                done()
            }
            Action::AllowRefused { ruling, command } => {
                let ruled = self.found_ruling(ruling, cx)?;
                let info = ruling_info(&ruled, self.cto.read(cx).known());
                if info.change != Some(RulingChange::Allow) || info.text != command {
                    return Err(stale("That was decided again since you looked."));
                }
                self.overrule(&ruled, None, "", cx)
            }
            Action::EditRecord {
                id,
                title,
                choice,
                why,
            } => {
                self.found_record(id, cx)?;
                self.cto
                    .update(cx, |cto, cx| cto.edit(id, &title, &choice, &why, cx))
                    .map(|()| Response::Done)
                    .map_err(|error| invalid(&error))
            }
            Action::RemoveRecord { id, title } => {
                if self.found_record(id, cx)? != title {
                    return Err(stale("That record changed since you looked."));
                }
                self.cto.update(cx, |cto, cx| cto.remove(id, cx));
                done()
            }
            Action::SettleRecords { how } => {
                let (one, other) = match how {
                    Settled::Keep { keep, drop } => (keep, drop),
                    Settled::Both { one, other } => (one, other),
                };
                let pair = [(one, other), (other, one)];
                let conflicts = self.cto.read(cx).known().conflicts();
                if !conflicts.iter().any(|conflict| pair.contains(conflict)) {
                    return Err(stale("Those two were settled already."));
                }
                self.cto.update(cx, |cto, cx| match how {
                    Settled::Keep { keep, drop } => cto.settle(keep, drop, cx),
                    Settled::Both { one, other } => cto.both_hold(one, other, cx),
                });
                done()
            }
            _ => Err(invalid("Helm can't do that here.")),
        }))
    }

    /// Where a finished issue's work is, while it waits to be merged.
    fn to_merge(
        &self,
        project: ProjectId,
        number: u32,
        cx: &App,
    ) -> Result<(PathBuf, Option<Place>), RemoteError> {
        let root = self.found_project(project)?;
        let (stage, place) = self.found_issue(project, number, cx)?;
        if stage != Stage::Review {
            return Err(stale("That issue doesn't wait to be merged any more."));
        }
        Ok((root, place))
    }

    fn merge_issue(
        &mut self,
        project: ProjectId,
        number: u32,
        work: WorkSnapshot,
        cx: &mut Context<Self>,
    ) -> Result<Task<Reply>, RemoteError> {
        let (root, place) = self.to_merge(project, number, cx)?;
        let (folder, reviewed) = (root.clone(), work.clone());
        // Checked here to tell the phone, and again when it merges.
        let check = cx
            .background_executor()
            .spawn(async move { seen(&folder, place.as_ref(), &reviewed).map(drop) });
        Ok(cx.spawn(async move |this, cx| {
            check.await?;
            this.update(cx, |this, cx| {
                this.to_merge(project, number, cx)?;
                let board = this.boards.read(cx).get(project).ok_or_else(no_board)?;
                // Two merges into one checkout would get in each other's way.
                let mut numbers = board.work.keys();
                if numbers.any(|other| board.stage(*other) == Some(Stage::Merging)) {
                    return Err(stale(
                        "Another issue is being merged. Try again in a moment.",
                    ));
                }
                this.boards.update(cx, |boards, cx| {
                    boards.merge(project, number, root, work, cx)
                });
                done()
            })
            .unwrap_or_else(|_| Err(RemoteError::failed("Helm's window is closed.")))
        }))
    }

    fn change_issue(
        &mut self,
        project: ProjectId,
        number: u32,
        step: IssueStep,
        text: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), RemoteError> {
        if text.len() > MAX_TEXT {
            return Err(invalid("That's too long."));
        }
        let (stage, _) = self.found_issue(project, number, cx)?;
        let offered = self
            .boards
            .read(cx)
            .get(project)
            .is_some_and(|board| steps(board, number, &stage).contains(&step));
        if !offered {
            return Err(stale("The issue has moved on since you looked."));
        }
        if step == IssueStep::SendBack {
            return self
                .boards
                .update(cx, |boards, cx| boards.send_back(project, number, text, cx))
                .map_err(|error| invalid(&error));
        }
        self.change_board(project, cx, |board| {
            let effects = match step {
                IssueStep::Later => board.set_later(number, true),
                IssueStep::Ready => board.set_later(number, false),
                IssueStep::Next => {
                    board.move_to_top(number);
                    Vec::new()
                }
                IssueStep::Stop => board.stop(number, now_ms()),
                IssueStep::GoOn => board.unstick(number, text),
                IssueStep::Cancel => board.cancel(number, now_ms()),
                IssueStep::SendBack => Vec::new(),
            };
            ((), effects)
        })
    }

    /// Starts a board, or says why it can't work here.
    fn start_board(
        &mut self,
        project: ProjectId,
        cx: &mut Context<Self>,
    ) -> Result<Task<Reply>, RemoteError> {
        let root = self.found_project(project)?;
        let board = self.boards.read(cx).get(project).ok_or_else(no_board)?;
        if board.settings.seats.is_empty() {
            return Err(invalid("Add an agent to the board first."));
        }
        let look = cx
            .background_executor()
            .spawn(async move { boards::cant_run(&root) });
        Ok(cx.spawn(async move |this, cx| {
            if let Some(why) = look.await {
                return Err(RemoteError::failed(why));
            }
            this.update(cx, |this, cx| {
                this.change_board(project, cx, |board| ((), board.start()))
                    .map(|()| Response::Done)
            })
            .unwrap_or_else(|_| Err(RemoteError::failed("Helm's window is closed.")))
        }))
    }

    /// What a phone chose for an issue, new or there already. One that's on
    /// the board or the issue already may be in no picker any more.
    fn issue_agent(
        &self,
        project: ProjectId,
        issue: Option<u32>,
        agent: Option<AgentChoice>,
        cx: &App,
    ) -> Result<Option<AgentPick>, RemoteError> {
        let Some(agent) = agent else {
            return Ok(None);
        };
        let used = self.boards.read(cx).get(project).is_some_and(|board| {
            let own = issue
                .and_then(|number| board.issue(number)?.1.agent.as_ref())
                .is_some_and(|had| had.harness == agent.harness);
            let mut seats = board.settings.seats.iter();
            own || seats.any(|seat| seat.harness == agent.harness)
        });
        if !used {
            self.found_harness(&agent.harness, cx)?;
        }
        Ok(Some(AgentPick {
            harness: agent.harness,
            model: agent.model,
            reasoning: agent.reasoning,
        }))
    }

    fn set_seats(
        &mut self,
        project: ProjectId,
        picks: Vec<SeatPick>,
        cx: &mut Context<Self>,
    ) -> Result<(), RemoteError> {
        if picks.is_empty() || picks.len() > helm_core::board::MAX_SEATS {
            return Err(invalid("A board has one to six agents."));
        }
        let board = self.boards.read(cx).get(project).ok_or_else(no_board)?;
        let (had, had_harnesses): (Vec<String>, Vec<String>) = board
            .settings
            .seats
            .iter()
            .map(|seat| (seat.handle.clone(), seat.harness.clone()))
            .unzip();
        let mut taken: Vec<String> = Vec::new();
        for handle in picks.iter().filter_map(|pick| pick.handle.as_ref()) {
            // An agent at work goes by its handle, so those stay with it.
            if !had.contains(handle) || taken.contains(handle) {
                return Err(stale("The board's agents changed since you looked."));
            }
            taken.push(handle.clone());
        }
        let mut seats = Vec::new();
        for pick in picks {
            // One that's on the board already may be in no picker any more.
            let harness = match had_harnesses.contains(&pick.agent.harness) {
                true => pick.agent.harness,
                false => self.found_harness(&pick.agent.harness, cx)?.id,
            };
            let handle = match pick.handle {
                Some(handle) => handle,
                None => {
                    let free = DEFAULT_HANDLES
                        .iter()
                        // One that just left may still be finishing its turn.
                        .find(|free| !taken.iter().chain(&had).any(|used| used == *free))
                        .or_else(|| {
                            let mut handles = DEFAULT_HANDLES.iter();
                            handles.find(|free| !taken.iter().any(|used| used == *free))
                        })
                        .ok_or_else(|| invalid("There's no place for another agent."))?;
                    taken.push(free.to_string());
                    free.to_string()
                }
            };
            seats.push(Seat {
                handle,
                harness,
                model: pick.agent.model,
                reasoning: pick.agent.reasoning,
            });
        }
        self.change_board(project, cx, |board| {
            board.settings.seats = seats;
            // A new one can start on something.
            ((), vec![helm_core::board::BoardEffect::Fill])
        })
    }

    fn switch(
        &mut self,
        what: Switch,
        on: bool,
        cx: &mut Context<Self>,
    ) -> Result<(), RemoteError> {
        let nothing_known = || {
            RemoteError::failed("Delegate has nothing to go by yet. Set it up on your computer.")
        };
        match what {
            Switch::Auto { project } => self.change_board(project, cx, |board| {
                board.settings.auto = on;
                ((), Vec::new())
            }),
            Switch::BoardDelegate { project } => {
                let boards = self.boards.read(cx);
                boards.get(project).ok_or_else(no_board)?;
                if on && boards.willing(project, cx) == Willing::No {
                    return Err(nothing_known());
                }
                self.boards
                    .update(cx, |boards, cx| boards.delegate(project, on, cx));
                Ok(())
            }
            Switch::Delegate => {
                if on && self.cto.read(cx).known().is_empty() {
                    return Err(nothing_known());
                }
                self.cto.update(cx, |cto, cx| cto.set_at_work(on, cx));
                Ok(())
            }
        }
    }

    fn found_ruling(&self, id: u64, cx: &App) -> Result<Ruled, RemoteError> {
        let cto = self.cto.read(cx);
        let ruled = cto.rulings().iter().find(|ruled| ruled.id == id);
        let ruled = ruled.ok_or_else(|| RemoteError::gone("That decision"))?;
        if !ruled.can_be_overruled() {
            return Err(stale("That decision was changed already."));
        }
        Ok(ruled.clone())
    }

    fn overrule(
        &mut self,
        ruled: &Ruled,
        choice: Option<u32>,
        text: &str,
        cx: &mut Context<Self>,
    ) -> Reply {
        let note = self
            .boards
            .update(cx, |boards, cx| {
                boards.overrule(ruled, choice.map(|choice| choice as usize), text, cx)
            })
            .map_err(refused)?;
        Ok(note.map_or(Response::Done, |text| Response::Message { text }))
    }

    /// A record's title.
    fn found_record(&self, id: u32, cx: &App) -> Result<String, RemoteError> {
        let record = self.cto.read(cx).known().get(id);
        record
            .map(|record| record.title.clone())
            .ok_or_else(|| RemoteError::gone("That record"))
    }

    fn record_detail(&self, id: u32, cx: &App) -> Option<RecordDetail> {
        let cto = self.cto.read(cx);
        let known = cto.known();
        let record = known.get(id)?;
        let others = known
            .conflicts()
            .into_iter()
            .filter_map(|(one, other)| match id {
                _ if one == id => Some(other),
                _ if other == id => Some(one),
                _ => None,
            });
        Some(RecordDetail {
            record: record_info(record, known),
            conflicts: others
                .filter_map(|other| Some(record_info(known.get(other)?, known)))
                .collect(),
            evidence: record
                .evidence
                .iter()
                .filter_map(|moment| cto.moment(moment))
                .take(MAX_EVIDENCE)
                .map(|moment| HistoryLine {
                    at: moment.at,
                    by: format!("{} · {}", moment.from.label(), name_of(&moment.project)),
                    text: clip(&moment.in_a_line()),
                })
                .collect(),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::process::Command;

    use gpui_kit::{Entity, TestAppContext, VisualTestContext};
    use helm_core::board::{Board, Place, Stage, Updated};
    use helm_core::cto::{Decided, Decision, Matter, Ruled};
    use helm_core::swarm::WorkSnapshot;
    use helm_core::{ProjectId, SwarmId};
    use helm_remote::host::Call;
    use helm_remote_proto::{
        Action, AgentChoice, BoardInfo, ErrorCode, IssueDetail, IssueStep, IssueTone, NewIssue,
        RemoteError, Request, Response, RulingChange, SeatPick, Settled, Switch,
    };
    use serde_json::json;

    use super::super::board::open_for_tests;
    use super::Workspace;
    use crate::cto::Cto;

    struct Phone<'a> {
        workspace: Entity<Workspace>,
        project: ProjectId,
        cx: &'a mut VisualTestContext,
    }

    impl Phone<'_> {
        fn call(&mut self, call: Call) -> Result<Response, RemoteError> {
            let task = self.workspace.update_in(self.cx, |this, window, cx| {
                this.remote_call(call, "Test phone", window, cx)
            });
            self.cx.executor().allow_parking();
            let answer = self
                .cx
                .update(|_, cx| cx.foreground_executor().clone())
                .block_test(task);
            self.cx.run_until_parked();
            answer
        }

        fn ask(&mut self, request: Request) -> Result<Response, RemoteError> {
            self.call(Call::Request(request))
        }

        fn sign(&mut self, action: Action) -> Result<Response, RemoteError> {
            self.call(Call::Action(action))
        }

        fn board(&mut self) -> BoardInfo {
            let project = self.project;
            self.workspace.read_with(self.cx, |this, cx| {
                let mut boards = this.remote_overview(cx).boards.into_iter();
                boards.find(|board| board.project == project).unwrap()
            })
        }

        fn issue(&mut self, number: u32) -> IssueDetail {
            let project = self.project;
            match self.ask(Request::Issue { project, number }) {
                Ok(Response::Issue { issue }) => *issue,
                other => panic!("{other:?}"),
            }
        }

        fn add(&mut self, title: &str) {
            let project = self.project;
            self.ask(Request::AddIssue(NewIssue {
                project,
                title: title.into(),
                detail: "In full".into(),
                later: false,
                after: Vec::new(),
                agent: None,
            }))
            .unwrap();
        }

        fn change<R>(&mut self, change: impl FnOnce(&mut Board) -> R) -> R {
            let project = self.project;
            self.workspace.update(self.cx, |this, cx| {
                this.boards.update(cx, |boards, cx| {
                    boards
                        .change(project, cx, |board| (change(board), Vec::new()))
                        .unwrap()
                })
            })
        }

        /// Has an agent take the first issue, without one running.
        fn begin(&mut self) {
            self.change(|board| {
                board.start();
                board.settings.seats.truncate(1);
                assert_eq!(board.fill(0).len(), 1);
            });
        }
    }

    fn phone(cx: &mut TestAppContext) -> Phone<'_> {
        let (workspace, cx) = open_for_tests(cx);
        let project = workspace.read_with(cx, |this, _| this.projects[0].id);
        let mut phone = Phone {
            workspace,
            project,
            cx,
        };
        phone.ask(Request::OpenBoard { project }).unwrap();
        phone
    }

    fn code(answer: Result<Response, RemoteError>) -> ErrorCode {
        answer.unwrap_err().code
    }

    fn ruled(project: ProjectId, id: u64, matter: Matter, decided: Decided) -> Ruled {
        Ruled {
            id,
            at: 5,
            board: project,
            project: "/code/app".into(),
            issue: 1,
            issue_title: "First".into(),
            matter,
            decision: Decision {
                decided,
                why: "They did so before.".into(),
                records: vec![1, 99],
                say: String::new(),
                lean: None,
            },
            only_suggested: false,
            overruled: None,
        }
    }

    #[gpui_kit::test]
    fn a_question_is_answered_from_a_phone_once(cx: &mut TestAppContext) {
        let mut phone = phone(cx);
        let project = phone.project;
        phone.add("First");
        phone.add("Second");
        let issues = phone.board().issues;
        assert_eq!(issues.len(), 2);
        assert!(issues.iter().all(|issue| !issue.waits));
        let first = phone.issue(1);
        assert_eq!(first.steps, [IssueStep::Later, IssueStep::Cancel]);
        assert!(first.can_edit && !first.can_merge);
        assert_eq!(first.version, issues[0].version);
        assert!(phone.issue(2).steps.contains(&IssueStep::Next));

        phone.begin();
        phone.change(|board| {
            let question = json!({
                "question": "Which?",
                "options": [{ "label": "Red" }, { "label": "Blue", "detail": "Like the logo" }],
                "hard_to_undo": true,
            });
            board.call_tool(1, "issue_ask", &question, 0);
            board.turn_ended(1, 0);
        });
        let row = phone.board().issues.remove(0);
        // Those under way come after those to do.
        let row = if row.number == 1 {
            row
        } else {
            phone.board().issues.remove(1)
        };
        assert!(row.waits && row.tone == IssueTone::NeedsYou);
        assert_eq!(row.line, "Asks: Which?");
        assert_ne!(row.version, first.version);
        let asked = phone.issue(1);
        assert_eq!(asked.version, row.version);
        assert!(!asked.can_edit);
        let question = &asked.questions[0];
        assert!(question.hard_to_undo && question.options[1].detail == "Like the logo");
        let answer = |choice| Request::AnswerQuestion {
            project,
            number: 1,
            question: question.id,
            choice,
            text: String::new(),
        };
        // Saying nothing isn't an answer.
        assert_eq!(code(phone.ask(answer(None))), ErrorCode::Stale);
        phone.ask(answer(Some(1))).unwrap();
        assert_eq!(code(phone.ask(answer(Some(0)))), ErrorCode::Stale);
        let answered = phone.issue(1);
        assert!(answered.questions.is_empty());
        assert_eq!(answered.history[0].by, "Asked, and you answered");
        assert!(answered.history[0].text.ends_with("→ Blue"));
    }

    #[gpui_kit::test]
    fn only_what_is_offered_can_be_done_to_an_issue(cx: &mut TestAppContext) {
        let mut phone = phone(cx);
        let project = phone.project;
        phone.add("First");
        phone.add("Second");
        let step = |number, step| Request::ChangeIssue {
            project,
            number,
            step,
            text: String::new(),
        };
        phone.ask(step(2, IssueStep::Next)).unwrap();
        assert_eq!(phone.board().issues[0].number, 2);
        phone.ask(step(2, IssueStep::Later)).unwrap();
        assert_eq!(phone.board().issues[1].line, "Set aside");
        for (number, wrong) in [
            (1, IssueStep::SendBack),
            (1, IssueStep::Stop),
            (2, IssueStep::Later),
        ] {
            assert_eq!(
                code(phone.ask(step(number, wrong))),
                ErrorCode::Stale,
                "{wrong:?}"
            );
        }
        assert_eq!(code(phone.ask(step(9, IssueStep::Cancel))), ErrorCode::Gone);
        phone
            .ask(Request::EditIssue {
                project,
                number: 1,
                title: "First, again".into(),
                detail: String::new(),
                agent: None,
            })
            .unwrap();
        assert_eq!(phone.issue(1).title, "First, again");
        phone.ask(step(1, IssueStep::Cancel)).unwrap();
        assert_eq!(phone.board().issues.len(), 1);
        // An issue that has started isn't changed under its agent.
        phone.ask(step(2, IssueStep::Ready)).unwrap();
        phone.begin();
        let edit = Request::EditIssue {
            project,
            number: 2,
            title: "Other".into(),
            detail: String::new(),
            agent: None,
        };
        assert_eq!(code(phone.ask(edit)), ErrorCode::Stale);
        let merge = Request::IssueReview { project, number: 2 };
        assert_eq!(code(phone.ask(merge)), ErrorCode::Stale);
    }

    #[gpui_kit::test]
    fn what_lets_agents_go_on_takes_a_signature(cx: &mut TestAppContext) {
        let mut phone = phone(cx);
        let project = phone.project;
        let switch = Switch::Auto { project };
        phone.sign(Action::SwitchOn { what: switch }).unwrap();
        assert!(phone.board().auto);
        phone.ask(Request::SwitchOff { what: switch }).unwrap();
        assert!(!phone.board().auto);
        let allow = |command: &str| Action::AllowCommand {
            project,
            command: command.into(),
        };
        phone.sign(allow("npm  test")).unwrap();
        assert_eq!(phone.board().commands, ["npm test"]);
        assert_eq!(code(phone.sign(allow(" "))), ErrorCode::Invalid);
        phone
            .ask(Request::RemoveCommand {
                project,
                command: "npm test".into(),
            })
            .unwrap();
        assert!(phone.board().commands.is_empty());

        // There's nothing for Delegate to go by, so it can't be switched on.
        assert_eq!(phone.board().delegating, None);
        for what in [Switch::Delegate, Switch::BoardDelegate { project }] {
            assert_eq!(
                code(phone.sign(Action::SwitchOn { what })),
                ErrorCode::Failed
            );
        }
        phone.workspace.update(phone.cx, |this, cx| {
            this.cto
                .update(cx, |cto, _| *cto = Cto::knowing_for_tests("Tabs", false));
        });
        // Whoever signs a swarm can't have it pass for this.
        let other = Action::ApproveMerge {
            swarm: SwarmId::new(),
            handle: "bo".into(),
            task: 1,
            work: WorkSnapshot {
                base: String::new(),
                tree: String::new(),
            },
        };
        assert!(phone.sign(other).is_err());
        phone
            .sign(Action::SwitchOn {
                what: Switch::Delegate,
            })
            .unwrap();
        let on = phone
            .workspace
            .read_with(phone.cx, |this, cx| this.remote_overview(cx).delegate);
        assert!(on.unwrap().on);
        phone
            .ask(Request::SwitchOff {
                what: Switch::Delegate,
            })
            .unwrap();
    }

    #[gpui_kit::test]
    fn a_boards_agents_are_chosen_from_a_phone(cx: &mut TestAppContext) {
        let mut phone = phone(cx);
        let project = phone.project;
        let had = phone.board().agents;
        let pick = |handle: Option<&str>, model: &str| SeatPick {
            handle: handle.map(str::to_string),
            agent: AgentChoice {
                harness: had[0].harness.clone(),
                model: Some(model.into()),
                reasoning: None,
            },
        };
        let set = |agents| Request::SetSeats { project, agents };
        // The first one leaves: the second keeps its name.
        phone
            .ask(set(vec![pick(Some(&had[1].handle), "a"), pick(None, "b")]))
            .unwrap();
        let now = phone.board().agents;
        assert_eq!(now.len(), 2);
        assert_eq!(now[0].handle, had[1].handle);
        assert!(!had.iter().any(|had| had.handle == now[1].handle));
        assert_eq!(now[1].model.as_deref(), Some("b"));
        for wrong in [
            Vec::new(),
            vec![pick(Some("nobody"), "a")],
            vec![
                pick(Some(&now[0].handle), "a"),
                pick(Some(&now[0].handle), "a"),
            ],
            vec![pick(None, "a"); 7],
        ] {
            assert!(phone.ask(set(wrong)).is_err());
        }
        let mut unknown = pick(None, "a");
        unknown.agent.harness = "nothing-like-it".into();
        assert_eq!(code(phone.ask(set(vec![unknown]))), ErrorCode::Gone);
        assert_eq!(phone.board().agents, now);
    }

    #[gpui_kit::test]
    fn an_issues_own_agent_is_chosen_from_a_phone(cx: &mut TestAppContext) {
        let mut phone = phone(cx);
        let project = phone.project;
        let agent = AgentChoice {
            harness: phone.board().agents[0].harness.clone(),
            model: Some("big".into()),
            reasoning: Some("high".into()),
        };
        let add = |agent: &AgentChoice| {
            Request::AddIssue(NewIssue {
                project,
                title: "First".into(),
                detail: String::new(),
                later: false,
                after: Vec::new(),
                agent: Some(agent.clone()),
            })
        };
        let unknown = AgentChoice {
            harness: "nothing-like-it".into(),
            ..agent.clone()
        };
        assert_eq!(code(phone.ask(add(&unknown))), ErrorCode::Gone);
        assert!(phone.board().issues.is_empty());
        phone.ask(add(&agent)).unwrap();
        let issue = phone.issue(1);
        assert_eq!(issue.agent.as_ref(), Some(&agent));
        assert!(issue.runs_on.unwrap().ends_with(" · big · high"));

        let edit = |agent| Request::EditIssue {
            project,
            number: 1,
            title: "First".into(),
            detail: String::new(),
            agent,
        };
        assert_eq!(
            code(phone.ask(edit(Some(unknown.clone())))),
            ErrorCode::Gone
        );
        phone.ask(edit(None)).unwrap();
        let left = phone.issue(1);
        assert_eq!((left.agent, left.runs_on), (None, None));
        assert_ne!(left.version, issue.version);
        // One that Helm no longer lists stays when only the text changes.
        phone.change(|board| {
            let pick = helm_core::board::AgentPick {
                harness: unknown.harness.clone(),
                model: unknown.model.clone(),
                reasoning: unknown.reasoning.clone(),
            };
            board.set_agent(1, Some(pick)).unwrap()
        });
        phone.ask(edit(Some(unknown.clone()))).unwrap();
        assert_eq!(phone.issue(1).agent, Some(unknown));
    }

    #[gpui_kit::test]
    fn decisions_are_read_and_changed_from_a_phone(cx: &mut TestAppContext) {
        let mut phone = phone(cx);
        let project = phone.project;
        phone.add("First");
        phone.begin();
        phone.workspace.update(phone.cx, |this, cx| {
            this.cto.update(cx, |cto, _| {
                *cto = Cto::knowing_for_tests("Tabs", true);
                cto.remember_for_tests("m", "Use tabs");
                let command = |command: &str| Matter::Command {
                    request: 1,
                    command: command.into(),
                };
                cto.rule_for_tests(ruled(project, 1, command("npm run lint"), Decided::Allowed));
                cto.rule_for_tests(ruled(project, 2, command("npm run e2e"), Decided::Refused));
            });
        });
        let Ok(Response::Rulings { rulings }) = phone.ask(Request::Rulings) else {
            panic!("no decisions");
        };
        assert_eq!(rulings[0].id, 2, "the latest first");
        assert_eq!(rulings[0].change, Some(RulingChange::Allow));
        assert_eq!(rulings[1].change, Some(RulingChange::AskMe));
        // A record that's gone isn't named.
        assert_eq!(rulings[0].records.len(), 1);
        assert_eq!(phone.issue(1).rulings.len(), 2);

        let overrule = |ruling| Request::Overrule {
            ruling,
            choice: None,
            text: String::new(),
        };
        phone.ask(overrule(1)).unwrap();
        assert_eq!(code(phone.ask(overrule(1))), ErrorCode::Stale);
        assert_eq!(code(phone.ask(overrule(2))), ErrorCode::Signature);
        let allow = |command: &str| Action::AllowRefused {
            ruling: 2,
            command: command.into(),
        };
        assert_eq!(code(phone.sign(allow("rm -rf /"))), ErrorCode::Stale);
        assert!(phone.board().commands.is_empty());
        phone.sign(allow("npm run e2e")).unwrap();
        assert_eq!(phone.board().commands, ["npm run e2e"]);

        // What it goes by.
        let records = |query: &str| Request::Records {
            query: query.into(),
        };
        let Ok(Response::Records { records }) = phone.ask(records("")) else {
            panic!("no records");
        };
        assert!(records[0].principle && records[0].times == 1);
        let Ok(Response::Record { record }) = phone.ask(Request::Record { id: 1 }) else {
            panic!("no record");
        };
        assert!(record.evidence[0].text.contains("Use tabs"));
        phone
            .sign(Action::EditRecord {
                id: 1,
                title: "Indent".into(),
                choice: "Spaces".into(),
                why: String::new(),
            })
            .unwrap();
        let remove = |title: &str| Action::RemoveRecord {
            id: 1,
            title: title.into(),
        };
        assert_eq!(code(phone.sign(remove("Tabs"))), ErrorCode::Stale);
        let settle = Action::SettleRecords {
            how: Settled::Keep { keep: 1, drop: 2 },
        };
        assert_eq!(code(phone.sign(settle)), ErrorCode::Stale);
        phone.sign(remove("Indent")).unwrap();
        assert_eq!(code(phone.ask(Request::Record { id: 1 })), ErrorCode::Gone);
    }

    fn git(dir: &Path, args: &[&str]) {
        let output = Command::new("git")
            .args(["-c", "user.name=T", "-c", "user.email=t@example.com"])
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}");
    }

    #[gpui_kit::test]
    fn a_merge_brings_in_what_the_phone_showed_or_nothing(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("main");
        std::fs::create_dir(&root).unwrap();
        git(&root, &["init", "-q", "-b", "main"]);
        git(&root, &["config", "user.name", "T"]);
        git(&root, &["config", "user.email", "t@example.com"]);
        git(&root, &["commit", "-q", "--allow-empty", "-m", "First"]);
        let worktree = dir.path().join("t1");
        let path = worktree.to_string_lossy().into_owned();
        git(&root, &["worktree", "add", "-q", "-b", "t1", &path]);
        std::fs::write(worktree.join("b.txt"), "new\n").unwrap();
        git(&worktree, &["add", "-A"]);
        git(&worktree, &["commit", "-qm", "Work"]);

        let mut phone = phone(cx);
        let project = phone.project;
        phone.workspace.update(phone.cx, |this, _| {
            this.projects[0].root = root.clone();
        });
        phone.add("First");
        phone.begin();
        phone.change(|board| {
            board.placed(
                1,
                Place {
                    worktree: worktree.clone(),
                    branch: "t1".into(),
                    base: Some("main".into()),
                },
            );
            let done = json!({ "summary": "Added b", "tested": "By eye" });
            board.call_tool(1, "issue_complete", &done, 0);
            board.turn_ended(1, 0);
            board.updated(1, Updated::Clean, 0);
            assert_eq!(board.stage(1), Some(Stage::Review));
        });
        let row = phone.board().issues.remove(0);
        assert!(row.waits && row.tone == IssueTone::ToMerge);
        let issue = phone.issue(1);
        assert!(issue.can_merge && issue.into.as_deref() == Some("main"));
        assert_eq!(issue.summary.as_deref(), Some("Added b"));

        let look = Request::IssueReview { project, number: 1 };
        let Ok(Response::Review { review }) = phone.ask(look.clone()) else {
            panic!("no review");
        };
        assert_eq!(review.files[0].path, "b.txt");
        let diff = Request::IssueDiff {
            project,
            number: 1,
            work: review.work.clone(),
            path: "b.txt".into(),
        };
        assert!(matches!(phone.ask(diff.clone()), Ok(Response::Diff { .. })));

        // Its agent changes something after that.
        std::fs::write(worktree.join("c.txt"), "later\n").unwrap();
        let merge = |work| Action::MergeIssue {
            project,
            number: 1,
            work,
        };
        assert_eq!(code(phone.ask(diff)), ErrorCode::Stale);
        assert_eq!(code(phone.sign(merge(review.work))), ErrorCode::Stale);
        assert!(!root.join("b.txt").exists());

        // It isn't committed yet, so Helm does that and has them look again.
        let until = |phone: &mut Phone, stage: Stage| {
            let Ok(Response::Review { review }) = phone.ask(look.clone()) else {
                panic!("no review");
            };
            assert_eq!(review.files.len(), 2);
            phone.sign(merge(review.work)).unwrap();
            for _ in 0..200 {
                phone.cx.run_until_parked();
                if phone.change(|board| board.stage(1)).as_ref() == Some(&stage) {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            panic!("{:?}", phone.issue(1));
        };
        until(&mut phone, Stage::Review);
        assert!(!root.join("b.txt").exists());
        let again = phone.issue(1);
        assert!(again.can_merge && again.merge_error.unwrap().contains("Look at it again"));
        until(&mut phone, Stage::Done);
        assert!(root.join("b.txt").exists() && root.join("c.txt").exists());
        let done = phone.board().issues.remove(0);
        assert!(done.line.is_empty() && done.finished_at.is_some() && !done.waits);
        assert!(phone.issue(1).steps.is_empty());
    }
}
