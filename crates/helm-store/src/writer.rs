//! The writer thread: owns the write connection and batches changes.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::Result;
use helm_core::{ProjectId, ThreadEvent, ThreadId};
use rusqlite::{Connection, OptionalExtension as _, Transaction, params};

use crate::attachments;
use crate::coalesce::coalesce;
use crate::cto::{self, CtoOp};
use crate::records::{
    ArchDecisionRecord, ProjectRecord, RemoteAuditRecord, RemoteDeviceRecord, ThreadRecord, now_ms,
};

/// How long the writer gathers changes before committing them together.
const BATCH_WINDOW: Duration = Duration::from_millis(60);
const MAX_BATCH: usize = 1000;
/// Entries kept of what was done from paired phones.
const MAX_AUDIT: i64 = 5000;

pub enum Op {
    SaveProject(ProjectRecord),
    SaveThread(ThreadRecord),
    AppendEvents {
        thread: ThreadId,
        events: Vec<ThreadEvent>,
    },
    DeleteThread(ThreadId),
    ArchiveThread(ThreadId),
    UnarchiveThread(ThreadId),
    DeleteProject(ProjectId),
    SaveSwarm {
        id: String,
        project_id: String,
        data: String,
        created_at: i64,
        updated_at: i64,
    },
    SaveMessage {
        swarm_id: String,
        seq: i64,
        data: String,
    },
    ArchiveSwarm(String),
    DeleteSwarm(String),
    SaveBoard {
        project_id: String,
        data: String,
        updated_at: i64,
    },
    SetSetting(String, String),
    SaveRemoteDevice(RemoteDeviceRecord),
    RemoteDeviceSeen(String, i64),
    DeleteRemoteDevice(String),
    AddRemoteAudit(RemoteAuditRecord),
    SaveArchDecision(ArchDecisionRecord),
    ReviewArchDecision(String, i64),
    Cto(CtoOp),
    Flush(mpsc::SyncSender<()>),
}

pub fn spawn(conn: Connection, attachments: PathBuf) -> Result<mpsc::Sender<Op>> {
    let (sender, receiver) = mpsc::channel();
    std::thread::Builder::new()
        .name("helm-store-writer".into())
        .spawn(move || run(conn, attachments, receiver))?;
    Ok(sender)
}

fn run(mut conn: Connection, attachments: PathBuf, ops: mpsc::Receiver<Op>) {
    attachments::sweep(&conn, &attachments);
    // Next sequence number per thread, learned from the database on first use.
    let mut next_seq: HashMap<ThreadId, i64> = HashMap::new();
    while let Ok(first) = ops.recv() {
        let mut batch = vec![first];
        let deadline = Instant::now() + BATCH_WINDOW;
        while batch.len() < MAX_BATCH {
            let remaining = deadline.saturating_duration_since(Instant::now());
            match ops.recv_timeout(remaining) {
                Ok(op) => batch.push(op),
                Err(_) => break,
            }
        }

        let mut waiters = Vec::new();
        let mut deleted = Vec::new();
        match conn.transaction() {
            Ok(tx) => {
                if let Err(error) = apply(&tx, batch, &mut next_seq, &mut waiters, &mut deleted) {
                    tracing::error!(%error, "could not save changes");
                    next_seq.clear();
                } else if let Err(error) = tx.commit() {
                    tracing::error!(%error, "could not commit changes");
                    next_seq.clear();
                } else {
                    attachments::remove(&attachments, &deleted);
                }
            }
            Err(error) => tracing::error!(%error, "could not start a transaction"),
        }
        for waiter in waiters {
            let _ = waiter.send(());
        }
    }
}

fn apply(
    tx: &Transaction<'_>,
    batch: Vec<Op>,
    next_seq: &mut HashMap<ThreadId, i64>,
    waiters: &mut Vec<mpsc::SyncSender<()>>,
    deleted: &mut Vec<String>,
) -> Result<()> {
    // Gather each thread's events in order so chunks can be merged across ops.
    let mut pending: Vec<(ThreadId, Vec<ThreadEvent>)> = Vec::new();
    let flush_events = |tx: &Transaction<'_>,
                        pending: &mut Vec<(ThreadId, Vec<ThreadEvent>)>,
                        next_seq: &mut HashMap<ThreadId, i64>|
     -> Result<()> {
        for (thread, events) in pending.drain(..) {
            append(tx, thread, coalesce(events), next_seq)?;
        }
        Ok(())
    };

    for op in batch {
        match op {
            Op::AppendEvents { thread, events } => match pending.last_mut() {
                Some((last, queued)) if *last == thread => queued.extend(events),
                _ => pending.push((thread, events)),
            },
            other => {
                // Keep event writes ordered relative to row changes.
                flush_events(tx, &mut pending, next_seq)?;
                // One bad change shouldn't lose the rest of the batch.
                tx.execute_batch("SAVEPOINT op")?;
                let result = apply_op(tx, other, next_seq, waiters, deleted);
                match result {
                    Ok(()) => tx.execute_batch("RELEASE op")?,
                    Err(error) => {
                        tracing::error!(%error, "could not save a change; skipping it");
                        tx.execute_batch("ROLLBACK TO op; RELEASE op")?;
                    }
                }
            }
        }
    }
    flush_events(tx, &mut pending, next_seq)
}

