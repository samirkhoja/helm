//! Reads Codex's sessions: a line of JSON for each event.

use std::collections::{HashMap, HashSet};
use std::io::{self, Read};

use helm_core::cto::{Moment, Offered, Origin, What};
use memchr::memmem;
use serde_json::Value;

use crate::claude::matched;
use crate::said::{is_between_agents, typed};
use crate::{Lines, Projects, when};

/// The events that matter here; the rest is the agent's own work.
const EVENTS: &[&str] = &[
    r#""session_meta""#,
    r#""item_completed""#,
    r#""user_message""#,
    r#""agent_message""#,
    r#""request_user_input""#,
    r#""verified_answer""#,
];

pub(crate) fn moments<R: Read>(
    mut lines: Lines<'_, R>,
    ours: &HashSet<String>,
    projects: &Projects,
) -> io::Result<Vec<Moment>> {
    let events: Vec<_> = EVENTS.iter().map(memmem::Finder::new).collect();

    let mut found = Vec::new();
    // Messages as older versions wrote them. A session that has both kinds
    // has each message twice.
    let mut older = Vec::new();
    let mut session = String::new();
    let mut project = None;
    let mut asked: HashMap<String, Vec<Asked>> = HashMap::new();
    let mut before = String::new();
    let mut count = 0;
    while let Some(line) = lines.next()? {
        if !events
            .iter()
            .any(|event| event.find(line.as_bytes()).is_some())
        {
            continue;
        }
        let Ok(line) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let payload = &line["payload"];
        if line["type"] == "session_meta" {
            // Its reviewers and helpers have sessions of their own, in which
            // the "user" is Codex.
            if payload["source"].is_object() || payload["parent_thread_id"].is_string() {
                return Ok(Vec::new());
            }
            // A session that was gone back to starts with the one it's from.
            if session.is_empty() {
                session = payload["id"].as_str().unwrap_or_default().to_string();
                project = payload["cwd"].as_str().and_then(|cwd| projects.of(cwd));
            }
            if ours.contains(&session) {
                return Ok(Vec::new());
            }
            continue;
        }
        let Some(project) = &project else {
            return Ok(Vec::new());
        };
        let Some(at) = line["timestamp"].as_str().and_then(when::millis) else {
            continue;
        };
        let moment = |id: String, what: What| Moment {
            id: format!("{session}/{id}"),
            from: Origin::Codex,
            session: session.clone(),
            project: project.clone(),
            at,
            what,
        };
        match payload["type"].as_str().unwrap_or_default() {
            "item_completed" => {
                let item = &payload["item"];
                let text = text_of(&item["content"]);
                match item["type"].as_str() {
                    Some("AgentMessage") if !text.trim().is_empty() => before = text,
                    Some("UserMessage") => {
                        if is_between_agents(&text) {
                            return Ok(Vec::new());
                        }
                        if let (Some(id), Some(text)) = (item["id"].as_str(), typed(&text)) {
                            let before = before.clone();
                            found.push(moment(id.to_string(), What::Said { text, before }));
                        }
                    }
                    _ => {}
                }
            }
            "agent_message" => {
                if let Some(text) = payload["message"].as_str() {
                    before = text.to_string();
                }
            }
            "user_message" => {
                let text = payload["message"].as_str().unwrap_or_default();
                if is_between_agents(text) {
                    return Ok(Vec::new());
                }
                count += 1;
                if let Some(text) = typed(text) {
                    let before = before.clone();
                    older.push(moment(format!("m{count}"), What::Said { text, before }));
                }
            }
            "function_call" if payload["name"] == "request_user_input" => {
                if let (Some(call), Some(questions)) = (
                    payload["call_id"].as_str(),
                    payload["arguments"].as_str().and_then(questions),
                ) {
                    asked.insert(call.to_string(), questions);
                }
            }
            "verified_answer" => {
                let Some(call) = payload["call_id"].as_str() else {
                    continue;
                };
                let questions = asked.remove(call).unwrap_or_default();
                for (at, answer) in payload["questions"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .enumerate()
                {
                    let (Some(question), Some(answer)) =
                        (answer["question"].as_str(), answer["answer"].as_str())
                    else {
                        continue;
                    };
                    // The answer has the question with more around it.
                    let asked = questions
                        .iter()
                        .find(|asked| {
                            !asked.question.is_empty() && question.contains(&asked.question)
                        })
                        .or_else(|| questions.get(at));
                    let (question, options) = match asked {
                        Some(asked) => (asked.question.as_str(), asked.options.clone()),
                        None => (question, Vec::new()),
                    };
                    let (chosen, said) = matched(&[answer.to_string()], &options);
                    if chosen.is_empty() && said.is_empty() {
                        continue;
                    }
                    found.push(moment(
                        format!("{call}#{at}"),
                        What::Picked {
                            question: question.to_string(),
                            options,
                            chosen,
                            said,
                        },
                    ));
                }
            }
            _ => {}
        }
    }
    if !found
        .iter()
        .any(|moment| matches!(moment.what, What::Said { .. }))
    {
        found.extend(older);
    }
    Ok(found)
}

struct Asked {
    question: String,
    options: Vec<Offered>,
}

fn questions(arguments: &str) -> Option<Vec<Asked>> {
    let arguments: Value = serde_json::from_str(arguments).ok()?;
    let text = |value: &Value| value.as_str().unwrap_or_default().to_string();
    Some(
        arguments["questions"]
            .as_array()?
            .iter()
            .map(|asked| Asked {
                question: text(&asked["question"]),
                options: asked["options"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|option| Offered {
                        label: text(&option["label"]),
                        about: text(&option["description"]),
                    })
                    .collect(),
            })
            .collect(),
    )
}

fn text_of(content: &Value) -> String {
    content
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|block| block["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}
