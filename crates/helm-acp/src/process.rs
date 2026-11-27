//! Child-process management for agent harnesses.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

/// How to launch an agent process.
#[derive(Clone, Debug)]
pub struct AgentLaunch {
    /// Absolute path of the program to run.
    pub program: PathBuf,
    pub args: Vec<String>,
    /// Full environment for the child. The parent's environment is not inherited.
    pub env: Vec<(String, String)>,
    /// Working directory; also the ACP session's `cwd`.
    pub cwd: PathBuf,
}

impl AgentLaunch {
    pub fn display_command(&self) -> String {
        let mut parts = vec![self.program.display().to_string()];
        parts.extend(self.args.iter().cloned());
        parts.join(" ")
    }
}

const STDERR_TAIL_LINES: usize = 200;

/// A running agent process. Dropping it terminates the process group.
pub(crate) struct AgentProcess {
    pid: u32,
    exited: Arc<AtomicBool>,
    exit_rx: async_channel::Receiver<Option<ExitStatus>>,
    stderr: Arc<Mutex<VecDeque<String>>>,
}

pub(crate) struct ProcessPipes {
    pub stdin: ChildStdin,
    pub stdout: ChildStdout,
}

impl AgentProcess {
    pub fn spawn(launch: &AgentLaunch) -> std::io::Result<(Self, ProcessPipes)> {
        let mut command = Command::new(&launch.program);
        command
            .args(&launch.args)
            .current_dir(&launch.cwd)
            .env_clear()
            .envs(launch.env.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            // Own process group, so npx/node wrappers die together with the agent.
            command.process_group(0);
        }

        let mut child = command.spawn()?;
        let stdin = child.stdin.take().expect("piped stdin");
        let stdout = child.stdout.take().expect("piped stdout");
        let stderr_pipe = child.stderr.take().expect("piped stderr");
        let pid = child.id();

        let stderr = Arc::new(Mutex::new(VecDeque::new()));
        {
            let stderr = stderr.clone();
            thread::Builder::new()
                .name(format!("agent-{pid}-stderr"))
                .spawn(move || {
                    for line in BufReader::new(stderr_pipe).lines() {
                        let Ok(line) = line else { break };
                        tracing::debug!(target: "helm_acp::stderr", pid, "{line}");
                        let mut tail = stderr.lock().unwrap();
                        if tail.len() == STDERR_TAIL_LINES {
                            tail.pop_front();
                        }
                        tail.push_back(line);
                    }
                })?;
        }

        let exited = Arc::new(AtomicBool::new(false));
        let (exit_tx, exit_rx) = async_channel::bounded(1);
        {
            let exited = exited.clone();
            thread::Builder::new()
                .name(format!("agent-{pid}-wait"))
                .spawn(move || {
                    let status = wait(child);
                    exited.store(true, Ordering::SeqCst);
                    let _ = exit_tx.try_send(status);
                })?;
        }

        Ok((
            Self {
                pid,
                exited,
                exit_rx,
                stderr,
            },
            ProcessPipes { stdin, stdout },
        ))
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn stderr_tail(&self, lines: usize) -> String {
        let tail = self.stderr.lock().unwrap();
        let skip = tail.len().saturating_sub(lines);
        tail.iter()
            .skip(skip)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Waits for the process to exit (after [`Self::terminate`] or on its own).
    pub async fn wait(&self) -> Option<ExitStatus> {
        self.exit_rx.recv().await.ok().flatten()
    }

    /// Asks the process group to stop, escalating to a hard kill after a grace period.
    pub fn terminate(&self) {
        if self.exited.load(Ordering::SeqCst) {
            return;
        }
        signal_group(self.pid, Signal::Term);
        let pid = self.pid;
        let exited = self.exited.clone();
        let _ = thread::Builder::new()
            .name(format!("agent-{pid}-reaper"))
            .spawn(move || {
                thread::sleep(Duration::from_secs(2));
                if !exited.load(Ordering::SeqCst) {
                    signal_group(pid, Signal::Kill);
                }
            });
    }
}

impl Drop for AgentProcess {
    fn drop(&mut self) {
        self.terminate();
    }
}

fn wait(mut child: Child) -> Option<ExitStatus> {
    child.wait().ok()
}

enum Signal {
    Term,
    Kill,
}

#[cfg(unix)]
fn signal_group(pid: u32, signal: Signal) {
    let signal = match signal {
        Signal::Term => libc::SIGTERM,
        Signal::Kill => libc::SIGKILL,
    };
    // SAFETY: plain syscall; a negative pid addresses the process group we created.
    unsafe {
        libc::kill(-(pid as libc::pid_t), signal);
    }
}

#[cfg(not(unix))]
fn signal_group(pid: u32, _signal: Signal) {
    // TODO(windows): put agents in a Job Object so the whole tree is terminated.
    let _ = Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}
