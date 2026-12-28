//! Rows as plain structs.

use std::path::PathBuf;
use std::str::FromStr as _;
use std::time::{SystemTime, UNIX_EPOCH};

use helm_core::{ProjectId, SwarmId, ThreadId};
use rusqlite::Row;

/// Milliseconds since the Unix epoch.
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or_default()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectRecord {
    pub id: ProjectId,
    pub name: String,
    pub root: PathBuf,
    pub collapsed: bool,
    pub created_at: i64,
    pub last_opened_at: i64,
}

impl ProjectRecord {
    /// `None` for a row whose id no longer parses.
    pub(crate) fn from_row(row: &Row<'_>) -> rusqlite::Result<Option<Self>> {
        let id: String = row.get(0)?;
        let Ok(id) = ulid::Ulid::from_str(&id) else {
            return Ok(None);
        };
        Ok(Some(Self {
            id: ProjectId(id),
            name: row.get(1)?,
            root: PathBuf::from(row.get::<_, String>(2)?),
            collapsed: row.get::<_, i64>(3)? != 0,
            created_at: row.get(4)?,
            last_opened_at: row.get(5)?,
        }))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreadRecord {
    pub id: ThreadId,
    pub project_id: ProjectId,
    pub title: Option<String>,
    pub harness_id: String,
    pub root: PathBuf,
    pub agent_name: Option<String>,
    /// The agent's own session id, used to resume the conversation.
    pub acp_session_id: Option<String>,
    pub unread: bool,
    pub next_turn: u32,
    pub created_at: i64,
    pub updated_at: i64,
    /// The swarm it is an agent of; `None` for a solo thread.
    pub swarm_id: Option<SwarmId>,
}

impl ThreadRecord {
    /// The columns [`ThreadRecord::from_row`] reads, in order.
    pub(crate) const COLUMNS: &'static str = "id, project_id, title, harness_id, root_path, \
         agent_name, acp_session_id, unread, next_turn, created_at, updated_at, swarm_id";
    /// How many there are: a query's next column is at this index.
    pub(crate) const COLUMN_COUNT: usize = 12;

    pub(crate) fn from_row(row: &Row<'_>) -> rusqlite::Result<Option<Self>> {
        let id: String = row.get(0)?;
        let project_id: String = row.get(1)?;
        let (Ok(id), Ok(project_id)) =
            (ulid::Ulid::from_str(&id), ulid::Ulid::from_str(&project_id))
        else {
            return Ok(None);
        };
        Ok(Some(Self {
            id: ThreadId(id),
            project_id: ProjectId(project_id),
            title: row.get(2)?,
            harness_id: row.get(3)?,
            root: PathBuf::from(row.get::<_, String>(4)?),
            agent_name: row.get(5)?,
            acp_session_id: row.get(6)?,
            unread: row.get::<_, i64>(7)? != 0,
            next_turn: row.get::<_, i64>(8)?.max(1) as u32,
            created_at: row.get(9)?,
            updated_at: row.get(10)?,
            swarm_id: row
                .get::<_, Option<String>>(11)?
                .and_then(|id| ulid::Ulid::from_str(&id).ok())
                .map(SwarmId),
        }))
    }
}

/// A phone paired for remote access.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteDeviceRecord {
    /// Its endpoint id, as hex.
    pub id: String,
    pub name: String,
    /// The public halves of its signing keys.
    pub p256: Vec<u8>,
    pub mldsa: Vec<u8>,
    pub paired_at: i64,
    pub last_seen: Option<i64>,
}

/// Something done from a paired phone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteAuditRecord {
    pub at: i64,
    pub device_id: String,
    /// Kept with the entry, which outlives the pairing.
    pub device_name: String,
    /// The human signed it with Face ID.
    pub signed: bool,
    pub action: String,
    /// "done", or why it wasn't.
    pub outcome: String,
}

/// An architecture decision an agent recorded through this Helm. What was
/// decided is in the repository, under the same id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArchDecisionRecord {
    pub id: String,
    /// The thread that made it, while it exists.
    pub thread: Option<ThreadId>,
    pub made_at: i64,
    /// When the human looked at it.
    pub reviewed_at: Option<i64>,
}
