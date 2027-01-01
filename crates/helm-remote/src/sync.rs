//! How a thread's transcript reaches a device and stays current.
//!
//! The host keeps a [`Feed`] of each followed thread's latest events. A
//! device starts from a snapshot and then gets events; both run them through
//! the same [`Transcript`]. A device that was away says where it was (its
//! [`Cursor`]) and gets only what it missed, unless that's no longer in the
//! feed: then it starts over from a new snapshot.

use std::collections::VecDeque;
use std::sync::{Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use aws_lc_rs::digest;
use helm_core::{
    Attachment, Item, ThreadEvent, ThreadId, ToolCall, ToolContent, Transcript, TranscriptMeta,
};
use helm_remote_proto::{Bytes, Cursor, Push, Snapshot};
use serde_json::Value;

/// How much a feed keeps: enough for a phone that was locked for a while.
const FEED_EVENTS: usize = 8192;
const FEED_BYTES: usize = 1024 * 1024;

/// About how much goes in one push.
const PUSH_BYTES: usize = 256 * 1024;

/// Longer tool output is cut for the device, which can ask for all of it.
const TOOL_TEXT: usize = 6 * 1024;
/// Longer changes to a file are only named.
const TOOL_DIFF: usize = 48 * 1024;
/// Longer tool input in the agent's own form is cut, and output left out.
const TOOL_RAW: usize = 4 * 1024;
/// How much is kept of each text in input that's cut, so that a long one
/// doesn't push the others out.
const TOOL_FIELD: usize = 512;

/// What cut text ends with.
pub const CUT_MARK: &str = "\n… (cut; the rest is on your computer)";

/// A number no earlier call gave, in this run of Helm or one before.
pub fn unique_stamp() -> u64 {
    static LAST: Mutex<u64> = Mutex::new(0);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_micros() as u64);
    let mut last = LAST.lock().unwrap_or_else(PoisonError::into_inner);
    *last = now.max(*last + 1);
    *last
}

/// A thread's latest events, for devices that follow it.
pub struct Feed {
    epoch: u64,
    /// The index of the first event kept.
    start: u64,
    events: VecDeque<(ThreadEvent, usize)>,
    bytes: usize,
}

impl Default for Feed {
    fn default() -> Self {
        Self::new()
    }
}

impl Feed {
    pub fn new() -> Self {
        Self {
            epoch: unique_stamp(),
            start: 0,
            events: VecDeque::new(),
            bytes: 0,
        }
    }

    /// The transcript was rebuilt: every device starts over.
    pub fn reset(&mut self) {
        *self = Self::new();
    }

    pub fn push(&mut self, event: &ThreadEvent) {
        let event = slim_event(event);
        let size = event_size(&event);
        self.bytes += size;
        self.events.push_back((event, size));
        while self.events.len() > FEED_EVENTS || self.bytes > FEED_BYTES {
            let Some((_, size)) = self.events.pop_front() else {
                break;
            };
            self.bytes -= size;
            self.start += 1;
        }
    }

    /// Where a device that has everything is.
    pub fn cursor(&self) -> Cursor {
        Cursor {
            epoch: self.epoch,
            index: self.start + self.events.len() as u64,
        }
    }

    /// What a device at `cursor` misses: the next events, as many as go in
    /// one push, and the index after them. `None` when it has to start over.
    pub fn since(&self, cursor: Cursor) -> Option<(Vec<ThreadEvent>, u64)> {
        if cursor.epoch != self.epoch || cursor.index > self.cursor().index {
            return None;
        }
        let skip = cursor.index.checked_sub(self.start)? as usize;
        let mut events: Vec<ThreadEvent> = Vec::new();
        let (mut next, mut bytes) = (cursor.index, 0);
        for (event, size) in self.events.iter().skip(skip) {
            if bytes > 0 && bytes + size > PUSH_BYTES {
                break;
            }
            next += 1;
            bytes += size;
            if !events
                .last_mut()
                .is_some_and(|last| join_events(last, event))
            {
                events.push(event.clone());
            }
        }
        Some((events, next))
    }
}

