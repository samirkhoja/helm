//! Reads Claude Code's sessions: a line of JSON for each message, with what
//! wrote it.

use std::collections::{HashMap, HashSet};
use std::io::{self, Read};

use helm_core::cto::{Moment, Offered, Origin, What};
use memchr::memmem;
use serde::Deserialize;
use serde_json::value::RawValue;

use crate::said::{is_between_agents, typed};
use crate::{Lines, Projects, when};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Line<'a> {
    #[serde(rename = "type")]
    kind: String,
    uuid: Option<String>,
    timestamp: Option<String>,
    cwd: Option<String>,
    session_id: Option<String>,
    #[serde(default)]
    is_meta: bool,
    #[serde(default)]
    is_sidechain: bool,
    #[serde(default)]
    is_compact_summary: bool,
    #[serde(default)]
    is_visible_in_transcript_only: bool,
    #[serde(default)]
    host_says_not_typed: bool,
    prompt_source: Option<String>,
    #[serde(borrow)]
    origin: Option<&'a RawValue>,
    #[serde(borrow)]
    turn_origin: Option<&'a RawValue>,
    #[serde(borrow)]
    message: Option<Message<'a>>,
    /// The answers to a question, when it's one that was asked. Otherwise it
    /// can be a whole file, so it's only looked into when it may be.
    #[serde(borrow)]
    tool_use_result: Option<&'a RawValue>,
    #[serde(borrow)]
    attachment: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct Message<'a> {
    #[serde(borrow)]
    content: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct Block<'a> {
    #[serde(rename = "type")]
    kind: String,
    text: Option<String>,
    id: Option<String>,
    name: Option<String>,
    #[serde(borrow)]
    input: Option<&'a RawValue>,
    tool_use_id: Option<String>,
    #[serde(default)]
    is_error: Option<bool>,
    #[serde(borrow)]
    content: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct KindOnly {
    kind: Option<String>,
}

/// A message typed while the agent was at work.
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
struct Queued {
    #[serde(rename = "type")]
    kind: String,
    prompt: Option<serde_json::Value>,
    source_uuid: Option<String>,
    origin: Option<KindOnly>,
    #[serde(default, rename = "isMeta")]
    is_meta: bool,
}

#[derive(Deserialize)]
struct Answers {
    questions: Vec<Asked>,
    answers: HashMap<String, serde_json::Value>,
    #[serde(default)]
    annotations: HashMap<String, Annotation>,
}

#[derive(Deserialize)]
struct Annotation {
    notes: Option<String>,
}

#[derive(Deserialize)]
struct Asked {
    question: String,
    #[serde(default)]
    options: Vec<AskedOption>,
}

#[derive(Deserialize)]
struct AskedOption {
    label: String,
    #[serde(default)]
    description: String,
}

#[derive(Deserialize)]
struct PlanInput {
    plan: String,
}

