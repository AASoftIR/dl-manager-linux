//! SQLite persistence for queue state and history.
//!
//! Full job records are stored as JSON (schema-flexible) alongside indexed
//! columns for querying. Progress is written in batches by the queue manager
//! rather than per tick to keep idle disk activity at zero.

use crate::model::{HistoryEntry, Job, JobId, JobState};
use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use std::path::Path;

pub struct Db {
    conn: Connection,
}

#[derive(Debug, Clone, Default)]
pub struct HistoryFilter {
    pub query: String,
    pub state: Option<JobState>,
    pub limit: usize,
}

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path).context("open database")?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.execute_batch(SCHEMA)?;
        Ok(Self { conn })
    }

    pub fn in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        conn.execute_batch(SCHEMA)?;
        Ok(Self { conn })
    }
}

const SCHEMA: &str = r#"
            CREATE TABLE IF NOT EXISTS jobs (
                id TEXT PRIMARY KEY,
                state TEXT NOT NULL,
                kind TEXT NOT NULL,
                source TEXT NOT NULL,
                source_norm TEXT NOT NULL,
                created_at INTEGER NOT NULL,
                data TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS jobs_source_norm ON jobs(source_norm);
            CREATE TABLE IF NOT EXISTS history (
                id TEXT PRIMARY KEY,
                kind TEXT NOT NULL,
                source TEXT NOT NULL,
                source_norm TEXT NOT NULL,
                path TEXT,
                state TEXT NOT NULL,
                size INTEGER,
                finished_at INTEGER NOT NULL,
                error TEXT,
                duration_secs INTEGER NOT NULL DEFAULT 0
            );
            CREATE INDEX IF NOT EXISTS history_finished ON history(finished_at DESC);
            CREATE INDEX IF NOT EXISTS history_source_norm ON history(source_norm);
"#;

impl Db {
    pub fn upsert_job(&self, job: &Job) -> Result<()> {
        let data = serde_json::to_string(job)?;
        self.conn.execute(
            "INSERT INTO jobs (id, state, kind, source, source_norm, created_at, data)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(id) DO UPDATE SET state = excluded.state, data = excluded.data",
            params![
                job.id.to_string(),
                format!("{:?}", job.state),
                format!("{:?}", job.kind),
                job.source,
                crate::util::normalize_url(&job.source),
                job.created_at.timestamp(),
                data
            ],
        )?;
        Ok(())
    }

    /// Persist many jobs in one transaction (used for batched progress flushes).
    pub fn upsert_jobs<'a>(&mut self, jobs: impl IntoIterator<Item = &'a Job>) -> Result<()> {
        let tx = self.conn.transaction()?;
        {
            let mut stmt = tx.prepare_cached(
                "INSERT INTO jobs (id, state, kind, source, source_norm, created_at, data)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(id) DO UPDATE SET state = excluded.state, data = excluded.data",
            )?;
            for job in jobs {
                stmt.execute(params![
                    job.id.to_string(),
                    format!("{:?}", job.state),
                    format!("{:?}", job.kind),
                    job.source,
                    crate::util::normalize_url(&job.source),
                    job.created_at.timestamp(),
                    serde_json::to_string(job)?
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn delete_job(&self, id: JobId) -> Result<()> {
        self.conn.execute("DELETE FROM jobs WHERE id = ?1", params![id.to_string()])?;
        Ok(())
    }

    pub fn load_jobs(&self) -> Result<Vec<Job>> {
        let mut stmt = self.conn.prepare("SELECT data FROM jobs ORDER BY created_at ASC")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for r in rows {
            match serde_json::from_str::<Job>(&r?) {
                Ok(j) => out.push(j),
                Err(e) => tracing::warn!("skipping corrupt job row: {e}"),
            }
        }
        Ok(out)
    }

    pub fn find_queued_by_source(&self, source: &str) -> Result<Option<JobId>> {
        let norm = crate::util::normalize_url(source);
        let id: Option<String> = self
            .conn
            .query_row("SELECT id FROM jobs WHERE source_norm = ?1 LIMIT 1", params![norm], |r| r.get(0))
            .optional()?;
        Ok(id.and_then(|s| s.parse().ok()))
    }

    pub fn add_history(&self, e: &HistoryEntry) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO history (id, kind, source, source_norm, path, state, size, finished_at, error, duration_secs)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                e.id.to_string(),
                format!("{:?}", e.kind),
                e.source,
                crate::util::normalize_url(&e.source),
                e.path.as_ref().map(|p| p.to_string_lossy().to_string()),
                format!("{:?}", e.state),
                e.size.map(|s| s as i64),
                e.finished_at.timestamp(),
                e.error,
                e.duration_secs as i64
            ],
        )?;
        Ok(())
    }

    pub fn list_history(&self, f: &HistoryFilter) -> Result<Vec<HistoryEntry>> {
        let like = format!("%{}%", f.query.trim());
        let state = f.state.map(|s| format!("{s:?}"));
        let limit = if f.limit == 0 { 500 } else { f.limit } as i64;
        let mut stmt = self.conn.prepare(
            "SELECT id, kind, source, path, state, size, finished_at, error, duration_secs FROM history
             WHERE (source LIKE ?1 OR IFNULL(path,'') LIKE ?1)
               AND (?2 IS NULL OR state = ?2)
             ORDER BY finished_at DESC LIMIT ?3",
        )?;
        let rows = stmt.query_map(params![like, state, limit], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, Option<i64>>(5)?,
                r.get::<_, i64>(6)?,
                r.get::<_, Option<String>>(7)?,
                r.get::<_, i64>(8)?,
            ))
        })?;
        let mut out = Vec::new();
        for r in rows {
            let (id, kind, source, path, state, size, finished, error, dur) = r?;
            out.push(HistoryEntry {
                id: id.parse().unwrap_or_else(|_| uuid::Uuid::nil()),
                kind: parse_kind(&kind),
                source,
                path: path.map(Into::into),
                state: parse_state(&state),
                size: size.map(|s| s as u64),
                finished_at: chrono::DateTime::from_timestamp(finished, 0).unwrap_or_default(),
                error,
                duration_secs: dur as u64,
            });
        }
        Ok(out)
    }

    pub fn find_history_by_source(&self, source: &str) -> Result<Option<HistoryEntry>> {
        let norm = crate::util::normalize_url(source);
        let id: Option<String> = self
            .conn
            .query_row("SELECT id FROM history WHERE source_norm = ?1 AND state = 'Completed' ORDER BY finished_at DESC LIMIT 1", params![norm], |r| r.get(0))
            .optional()?;
        match id {
            Some(id) => Ok(self.list_history(&HistoryFilter { query: String::new(), state: None, limit: 2000 })?.into_iter().find(|h| h.id.to_string() == id)),
            None => Ok(None),
        }
    }

    pub fn delete_history(&self, id: JobId) -> Result<()> {
        self.conn.execute("DELETE FROM history WHERE id = ?1", params![id.to_string()])?;
        Ok(())
    }

    pub fn clear_history(&self) -> Result<()> {
        self.conn.execute("DELETE FROM history", [])?;
        Ok(())
    }

    /// Remove entries older than `days`; returns count removed.
    pub fn cleanup_history(&self, days: u32) -> Result<usize> {
        if days == 0 {
            return Ok(0);
        }
        let cutoff = chrono::Utc::now().timestamp() - (days as i64) * 86_400;
        Ok(self.conn.execute("DELETE FROM history WHERE finished_at < ?1", params![cutoff])?)
    }
}

