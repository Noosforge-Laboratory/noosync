//! Persistent transfer records (history, resume state).

use noosync_core::Db;
use noosync_core::util::now_unix;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::{LocalManifest, TransferError};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Outgoing,
    Incoming,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferStatus {
    /// Waiting for the receiving user to accept.
    AwaitingConsent,
    /// Waiting for a free slot (`max_active_transfers`).
    Queued,
    Active,
    /// Connection lost; retrying automatically.
    Retrying,
    /// Stopped by the user; can be resumed.
    Paused,
    Completed,
    Failed,
    Declined,
    Cancelled,
}

impl TransferStatus {
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Failed | Self::Declined | Self::Cancelled
        )
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::AwaitingConsent => "awaiting_consent",
            Self::Queued => "queued",
            Self::Active => "active",
            Self::Retrying => "retrying",
            Self::Paused => "paused",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Declined => "declined",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "awaiting_consent" => Self::AwaitingConsent,
            "queued" => Self::Queued,
            "active" => Self::Active,
            "retrying" => Self::Retrying,
            "paused" => Self::Paused,
            "completed" => Self::Completed,
            "declined" => Self::Declined,
            "cancelled" => Self::Cancelled,
            _ => Self::Failed,
        }
    }
}

impl Direction {
    fn as_str(self) -> &'static str {
        match self {
            Self::Outgoing => "outgoing",
            Self::Incoming => "incoming",
        }
    }
    fn parse(s: &str) -> Self {
        if s == "incoming" {
            Self::Incoming
        } else {
            Self::Outgoing
        }
    }
}

/// Summary of a transfer (the manifest is loaded separately).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferRecord {
    pub id: String,
    pub direction: Direction,
    pub peer: String,
    pub peer_name: String,
    pub status: TransferStatus,
    pub total_bytes: u64,
    pub done_bytes: u64,
    pub file_count: u64,
    pub created_at: i64,
    pub updated_at: i64,
    pub error: Option<String>,
    /// Destination root (incoming) or a short description of the sources.
    pub location: String,
}

