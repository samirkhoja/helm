//! Messages between a swarm's agents and the human.
//!
//! Helm never types into a running turn. A message waits in the mailbox until
//! its recipient is idle; the Mailroom then starts a turn whose prompt is a
//! `<helm-messages>` block made by [`delivery_prompt`]. Agents can also read
//! their mail mid-turn with the `inbox_read` tool.

use serde::{Deserialize, Serialize};

/// The longest message body accepted, in bytes.
pub const MAX_MESSAGE_BYTES: usize = 16 * 1024;

/// The sender name Helm itself uses for notes it posts.
pub const HELM: &str = "helm";
/// The name agents use to write to the human.
pub const HUMAN: &str = "human";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MessageKind {
    /// One agent (or the human) writing to another.
    #[default]
    Message,
    /// A worker finished its task.
    Completion,
    /// A worker went idle without finishing.
    Idle,
    /// A worker failed or crashed.
    Failed,
    /// Something Helm noticed, such as new tasks on the board.
    Note,
}

impl MessageKind {
    pub fn key(self) -> &'static str {
        match self {
            MessageKind::Message => "message",
            MessageKind::Completion => "completion",
            MessageKind::Idle => "idle",
            MessageKind::Failed => "failed",
            MessageKind::Note => "note",
        }
    }

    fn from_key(key: &str) -> Self {
        match key {
            "completion" => MessageKind::Completion,
            "idle" => MessageKind::Idle,
            "failed" => MessageKind::Failed,
            "note" => MessageKind::Note,
            _ => MessageKind::Message,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "handle", rename_all = "snake_case")]
pub enum Recipient {
    Agent(String),
    /// Everyone in the swarm except the sender.
    All,
    Human,
}

impl Recipient {
    pub fn label(&self) -> String {
        match self {
            Recipient::Agent(handle) => handle.clone(),
            Recipient::All => "everyone".into(),
            Recipient::Human => "you".into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SwarmMessage {
    /// Order within the swarm, from 1.
    pub seq: u64,
    pub from: String,
    pub to: Recipient,
    pub body: String,
    #[serde(default)]
    pub kind: MessageKind,
    pub at: i64,
    /// Handles (and [`HUMAN`]) that haven't received it yet.
    #[serde(default)]
    pub pending: Vec<String>,
    /// For Helm's "tasks ready" notes: the tasks it announces, so a note
    /// that went stale before delivery can be dropped.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tasks: Vec<u32>,
}

impl SwarmMessage {
    pub fn is_pending_for(&self, handle: &str) -> bool {
        self.pending.iter().any(|pending| pending == handle)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mailbox {
    pub messages: Vec<SwarmMessage>,
}

impl Mailbox {
    /// Adds a message for `recipients` and returns its sequence number.
    pub fn post(
        &mut self,
        from: &str,
        to: Recipient,
        recipients: Vec<String>,
        body: &str,
        kind: MessageKind,
        now: i64,
    ) -> u64 {
        let seq = self.messages.last().map(|message| message.seq).unwrap_or(0) + 1;
        self.messages.push(SwarmMessage {
            seq,
            from: from.to_string(),
            to,
            body: body.to_string(),
            kind,
            at: now,
            pending: recipients,
            tasks: Vec::new(),
        });
        seq
    }

    /// Messages still waiting for `handle`, oldest first.
    pub fn pending_for(&self, handle: &str) -> Vec<&SwarmMessage> {
        self.messages
            .iter()
            .filter(|message| message.is_pending_for(handle))
            .collect()
    }

    pub fn pending_count(&self, handle: &str) -> usize {
        self.messages
            .iter()
            .filter(|message| message.is_pending_for(handle))
            .count()
    }

    /// Marks everything waiting for `handle` as received and returns it,
    /// with the sequence numbers that changed.
    pub fn take_for(&mut self, handle: &str) -> Vec<SwarmMessage> {
        let mut taken = Vec::new();
        for message in &mut self.messages {
            if let Some(index) = message.pending.iter().position(|pending| pending == handle) {
                message.pending.remove(index);
                taken.push(message.clone());
            }
        }
        taken
    }

    /// Handles with mail waiting (not counting the human).
    pub fn waiting_handles(&self) -> Vec<String> {
        let mut handles: Vec<String> = Vec::new();
        for message in &self.messages {
            for handle in &message.pending {
                if handle != HUMAN && !handles.contains(handle) {
                    handles.push(handle.clone());
                }
            }
        }
        handles
    }
}

const OPEN: &str = "<helm-messages>";
const CLOSE: &str = "</helm-messages>";

/// The prompt that delivers `messages` to an agent.
pub fn delivery_prompt(messages: &[SwarmMessage]) -> String {
    let mut prompt = String::from(OPEN);
    prompt.push('\n');
    for message in messages {
        prompt.push_str(&format!(
            "<message from=\"{}\" kind=\"{}\">\n{}\n</message>\n",
            attribute(&message.from),
            message.kind.key(),
            message.body.replace("</message>", "<\\/message>")
        ));
    }
    prompt.push_str(CLOSE);
    prompt.push_str(
        "\nThese arrived from your swarm while you were idle. Act on them if they need it; \
         reply with message_send only when there is something to say.",
    );
    prompt
}

fn attribute(value: &str) -> String {
    value.replace('"', "'").replace(['<', '>'], "")
}

/// One message from a delivery prompt, for display.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IncomingMessage {
    pub from: String,
    pub kind: MessageKind,
    pub body: String,
}

/// Reads the messages back out of a prompt made by [`delivery_prompt`].
pub fn parse_delivery(prompt: &str) -> Option<Vec<IncomingMessage>> {
    let start = prompt.find(OPEN)? + OPEN.len();
    let end = prompt[start..].find(CLOSE)? + start;
    let mut rest = &prompt[start..end];
    let mut messages = Vec::new();
    while let Some(open) = rest.find("<message ") {
        let after = &rest[open..];
        let header_end = after.find(">\n")?;
        let header = &after[..header_end];
        let body_start = header_end + 2;
        let body_end = after[body_start..].find("\n</message>")? + body_start;
        messages.push(IncomingMessage {
            from: header_value(header, "from").unwrap_or_default(),
            kind: MessageKind::from_key(&header_value(header, "kind").unwrap_or_default()),
            body: after[body_start..body_end].replace("<\\/message>", "</message>"),
        });
        rest = &after[body_end + "\n</message>".len()..];
    }
    Some(messages)
}

fn header_value(header: &str, name: &str) -> Option<String> {
    let key = format!("{name}=\"");
    let start = header.find(&key)? + key.len();
    let end = header[start..].find('"')? + start;
    Some(header[start..end].to_string())
}