fn parse_kind(s: &str) -> crate::model::JobKind {
    match s {
        "Media" => crate::model::JobKind::Media,
        "LocalTransfer" => crate::model::JobKind::LocalTransfer,
        _ => crate::model::JobKind::Http,
    }
}

fn parse_state(s: &str) -> JobState {
    match s {
        "Completed" => JobState::Completed,
        "Failed" => JobState::Failed,
        "Cancelled" => JobState::Cancelled,
        "Paused" => JobState::Paused,
        "Running" => JobState::Running,
        "Scheduled" => JobState::Scheduled,
        "Verifying" => JobState::Verifying,
        _ => JobState::Queued,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::JobKind;
    use std::path::PathBuf;

    #[test]
    fn job_roundtrip_and_history() {
        let mut db = Db::in_memory().unwrap();
        let mut j = Job::new(JobKind::Http, "https://example.com/x.zip?utm_source=a", PathBuf::from("/tmp"));
        db.upsert_job(&j).unwrap();
        j.downloaded = 42;
        db.upsert_jobs([&j]).unwrap();
        let loaded = db.load_jobs().unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].downloaded, 42);
        assert_eq!(db.find_queued_by_source("https://example.com/x.zip").unwrap(), Some(j.id));

        j.state = JobState::Completed;
        j.filename = Some("x.zip".into());
        db.add_history(&HistoryEntry::from(&j)).unwrap();
        db.delete_job(j.id).unwrap();
        assert!(db.load_jobs().unwrap().is_empty());
        let h = db.list_history(&HistoryFilter { query: "x.zip".into(), state: Some(JobState::Completed), limit: 10 }).unwrap();
        assert_eq!(h.len(), 1);
        assert!(db.find_history_by_source("https://example.com/x.zip").unwrap().is_some());
        assert_eq!(db.cleanup_history(0).unwrap(), 0);
        db.clear_history().unwrap();
        assert!(db.list_history(&HistoryFilter::default()).unwrap().is_empty());
    }
}
