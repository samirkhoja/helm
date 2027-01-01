//! Merges adjacent streamed chunks before they are written.
//!
//! The transcript reducer appends consecutive chunks of the same message to
//! one item, so joining them first produces the same transcript from far
//! fewer rows.

use helm_core::ThreadEvent;

pub fn coalesce(events: Vec<ThreadEvent>) -> Vec<ThreadEvent> {
    let mut out: Vec<ThreadEvent> = Vec::with_capacity(events.len());
    for event in events {
        if let Some(last) = out.last_mut()
            && merge(last, &event)
        {
            continue;
        }
        out.push(event);
    }
    out
}

/// Appends `next` into `last` when both are chunks of the same message.
fn merge(last: &mut ThreadEvent, next: &ThreadEvent) -> bool {
    match (last, next) {
        (
            ThreadEvent::AgentMessageChunk {
                message_id: a,
                text,
            },
            ThreadEvent::AgentMessageChunk {
                message_id: b,
                text: more,
            },
        )
        | (
            ThreadEvent::ThoughtChunk {
                message_id: a,
                text,
            },
            ThreadEvent::ThoughtChunk {
                message_id: b,
                text: more,
            },
        ) if a == b => {
            text.push_str(more);
            true
        }
        (ThreadEvent::UserMessageChunk { text }, ThreadEvent::UserMessageChunk { text: more }) => {
            text.push_str(more);
            true
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use helm_core::Transcript;

    fn chunk(id: Option<&str>, text: &str) -> ThreadEvent {
        ThreadEvent::AgentMessageChunk {
            message_id: id.map(str::to_string),
            text: text.into(),
        }
    }

    #[test]
    fn merges_runs_of_the_same_message() {
        let events = vec![
            chunk(None, "Hel"),
            chunk(None, "lo"),
            ThreadEvent::ThoughtChunk {
                message_id: None,
                text: "hm".into(),
            },
            chunk(Some("a"), "x"),
            chunk(Some("a"), "y"),
            chunk(Some("b"), "z"),
        ];
        let merged = coalesce(events);
        assert_eq!(merged.len(), 4);
        assert_eq!(merged[0], chunk(None, "Hello"));
        assert_eq!(merged[2], chunk(Some("a"), "xy"));
    }

    #[test]
    fn transcript_is_unchanged_by_coalescing() {
        let events = vec![
            ThreadEvent::UserPrompt {
                turn: 1,
                text: "hi".into(),
                origin: Default::default(),
                attachments: Vec::new(),
            },
            ThreadEvent::ThoughtChunk {
                message_id: None,
                text: "thinking ".into(),
            },
            ThreadEvent::ThoughtChunk {
                message_id: None,
                text: "hard".into(),
            },
            chunk(None, "one "),
            chunk(None, "two"),
            chunk(Some("m2"), "three"),
        ];
        let mut raw = Transcript::new();
        for event in &events {
            raw.apply(event);
        }
        let mut merged = Transcript::new();
        for event in &coalesce(events) {
            merged.apply(event);
        }
        assert_eq!(raw.items(), merged.items());
    }
}
