//! Turns what Helm itself keeps into moments: messages in its threads,
//! answers on its boards, and decisions overruled in the Arch tab.

use helm_core::arch::Decision;
use helm_core::board::{Board, By};
use helm_core::cto::{Moment, Offered, Origin, What};
use helm_core::{ThreadEvent, ThreadId};

use crate::finish;
use crate::said::typed;

/// What the human wrote in a thread of their own, from its events and when
/// each came. Threads of a swarm or a board aren't theirs.
pub fn from_thread(
    thread: ThreadId,
    project: &str,
    events: impl IntoIterator<Item = (i64, ThreadEvent)>,
) -> Vec<Moment> {
    let mut found = Vec::new();
    let mut before = String::new();
    let mut message = None;
    for (at, event) in events {
        match event {
            ThreadEvent::AgentMessageChunk { message_id, text } => {
                if message != Some(message_id.clone()) {
                    before.clear();
                    message = Some(message_id);
                }
                before.push_str(&text);
            }
            ThreadEvent::UserPrompt {
                turn, text, origin, ..
            } => {
                if origin.is_human()
                    && let Some(text) = typed(&text)
                {
                    found.push(finish(Moment {
                        id: format!("{thread}/{turn}"),
                        from: Origin::Helm,
                        session: thread.to_string(),
                        project: project.to_string(),
                        at,
                        what: What::Said {
                            text,
                            before: std::mem::take(&mut before),
                        },
                    }));
                }
                before.clear();
                message = None;
            }
            // What it says after using a tool is a message of its own.
            ThreadEvent::ToolCall(_) => message = None,
            _ => {}
        }
    }
    found
}

/// What the human decided on a board: answers to its agents' questions, those
/// of the CTO's they changed, and work they sent back.
pub fn from_board(board: &Board, project: &str) -> Vec<Moment> {
    let mut found = Vec::new();
    for (number, work) in &board.work {
        let task = board.issues.get(*number);
        for note in task.into_iter().flat_map(|task| &task.notes) {
            let Some(points) = note
                .text
                .strip_prefix("Sent back: ")
                .filter(|_| note.by == "human")
            else {
                continue;
            };
            let summary = task.and_then(|task| task.summary.clone());
            found.push(finish(Moment {
                id: format!("board/{}/{number}/back/{}", board.project, note.at),
                from: Origin::Helm,
                session: board.project.to_string(),
                project: project.to_string(),
                at: note.at,
                what: What::Said {
                    text: points.to_string(),
                    before: format!("I finished the issue. {}", summary.unwrap_or_default()),
                },
            }));
        }
        for question in &work.questions {
            let Some(answer) = question
                .answer
                .as_ref()
                .filter(|answer| answer.by == By::Human)
            else {
                continue;
            };
            found.push(finish(Moment {
                id: format!("board/{}/{}/{}", board.project, number, question.id),
                from: Origin::Helm,
                session: board.project.to_string(),
                project: project.to_string(),
                at: answer.at,
                what: match &answer.instead_of {
                    Some(was) => What::Overruled {
                        title: question.text.clone(),
                        was: was.clone(),
                        now: question.answer_text().unwrap_or_default(),
                        why: String::new(),
                    },
                    None => What::Picked {
                        question: question.text.clone(),
                        options: question
                            .options
                            .iter()
                            .map(|option| Offered {
                                label: option.label.clone(),
                                about: option.detail.clone(),
                            })
                            .collect(),
                        chosen: answer.choice.into_iter().collect(),
                        said: answer.text.clone(),
                    },
                },
            }));
        }
    }
    found
}

/// Decisions in a project's architecture that the human made in place of an
/// agent's.
pub fn from_decisions<'a>(
    decisions: impl IntoIterator<Item = (&'a String, &'a Decision)> + Clone,
    project: &str,
) -> Vec<Moment> {
    decisions
        .clone()
        .into_iter()
        .filter(|(_, decision)| decision.overruled)
        .map(|(id, decision)| {
            let was = decision.supersedes.as_ref().and_then(|replaced| {
                decisions
                    .clone()
                    .into_iter()
                    .find(|(id, _)| *id == replaced)
                    .map(|(_, decision)| decision.choice.clone())
            });
            finish(Moment {
                id: format!("arch/{id}"),
                from: Origin::Arch,
                session: String::new(),
                project: project.to_string(),
                at: decision.at,
                what: What::Overruled {
                    title: decision.title.clone(),
                    was: was.unwrap_or_default(),
                    now: decision.choice.clone(),
                    why: decision.why.clone(),
                },
            })
        })
        .collect()
}
