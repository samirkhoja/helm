//! The hub: a local socket inside the Helm app that bridges connect to.

use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use interprocess::local_socket::prelude::*;
use interprocess::local_socket::{ListenerOptions, Stream};
use serde_json::Value;

use helm_core::swarm::{SwarmRole, ToolDef, ToolReply, tools_for};
use helm_core::{ProjectId, SwarmId, ThreadId};
use helm_core::{arch, board, cto};

use crate::Shared;
use crate::protocol::{self, Handling};

/// The longest JSON-RPC message accepted, in bytes.
const MAX_LINE: u64 = 4 * 1024 * 1024;

/// Who is on the other end of a connection, as their token says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Caller {
    pub thread: ThreadId,
    /// The agent's name ("Claude Code"), noted on what it records.
    pub agent: String,
    /// The checkout whose architecture it keeps, when that's tracked.
    pub arch: Option<PathBuf>,
    /// Its place in a swarm; `None` for a solo thread.
    pub member: Option<Member>,
    /// The issue it works on, from a project's board.
    pub issue: Option<IssueSeat>,
    /// What it does for the CTO, when it's one of its runs. It has no other
    /// tools then.
    pub cto: Option<cto::Job>,
}

/// The issue on a project's board that an agent works on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IssueSeat {
    pub project: ProjectId,
    pub number: u32,
}

/// An agent's place in a swarm.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Member {
    pub swarm: SwarmId,
    pub handle: String,
    pub role: SwarmRole,
}

impl Caller {
    /// The tools it can call.
    pub fn tools(&self) -> Vec<ToolDef> {
        if let Some(job) = self.cto {
            return cto::tool_defs(job);
        }
        let mut tools = self
            .member
            .as_ref()
            .map(|member| tools_for(member.role))
            .unwrap_or_default();
        if self.issue.is_some() {
            tools.extend(board::tool_defs());
        }
        if self.arch.is_some() {
            tools.extend(arch::tool_defs());
        }
        tools
    }
}

/// Runs tools for the hub, each one the caller was offered. Called on hub
/// threads; implementations may block while the app does the work.
pub trait Backend: Send + Sync + 'static {
    fn call(&self, caller: &Caller, tool: &str, arguments: Value) -> ToolReply;

    /// An agent's MCP client connected and initialized.
    fn connected(&self, _caller: &Caller) {}

    /// An agent's MCP connection closed.
    fn disconnected(&self, _caller: &Caller) {}
}

struct Inner {
    socket: String,
    /// The private folder holding the socket (Unix).
    folder: Option<PathBuf>,
    callers: Mutex<HashMap<String, Caller>>,
    backend: Arc<dyn Backend>,
}

/// The running hub. Cheap to clone.
#[derive(Clone)]
pub struct Hub {
    inner: Arc<Inner>,
}

impl Hub {
    /// Starts listening on a fresh private socket.
    pub fn start(backend: Arc<dyn Backend>) -> io::Result<Self> {
        let suffix = hex(&random_bytes::<6>()?);
        #[cfg(unix)]
        let (socket, folder) = {
            use std::os::unix::fs::DirBuilderExt;
            let folder = std::env::temp_dir().join(format!("helm-{suffix}"));
            std::fs::DirBuilder::new().mode(0o700).create(&folder)?;
            let socket = folder.join("mcp.sock").to_string_lossy().into_owned();
            (socket, Some(folder))
        };
        #[cfg(not(unix))]
        let (socket, folder) = (format!("helm-mcp-{suffix}"), None);

        let listener = ListenerOptions::new()
            .name(crate::socket_name(&socket)?)
            .create_sync()?;
        let inner = Arc::new(Inner {
            socket,
            folder,
            callers: Mutex::new(HashMap::new()),
            backend,
        });
        let accepting = inner.clone();
        std::thread::Builder::new()
            .name("helm-mcp-hub".into())
            .spawn(move || {
                for connection in listener.incoming() {
                    match connection {
                        Ok(connection) => {
                            let inner = accepting.clone();
                            let _ = std::thread::Builder::new()
                                .name("helm-mcp-conn".into())
                                .spawn(move || serve(connection, inner));
                        }
                        Err(error) => tracing::warn!(%error, "MCP hub accept failed"),
                    }
                }
            })?;
        Ok(Self { inner })
    }

    /// The socket name bridges connect to (for [`crate::SOCKET_ENV`]).
    pub fn socket(&self) -> &str {
        &self.inner.socket
    }