#[derive(Debug, Clone)]
pub struct TransferStore {
    db: Db,
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS transfers (
    id TEXT PRIMARY KEY NOT NULL,
    direction TEXT NOT NULL,
    peer TEXT NOT NULL,
    peer_name TEXT NOT NULL,
    status TEXT NOT NULL,
    total_bytes INTEGER NOT NULL,
    done_bytes INTEGER NOT NULL DEFAULT 0,
    file_count INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    error TEXT,
    location TEXT NOT NULL,
    manifest TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS transfer_files (
    transfer_id TEXT NOT NULL REFERENCES transfers(id) ON DELETE CASCADE,
    idx INTEGER NOT NULL,
    PRIMARY KEY (transfer_id, idx)
);
CREATE INDEX IF NOT EXISTS transfers_by_time ON transfers(created_at DESC);
";

const COLUMNS: &str = "id, direction, peer, peer_name, status, total_bytes, done_bytes,
    file_count, created_at, updated_at, error, location";

fn to_u64(v: i64) -> u64 {
    u64::try_from(v).unwrap_or(0)
}

fn to_i64(v: u64) -> i64 {
    i64::try_from(v).unwrap_or(i64::MAX)
}

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<TransferRecord> {
    Ok(TransferRecord {
        id: r.get(0)?,
        direction: Direction::parse(&r.get::<_, String>(1)?),
        peer: r.get(2)?,
        peer_name: r.get(3)?,
        status: TransferStatus::parse(&r.get::<_, String>(4)?),
        total_bytes: to_u64(r.get(5)?),
        done_bytes: to_u64(r.get(6)?),
        file_count: to_u64(r.get(7)?),
        created_at: r.get(8)?,
        updated_at: r.get(9)?,
        error: r.get(10)?,
        location: r.get(11)?,
    })
}

impl TransferStore {
    pub fn new(db: Db) -> Result<Self, TransferError> {
        db.lock().execute_batch(SCHEMA)?;
        Ok(Self { db })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create(
        &self,
        id: &str,
        direction: Direction,
        peer: &str,
        peer_name: &str,
        status: TransferStatus,
        location: &str,
        manifest: &LocalManifest,
    ) -> Result<(), TransferError> {
        let json = serde_json::to_string(manifest)
            .map_err(|e| TransferError::BadRequest(e.to_string()))?;
        let now = now_unix();
        self.db.lock().execute(
            "INSERT INTO transfers (id, direction, peer, peer_name, status, total_bytes,
                file_count, created_at, updated_at, location, manifest)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8, ?9, ?10)",
            params![
                id,
                direction.as_str(),
                peer,
                peer_name,
                status.as_str(),
                to_i64(manifest.total_bytes()),
                to_i64(manifest.file_count() as u64),
                now,
                location,
                json
            ],
        )?;
        Ok(())
    }

    pub fn get(&self, id: &str) -> Result<Option<TransferRecord>, TransferError> {
        Ok(self
            .db
            .lock()
            .query_row(
                &format!("SELECT {COLUMNS} FROM transfers WHERE id = ?1"),
                params![id],
                row,
            )
            .optional()?)
    }

    pub fn manifest(&self, id: &str) -> Result<Option<LocalManifest>, TransferError> {
        let json: Option<String> = self
            .db
            .lock()
            .query_row(
                "SELECT manifest FROM transfers WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )
            .optional()?;
        json.map(|j| serde_json::from_str(&j).map_err(|e| TransferError::BadRequest(e.to_string())))
            .transpose()
    }

    pub fn list(&self, limit: u32) -> Result<Vec<TransferRecord>, TransferError> {
        let conn = self.db.lock();
        let mut stmt = conn.prepare(&format!(
            "SELECT {COLUMNS} FROM transfers ORDER BY created_at DESC, rowid DESC LIMIT ?1"
        ))?;
        let rows = stmt
            .query_map(params![limit], row)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Outgoing transfers interrupted by an agent restart.
    pub fn interrupted_outgoing(&self) -> Result<Vec<TransferRecord>, TransferError> {
        let conn = self.db.lock();
        let mut stmt = conn.prepare(&format!(
            "SELECT {COLUMNS} FROM transfers
             WHERE direction = 'outgoing' AND status IN ('queued', 'active', 'retrying', 'awaiting_consent')"
        ))?;
        let rows = stmt.query_map([], row)?.collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn set_status(
        &self,
        id: &str,
        status: TransferStatus,
        error: Option<&str>,
    ) -> Result<(), TransferError> {
        self.db.lock().execute(
            "UPDATE transfers SET status = ?2, error = ?3, updated_at = ?4 WHERE id = ?1",
            params![id, status.as_str(), error, now_unix()],
        )?;
        Ok(())
    }

    pub fn set_done_bytes(&self, id: &str, done: u64) -> Result<(), TransferError> {
        self.db.lock().execute(
            "UPDATE transfers SET done_bytes = ?2, updated_at = ?3 WHERE id = ?1",
            params![id, to_i64(done), now_unix()],
        )?;
        Ok(())
    }

    pub fn mark_file_done(&self, id: &str, index: usize) -> Result<(), TransferError> {
        self.db.lock().execute(
            "INSERT OR IGNORE INTO transfer_files (transfer_id, idx) VALUES (?1, ?2)",
            params![id, to_i64(index as u64)],
        )?;
        Ok(())
    }

    /// Completion flags indexed by manifest entry.
    pub fn completed_files(&self, id: &str, len: usize) -> Result<Vec<bool>, TransferError> {
        let mut out = vec![false; len];
        let conn = self.db.lock();
        let mut stmt = conn.prepare("SELECT idx FROM transfer_files WHERE transfer_id = ?1")?;
        for idx in stmt.query_map(params![id], |r| r.get::<_, i64>(0))? {
            if let Some(slot) = usize::try_from(idx?).ok().and_then(|i| out.get_mut(i)) {
                *slot = true;
            }
        }
        Ok(out)
    }

    /// Remove finished records older than `max_age_secs`.
    pub fn prune(&self, max_age_secs: i64) -> Result<usize, TransferError> {
        Ok(self.db.lock().execute(
            "DELETE FROM transfers WHERE status IN ('completed','failed','declined','cancelled')
             AND updated_at < ?1",
            params![now_unix() - max_age_secs],
        )?)
    }
}
