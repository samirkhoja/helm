//! `helm mcp-bridge`: the command an agent's harness launches as Helm's MCP
//! server. It connects to the hub, proves who it is with its token, and then
//! copies MCP messages between its stdio and the hub.

use std::fmt;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::sync::{Arc, mpsc};

use interprocess::local_socket::Stream;
use interprocess::local_socket::prelude::*;

use crate::Shared;

#[derive(Debug)]
pub enum BridgeError {
    MissingEnv(&'static str),
    Connect(io::Error),
    Denied,
    Io(io::Error),
}

impl fmt::Display for BridgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BridgeError::MissingEnv(name) => {
                write!(
                    f,
                    "{name} isn't set; this command is run by Helm for its agents"
                )
            }
            BridgeError::Connect(error) => {
                write!(
                    f,
                    "can't reach Helm ({error}); is the Helm app still running?"
                )
            }
            BridgeError::Denied => {
                f.write_str("Helm refused the token; the agent's session may have been restarted")
            }
            BridgeError::Io(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for BridgeError {}

/// Runs the bridge on this process's stdio. Returns the exit code.
pub fn run() -> i32 {
    let socket = std::env::var(crate::SOCKET_ENV);
    let token = std::env::var(crate::TOKEN_ENV);
    let result = match (socket, token) {
        (Err(_), _) => Err(BridgeError::MissingEnv(crate::SOCKET_ENV)),
        (_, Err(_)) => Err(BridgeError::MissingEnv(crate::TOKEN_ENV)),
        (Ok(socket), Ok(token)) => pipe(&socket, &token, io::stdin(), io::stdout()),
    };
    match result {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("helm mcp-bridge: {error}");
            1
        }
    }
}

/// Connects to the hub at `socket` and copies `input` to it and its replies
/// to `output`, until either side closes.
pub fn pipe<R, W>(socket: &str, token: &str, input: R, output: W) -> Result<(), BridgeError>
where
    R: Read + Send + 'static,
    W: Write + Send + 'static,
{
    let name = crate::socket_name(socket).map_err(BridgeError::Connect)?;
    let stream = Shared(Arc::new(
        Stream::connect(name).map_err(BridgeError::Connect)?,
    ));
    let mut send = stream.clone();
    send.write_all(format!("{} {token}\n", crate::HANDSHAKE).as_bytes())
        .and_then(|()| send.flush())
        .map_err(BridgeError::Io)?;
    let mut reader = BufReader::new(stream);
    let mut answer = String::new();
    reader.read_line(&mut answer).map_err(BridgeError::Io)?;
    if answer.trim_end() != format!("{} ok", crate::HANDSHAKE) {
        return Err(BridgeError::Denied);
    }

    let (done, finished) = mpsc::channel::<()>();
    let upstream_done = done.clone();
    std::thread::spawn(move || {
        let mut input = input;
        let _ = io::copy(&mut input, &mut send);
        let _ = upstream_done.send(());
    });
    std::thread::spawn(move || {
        let mut output = output;
        let mut line = Vec::new();
        loop {
            line.clear();
            match reader.read_until(b'\n', &mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if output
                        .write_all(&line)
                        .and_then(|()| output.flush())
                        .is_err()
                    {
                        break;
                    }
                }
            }
        }
        let _ = done.send(());
    });
    // Whichever side closes first ends the bridge.
    let _ = finished.recv();
    Ok(())
}
