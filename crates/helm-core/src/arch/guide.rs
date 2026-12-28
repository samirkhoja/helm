//! What agents are told about making a diagram. Its examples are checked by
//! the tests, so they always work.

use serde_json::{Value, json};

const HOW: &str = "\
A diagram is something to try, not a picture: the human changes a control, takes a branch or \
fires an event, and sees what follows. Make one about one question (\"What happens when an agent \
needs me to sign in?\"). How parts connect belongs on the map instead.

Send { id, diagram }. It replaces any diagram with that id. The parts of a diagram:
- title, summary: the question, and what there is to see.
- nodes [{ id, component?, label?, detail?, when? }]: 2 to 12. Give component for a part that's on \
the map; it brings its name and links there.
- edges [{ from, to, label?, when? }]: at most 20.
- controls: what the human sets. A switch { id, label, kind: \"switch\", start? }, a choice \
{ ..., kind: \"choice\", options: [{ id, label }] } or a slider { ..., kind: \"slider\", min, max, \
step, start?, unit? }. Ids are like_this. Each has to change something.
- values [{ id, label, formula, unit?, over? }]: numbers worked out from the controls. over names a \
slider to draw it over as a chart.
- notes [{ text, when? }]: what to take away, for how things are set.
Then one of these, if it's walked through:
- steps [{ id?, from, to?, label, when?, set?, next? }]: played in order. next is where it can go: \
[{ to, label, when? }] branches, with the human picking when several apply; [] ends there; left \
out, the next step follows.
- start, the first state: nodes are states, and edges are events the human clicks. An edge's set \
changes controls: { \"tries\": \"tries + 1\" }.

when, formula and set are formulas over control and value ids: and or not == != < <= > >= + - * / \
% ( ) a ? b : c, min max pow round floor ceil abs sqrt log. A choice compares with 'an option id'. \
Any label, detail or note can hold one in braces: \"Tries: {tries}\".

A part whose when doesn't hold is dimmed.

Ids: nodes and steps like-this, controls and values like_this. At most 12 nodes, 20 edges, 5 \
controls, 4 values, 20 steps and 8 notes; in characters, title 60, summary and notes 140, node \
label 28 and detail 40, edge label 40, control and branch label 44, step label 100. Around 8 steps \
reads best: tell the main ways it goes, and leave rare cases to a note. Only say what the code \
does; read it first.";

/// A switch that changes the path, and a branch the human takes.
pub(super) fn steps_example() -> Value {
    json!({
        "title": "Uploading a file",
        "summary": "What a dropped connection costs, with and without resuming.",
        "controls": [
            { "id": "resume", "label": "Resumable uploads", "kind": "switch", "start": true }
        ],
        "nodes": [
            { "id": "phone", "label": "Phone" },
            { "id": "server", "label": "Server" },
            { "id": "parts", "label": "Saved parts", "when": "resume" }
        ],
        "edges": [
            { "from": "server", "to": "parts", "label": "keeps", "when": "resume" }
        ],
        "steps": [
            { "from": "phone", "to": "server", "label": "The upload starts",
              "next": [
                { "to": "done", "label": "It gets through" },
                { "to": "drop", "label": "The connection drops" }
              ] },
            { "id": "drop", "from": "server", "label": "Half the file has arrived",
              "next": [
                { "to": "again", "when": "resume" },
                { "to": "over", "when": "not resume" }
              ] },
            { "id": "again", "from": "phone", "to": "server",
              "label": "The phone sends only the missing parts",
              "next": [{ "to": "done", "label": "" }] },
            { "id": "over", "from": "phone", "to": "server",
              "label": "The phone sends the whole file again" },
            { "id": "done", "from": "server", "label": "The server has the file", "next": [] }
        ],
        "notes": [
            { "text": "Without resuming, a drop costs everything sent so far.", "when": "not resume" }
        ]
    })
}

/// States with events between them, and a counter.
pub(super) fn states_example() -> Value {
    json!({
        "title": "A job's life",
        "summary": "When a failed job is tried again, and when it's given up on.",
        "controls": [
            { "id": "tries", "label": "Tries so far", "kind": "slider",
              "min": 0, "max": 3, "step": 1, "start": 0 }
        ],
        "nodes": [
            { "id": "queued", "label": "Queued" },
            { "id": "running", "label": "Running", "detail": "try {tries} of 3" },
            { "id": "done", "label": "Done" },
            { "id": "dead", "label": "Given up" }
        ],
        "start": "queued",
        "edges": [
            { "from": "queued", "to": "running", "label": "a worker is free",
              "set": { "tries": "tries + 1" } },
            { "from": "running", "to": "done", "label": "it works" },
            { "from": "running", "to": "queued", "label": "it fails", "when": "tries < 3" },
            { "from": "running", "to": "dead", "label": "it fails again", "when": "tries >= 3" }
        ]
    })
}

/// A slider, a number worked out from it, and its chart.
pub(super) fn values_example() -> Value {
    json!({
        "title": "Batching writes",
        "summary": "What waiting longer before a save buys, and what it costs.",
        "controls": [
            { "id": "wait", "label": "Wait before saving", "kind": "slider",
              "min": 10, "max": 500, "step": 10, "start": 60, "unit": "ms" }
        ],
        "values": [
            { "id": "saves", "label": "Saves", "formula": "1000 / wait", "unit": "/s", "over": "wait" }
        ],
        "nodes": [
            { "id": "stream", "label": "Reply streaming in" },
            { "id": "disk", "label": "Disk", "detail": "{saves}" }
        ],
        "edges": [{ "from": "stream", "to": "disk", "label": "every {wait}" }],
        "notes": [
            { "text": "A crash now loses up to {wait} of the reply.", "when": "wait >= 200" }
        ]
    })
}

pub(super) fn guide() -> Value {
    json!({
        "how": HOW,
        "examples": {
            "steps that branch": steps_example(),
            "states and events": states_example(),
            "numbers and a chart": values_example(),
        }
    })
}