/// `deleted` gets the ids of the threads that go.
fn apply_op(
    tx: &Transaction<'_>,
    op: Op,
    next_seq: &mut HashMap<ThreadId, i64>,
    waiters: &mut Vec<mpsc::SyncSender<()>>,
    deleted: &mut Vec<String>,
) -> Result<()> {
    match op {
        Op::SaveProject(project) => save_project(tx, &project)?,
        Op::SaveThread(thread) => save_thread(tx, &thread)?,
        Op::DeleteThread(thread) => {
            tx.execute(
                "DELETE FROM threads WHERE id = ?1",
                params![thread.to_string()],
            )?;
            next_seq.remove(&thread);
            deleted.push(thread.to_string());
        }
        Op::ArchiveThread(thread) => {
            tx.execute(
                "UPDATE threads SET archived_at = ?2 WHERE id = ?1",
                params![thread.to_string(), now_ms()],
            )?;
        }
        Op::UnarchiveThread(thread) => {
            tx.execute(
                "UPDATE threads SET archived_at = NULL WHERE id = ?1",
                params![thread.to_string()],
            )?;
        }
        Op::DeleteProject(project) => {
            // Its threads (with their events) and swarms (with their
            // messages) go too, by cascade.
            let project = project.to_string();
            let threads = thread_ids(tx, "project_id", &project)?;
            tx.execute("DELETE FROM projects WHERE id = ?1", params![project])?;
            deleted.extend(threads);
        }
        Op::SaveSwarm {
            id,
            project_id,
            data,
            created_at,
            updated_at,
        } => {
            tx.execute(
                "INSERT INTO swarms (id, project_id, data, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(id) DO UPDATE SET
                    data = excluded.data,
                    updated_at = excluded.updated_at",
                params![id, project_id, data, created_at, updated_at],
            )?;
        }
        Op::SaveMessage {
            swarm_id,
            seq,
            data,
        } => {
            tx.execute(
                "INSERT INTO swarm_messages (swarm_id, seq, data) VALUES (?1, ?2, ?3)
                 ON CONFLICT(swarm_id, seq) DO UPDATE SET data = excluded.data",
                params![swarm_id, seq, data],
            )?;
        }
        Op::ArchiveSwarm(id) => {
            let now = now_ms();
            tx.execute(
                "UPDATE swarms SET archived_at = ?2 WHERE id = ?1",
                params![id, now],
            )?;
            tx.execute(
                "UPDATE threads SET archived_at = ?2 WHERE swarm_id = ?1",
                params![id, now],
            )?;
        }
        Op::DeleteSwarm(id) => {
            // Its threads first: deleting the swarm alone would only unlink
            // them (`ON DELETE SET NULL`), leaving them as solo threads.
            // Their events and the swarm's messages go by cascade.
            let threads = thread_ids(tx, "swarm_id", &id)?;
            tx.execute("DELETE FROM threads WHERE swarm_id = ?1", params![id])?;
            tx.execute("DELETE FROM swarms WHERE id = ?1", params![id])?;
            deleted.extend(threads);
        }
        Op::SaveBoard {
            project_id,
            data,
            updated_at,
        } => {
            tx.execute(
                "INSERT INTO boards (project_id, data, updated_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(project_id) DO UPDATE SET
                    data = excluded.data,
                    updated_at = excluded.updated_at",
                params![project_id, data, updated_at],
            )?;
        }
        Op::Cto(op) => cto::apply(tx, op)?,
        Op::SetSetting(key, value) => {
            tx.execute(
                "INSERT INTO settings (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![key, value],
            )?;
        }
        Op::SaveRemoteDevice(device) => {
            tx.execute(
                "INSERT INTO remote_devices (id, name, p256, mldsa, paired_at, last_seen)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(id) DO UPDATE SET
                    name = excluded.name,
                    p256 = excluded.p256,
                    mldsa = excluded.mldsa,
                    paired_at = excluded.paired_at,
                    last_seen = excluded.last_seen",
                params![
                    device.id,
                    device.name,
                    device.p256,
                    device.mldsa,
                    device.paired_at,
                    device.last_seen,
                ],
            )?;
        }
        Op::RemoteDeviceSeen(id, at) => {
            tx.execute(
                "UPDATE remote_devices SET last_seen = ?2 WHERE id = ?1",
                params![id, at],
            )?;
        }
        Op::DeleteRemoteDevice(id) => {
            tx.execute("DELETE FROM remote_devices WHERE id = ?1", params![id])?;
        }
        Op::SaveArchDecision(decision) => {
            // By way of the threads table: a thread deleted meanwhile leaves
            // the column empty instead of failing the batch.
            tx.execute(
                "INSERT OR IGNORE INTO arch_decisions (id, thread_id, made_at, reviewed_at)
                 VALUES (?1, (SELECT id FROM threads WHERE id = ?2), ?3, ?4)",
                params![
                    decision.id,
                    decision.thread.map(|thread| thread.to_string()),
                    decision.made_at,
                    decision.reviewed_at,
                ],
            )?;
        }
        Op::ReviewArchDecision(id, at) => {
            tx.execute(
                "UPDATE arch_decisions SET reviewed_at = ?2 WHERE id = ?1",
                params![id, at],
            )?;
        }
        Op::AddRemoteAudit(entry) => {
            tx.execute(
                "INSERT INTO remote_audit (at, device_id, device_name, signed, action, outcome)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    entry.at,
                    entry.device_id,
                    entry.device_name,
                    entry.signed as i64,
                    entry.action,
                    entry.outcome,
                ],
            )?;
            tx.execute(
                "DELETE FROM remote_audit WHERE seq <= ?1",
                params![tx.last_insert_rowid() - MAX_AUDIT],
            )?;
        }
        Op::Flush(waiter) => waiters.push(waiter),
        Op::AppendEvents { .. } => unreachable!("handled above"),
    }
    Ok(())
}