/// Adds `next` to `last` when both are pieces of the same message, which
/// folds into the same transcript as the two apart.
fn join_events(last: &mut ThreadEvent, next: &ThreadEvent) -> bool {
    match (last, next) {
        (
            ThreadEvent::AgentMessageChunk { message_id, text },
            ThreadEvent::AgentMessageChunk {
                message_id: next_id,
                text: more,
            },
        )
        | (
            ThreadEvent::ThoughtChunk { message_id, text },
            ThreadEvent::ThoughtChunk {
                message_id: next_id,
                text: more,
            },
        ) if message_id == next_id => {
            text.push_str(more);
            true
        }
        (last @ ThreadEvent::Usage(_), ThreadEvent::Usage(_)) => {
            last.clone_from(next);
            true
        }
        _ => false,
    }
}

/// About how long an event is as JSON.
fn event_size(event: &ThreadEvent) -> usize {
    const REST: usize = 64;
    REST + match event {
        ThreadEvent::UserPrompt {
            text, attachments, ..
        } => text.len() + attachments_size(attachments),
        ThreadEvent::UserMessageChunk { text }
        | ThreadEvent::AgentMessageChunk { text, .. }
        | ThreadEvent::ThoughtChunk { text, .. }
        | ThreadEvent::Notice { text, .. } => text.len(),
        ThreadEvent::TurnEnded { error, .. } => error.as_ref().map_or(0, String::len),
        // Seldom sent, and their shapes vary.
        other => serde_json::to_vec(other).map_or(0, |json| json.len()),
    }
}

/// What's attached is only named: a phone doesn't get the files.
fn attachments_size(attachments: &[Attachment]) -> usize {
    const EACH: usize = 512;
    attachments.len() * EACH
}

fn item_size(item: &Item) -> usize {
    const REST: usize = 64;
    REST + match item {
        Item::User {
            text, attachments, ..
        } => text.len() + attachments_size(attachments),
        Item::Agent { text, .. } | Item::Thought { text, .. } | Item::Notice { text, .. } => {
            text.len()
        }
        other => serde_json::to_vec(other).map_or(0, |json| json.len()),
    }
}

/// A tool call without what's too long to send along.
pub fn slim_call(call: &ToolCall) -> ToolCall {
    ToolCall {
        id: call.id.clone(),
        title: call.title.clone(),
        kind: call.kind,
        status: call.status,
        content: slim_content(&call.content),
        locations: call.locations.clone(),
        raw_input: slim_input(&call.title, &call.content, &call.raw_input),
        raw_output: fits(&call.raw_output),
    }
}

/// Whether a line looks the same as Markdown, with nothing in it that would
/// go missing there, such as where a link leads.
fn reads_as_written(text: &str) -> bool {
    !text.trim().contains([
        '\n', '<', '>', '[', ']', '`', '*', '_', '#', '\\', '&', '|', '~', '!',
    ])
}

/// What a call's input says that its title, text and changes don't: often
/// the only place that says what a tool was told to do.
pub fn own_input(title: &str, content: &[ToolContent], input: &Value) -> Option<Value> {
    let in_the_content = |value: &Value| {
        value.as_str().is_some_and(|text| {
            content.iter().any(|content| match content {
                ToolContent::Diff {
                    path,
                    old_text,
                    new_text,
                } => {
                    path.to_str() == Some(text)
                        || old_text.as_deref() == Some(text)
                        || new_text == text
                }
                ToolContent::Text { text: written } => {
                    written.trim() == text.trim() && reads_as_written(text)
                }
                _ => false,
            })
        })
    };
    let in_title = |key: &str, value: &Value| {
        let quoted = || title.strip_prefix('`')?.strip_suffix('`');
        key == "command"
            && value.as_str().is_some_and(|command| {
                title == command
                    || quoted().is_some_and(|title| title.replace("\\`", "`") == command)
            })
    };
    match input {
        Value::Null => None,
        Value::Object(fields) => {
            let own: serde_json::Map<String, Value> = fields
                .iter()
                .filter(|(key, value)| {
                    !value.is_null() && !in_the_content(value) && !in_title(key, value)
                })
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect();
            (!own.is_empty()).then_some(Value::Object(own))
        }
        other => Some(other.clone()),
    }
}