pub(crate) fn moments<R: Read>(
    mut lines: Lines<'_, R>,
    ours: &HashSet<String>,
    projects: &Projects,
) -> io::Result<Vec<Moment>> {
    let user = memmem::Finder::new(r#""user""#);
    let assistant = memmem::Finder::new(r#""assistant""#);
    let queued = memmem::Finder::new(r#""queued_command""#);

    let mut found = Vec::new();
    // Plans put to the human, by the call that did.
    let mut plans: HashMap<String, String> = HashMap::new();
    let mut before = String::new();
    while let Some(line) = lines.next()? {
        let bytes = line.as_bytes();
        // Most of a session is tool output and bookkeeping. Looking first is
        // several times faster than reading it all as JSON.
        if user.find(bytes).is_none()
            && assistant.find(bytes).is_none()
            && queued.find(bytes).is_none()
        {
            continue;
        }
        let Ok(line) = serde_json::from_str::<Line<'_>>(line) else {
            continue;
        };
        if line.is_sidechain {
            continue;
        }
        if line
            .session_id
            .as_ref()
            .is_some_and(|session| ours.contains(session))
        {
            return Ok(Vec::new());
        }
        if line.kind == "assistant" {
            for block in blocks(&line) {
                match (block.kind.as_str(), block.text) {
                    ("text", Some(text)) if !text.trim().is_empty() => before = text,
                    ("tool_use", _) if block.name.as_deref() == Some("ExitPlanMode") => {
                        if let (Some(id), Some(input)) = (block.id, block.input)
                            && let Ok(input) = serde_json::from_str::<PlanInput>(input.get())
                        {
                            plans.insert(id, input.plan);
                        }
                    }
                    _ => {}
                }
            }
            continue;
        }

        let Some(project) = line.cwd.as_deref().and_then(|cwd| projects.of(cwd)) else {
            continue;
        };
        let (Some(at), Some(session)) = (
            line.timestamp.as_deref().and_then(when::millis),
            line.session_id.clone(),
        ) else {
            continue;
        };
        let moment = |id: String, what: What| Moment {
            id,
            from: Origin::ClaudeCode,
            session: session.clone(),
            project: project.clone(),
            at,
            what,
        };

        if line.kind == "attachment" {
            let Some(queued) = line
                .attachment
                .and_then(|queued| serde_json::from_str::<Queued>(queued.get()).ok())
            else {
                continue;
            };
            let by_human = queued
                .origin
                .as_ref()
                .is_some_and(|origin| origin.kind.as_deref() == Some("human"));
            if queued.kind != "queued_command" || !by_human || queued.is_meta {
                continue;
            }
            let text = match &queued.prompt {
                Some(serde_json::Value::String(text)) => text.clone(),
                Some(serde_json::Value::Array(blocks)) => blocks
                    .iter()
                    .filter_map(|block| block.get("text")?.as_str())
                    .collect::<Vec<_>>()
                    .join("\n"),
                _ => continue,
            };
            if let (Some(id), Some(text)) = (queued.source_uuid.or(line.uuid), typed(&text)) {
                found.push(moment(
                    id,
                    What::Said {
                        text,
                        before: before.clone(),
                    },
                ));
            }
            continue;
        }
        if line.kind != "user" {
            continue;
        }

        let blocks = blocks(&line);
        let results: Vec<&Block<'_>> = blocks
            .iter()
            .filter(|block| block.kind == "tool_result")
            .collect();
        if !results.is_empty() {
            for result in results {
                let Some(id) = &result.tool_use_id else {
                    continue;
                };
                if let Some(plan) = plans.remove(id) {
                    let reply = result.content.map(text_of).unwrap_or_default();
                    if let Some((approved, said)) =
                        plan_reply(result.is_error == Some(true), &reply)
                    {
                        found.push(moment(
                            id.clone(),
                            What::Plan {
                                plan,
                                approved,
                                said,
                            },
                        ));
                    }
                } else if let Some(answers) = line
                    .tool_use_result
                    .filter(|result| {
                        result.get().starts_with('{') && result.get().contains(r#""answers""#)
                    })
                    .and_then(|result| serde_json::from_str::<Answers>(result.get()).ok())
                {
                    for (at, what) in picked(answers).into_iter().enumerate() {
                        found.push(moment(format!("{id}#{at}"), what));
                    }
                }
            }
            continue;
        }

        let text = match line.message.as_ref().and_then(|message| message.content) {
            Some(content) => text_of(content),
            None => continue,
        };
        if is_between_agents(&text) {
            return Ok(Vec::new());
        }
        if !by_human(&line) {
            continue;
        }
        if let (Some(id), Some(text)) = (line.uuid.clone(), typed(&text)) {
            found.push(moment(
                id,
                What::Said {
                    text,
                    before: before.clone(),
                },
            ));
        }
    }
    Ok(found)
}

/// Whether the human wrote a message. Newer versions say who did; for older
/// ones it's everything the app doesn't mark as its own.
fn by_human(line: &Line<'_>) -> bool {
    if line.is_meta
        || line.is_compact_summary
        || line.is_visible_in_transcript_only
        || line.host_says_not_typed
        || line.prompt_source.as_deref() == Some("system")
    {
        return false;
    }
    [line.origin, line.turn_origin]
        .into_iter()
        .flatten()
        .next()
        .is_none_or(|origin| {
            serde_json::from_str::<KindOnly>(origin.get())
                .ok()
                .and_then(|origin| origin.kind)
                .is_some_and(|kind| kind == "human")
        })
}

fn blocks<'a>(line: &Line<'a>) -> Vec<Block<'a>> {
    line.message
        .as_ref()
        .and_then(|message| message.content)
        .filter(|content| content.get().starts_with('['))
        .and_then(|content| serde_json::from_str(content.get()).ok())
        .unwrap_or_default()
}

/// The text of a message or a result, which is either plain or in blocks.
fn text_of(content: &RawValue) -> String {
    #[derive(Deserialize)]
    struct Text {
        text: Option<String>,
    }
    if let Ok(text) = serde_json::from_str::<String>(content.get()) {
        return text;
    }
    serde_json::from_str::<Vec<Text>>(content.get())
        .unwrap_or_default()
        .into_iter()
        .filter_map(|block| block.text)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Whether a plan was approved, and what was said with that. `None` when the
/// result isn't the human's, such as an error.
fn plan_reply(is_error: bool, reply: &str) -> Option<(bool, String)> {
    if !is_error {
        return reply
            .contains("approved your plan")
            .then(|| (true, String::new()));
    }
    if !reply.contains("The user doesn't want to") {
        return None;
    }
    let said = reply
        .split_once("the user said:")
        .map(|(_, said)| said.split("\n\nNote:").next().unwrap_or(said).trim())
        .and_then(typed)
        .unwrap_or_default();
    Some((false, said))
}

fn picked(answers: Answers) -> Vec<What> {
    let Answers {
        questions,
        answers,
        annotations,
    } = answers;
    questions
        .into_iter()
        .filter_map(|asked| {
            let answer = match answers.get(&asked.question)? {
                serde_json::Value::String(answer) => vec![answer.clone()],
                serde_json::Value::Array(answers) => answers
                    .iter()
                    .filter_map(|answer| answer.as_str().map(str::to_string))
                    .collect(),
                _ => return None,
            };
            let options: Vec<Offered> = asked
                .options
                .into_iter()
                .map(|option| Offered {
                    label: option.label,
                    about: option.description,
                })
                .collect();
            let (chosen, mut said) = matched(&answer, &options);
            if let Some(notes) = annotations
                .get(&asked.question)
                .and_then(|annotation| annotation.notes.as_deref())
                .and_then(typed)
            {
                if !said.is_empty() {
                    said.push_str(". ");
                }
                said.push_str(&notes);
            }
            (!chosen.is_empty() || !said.is_empty()).then_some(What::Picked {
                question: asked.question,
                options,
                chosen,
                said,
            })
        })
        .collect()
}

/// Which options an answer names, and what's left of it: their own words.
/// Several picks can come as one text, "This, That".
pub(crate) fn matched(answers: &[String], options: &[Offered]) -> (Vec<usize>, String) {
    let mut chosen = Vec::new();
    let mut own: Vec<&str> = Vec::new();
    for answer in answers {
        let mut rest = answer.trim();
        while !rest.is_empty() {
            // The longest label that fits: one can begin like another.
            let next = options
                .iter()
                .enumerate()
                .filter_map(|(at, option)| {
                    let label = option.label.trim();
                    let after = rest.strip_prefix(label)?;
                    (!label.is_empty() && (after.is_empty() || after.starts_with(',')))
                        .then_some((at, label.len()))
                })
                .max_by_key(|(_, length)| *length);
            let Some((at, length)) = next else {
                own.push(rest);
                break;
            };
            if !chosen.contains(&at) {
                chosen.push(at);
            }
            rest = rest[length..].trim_start_matches([',', ' ']);
        }
    }
    chosen.sort_unstable();
    (chosen, typed(&own.join("\n")).unwrap_or_default())
}