/// The threads whose `column` is `id`.
fn thread_ids(tx: &Transaction<'_>, column: &'static str, id: &str) -> Result<Vec<String>> {
    let mut statement = tx.prepare(&format!("SELECT id FROM threads WHERE {column} = ?1"))?;
    let ids = statement.query_map(params![id], |row| row.get(0))?;
    Ok(ids.collect::<Result<_, _>>()?)
}

fn save_project(tx: &Transaction<'_>, project: &ProjectRecord) -> Result<()> {
    tx.execute(
        "INSERT INTO projects (id, name, root_path, collapsed, created_at, last_opened_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(id) DO UPDATE SET
            name = excluded.name,
            root_path = excluded.root_path,
            collapsed = excluded.collapsed,
            last_opened_at = excluded.last_opened_at
         ON CONFLICT(root_path) DO NOTHING",
        params![
            project.id.to_string(),
            project.name,
            project.root.to_string_lossy(),
            project.collapsed as i64,
            project.created_at,
            project.last_opened_at,
        ],
    )?;
    Ok(())
}

fn save_thread(tx: &Transaction<'_>, thread: &ThreadRecord) -> Result<()> {
    tx.execute(
        "INSERT INTO threads (id, project_id, title, harness_id, root_path, agent_name,
                              acp_session_id, unread, next_turn, created_at, updated_at,
                              swarm_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
         ON CONFLICT(id) DO UPDATE SET
            title = excluded.title,
            swarm_id = excluded.swarm_id,
            harness_id = excluded.harness_id,
            agent_name = excluded.agent_name,
            acp_session_id = excluded.acp_session_id,
            unread = excluded.unread,
            next_turn = excluded.next_turn,
            updated_at = excluded.updated_at",
        params![
            thread.id.to_string(),
            thread.project_id.to_string(),
            thread.title,
            thread.harness_id,
            thread.root.to_string_lossy(),
            thread.agent_name,
            thread.acp_session_id,
            thread.unread as i64,
            thread.next_turn as i64,
            thread.created_at,
            thread.updated_at,
            thread.swarm_id.map(|id| id.to_string()),
        ],
    )?;
    Ok(())
}

fn append(
    tx: &Transaction<'_>,
    thread: ThreadId,
    events: Vec<ThreadEvent>,
    next_seq: &mut HashMap<ThreadId, i64>,
) -> Result<()> {
    let id = thread.to_string();
    let seq = match next_seq.get(&thread) {
        Some(seq) => *seq,
        None => {
            let max: Option<i64> = tx
                .query_row(
                    "SELECT MAX(seq) FROM thread_events WHERE thread_id = ?1",
                    params![id],
                    |row| row.get(0),
                )
                .optional()?
                .flatten();
            max.map(|max| max + 1).unwrap_or(0)
        }
    };
    let mut statement = tx.prepare_cached(
        "INSERT INTO thread_events (thread_id, seq, payload, created_at) VALUES (?1, ?2, ?3, ?4)",
    )?;
    let now = now_ms();
    let mut next = seq;
    for event in &events {
        statement.execute(params![id, next, serde_json::to_string(event)?, now])?;
        next += 1;
    }
    next_seq.insert(thread, next);
    Ok(())
}