    /// Issues a token for `caller`. Any earlier token for the same thread
    /// stops working.
    pub fn register(&self, caller: Caller) -> io::Result<String> {
        let token = hex(&random_bytes::<32>()?);
        let mut callers = self.inner.callers.lock().unwrap_or_else(|e| e.into_inner());
        callers.retain(|_, existing| existing.thread != caller.thread);
        callers.insert(token.clone(), caller);
        Ok(token)
    }

    /// Stops accepting a thread's token.
    pub fn revoke(&self, thread: ThreadId) {
        let mut callers = self.inner.callers.lock().unwrap_or_else(|e| e.into_inner());
        callers.retain(|_, caller| caller.thread != thread);
    }

    /// Removes the socket file; call when the app quits.
    pub fn shutdown(&self) {
        if let Some(folder) = &self.inner.folder {
            let _ = std::fs::remove_dir_all(folder);
        }
    }

    fn caller(inner: &Inner, token: &str) -> Option<Caller> {
        inner
            .callers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(token)
            .cloned()
    }
}

/// Serves one bridge connection until it closes.
fn serve(connection: Stream, inner: Arc<Inner>) {
    let shared = Shared(Arc::new(connection));
    let mut reader = BufReader::new(shared.clone());
    let writer = Arc::new(Mutex::new(shared));

    let mut line = String::new();
    if read_line(&mut reader, &mut line).unwrap_or(0) == 0 {
        return;
    }
    let token = line
        .trim_end()
        .strip_prefix(crate::HANDSHAKE)
        .map(str::trim)
        .unwrap_or_default();
    let Some(caller) = Hub::caller(&inner, token) else {
        let _ = write_line(&writer, &format!("{} denied", crate::HANDSHAKE));
        return;
    };
    if write_line(&writer, &format!("{} ok", crate::HANDSHAKE)).is_err() {
        return;
    }

    let mut calls = Vec::new();
    let mut connected = false;
    loop {
        line.clear();
        match read_line(&mut reader, &mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        if line.trim().is_empty() {
            continue;
        }
        let message: Value = match serde_json::from_str(&line) {
            Ok(message) => message,
            Err(_) => {
                let _ = write_json(&writer, &protocol::parse_error());
                continue;
            }
        };
        // JSON-RPC batches (older MCP revisions) are answered one by one.
        let messages = match message {
            Value::Array(messages) => messages,
            message => vec![message],
        };
        for message in messages {
            match protocol::handle(&caller, &message) {
                Handling::Reply(reply) => {
                    if !connected
                        && message.get("method").and_then(Value::as_str) == Some("initialize")
                    {
                        connected = true;
                        inner.backend.connected(&caller);
                    }
                    let _ = write_json(&writer, &reply);
                }
                Handling::Call {
                    id,
                    tool,
                    arguments,
                } => {
                    // Tools may wait on the app; keep reading meanwhile.
                    let (backend, caller, writer) =
                        (inner.backend.clone(), caller.clone(), writer.clone());
                    calls.push(std::thread::spawn(move || {
                        let reply = backend.call(&caller, &tool, arguments);
                        let _ = write_json(&writer, &protocol::tool_result(id, &reply));
                    }));
                    calls.retain(|call| !call.is_finished());
                }
                Handling::Nothing => {}
            }
        }
    }
    for call in calls {
        let _ = call.join();
    }
    if connected {
        inner.backend.disconnected(&caller);
    }
}

/// Reads one line, refusing absurdly long ones.
fn read_line(reader: &mut impl BufRead, line: &mut String) -> io::Result<usize> {
    let read = reader.by_ref().take(MAX_LINE).read_line(line)?;
    if read as u64 >= MAX_LINE && !line.ends_with('\n') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "message too long",
        ));
    }
    Ok(read)
}

fn write_json(writer: &Mutex<Shared>, value: &Value) -> io::Result<()> {
    write_line(writer, &value.to_string())
}

fn write_line(writer: &Mutex<Shared>, line: &str) -> io::Result<()> {
    let mut writer = writer.lock().unwrap_or_else(|e| e.into_inner());
    writer.write_all(line.as_bytes())?;
    writer.write_all(b"\n")?;
    writer.flush()
}

fn random_bytes<const N: usize>() -> io::Result<[u8; N]> {
    let mut bytes = [0u8; N];
    getrandom::fill(&mut bytes).map_err(|error| io::Error::other(error.to_string()))?;
    Ok(bytes)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
