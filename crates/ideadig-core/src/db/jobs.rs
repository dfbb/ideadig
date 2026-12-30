//! Background job run history, status transitions, and track run timestamps.

use chrono::{DateTime, Utc};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::Database;
use crate::error::Result;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct JobRunRow {
    pub id: String,
    pub job_kind: String,
    pub checkpoint_json: Option<String>,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub status: String,
    pub stats_json: Option<String>,
    pub error_summary: Option<String>,
}


impl Database {
    pub fn upsert_job_run(&self, run: &JobRunRow) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO job_runs (
                id, job_kind, checkpoint_json, started_at, finished_at, status, stats_json, error_summary
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(id) DO UPDATE SET
                checkpoint_json = COALESCE(excluded.checkpoint_json, job_runs.checkpoint_json),
                finished_at = COALESCE(excluded.finished_at, job_runs.finished_at),
                status = excluded.status,
                stats_json = COALESCE(excluded.stats_json, job_runs.stats_json),
                error_summary = excluded.error_summary",
            params![
                run.id,
                run.job_kind,
                run.checkpoint_json,
                run.started_at,
                run.finished_at,
                run.status,
                run.stats_json,
                run.error_summary,
            ],
        )?;
        Ok(())
    }

    pub fn list_job_runs(&self, job_kind: Option<&str>, limit: usize) -> Result<Vec<JobRunRow>> {
        let conn = self.lock_conn()?;
        let mut out = Vec::new();
        if let Some(kind) = job_kind {
            let mut stmt = conn.prepare(
                "SELECT id, job_kind, checkpoint_json, started_at, finished_at, status, stats_json, error_summary
                 FROM job_runs WHERE job_kind = ?1 ORDER BY started_at DESC LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![kind, limit as i64], map_job_run_row)?;
            for item in rows {
                out.push(item?);
            }
        } else {
            let mut stmt = conn.prepare(
                "SELECT id, job_kind, checkpoint_json, started_at, finished_at, status, stats_json, error_summary
                 FROM job_runs ORDER BY started_at DESC LIMIT ?1",
            )?;
            let rows = stmt.query_map(params![limit as i64], map_job_run_row)?;
            for item in rows {
                out.push(item?);
            }
        }
        Ok(out)
    }

    pub fn get_latest_job_run(&self, job_kind: &str) -> Result<Option<JobRunRow>> {
        let conn = self.lock_conn()?;
        let row = conn
            .query_row(
                "SELECT id, job_kind, checkpoint_json, started_at, finished_at, status, stats_json, error_summary
                 FROM job_runs WHERE job_kind = ?1 ORDER BY started_at DESC LIMIT 1",
                params![job_kind],
                map_job_run_row,
            )
            .optional()?;
        Ok(row)
    }

    pub fn find_latest_incomplete_job(&self, kind: &str) -> Result<Option<String>> {
        let conn = self.lock_conn()?;
        let id = conn
            .query_row(
                "SELECT id FROM job_runs
                 WHERE job_kind = ?1 AND status IN ('running', 'interrupted', 'failed', 'cancelled')
                 ORDER BY started_at DESC LIMIT 1",
                params![kind],
                |row| row.get(0),
            )
            .optional()?;
        Ok(id)
    }

    pub fn cancel_running_job_runs_by_kind(&self, job_kind: &str, reason: &str) -> Result<usize> {
        let conn = self.lock_conn()?;
        let now = Utc::now().to_rfc3339();
        let affected = conn.execute(
            "UPDATE job_runs
             SET status = 'cancelled', finished_at = ?2, error_summary = ?3
             WHERE job_kind = ?1 AND status = 'running'",
            params![job_kind, now, reason],
        )?;
        Ok(affected)
    }

    pub fn fail_running_job_runs_by_kind(&self, job_kind: &str, reason: &str) -> Result<usize> {
        let conn = self.lock_conn()?;
        let now = Utc::now().to_rfc3339();
        let affected = conn.execute(
            "UPDATE job_runs
             SET status = 'failed', finished_at = ?2, error_summary = ?3
             WHERE job_kind = ?1 AND status = 'running'",
            params![job_kind, now, reason],
        )?;
        Ok(affected)
    }

    /// Returns the latest `started_at` across ALL statuses (`running`, `completed`, `failed`,
    /// `cancelled`) for `job_kind`.
    pub fn latest_track_run_timestamp(&self, job_kind: &str) -> Result<Option<DateTime<Utc>>> {
        let conn = self.lock_conn()?;
        let raw: Option<String> = conn
            .query_row(
                "SELECT started_at FROM job_runs WHERE job_kind = ?1 ORDER BY started_at DESC LIMIT 1",
                params![job_kind],
                |row| row.get(0),
            )
            .optional()?;
        Ok(raw.and_then(|s| {
            DateTime::parse_from_rfc3339(&s)
                .ok()
                .map(|dt| dt.with_timezone(&Utc))
        }))
    }
}

fn map_job_run_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<JobRunRow> {
    Ok(JobRunRow {
        id: row.get(0)?,
        job_kind: row.get(1)?,
        checkpoint_json: row.get(2)?,
        started_at: row.get(3)?,
        finished_at: row.get(4)?,
        status: row.get(5)?,
        stats_json: row.get(6)?,
        error_summary: row.get(7)?,
    })
}
