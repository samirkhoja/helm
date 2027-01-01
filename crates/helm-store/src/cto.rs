//! What the CTO learned: the moments found in past sessions, the records made
//! from them, how those are linked, and how trying it out went. And the log
//! of what it decided, which outlasts all of that.

use std::collections::HashMap;
use std::path::PathBuf;

use anyhow::Result;
use helm_core::ProjectId;
use helm_core::cto::{Changed, Knowledge, Link, LogEntry, Logged, Moment, Record, Ruled, Trial};
use rusqlite::{Connection, Transaction, params};

use crate::writer::Op;
use crate::{Store, open_connection};

/// Everything saved, for the app to start from.
#[derive(Debug, Default)]
pub struct SavedCto {
    /// Oldest first, each with whether it has been learned from.
    pub moments: Vec<(Moment, bool)>,
    pub records: Vec<Record>,
    pub links: Vec<Link>,
    pub trials: Vec<Trial>,
    /// What it decided on the boards, oldest first.
    pub rulings: Vec<Ruled>,
    /// Session files already read: their size, and when they last changed.
    pub files: HashMap<PathBuf, (u64, i64)>,
    /// How many entries the log of decisions has.
    pub logged: usize,
}

pub enum CtoOp {
    Read {
        files: Vec<(String, u64, i64)>,
        moments: Vec<Moment>,
    },
    Learned(Vec<String>),
    Records {
        save: Vec<Record>,
        removed: Vec<u32>,
        /// All of them, when any changed.
        links: Option<Vec<Link>>,
    },
    Trial(Trial),
    ClearTrials,
    Ruling(Box<Ruled>),
    /// Files are read anew, for a project that's included again.
    ReadAgain,
    DropProject(String),
    Forget,
    Log {
        entry: LogEntry,
        /// The moments its records come from.
        quotes: Vec<Moment>,
    },
    ClearLog,
}

/// What the log last said about a board: whether the CTO decides there, and
/// whether its agents are on Auto.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Switches {
    pub delegating: bool,
    pub auto: bool,
}

/// Words that say nothing about what a question is on. They'd find every
/// record.
const COMMON: &[&str] = &[
    "a", "an", "and", "any", "are", "as", "at", "be", "by", "can", "do", "does", "for", "from",
    "how", "i", "if", "in", "is", "it", "its", "of", "on", "or", "our", "should", "so", "that",
    "the", "their", "then", "there", "they", "this", "to", "use", "want", "was", "we", "what",
    "when", "where", "which", "who", "will", "with", "would", "you", "your",
];