/// Whether some of this was cut.
pub fn is_cut(value: &Value) -> bool {
    match value {
        Value::String(text) => text.ends_with(CUT_MARK.trim_start()),
        Value::Array(values) => values.iter().any(is_cut),
        Value::Object(fields) => fields.values().any(is_cut),
        _ => false,
    }
}

/// A hash of what a call is about to do: everything but how far along it is
/// and what came of it.
pub fn call_digest(call: &ToolCall) -> String {
    let what = (
        &call.title,
        &call.raw_input,
        &call.kind,
        &call.content,
        &call.locations,
    );
    let mut hash = Hash(digest::Context::new(&digest::SHA256));
    // Only a file name that isn't text can stop this, and what came before
    // it counts.
    let _ = serde_json::to_writer(&mut hash, &what);
    Bytes::from(hash.0.finish().as_ref().to_vec()).hex()
}

struct Hash(digest::Context);

impl std::io::Write for Hash {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.update(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn slim_content(content: &[ToolContent]) -> Vec<ToolContent> {
    content
        .iter()
        .map(|content| match content {
            ToolContent::Text { text } if text.len() > TOOL_TEXT => ToolContent::Text {
                text: format!("{}{CUT_MARK}", helm_remote_proto::clip(text, TOOL_TEXT)),
            },
            ToolContent::Diff {
                path,
                old_text,
                new_text,
            } if old_text.as_ref().map_or(0, String::len) + new_text.len() > TOOL_DIFF => {
                ToolContent::Other {
                    summary: format!("{}: a long change{CUT_MARK}", path.display()),
                }
            }
            other => other.clone(),
        })
        .collect()
}

/// The input, or what fits of it, marked where it's cut. What the call shows
/// anyway goes first.
fn slim_input(title: &str, content: &[ToolContent], input: &Option<Value>) -> Option<Value> {
    if let Some(whole) = fits(input) {
        return Some(whole);
    }
    let mut own = own_input(title, content, input.as_ref()?)?;
    if is_short(&own) {
        return Some(own);
    }
    cut_texts(&mut own);
    if is_short(&own) {
        return Some(own);
    }
    let text = serde_json::to_string_pretty(&own).unwrap_or_default();
    let start = helm_remote_proto::clip(&text, TOOL_RAW - CUT_MARK.len());
    Some(Value::String(start + CUT_MARK))
}

fn cut_texts(value: &mut Value) {
    match value {
        Value::String(text) if text.len() > TOOL_FIELD => {
            // On the same line: a line break would show as `\n` in here.
            *text = helm_remote_proto::clip(text, TOOL_FIELD) + CUT_MARK.trim_start();
        }
        Value::Array(values) => values.iter_mut().for_each(cut_texts),
        Value::Object(fields) => fields.values_mut().for_each(cut_texts),
        _ => {}
    }
}

fn fits(raw: &Option<Value>) -> Option<Value> {
    raw.as_ref().filter(|value| is_short(value)).cloned()
}

fn is_short(value: &Value) -> bool {
    // Counts without building the text.
    serde_json::to_writer(&mut Counter(0), value).is_ok()
}

/// Fails once more than [`TOOL_RAW`] bytes were written.
struct Counter(usize);

impl std::io::Write for Counter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0 += bytes.len();
        if self.0 > TOOL_RAW {
            return Err(std::io::ErrorKind::FileTooLarge.into());
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn slim_event(event: &ThreadEvent) -> ThreadEvent {
    match event {
        ThreadEvent::ToolCall(call) => ThreadEvent::ToolCall(slim_call(call)),
        ThreadEvent::ToolCallUpdate(patch) => {
            let mut patch = patch.clone();
            patch.raw_input = slim_input(
                patch.title.as_deref().unwrap_or_default(),
                patch.content.as_deref().unwrap_or_default(),
                &patch.raw_input,
            );
            patch.raw_output = fits(&patch.raw_output);
            patch.content = patch.content.as_deref().map(slim_content);
            ThreadEvent::ToolCallUpdate(patch)
        }
        other => other.clone(),
    }
}

/// `transcript` as pushes: its latest `limit` items, in parts.
pub fn snapshot(
    thread: ThreadId,
    transcript: &Transcript,
    cursor: Cursor,
    limit: usize,
) -> Vec<Push> {
    let items = transcript.items();
    let omitted = items.len().saturating_sub(limit.max(1));
    let mut parts: Vec<Vec<Item>> = vec![Vec::new()];
    let mut bytes = 0;
    for item in &items[omitted..] {
        let item = match item {
            Item::Tool(call) => Item::Tool(slim_call(call)),
            other => other.clone(),
        };
        let size = item_size(&item);
        if bytes > 0 && bytes + size > PUSH_BYTES {
            parts.push(Vec::new());
            bytes = 0;
        }
        bytes += size;
        parts.last_mut().expect("never empty").push(item);
    }
    let count = parts.len() as u32;
    parts
        .into_iter()
        .enumerate()
        .map(|(part, items)| {
            Push::Snapshot(Snapshot {
                thread,
                cursor,
                part: part as u32,
                parts: count,
                omitted: omitted as u32,
                items,
                meta: (part == 0).then(|| transcript.meta()),
            })
        })
        .collect()
}

/// What a push did to a [`Replica`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Applied {
    /// Nothing to show changed.
    Nothing,
    /// All of it may have: it was replaced.
    Everything,
    /// Items from this index on, and maybe the rest of its state.
    From(usize),
    /// The push doesn't follow what's here: ask for the thread again,
    /// without a cursor.
    Lost,
}

/// A device's copy of a thread's transcript.
#[derive(Default)]
pub struct Replica {
    transcript: Transcript,
    cursor: Option<Cursor>,
    omitted: u32,
    /// The parts of a snapshot so far.
    partial: Option<(Snapshot, TranscriptMeta)>,
}

impl Replica {
    pub fn transcript(&self) -> &Transcript {
        &self.transcript
    }

    /// Where it is, to ask for only what's new.
    pub fn cursor(&self) -> Option<Cursor> {
        self.cursor
    }

    /// How many earlier items the host has.
    pub fn omitted(&self) -> u32 {
        self.omitted
    }

    pub fn snapshot(&mut self, part: Snapshot) -> Applied {
        let whole = if part.part == 0 {
            let mut part = part;
            let meta = part.meta.take().unwrap_or_default();
            (part, meta)
        } else {
            match self.partial.take() {
                Some((mut whole, meta))
                    if whole.part + 1 == part.part
                        && whole.parts == part.parts
                        && whole.cursor == part.cursor =>
                {
                    whole.part = part.part;
                    whole.items.extend(part.items);
                    (whole, meta)
                }
                _ => return Applied::Lost,
            }
        };
        if whole.0.part + 1 < whole.0.parts {
            self.partial = Some(whole);
            return Applied::Nothing;
        }
        let (whole, meta) = whole;
        self.partial = None;
        self.transcript = Transcript::from_parts(whole.items, meta);
        self.cursor = Some(whole.cursor);
        self.omitted = whole.omitted;
        Applied::Everything
    }

    pub fn events(&mut self, from: Cursor, next: u64, events: &[ThreadEvent]) -> Applied {
        if self.cursor != Some(from) || next < from.index {
            return Applied::Lost;
        }
        self.cursor = Some(Cursor {
            epoch: from.epoch,
            index: next,
        });
        let mut first = None;
        let mut note = |index: usize| first = Some(first.map_or(index, |f: usize| f.min(index)));
        for event in events {
            let last = self.transcript.len();
            match self.transcript.apply(event) {
                helm_core::Change::None => {}
                // A new item can finish the thought before it.
                helm_core::Change::Inserted { index } => note(index.saturating_sub(1)),
                helm_core::Change::Updated { index } => note(index),
                helm_core::Change::Meta => note(last),
            }
            // Ending a turn settles its open requests and tool calls,
            // wherever they are.
            if matches!(event, ThreadEvent::TurnEnded { .. }) {
                note(self.turn_start(last));
            }
        }
        first.map_or(Applied::Nothing, Applied::From)
    }

    /// The first prompt of the turn that ends before `end`.
    fn turn_start(&self, end: usize) -> usize {
        self.transcript.last_turn_start(end).unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use helm_core::{StopReason, ToolKind, ToolStatus, TurnOrigin};
    use serde_json::json;

    use super::*;

    fn chunk(text: &str) -> ThreadEvent {
        ThreadEvent::AgentMessageChunk {
            message_id: None,
            text: text.into(),
        }
    }

    fn prompt(turn: u32) -> ThreadEvent {
        ThreadEvent::UserPrompt {
            turn,
            text: "go".into(),
            origin: TurnOrigin::User,
            attachments: Vec::new(),
        }
    }

    fn tool(id: &str, output: &str) -> ThreadEvent {
        ThreadEvent::ToolCall(ToolCall {
            id: id.into(),
            title: "Run tests".into(),
            kind: ToolKind::Execute,
            status: ToolStatus::InProgress,
            content: vec![ToolContent::Text {
                text: output.into(),
            }],
            ..Default::default()
        })
    }

    fn end(turn: u32) -> ThreadEvent {
        ThreadEvent::TurnEnded {
            turn,
            stop_reason: StopReason::Cancelled,
            error: None,
        }
    }

    /// The host: a thread's transcript with its feed.
    struct Host {
        thread: ThreadId,
        transcript: Transcript,
        feed: Feed,
    }

    impl Host {
        fn new() -> Self {
            Self {
                thread: ThreadId::new(),
                transcript: Transcript::new(),
                feed: Feed::new(),
            }
        }

        fn happens(&mut self, event: ThreadEvent) {
            self.transcript.apply(&event);
            self.feed.push(&event);
        }

        /// Brings `replica` up to date as the app does, and says whether
        /// that took a new snapshot.
        fn send_to(&self, replica: &mut Replica, limit: usize) -> bool {
            let mut started_over = false;
            loop {
                let Some(cursor) = replica.cursor() else {
                    started_over = true;
                    for push in snapshot(self.thread, &self.transcript, self.feed.cursor(), limit) {
                        let Push::Snapshot(part) = push else {
                            unreachable!()
                        };
                        assert_ne!(replica.snapshot(part), Applied::Lost);
                    }
                    continue;
                };
                if cursor == self.feed.cursor() {
                    return started_over;
                }
                match self.feed.since(cursor) {
                    Some((events, next)) => {
                        assert_ne!(replica.events(cursor, next, &events), Applied::Lost)
                    }
                    None => *replica = Replica::default(),
                }
            }
        }
    }

    #[test]
    fn a_device_follows_and_catches_up_without_starting_over() {
        let mut host = Host::new();
        let mut phone = Replica::default();
        host.happens(prompt(1));
        host.happens(chunk("Hel"));
        assert!(host.send_to(&mut phone, 100));
        for word in ["lo", ", ", "world"] {
            host.happens(chunk(word));
        }
        host.happens(tool("a", "ok"));
        assert!(!host.send_to(&mut phone, 100), "only what was missed");
        assert_eq!(phone.transcript().items(), host.transcript.items());

        // The phone was locked while a lot happened.
        for turn in 2..50 {
            host.happens(prompt(turn));
            host.happens(chunk("working"));
            host.happens(end(turn));
        }
        assert!(!host.send_to(&mut phone, 100));
        assert_eq!(phone.transcript().items(), host.transcript.items());
        assert_eq!(phone.transcript().meta(), host.transcript.meta());
    }

    #[test]
    fn a_cursor_the_feed_no_longer_has_starts_over() {
        let mut host = Host::new();
        let mut phone = Replica::default();
        host.happens(prompt(1));
        host.send_to(&mut phone, 100);
        for _ in 0..FEED_EVENTS + 1 {
            host.happens(end(1));
        }
        assert!(host.feed.since(phone.cursor().unwrap()).is_none());
        assert!(host.send_to(&mut phone, usize::MAX));
        assert_eq!(phone.transcript().items(), host.transcript.items());

        // The host rebuilt the transcript: the same index means something else.
        let before = phone.cursor().unwrap();
        host.feed.reset();
        assert!(host.feed.since(before).is_none());
        assert!(
            host.feed
                .since(Cursor {
                    epoch: host.feed.cursor().epoch,
                    index: 5
                })
                .is_none(),
            "a cursor from the future"
        );
    }

    #[test]
    fn a_feed_stays_small() {
        let mut feed = Feed::new();
        for _ in 0..100 {
            feed.push(&chunk(&"x".repeat(FEED_BYTES / 10)));
        }
        assert!(feed.bytes <= FEED_BYTES);
        assert!(feed.events.len() < 11);
        assert_eq!(feed.cursor().index, 100);
        let first = Cursor {
            epoch: feed.epoch,
            index: feed.start,
        };
        // And pushes stay near their size, however much is missed.
        let (events, next) = feed.since(first).unwrap();
        assert!(next < 100);
        assert!(serde_json::to_vec(&events).unwrap().len() <= PUSH_BYTES + 1024);
    }

    #[test]
    fn text_in_pieces_goes_as_one() {
        let mut feed = Feed::new();
        let start = feed.cursor();
        for piece in ["a", "b", "c"] {
            feed.push(&chunk(piece));
        }
        feed.push(&ThreadEvent::AgentMessageChunk {
            message_id: Some("2".into()),
            text: "d".into(),
        });
        let (events, next) = feed.since(start).unwrap();
        assert_eq!(next, start.index + 4);
        assert_eq!(events.len(), 2);
        assert_eq!(events[0], chunk("abc"));
    }

    #[test]
    fn long_transcripts_come_in_parts_from_the_end() {
        let mut host = Host::new();
        for turn in 0..40 {
            host.happens(prompt(turn));
            host.happens(ThreadEvent::AgentMessageChunk {
                message_id: Some(turn.to_string()),
                text: "y".repeat(20_000),
            });
        }
        let parts = snapshot(host.thread, &host.transcript, host.feed.cursor(), 60);
        assert!(parts.len() > 1);
        for part in &parts {
            assert!(serde_json::to_vec(part).unwrap().len() < PUSH_BYTES + 1024);
        }
        let mut phone = Replica::default();
        host.send_to(&mut phone, 60);
        assert_eq!(phone.omitted(), 20);
        assert_eq!(phone.transcript().items(), &host.transcript.items()[20..]);

        // A part went missing.
        let Push::Snapshot(last) = parts.last().unwrap().clone() else {
            unreachable!()
        };
        assert_eq!(Replica::default().snapshot(last), Applied::Lost);
    }

    #[test]
    fn long_tool_output_is_cut_and_says_so() {
        let mut host = Host::new();
        let mut phone = Replica::default();
        host.send_to(&mut phone, 100);
        host.happens(tool("a", &"é".repeat(TOOL_TEXT)));
        host.send_to(&mut phone, 100);
        let text = |transcript: &Transcript| match &transcript.tool_call("a").unwrap().content[0] {
            ToolContent::Text { text } => text.clone(),
            other => panic!("{other:?}"),
        };
        assert!(text(phone.transcript()).ends_with(CUT_MARK));
        assert!(text(phone.transcript()).len() < TOOL_TEXT + 100);
        assert_eq!(text(&host.transcript).len(), 2 * TOOL_TEXT);

        let call = ToolCall {
            content: vec![ToolContent::Diff {
                path: "/work/a.rs".into(),
                old_text: None,
                new_text: "z".repeat(TOOL_DIFF + 1),
            }],
            raw_input: Some(json!({"command": "ls"})),
            raw_output: Some(json!("z".repeat(TOOL_RAW))),
            ..Default::default()
        };
        let slim = slim_call(&call);
        assert!(matches!(&slim.content[0], ToolContent::Other { summary }
            if summary.starts_with("/work/a.rs") && summary.ends_with(CUT_MARK)));
        assert_eq!(slim.raw_input, call.raw_input);
        assert_eq!(slim.raw_output, None);
    }

    #[test]
    fn long_tool_input_is_cut_and_says_so() {
        let input = |input: Value, call: ToolCall| {
            slim_call(&ToolCall {
                raw_input: Some(input),
                ..call
            })
            .raw_input
        };
        let long = "z".repeat(TOOL_RAW);
        let email = json!({"body": long, "to": "someone@example.com"});

        // Every field is still there, and the long one says it's cut.
        let slim = input(email.clone(), ToolCall::default()).unwrap();
        assert!(is_cut(&slim) && is_short(&slim));
        assert_eq!(slim["to"], email["to"]);
        assert!(slim["body"].as_str().unwrap().starts_with("zzz"));

        // Too many fields for that: the start of it all.
        let many: Vec<String> = (0..TOOL_RAW).map(|n| n.to_string()).collect();
        let slim = input(json!(many), ToolCall::default()).unwrap();
        assert!(is_cut(&slim) && slim.is_string());

        // What the title or a change shows in full needn't come twice.
        let written = ToolCall {
            content: vec![ToolContent::Diff {
                path: "/work/a.rs".into(),
                old_text: None,
                new_text: long.clone(),
            }],
            ..ToolCall::default()
        };
        let slim = input(json!({"content": long, "mode": "0755"}), written);
        assert_eq!(slim, Some(json!({"mode": "0755"})));
        let ran = ToolCall {
            title: long.clone(),
            ..ToolCall::default()
        };
        assert_eq!(input(json!({"command": long}), ran), None);

        // The same goes for updates to a call.
        let patch = ThreadEvent::ToolCallUpdate(helm_core::ToolCallPatch {
            id: "a".into(),
            raw_input: Some(email.clone()),
            ..Default::default()
        });
        let ThreadEvent::ToolCallUpdate(slim) = slim_event(&patch) else {
            unreachable!()
        };
        assert!(is_cut(&slim.raw_input.unwrap()));
    }

    #[test]
    fn input_the_text_already_says_is_not_repeated() {
        let own = |said: &str, value: &str| {
            let content = [ToolContent::Text { text: said.into() }];
            own_input("Run", &content, &json!({ "description": value }))
        };
        assert_eq!(own("Adds columns", "Adds columns"), None);
        assert!(own("Adds columns", "Drops columns").is_some());
        // As Markdown, these don't show all of it.
        for text in [
            "See [this](https://example.com)",
            "Fine <!-- not -->",
            "a\nb",
        ] {
            assert!(own(text, text).is_some(), "{text}");
        }
    }

    #[test]
    fn a_digest_names_what_a_call_would_do() {
        let call = ToolCall {
            title: "mail: send".into(),
            raw_input: Some(json!({"to": "a"})),
            ..ToolCall::default()
        };
        let digest = call_digest(&call);
        assert_eq!(digest.len(), 64);
        let mut later = call.clone();
        later.status = helm_core::ToolStatus::InProgress;
        later.raw_output = Some(json!("sent"));
        assert_eq!(call_digest(&later), digest);
        for change in [
            |call: &mut ToolCall| call.raw_input = Some(json!({"to": "b"})),
            |call: &mut ToolCall| call.title = "mail: delete".into(),
            |call: &mut ToolCall| call.content = vec![ToolContent::Text { text: "x".into() }],
        ] {
            let mut other = call.clone();
            change(&mut other);
            assert_ne!(call_digest(&other), digest);
        }
    }

    #[test]
    fn a_replica_says_what_changed() {
        let mut host = Host::new();
        let mut phone = Replica::default();
        host.happens(prompt(1));
        host.send_to(&mut phone, 100);
        let mut step = |event: ThreadEvent| {
            let from = host.feed.cursor();
            host.happens(event);
            let (events, next) = host.feed.since(from).unwrap();
            phone.events(from, next, &events)
        };
        // The item before it might have been a thought that's now done.
        assert_eq!(step(tool("a", "")), Applied::From(0));
        assert_eq!(step(chunk("Look")), Applied::From(1));
        assert_eq!(step(chunk("ing")), Applied::From(2));
        assert_eq!(step(tool("a", "done")), Applied::From(1));
        // Cancelling settles the tool calls of the whole turn.
        assert_eq!(step(end(1)), Applied::From(0));

        let elsewhere = Cursor { epoch: 1, index: 1 };
        assert_eq!(phone.events(elsewhere, 2, &[]), Applied::Lost);
    }

    #[test]
    fn stamps_never_repeat() {
        let stamps: HashSet<u64> = (0..10_000).map(|_| unique_stamp()).collect();
        assert_eq!(stamps.len(), 10_000);
        // Whole in JSON numbers, which some readers hold as doubles.
        assert!(unique_stamp() < 1 << 53);
    }
}
