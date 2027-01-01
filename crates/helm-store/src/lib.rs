//! Helm's local store.
//!
//! One SQLite file holds projects, threads and each thread's normalized event
//! log. Writes go through a dedicated writer thread that batches them into a
//! transaction every few tens of milliseconds, merging streamed text chunks so
//! a long reply is stored as a handful of rows rather than thousands. Reads use
//! their own connection.

mod attachments;
mod coalesce;
mod cto;
mod migrations;
mod records;
mod writer;

use std::path::{Path, PathBuf};
use std::sync::mpsc;

use anyhow::{Context as _, Result};
use helm_core::board::Board;
use helm_core::swarm::{Swarm, SwarmMessage};
use helm_core::{ProjectId, SwarmId, ThreadEvent, ThreadId};
use rusqlite::{Connection, OptionalExtension as _, params};

pub use cto::{SavedCto, Switches};
pub use records::{
    ArchDecisionRecord, ProjectRecord, RemoteAuditRecord, RemoteDeviceRecord, ThreadRecord, now_ms,
};
use writer::Op;

/// A handle to the store. Cheap to clone; writes are asynchronous and ordered.
#[derive(Clone)]
pub struct Store {
    path: PathBuf,
    ops: mpsc::Sender<Op>,
}

impl Store {
    /// Opens (creating if needed) the database at `path` and starts its writer.
    pub fn open(path: &Path) -> Result<Self> {
        prepare_file(path)?;
        let mut conn = open_connection(path)?;
        migrations::run(&mut conn).context("migrating the Helm database")?;
        let ops = writer::spawn(conn, attachments::dir(path))?;
        Ok(Self {
            path: path.to_path_buf(),
            ops,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn save_project(&self, project: ProjectRecord) {
        self.send(Op::SaveProject(project));
    }

    pub fn save_thread(&self, thread: ThreadRecord) {
        self.send(Op::SaveThread(thread));
    }

    /// Appends events to a thread's log, in order.
    pub fn append_events(&self, thread: ThreadId, events: Vec<ThreadEvent>) {
        if !events.is_empty() {
            self.send(Op::AppendEvents { thread, events });
        }
    }

    /// Where Helm's copies of the pictures attached in `thread` go. The
    /// folder may not exist yet. It's removed with the thread.
    pub fn attachments_dir(&self, thread: ThreadId) -> PathBuf {
        attachments::dir(&self.path).join(thread.to_string())
    }

    pub fn delete_thread(&self, thread: ThreadId) {
        self.send(Op::DeleteThread(thread));
    }

    /// Hides a thread from the sidebar, keeping its history.
    pub fn archive_thread(&self, thread: ThreadId) {
        self.send(Op::ArchiveThread(thread));
    }

    /// Deletes a project with all its threads, their histories and its swarms.
    pub fn delete_project(&self, project: ProjectId) {
        self.send(Op::DeleteProject(project));
    }

    /// Brings an archived thread back.
    pub fn unarchive_thread(&self, thread: ThreadId) {
        self.send(Op::UnarchiveThread(thread));
    }

    /// Saves a swarm's roster, settings and board (not its messages).
    pub fn save_swarm(&self, swarm: &Swarm) {
        match serde_json::to_string(swarm) {
            Ok(data) => self.send(Op::SaveSwarm {
                id: swarm.id.to_string(),
                project_id: swarm.project.to_string(),
                data,
                created_at: swarm.created_at,
                updated_at: swarm.updated_at,
            }),
            Err(error) => tracing::error!(%error, "could not encode a swarm"),
        }
    }

    /// Saves a new message, or one whose delivery state changed.
    pub fn save_message(&self, swarm: SwarmId, message: &SwarmMessage) {
        match serde_json::to_string(message) {
            Ok(data) => self.send(Op::SaveMessage {
                swarm_id: swarm.to_string(),
                seq: message.seq as i64,
                data,
            }),
            Err(error) => tracing::error!(%error, "could not encode a message"),
        }
    }

    /// Hides a swarm and its threads, keeping their history.
    pub fn archive_swarm(&self, swarm: SwarmId) {
        self.send(Op::ArchiveSwarm(swarm.to_string()));
    }

    /// Deletes a swarm for good: its threads, their histories and its
    /// messages. Its worktrees and branches are the app's to keep or remove.
    pub fn delete_swarm(&self, swarm: SwarmId) {
        self.send(Op::DeleteSwarm(swarm.to_string()));
    }

    /// Saves a project's board.
    pub fn save_board(&self, board: &Board) {
        match serde_json::to_string(board) {
            Ok(data) => self.send(Op::SaveBoard {
                project_id: board.project.to_string(),
                data,
                updated_at: now_ms(),
            }),
            Err(error) => tracing::error!(%error, "could not encode a board"),
        }
    }

    /// Blocks until every write sent before this call is committed.
    pub fn flush(&self) {
        let (done, wait) = mpsc::sync_channel(1);
        if self.ops.send(Op::Flush(done)).is_ok() {
            let _ = wait.recv();
        }
    }

    pub fn load_projects(&self) -> Result<Vec<ProjectRecord>> {
        let conn = open_connection(&self.path)?;
        let mut statement = conn.prepare(
            "SELECT id, name, root_path, collapsed, created_at, last_opened_at
             FROM projects ORDER BY sort_order, created_at",
        )?;
        let rows = statement.query_map([], ProjectRecord::from_row)?;
        rows.filter_map(skip_bad_row).collect()
    }

    /// Threads that are not archived, most recently active first.
    pub fn load_threads(&self) -> Result<Vec<ThreadRecord>> {
        let conn = open_connection(&self.path)?;
        let mut statement = conn.prepare(&format!(
            "SELECT {} FROM threads WHERE archived_at IS NULL ORDER BY updated_at DESC",
            ThreadRecord::COLUMNS
        ))?;
        let rows = statement.query_map([], ThreadRecord::from_row)?;
        rows.filter_map(skip_bad_row).collect()
    }

    /// Archived threads outside swarms (a swarm's threads go with it), most
    /// recently archived first, each with when it was archived.
    pub fn load_archived_threads(&self) -> Result<Vec<(ThreadRecord, i64)>> {
        let conn = open_connection(&self.path)?;
        let mut statement = conn.prepare(&format!(
            "SELECT {}, archived_at FROM threads
             WHERE archived_at IS NOT NULL AND swarm_id IS NULL ORDER BY archived_at DESC",
            ThreadRecord::COLUMNS
        ))?;
        let rows = statement.query_map([], |row| {
            let archived_at: i64 = row.get(ThreadRecord::COLUMN_COUNT)?;
            Ok(ThreadRecord::from_row(row)?.map(|record| (record, archived_at)))
        })?;
        rows.filter_map(skip_bad_row).collect()
    }

    /// Swarms that are not archived, oldest first, with their messages.
    /// Swarms that no longer parse are skipped.
    pub fn load_swarms(&self) -> Result<Vec<Swarm>> {
        let conn = open_connection(&self.path)?;
        let mut statement = conn
            .prepare("SELECT id, data FROM swarms WHERE archived_at IS NULL ORDER BY created_at")?;
        let rows = statement.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut messages =
            conn.prepare("SELECT data FROM swarm_messages WHERE swarm_id = ?1 ORDER BY seq")?;
        let mut swarms = Vec::new();
        for row in rows {
            let (id, data) = row?;
            let mut swarm: Swarm = match serde_json::from_str(&data) {
                Ok(swarm) => swarm,
                Err(error) => {
                    tracing::warn!(%id, %error, "skipping unreadable swarm");
                    continue;
                }
            };
            let stored = messages.query_map(params![id], |row| row.get::<_, String>(0))?;
            for data in stored {
                match serde_json::from_str(&data?) {
                    Ok(message) => swarm.mail.messages.push(message),
                    Err(error) => tracing::warn!(%id, %error, "skipping unreadable message"),
                }
            }
            swarms.push(swarm);
        }
        Ok(swarms)
    }

    /// Every project's board. One that no longer parses is skipped.
    pub fn load_boards(&self) -> Result<Vec<Board>> {
        let conn = open_connection(&self.path)?;
        let mut statement = conn.prepare("SELECT project_id, data FROM boards")?;
        let rows = statement.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut boards = Vec::new();
        for row in rows {
            let (project, data) = row?;
            match serde_json::from_str(&data) {
                Ok(board) => boards.push(board),
                Err(error) => tracing::warn!(%project, %error, "skipping an unreadable board"),
            }
        }
        Ok(boards)
    }

    /// A thread's events in order. Events that no longer parse are skipped.
    pub fn load_events(&self, thread: ThreadId) -> Result<Vec<ThreadEvent>> {
        let events = self.load_dated_events(thread)?;
        Ok(events.into_iter().map(|(_, event)| event).collect())
    }

    /// The same, each with when it was saved.
    pub fn load_dated_events(&self, thread: ThreadId) -> Result<Vec<(i64, ThreadEvent)>> {
        let conn = open_connection(&self.path)?;
        let mut statement = conn.prepare(
            "SELECT created_at, payload FROM thread_events WHERE thread_id = ?1 ORDER BY seq",
        )?;
        let rows = statement.query_map(params![thread.to_string()], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut events = Vec::new();
        for row in rows {
            let (at, payload) = row?;
            match serde_json::from_str(&payload) {
                Ok(event) => events.push((at, event)),
                Err(error) => tracing::warn!(%thread, %error, "skipping unreadable event"),
            }
        }
        Ok(events)
    }

    /// A value from the settings table.
    pub fn setting(&self, key: &str) -> Result<Option<String>> {
        let conn = open_connection(&self.path)?;
        Ok(conn
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                params![key],
                |row| row.get(0),
            )
            .optional()?)
    }

    pub fn set_setting(&self, key: &str, value: &str) {
        self.send(Op::SetSetting(key.to_string(), value.to_string()));
    }

    /// Phones paired for remote access, in the order they were paired.
    pub fn load_remote_devices(&self) -> Result<Vec<RemoteDeviceRecord>> {
        let conn = open_connection(&self.path)?;
        let mut statement = conn.prepare(
            "SELECT id, name, p256, mldsa, paired_at, last_seen
             FROM remote_devices ORDER BY paired_at, id",
        )?;
        let rows = statement.query_map([], |row| {
            Ok(RemoteDeviceRecord {
                id: row.get(0)?,
                name: row.get(1)?,
                p256: row.get(2)?,
                mldsa: row.get(3)?,
                paired_at: row.get(4)?,
                last_seen: row.get(5)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn save_remote_device(&self, device: RemoteDeviceRecord) {
        self.send(Op::SaveRemoteDevice(device));
    }

    /// A paired phone connected, or was connected until now.
    pub fn remote_device_seen(&self, id: &str, at: i64) {
        self.send(Op::RemoteDeviceSeen(id.to_string(), at));
    }

    pub fn delete_remote_device(&self, id: &str) {
        self.send(Op::DeleteRemoteDevice(id.to_string()));
    }

    /// Notes something done from a paired phone. Only the latest few
    /// thousand are kept.
    pub fn add_remote_audit(&self, entry: RemoteAuditRecord) {
        self.send(Op::AddRemoteAudit(entry));
    }

    /// The latest things done from paired phones, newest first.
    pub fn load_remote_audit(&self, limit: usize) -> Result<Vec<RemoteAuditRecord>> {
        let conn = open_connection(&self.path)?;
        let mut statement = conn.prepare(
            "SELECT at, device_id, device_name, signed, action, outcome
             FROM remote_audit ORDER BY seq DESC LIMIT ?1",
        )?;
        let rows = statement.query_map(params![limit as i64], |row| {
            Ok(RemoteAuditRecord {
                at: row.get(0)?,
                device_id: row.get(1)?,
                device_name: row.get(2)?,
                signed: row.get::<_, i64>(3)? != 0,
                action: row.get(4)?,
                outcome: row.get(5)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Architecture decisions agents recorded through this Helm.
    pub fn load_arch_decisions(&self) -> Result<Vec<ArchDecisionRecord>> {
        let conn = open_connection(&self.path)?;
        let mut statement = conn.prepare(
            "SELECT id, thread_id, made_at, reviewed_at FROM arch_decisions ORDER BY made_at, id",
        )?;
        let rows = statement.query_map([], |row| {
            Ok(ArchDecisionRecord {
                id: row.get(0)?,
                thread: row
                    .get::<_, Option<String>>(1)?
                    .and_then(|id| id.parse().ok()),
                made_at: row.get(2)?,
                reviewed_at: row.get(3)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn save_arch_decision(&self, decision: ArchDecisionRecord) {
        self.send(Op::SaveArchDecision(decision));
    }

    /// The human looked at a decision.
    pub fn review_arch_decision(&self, id: &str, at: i64) {
        self.send(Op::ReviewArchDecision(id.to_string(), at));
    }

    fn send(&self, op: Op) {
        if self.ops.send(op).is_err() {
            tracing::error!("the store's writer has stopped; a change was not saved");
        }
    }
}

fn skip_bad_row<T>(row: rusqlite::Result<Option<T>>) -> Option<Result<T>> {
    match row {
        Ok(Some(value)) => Some(Ok(value)),
        Ok(None) => None,
        Err(error) => Some(Err(error.into())),
    }
}

/// Project folders recorded by Helm 1 (the Go app) in its `state.db`, for a
/// one-time import. Missing or unreadable files yield nothing.
pub fn legacy_project_roots(state_db: &Path) -> Vec<PathBuf> {
    let Ok(conn) =
        Connection::open_with_flags(state_db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
    else {
        return Vec::new();
    };
    let Ok(mut statement) = conn.prepare(
        "SELECT worktree_root_path FROM sessions GROUP BY worktree_root_path
         ORDER BY MAX(last_active_at) DESC",
    ) else {
        return Vec::new();
    };
    let Ok(rows) = statement.query_map([], |row| row.get::<_, String>(0)) else {
        return Vec::new();
    };
    rows.flatten()
        .map(PathBuf::from)
        .filter(|path| path.is_dir())
        .collect()
}

/// The default database location: `<config dir>/helm/helm.db`.
pub fn default_path() -> Option<PathBuf> {
    let base = std::env::var_os("HELM_DATA_DIR")
        .map(PathBuf::from)
        .or_else(|| dirs_config_dir().map(|dir| dir.join("helm")))?;
    Some(base.join("helm.db"))
}

fn dirs_config_dir() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        std::env::var_os("HOME").map(|home| PathBuf::from(home).join("Library/Application Support"))
    }
    #[cfg(target_os = "windows")]
    {
        std::env::var_os("APPDATA").map(PathBuf::from)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
    }
}

/// Creates the folder (owner-only) and the file (owner read/write) up front,
/// so SQLite never creates them with looser permissions.
fn prepare_file(path: &Path) -> Result<()> {
    if let Some(dir) = path.parent() {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder
            .create(dir)
            .with_context(|| format!("creating {}", dir.display()))?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
        .open(path)
        .with_context(|| format!("creating {}", path.display()))?;
    Ok(())
}

pub(crate) fn open_connection(path: &Path) -> Result<Connection> {
    let conn = Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    Ok(conn)
}

#[cfg(test)]
mod tests;
