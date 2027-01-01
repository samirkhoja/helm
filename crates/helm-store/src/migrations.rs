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
    // v3: phones paired for remote access, and what was done from them. The
    // key each one shares with Helm is in the credential store, not here.
    r#"
    CREATE TABLE remote_devices (
        id         TEXT PRIMARY KEY,
        name       TEXT NOT NULL,
        p256       BLOB NOT NULL,
        mldsa      BLOB NOT NULL,
        paired_at  INTEGER NOT NULL,
        last_seen  INTEGER
    );

    CREATE TABLE remote_audit (
        seq         INTEGER PRIMARY KEY AUTOINCREMENT,
        at          INTEGER NOT NULL,
        device_id   TEXT NOT NULL,
        device_name TEXT NOT NULL,
        signed      INTEGER NOT NULL,
        action      TEXT NOT NULL,
        outcome     TEXT NOT NULL
    );
    "#,
    // v4: architecture decisions agents recorded through this Helm, and which
    // the human has looked at. What was decided is in the repository; this is
    // only what's private to the human.
    r#"
    CREATE TABLE arch_decisions (
        id          TEXT PRIMARY KEY,
        thread_id   TEXT REFERENCES threads(id) ON DELETE SET NULL,
        made_at     INTEGER NOT NULL,
        reviewed_at INTEGER
    );
    "#,
    // v5: each project's board, as one JSON document: its issues, who has
    // which, and what agents may run.
    r#"
    CREATE TABLE boards (
        project_id TEXT PRIMARY KEY REFERENCES projects(id) ON DELETE CASCADE,
        data       TEXT NOT NULL,
        updated_at INTEGER NOT NULL
    );
    "#,
    // v6: what the CTO knows. `cto_moments` is what past sessions showed,
    // `cto_records` what was learned from it, and `cto_search` finds those by
    // their words. `cto_files` is which sessions were read, and `cto_trials`
    // how it did on questions the human had answered.
    r#"
    CREATE TABLE cto_files (
        path     TEXT PRIMARY KEY,
        size     INTEGER NOT NULL,
        modified INTEGER NOT NULL
    );

    CREATE TABLE cto_moments (
        id      TEXT PRIMARY KEY,
        project TEXT NOT NULL,
        at      INTEGER NOT NULL,
        learned INTEGER NOT NULL DEFAULT 0,
        data    TEXT NOT NULL
    );
    CREATE INDEX cto_moments_by_project ON cto_moments(project);

    CREATE TABLE cto_records (
        id   INTEGER PRIMARY KEY,
        data TEXT NOT NULL
    );

    CREATE TABLE cto_links (
        data TEXT PRIMARY KEY
    );

    CREATE VIRTUAL TABLE cto_search USING fts5(
        title, body, topics, tokenize = 'porter unicode61'
    );

    CREATE TABLE cto_trials (
        moment TEXT PRIMARY KEY,
        data   TEXT NOT NULL
    );
    "#,
    // v7: what the CTO decided for agents on the boards, and what the human
    // changed of that.
    r#"
    CREATE TABLE cto_rulings (
        id   INTEGER PRIMARY KEY,
        at   INTEGER NOT NULL,
        data TEXT NOT NULL
    );
    "#,
    // v8: the log of what the CTO decided. An entry is never changed, and no
    // number is used twice, so that a gap shows. `decision_log_quotes` has
    // the moments entries rest on, apart from them so that the human can have
    // those forgotten. It starts with the decisions made so far, without what
    // wasn't kept about them.
    r#"
    CREATE TABLE decision_log (
        id      INTEGER PRIMARY KEY AUTOINCREMENT,
        at      INTEGER NOT NULL,
        project TEXT NOT NULL,
        data    TEXT NOT NULL
    );
    CREATE TRIGGER decision_log_stays BEFORE UPDATE ON decision_log
    BEGIN
        SELECT RAISE(ABORT, 'an entry of the decision log is never changed');
    END;

    CREATE TABLE decision_log_quotes (
        moment  TEXT PRIMARY KEY,
        project TEXT NOT NULL,
        data    TEXT NOT NULL
    );

    INSERT INTO decision_log (at, project, data)
    SELECT at, project, data FROM (
        SELECT
            at,
            0 AS later,
            id,
            json_extract(data, '$.project') AS project,
            json_object(
                'at', at,
                'board', json_extract(data, '$.board'),
                'project', json_extract(data, '$.project'),
                'entry', 'decision',
                'ruled', json_remove(data, '$.overruled')
            ) AS data
        FROM cto_rulings
        UNION ALL
        SELECT
            json_extract(data, '$.overruled.at'),
            1,
            id,
            json_extract(data, '$.project'),
            json_object(
                'at', json_extract(data, '$.overruled.at'),
                'board', json_extract(data, '$.board'),
                'project', json_extract(data, '$.project'),
                'entry', 'changed',
                'ruling', id,
                'issue', json_extract(data, '$.issue'),
                'was', '',
                'to', json_extract(data, '$.overruled.to')
            )
        FROM cto_rulings
        WHERE json_type(data, '$.overruled') = 'object'
    )
    ORDER BY at, later, id;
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