impl Store {
    pub fn load_cto(&self) -> Result<SavedCto> {
        let conn = open_connection(&self.path)?;
        let mut saved = SavedCto {
            records: parsed(&conn, "SELECT data FROM cto_records ORDER BY id")?,
            trials: parsed(&conn, "SELECT data FROM cto_trials ORDER BY rowid")?,
            rulings: parsed(&conn, "SELECT data FROM cto_rulings ORDER BY id")?,
            ..SavedCto::default()
        };
        let mut statement =
            conn.prepare("SELECT data, learned FROM cto_moments ORDER BY at, id")?;
        let rows = statement.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?))
        })?;
        for row in rows {
            let (data, learned) = row?;
            match serde_json::from_str(&data) {
                Ok(moment) => saved.moments.push((moment, learned)),
                Err(error) => tracing::warn!(%error, "skipping an unreadable moment"),
            }
        }
        let mut statement = conn.prepare("SELECT data FROM cto_links")?;
        let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
        for row in rows {
            if let Ok(link) = serde_json::from_str(&row?) {
                saved.links.push(link);
            }
        }
        let mut statement = conn.prepare("SELECT path, size, modified FROM cto_files")?;
        let rows = statement.query_map([], |row| {
            Ok((
                PathBuf::from(row.get::<_, String>(0)?),
                (row.get::<_, i64>(1)? as u64, row.get::<_, i64>(2)?),
            ))
        })?;
        saved.files = rows.collect::<rusqlite::Result<_>>()?;
        let logged: i64 =
            conn.query_row("SELECT count(*) FROM decision_log", [], |row| row.get(0))?;
        saved.logged = logged as usize;
        Ok(saved)
    }

    /// Records with any of the words in `query`, best first.
    pub fn search_records(&self, query: &str, limit: usize) -> Result<Vec<u32>> {
        let words: Vec<String> = query
            .split(|c: char| !c.is_alphanumeric())
            .map(str::to_lowercase)
            .filter(|word| !word.is_empty() && !COMMON.contains(&word.as_str()))
            .take(24)
            // Quoted, so that none is taken for an operator.
            .map(|word| format!("\"{word}\""))
            .collect();
        if words.is_empty() {
            return Ok(Vec::new());
        }
        let conn = open_connection(&self.path)?;
        let mut statement = conn.prepare(
            "SELECT rowid FROM cto_search WHERE cto_search MATCH ?1
             ORDER BY bm25(cto_search, 3.0, 1.0, 2.0) LIMIT ?2",
        )?;
        let rows = statement.query_map(params![words.join(" OR "), limit as i64], |row| {
            row.get::<_, u32>(0)
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Saves what reading the sessions found. Moments that are there already
    /// stay as they are.
    pub fn save_moments(&self, files: Vec<(PathBuf, u64, i64)>, moments: Vec<Moment>) {
        let files = files
            .into_iter()
            .map(|(path, size, modified)| (path.to_string_lossy().into_owned(), size, modified))
            .collect();
        self.send(Op::Cto(CtoOp::Read { files, moments }));
    }

    pub fn mark_learned(&self, moments: Vec<String>) {
        self.send(Op::Cto(CtoOp::Learned(moments)));
    }

    /// Saves what a change to `knowledge` touched.
    pub fn save_knowledge(&self, knowledge: &Knowledge, changed: &Changed) {
        self.send(Op::Cto(CtoOp::Records {
            save: changed
                .records
                .iter()
                .filter_map(|id| knowledge.get(*id).cloned())
                .collect(),
            removed: changed.removed.iter().copied().collect(),
            links: changed.links.then(|| knowledge.links().collect()),
        }));
    }

    pub fn save_trial(&self, trial: &Trial) {
        self.send(Op::Cto(CtoOp::Trial(trial.clone())));
    }

    pub fn clear_trials(&self) {
        self.send(Op::Cto(CtoOp::ClearTrials));
    }

    /// Saves a ruling, or what was changed about it since.
    pub fn save_ruling(&self, ruling: &Ruled) {
        self.send(Op::Cto(CtoOp::Ruling(Box::new(ruling.clone()))));
    }

    /// Has every session file read again next time.
    pub fn read_sessions_again(&self) {
        self.send(Op::Cto(CtoOp::ReadAgain));
    }

    /// Deletes a project's moments. Records are the caller's to change.
    pub fn drop_moments_of(&self, project: &str) {
        self.send(Op::Cto(CtoOp::DropProject(project.to_string())));
    }

    /// Deletes everything the CTO knows and what it came from. The log stays,
    /// without the human's own words.
    pub fn forget_cto(&self) {
        self.send(Op::Cto(CtoOp::Forget));
    }

    /// Adds to the log of decisions. Nothing changes an entry afterwards.
    pub fn log_decision(&self, entry: LogEntry, quotes: Vec<Moment>) {
        self.send(Op::Cto(CtoOp::Log { entry, quotes }));
    }

    /// The whole log, oldest first, each entry with its number.
    pub fn decision_log(&self) -> Result<Vec<(i64, LogEntry)>> {
        let conn = open_connection(&self.path)?;
        let mut statement = conn.prepare("SELECT id, data FROM decision_log ORDER BY id")?;
        let rows = statement.query_map([], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut entries = Vec::new();
        for row in rows {
            let (id, data) = row?;
            match serde_json::from_str(&data) {
                Ok(entry) => entries.push((id, entry)),
                Err(error) => tracing::warn!(id, %error, "skipping an unreadable log entry"),
            }
        }
        Ok(entries)
    }

    /// The moments the log's entries rest on, as far as they weren't
    /// forgotten.
    pub fn log_quotes(&self) -> Result<Vec<Moment>> {
        let conn = open_connection(&self.path)?;
        parsed(
            &conn,
            "SELECT data FROM decision_log_quotes ORDER BY moment",
        )
    }

    /// How each board's switches were when the log last had something to say
    /// about them.
    pub fn logged_switches(&self) -> Result<HashMap<ProjectId, Switches>> {
        let conn = open_connection(&self.path)?;
        let entries: Vec<LogEntry> = parsed(
            &conn,
            "SELECT data FROM decision_log
             WHERE json_extract(data, '$.entry') IN ('delegating', 'auto') ORDER BY id",
        )?;
        let mut switches: HashMap<ProjectId, Switches> = HashMap::new();
        for entry in entries {
            let known = switches.entry(entry.board).or_default();
            match entry.what {
                Logged::Delegating { on } => known.delegating = on,
                Logged::Auto { on } => known.auto = on,
                _ => {}
            }
        }
        Ok(switches)
    }

    /// Deletes the log, for the human alone to ask for.
    pub fn clear_log(&self) {
        self.send(Op::Cto(CtoOp::ClearLog));
    }
}

fn parsed<T: serde::de::DeserializeOwned>(conn: &Connection, query: &str) -> Result<Vec<T>> {
    let mut statement = conn.prepare(query)?;
    let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
    let mut all = Vec::new();
    for row in rows {
        match serde_json::from_str(&row?) {
            Ok(value) => all.push(value),
            Err(error) => tracing::warn!(%error, "skipping something the CTO knew"),
        }
    }
    Ok(all)
}

pub(crate) fn apply(tx: &Transaction<'_>, op: CtoOp) -> Result<()> {
    // What the human wants gone is overwritten, not only marked as free.
    let overwrite = matches!(op, CtoOp::DropProject(_) | CtoOp::Forget | CtoOp::ClearLog);
    if overwrite {
        tx.pragma_update(None, "secure_delete", true)?;
    }
    let result = change(tx, op);
    if overwrite {
        tx.pragma_update(None, "secure_delete", false)?;
    }
    result
}

fn change(tx: &Transaction<'_>, op: CtoOp) -> Result<()> {
    match op {
        CtoOp::Read { files, moments } => {
            let mut add = tx.prepare_cached(
                "INSERT OR IGNORE INTO cto_moments (id, project, at, data) VALUES (?1, ?2, ?3, ?4)",
            )?;
            for moment in moments {
                add.execute(params![
                    moment.id,
                    moment.project,
                    moment.at,
                    serde_json::to_string(&moment)?
                ])?;
            }
            let mut mark = tx.prepare_cached(
                "INSERT OR REPLACE INTO cto_files (path, size, modified) VALUES (?1, ?2, ?3)",
            )?;
            for (path, size, modified) in files {
                mark.execute(params![path, size as i64, modified])?;
            }
        }
        CtoOp::Learned(moments) => {
            let mut mark = tx.prepare_cached("UPDATE cto_moments SET learned = 1 WHERE id = ?1")?;
            for id in moments {
                mark.execute(params![id])?;
            }
        }
        CtoOp::Records {
            save,
            removed,
            links,
        } => {
            for id in removed {
                tx.execute("DELETE FROM cto_records WHERE id = ?1", params![id])?;
                tx.execute("DELETE FROM cto_search WHERE rowid = ?1", params![id])?;
            }
            for record in save {
                tx.execute(
                    "INSERT OR REPLACE INTO cto_records (id, data) VALUES (?1, ?2)",
                    params![record.id, serde_json::to_string(&record)?],
                )?;
                tx.execute(
                    "DELETE FROM cto_search WHERE rowid = ?1",
                    params![record.id],
                )?;
                tx.execute(
                    "INSERT INTO cto_search (rowid, title, body, topics) VALUES (?1, ?2, ?3, ?4)",
                    params![
                        record.id,
                        record.title,
                        format!("{}\n{}", record.choice, record.why),
                        record.topics.join(", ")
                    ],
                )?;
            }
            if let Some(links) = links {
                tx.execute("DELETE FROM cto_links", [])?;
                for link in links {
                    tx.execute(
                        "INSERT INTO cto_links (data) VALUES (?1)",
                        params![serde_json::to_string(&link)?],
                    )?;
                }
            }
        }
        CtoOp::Trial(trial) => {
            tx.execute(
                "INSERT OR REPLACE INTO cto_trials (moment, data) VALUES (?1, ?2)",
                params![trial.moment, serde_json::to_string(&trial)?],
            )?;
        }
        CtoOp::ClearTrials => {
            tx.execute("DELETE FROM cto_trials", [])?;
        }
        CtoOp::Ruling(ruling) => {
            tx.execute(
                "INSERT OR REPLACE INTO cto_rulings (id, at, data) VALUES (?1, ?2, ?3)",
                params![ruling.id as i64, ruling.at, serde_json::to_string(&ruling)?],
            )?;
        }
        CtoOp::ReadAgain => {
            tx.execute("DELETE FROM cto_files", [])?;
        }
        CtoOp::DropProject(project) => {
            tx.execute(
                "DELETE FROM cto_trials WHERE moment IN
                    (SELECT id FROM cto_moments WHERE project = ?1)",
                params![project],
            )?;
            tx.execute(
                "DELETE FROM cto_rulings WHERE json_extract(data, '$.project') = ?1",
                params![project],
            )?;
            tx.execute(
                "DELETE FROM cto_moments WHERE project = ?1",
                params![project],
            )?;
            tx.execute(
                "DELETE FROM decision_log_quotes WHERE project = ?1",
                params![project],
            )?;
        }
        CtoOp::Forget => {
            for table in [
                "cto_files",
                "cto_moments",
                "cto_records",
                "cto_links",
                "cto_search",
                "cto_trials",
                "cto_rulings",
                "decision_log_quotes",
            ] {
                tx.execute(&format!("DELETE FROM {table}"), [])?;
            }
        }
        CtoOp::Log { entry, quotes } => {
            tx.execute(
                "INSERT INTO decision_log (at, project, data) VALUES (?1, ?2, ?3)",
                params![entry.at, entry.project, serde_json::to_string(&entry)?],
            )?;
            // The same moment is the same every time, so it's kept once.
            for moment in quotes {
                tx.execute(
                    "INSERT OR IGNORE INTO decision_log_quotes (moment, project, data)
                     VALUES (?1, ?2, ?3)",
                    params![moment.id, moment.project, serde_json::to_string(&moment)?],
                )?;
            }
        }
        CtoOp::ClearLog => {
            tx.execute("DELETE FROM decision_log", [])?;
            tx.execute("DELETE FROM decision_log_quotes", [])?;
        }
    }
    Ok(())
}
