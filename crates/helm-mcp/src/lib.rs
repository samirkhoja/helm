//! Helm's MCP server.
//!
//! Every agent in a swarm, and every one working in a repository whose
//! architecture is tracked, gets one MCP server entry in its ACP `session/new`:
//! `helm mcp-bridge`, with a socket name and a token in its environment. The
//! agent's harness launches that command and speaks MCP (newline-delimited
//! JSON-RPC) on its stdio. The bridge is a plain pipe: it connects to the
//! [`Hub`] inside the running Helm app, sends its token, and copies bytes both
//! ways. The hub knows who is calling from the token alone, answers MCP's
//! `initialize` and `tools/list` itself, and hands each `tools/call` to a
//! [`Backend`] (the app). Which tools an agent has depends on both: see
//! [`Caller::tools`].
//!
//! No async runtime: the hub uses a thread per connection, which is plenty for
//! a few dozen agents.

pub mod bridge;
mod hub;
mod protocol;

pub use hub::{Backend, Caller, Hub, IssueSeat, Member};

/// The environment variable that names the hub's socket.
pub const SOCKET_ENV: &str = "HELM_MCP_SOCKET";
/// The environment variable holding the agent's token.
pub const TOKEN_ENV: &str = "HELM_MCP_TOKEN";
/// The first line a bridge sends, followed by a space and its token.
pub const HANDSHAKE: &str = "HELM-MCP/1";
/// The MCP server name agents see (tools show up as `mcp__helm__…`).
pub const SERVER_NAME: &str = "helm";

/// One connection shared by a reading and a writing thread (`&Stream` is both
/// `Read` and `Write`).
#[derive(Clone)]
pub(crate) struct Shared(pub std::sync::Arc<interprocess::local_socket::Stream>);

impl std::io::Read for Shared {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        (&*self.0).read(buf)
    }
}

impl std::io::Write for Shared {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        (&*self.0).write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        (&*self.0).flush()
    }
}

/// A local socket name for `name`: a file path on Unix, a named pipe on Windows.
pub(crate) fn socket_name(name: &str) -> std::io::Result<interprocess::local_socket::Name<'_>> {
    use interprocess::local_socket::prelude::*;
    #[cfg(unix)]
    {
        name.to_fs_name::<interprocess::local_socket::GenericFilePath>()
    }
    #[cfg(not(unix))]
    {
        name.to_ns_name::<interprocess::local_socket::GenericNamespaced>()
    }
}
