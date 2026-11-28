//! Schema migrations, tracked with SQLite's `user_version`.
//!
//! Each entry upgrades the schema by one version and runs in its own
//! transaction. Never edit a released migration; append a new one.

use anyhow::{Result, bail};
use rusqlite::Connection;

pub(crate) const MIGRATIONS: &[&str] = &[
    // v1: projects, threads and thread event logs.
    r#"
    CREATE TABLE projects (
        id             TEXT PRIMARY KEY,
        name           TEXT NOT NULL,
        root_path      TEXT NOT NULL UNIQUE,
        collapsed      INTEGER NOT NULL DEFAULT 0,
        sort_order     INTEGER NOT NULL DEFAULT 0,
        created_at     INTEGER NOT NULL,
        last_opened_at INTEGER NOT NULL
    );

    CREATE TABLE threads (
        id             TEXT PRIMARY KEY,
        project_id     TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
        title          TEXT,
        harness_id     TEXT NOT NULL,
        root_path      TEXT NOT NULL,
        agent_name     TEXT,
        acp_session_id TEXT,
        unread         INTEGER NOT NULL DEFAULT 0,
        next_turn      INTEGER NOT NULL DEFAULT 1,
        created_at     INTEGER NOT NULL,
        updated_at     INTEGER NOT NULL,
        archived_at    INTEGER
    );
    CREATE INDEX threads_by_project ON threads(project_id, archived_at, updated_at DESC);

    CREATE TABLE thread_events (
        thread_id  TEXT NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
        seq        INTEGER NOT NULL,
        payload    TEXT NOT NULL,
        created_at INTEGER NOT NULL,
        PRIMARY KEY (thread_id, seq)
    ) WITHOUT ROWID;

    CREATE TABLE settings (
        key   TEXT PRIMARY KEY,
        value TEXT NOT NULL
    );
    "#,
    // v2: swarms, their messages, and which swarm a thread belongs to. A
    // swarm's roster, settings and task board are one JSON document.
    r#"
    CREATE TABLE swarms (
        id          TEXT PRIMARY KEY,
        project_id  TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
        data        TEXT NOT NULL,
        created_at  INTEGER NOT NULL,
        updated_at  INTEGER NOT NULL,
        archived_at INTEGER
    );

    CREATE TABLE swarm_messages (
        swarm_id TEXT NOT NULL REFERENCES swarms(id) ON DELETE CASCADE,
        seq      INTEGER NOT NULL,
        data     TEXT NOT NULL,
        PRIMARY KEY (swarm_id, seq)
    ) WITHOUT ROWID;

    ALTER TABLE threads ADD COLUMN swarm_id TEXT REFERENCES swarms(id) ON DELETE SET NULL;
    "#,
];

#[cfg(test)]
pub fn latest_version() -> usize {
    MIGRATIONS.len()
}

pub fn run(conn: &mut Connection) -> Result<()> {
    let current: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    let current = usize::try_from(current).unwrap_or(0);
    if current > MIGRATIONS.len() {
        bail!(
            "the database was written by a newer Helm (schema v{current}; this build knows v{})",
            MIGRATIONS.len()
        );
    }
    for (index, sql) in MIGRATIONS.iter().enumerate().skip(current) {
        let tx = conn.transaction()?;
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", (index + 1) as i64)?;
        tx.commit()?;
        tracing::info!(version = index + 1, "migrated the Helm database");
    }
    Ok(())
}
