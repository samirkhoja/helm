//! Helm's logs, in `<data folder>/logs`:
//!
//! - `helm.log`: Helm's own log, also written to stderr. It moves to
//!   `helm.1.log` at [`HELM_LOG_MAX_BYTES`], keeping [`HELM_LOG_KEEP`] old
//!   files.
//! - `agents/<thread id>.log`: each thread's agent's stderr (see
//!   [`helm_acp::AgentLaunch::stderr_log`]). Logs untouched for
//!   [`AGENT_LOG_MAX_AGE`] go at startup, and the oldest go while the folder
//!   holds more than [`AGENT_LOGS_MAX_BYTES`].
//!
//! `HELM_LOG` sets what's logged, as a `tracing` filter (`helm=debug`; the
//! agents' stderr lines are `helm_acp::stderr=debug`). Helm logs what it does,
//! never prompts, replies, API keys or environment values.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use gpui_kit::App;
use helm_acp::log_file::CappedLog;
use helm_core::ThreadId;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::prelude::*;

const HELM_LOG_MAX_BYTES: u64 = 4 * 1024 * 1024;
const HELM_LOG_KEEP: usize = 2;
const AGENT_LOG_MAX_AGE: Duration = Duration::from_secs(14 * 24 * 60 * 60);
const AGENT_LOGS_MAX_BYTES: u64 = 50 * 1024 * 1024;

/// Everything from Helm's crates at info and up, warnings from the rest.
const DEFAULT_FILTER: &str = "warn,helm=info";

/// `<data folder>/logs`.
pub fn logs_dir() -> Option<PathBuf> {
    Some(crate::app_state::data_dir()?.join("logs"))
}

fn helm_log() -> Option<PathBuf> {
    Some(logs_dir()?.join("helm.log"))
}

fn agent_logs_dir() -> Option<PathBuf> {
    Some(logs_dir()?.join("agents"))
}

/// Where `thread`'s agent keeps its stderr.
pub fn agent_log(thread: ThreadId) -> Option<PathBuf> {
    Some(agent_logs_dir()?.join(format!("{thread}.log")))
}

/// Logs to stderr and to `helm.log`, and logs panics.
pub fn init() {
    let filter =
        EnvFilter::try_from_env("HELM_LOG").unwrap_or_else(|_| EnvFilter::new(DEFAULT_FILTER));
    let file = helm_log().map(|path| CappedLog::open(path, HELM_LOG_MAX_BYTES, HELM_LOG_KEEP));
    let (file, file_error) = match file {
        Some(Ok(log)) => (Some(log), None),
        Some(Err(error)) => (None, Some(error)),
        None => (None, None),
    };
    let path = file.as_ref().map(|log| log.path().to_path_buf());
    let file_layer = file.map(|log| {
        tracing_subscriber::fmt::layer()
            .with_ansi(false)
            .with_writer(Mutex::new(log))
    });
    let stderr_layer = tracing_subscriber::fmt::layer().with_writer(std::io::stderr);
    let _ = tracing_subscriber::registry()
        .with(filter)
        .with(stderr_layer)
        .with(file_layer)
        .try_init();

    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        tracing::error!(target: "helm::panic", "{info}");
        previous(info);
    }));

    let log = path.map_or_else(|| "stderr only".into(), |path| path.display().to_string());
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        os = std::env::consts::OS,
        arch = std::env::consts::ARCH,
        %log,
        "Helm started"
    );
    if let Some(error) = file_error {
        tracing::warn!(%error, "couldn't open helm.log; logging to stderr only");
    }
    if let Some(dir) = agent_logs_dir() {
        let _ = std::thread::Builder::new()
            .name("prune-agent-logs".into())
            .spawn(move || prune(&dir, SystemTime::now()));
    }
}

/// Shows the logs folder in Finder (or the platform's file manager), with
/// `helm.log` selected.
pub fn reveal(cx: &mut App) {
    let Some(dir) = logs_dir() else {
        return;
    };
    match helm_log().filter(|path| path.exists()) {
        Some(log) => cx.reveal_path(&log),
        None => {
            if let Err(error) = helm_acp::log_file::create_private_dir(&dir) {
                tracing::warn!(%error, "couldn't create the logs folder");
            }
            cx.open_with_system(&dir);
        }
    }
}

/// Deletes agent logs older than [`AGENT_LOG_MAX_AGE`], then the oldest of
/// the rest while they add up to more than [`AGENT_LOGS_MAX_BYTES`].
fn prune(dir: &Path, now: SystemTime) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut logs: Vec<(PathBuf, SystemTime, u64)> = entries
        .flatten()
        .filter_map(|entry| {
            let metadata = entry.metadata().ok().filter(|meta| meta.is_file())?;
            Some((entry.path(), metadata.modified().ok()?, metadata.len()))
        })
        .filter(|(path, _, _)| path.extension().is_some_and(|ext| ext == "log"))
        .collect();
    logs.sort_by_key(|(_, modified, _)| *modified);
    let mut total: u64 = logs.iter().map(|(_, _, len)| len).sum();
    for (path, modified, len) in logs {
        let stale = now
            .duration_since(modified)
            .is_ok_and(|age| age > AGENT_LOG_MAX_AGE);
        if (stale || total > AGENT_LOGS_MAX_BYTES) && std::fs::remove_file(&path).is_ok() {
            total -= len;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs::File;

    use super::*;

    fn touch(path: &Path, len: u64, modified: SystemTime) {
        let file = File::create(path).unwrap();
        file.set_len(len).unwrap();
        file.set_modified(modified).unwrap();
    }

    #[test]
    fn pruning_drops_stale_logs_then_the_oldest_past_the_cap() {
        let dir = tempfile::tempdir().unwrap();
        let now = SystemTime::now();
        let day = Duration::from_secs(24 * 60 * 60);
        let mb = 1024 * 1024;
        touch(&dir.path().join("stale.log"), 10, now - 20 * day);
        touch(&dir.path().join("oldest.log"), 30 * mb, now - 3 * day);
        touch(&dir.path().join("older.1.log"), 20 * mb, now - 2 * day);
        touch(&dir.path().join("newest.log"), 20 * mb, now - day);
        touch(&dir.path().join("notes.txt"), 10, now - 30 * day);

        prune(dir.path(), now);

        let mut left: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(left, ["newest.log", "notes.txt", "older.1.log"]);
    }
}
