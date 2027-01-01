//! SQLite WAL + FTS5 persistence layer for IdeaDig (`<data_dir>/db/ideadig.db`).

use std::path::Path;
use std::sync::Mutex;

use chrono::Utc;
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::{CoreError, Result};

/// Outcome of a cancellation-aware background translation DB write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueDbWrite {
    Written,
    Skipped,
    Cancelled,
}

mod articles;
mod corpus;
mod embeddings;
mod feed_items;
mod feedback;
mod intelligence;
mod jobs;
mod rss_sources;
mod schema;
mod sources;
mod studio;
mod wiki_ingest;
#[cfg(test)]
mod tests;

pub use articles::{
    ArticleDeepAnalysisUpdate, ArticleRerankUpdate, ArticleRow, ArticleUnderstandingUpdate,
    NewArticle, PoolOrderScoreUpdate,
};
pub use corpus::{CorpusDocRow, CorpusHit, NewCorpusDoc};
use embeddings::{decode_f32_blob, encode_f32_blob};
pub use feed_items::{
    ActiveSearchTitleCandidate, BookmarkTreeEntryRow, ClearFetchedResult, FeedEnrichmentUpdate,
    FeedFilter, FeedItemRow, HistoryCandidate, NewFeedItem, QuotaRow, RssDirectoryEntryRow,
    UpsertOutcome,
};
use feed_items::{local_date_from_iso, normalize_db_platform};
pub use feedback::{
    BlockRuleRow, FeedbackEventRow, FeedbackItemStateRow, FeedbackSignal,
    FeedbackTransitionResult, NewFeedbackEvent,
};
pub use intelligence::{
    DailyMetricsRow, EffectivenessSummary, InterestPersonaVersionRow, LocalModelStateRow,
    MAX_RETAINED_VERSION_SNAPSHOTS, ProfileScoringRuleVersionRow,
};
pub use jobs::JobRunRow;
pub use rss_sources::{
    BuiltinSyncOutcome, CUSTOM_TAG_PREFIX, ImportOpmlSummary, ListRssSourcesQuery,
    RssDeleteOutcome, RssOverrideAction, RssOverview, RssSourceFilter, RssSourcePage,
    RssSourceReason, RssSourceRecord, RssSourceStatus, RssSourceTarget, RssTagEffect,
    RssTagSummary, STARTER_BUNDLE_TAG, USER_UPLOADED_TAG, rss_url_key,
};
pub use schema::{
    META_INTEREST_INPUTS_DIRTY, TARGET_SCHEMA_VERSION, clear_legacy_filter_logs,
};
use schema::{
    migrate_to_v2_clean_slate, migrate_to_v3_rss_rules, migrate_to_v4_wiki_ingest_ledger,
};
pub use sources::SourceRow;
use sources::map_source_row;
pub use studio::StudioProjectRow;
pub use wiki_ingest::{
    META_WIKI_INGEST_BACKFILL_DONE, WikiIngestBackfillEntry, WikiIngestLedgerRow,
};

/// Thread-safe SQLite database handle backed by WAL mode, FTS5, and `PRAGMA user_version`.
pub struct Database {
    conn: Mutex<Connection>,
}

impl Database {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        Self::init(conn)
    }

    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        Self::init(conn)
    }

    fn init(mut conn: Connection) -> Result<Self> {
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 5000;",
        )?;

        let user_version: i32 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if user_version < 2 {
            migrate_to_v2_clean_slate(&mut conn)?;
        }
        if user_version < 3 {
            migrate_to_v3_rss_rules(&mut conn)?;
        }
        if user_version < 4 {
            migrate_to_v4_wiki_ingest_ledger(&mut conn)?;
        }

        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    fn lock_conn(&self) -> Result<std::sync::MutexGuard<'_, Connection>> {
        self.conn
            .lock()
            .map_err(|_| CoreError::Internal("SQLite mutex poisoned".to_owned()))
    }

    /// Flushes all pending SQLite WAL frames into the main database file and verifies that
    /// the checkpoint completed without busy readers or uncheckpointed frames.
    pub fn checkpoint_wal(&self) -> Result<()> {
        let conn = self.lock_conn()?;
        let (busy, log, checkpointed): (i64, i64, i64) = conn.query_row(
            "PRAGMA wal_checkpoint(TRUNCATE);",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        if busy != 0 || (log >= 0 && checkpointed != log) {
            return Err(CoreError::Internal(format!(
                "SQLite WAL checkpoint incomplete (busy={busy}, log={log}, checkpointed={checkpointed})"
            )));
        }
        Ok(())
    }

    /// Executes `f` while counting SQLite statements executed on this connection
    /// (for O(1) batched query-count verification in tests).
    #[doc(hidden)]
    pub fn count_sql_statements<R>(&self, f: impl FnOnce() -> R) -> Result<(R, usize)> {
        use std::ffi::c_void;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use rusqlite::ffi;

        unsafe extern "C" fn on_trace(
            mask: u32,
            ctx: *mut c_void,
            _p: *mut c_void,
            _x: *mut c_void,
        ) -> i32 {
            if mask == ffi::SQLITE_TRACE_STMT && !ctx.is_null() {
                unsafe { &*(ctx as *const AtomicUsize) }.fetch_add(1, Ordering::Relaxed);
            }
            0
        }

        let counter = Box::new(AtomicUsize::new(0));
        let counter_ptr = &*counter as *const AtomicUsize as *mut c_void;
        {
            let conn = self.lock_conn()?;
            unsafe {
                ffi::sqlite3_trace_v2(
                    conn.handle(),
                    ffi::SQLITE_TRACE_STMT,
                    Some(on_trace),
                    counter_ptr,
                );
            }
        }
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
        if let Ok(conn) = self.lock_conn() {
            unsafe {
                ffi::sqlite3_trace_v2(conn.handle(), 0, None, std::ptr::null_mut());
            }
        }
        let count = counter.load(Ordering::Relaxed);
        match result {
            Ok(val) => Ok((val, count)),
            Err(payload) => std::panic::resume_unwind(payload),
        }
    }

    // -----------------------------------------------------------------------
    // profile_suggestions
    // -----------------------------------------------------------------------

    pub fn insert_profile_suggestion(&self, suggestion: &NewProfileSuggestion) -> Result<String> {
        let conn = self.lock_conn()?;
        let id = suggestion
            .id
            .clone()
            .unwrap_or_else(|| format!("ps_{}", Uuid::new_v4().simple()));
        let created_at = suggestion
            .created_at
            .clone()
            .unwrap_or_else(|| Utc::now().to_rfc3339());
        conn.execute(
            "INSERT INTO profile_suggestions (id, kind, payload_json, source_ref, status, created_at)
             VALUES (?1, ?2, ?3, ?4, 'pending', ?5)",
            params![
                id,
                suggestion.kind,
                suggestion.payload_json,
                suggestion.source_ref,
                created_at,
            ],
        )?;
        Ok(id)
    }

    pub fn list_profile_suggestions(
        &self,
        status_filter: Option<&str>,
    ) -> Result<Vec<ProfileSuggestionRow>> {
        let conn = self.lock_conn()?;
        let mut out = Vec::new();
        if let Some(status) = status_filter {
            let mut stmt = conn.prepare(
                "SELECT id, kind, payload_json, source_ref, status, created_at
                 FROM profile_suggestions WHERE status = ?1 ORDER BY created_at DESC",
            )?;
            let rows = stmt.query_map(params![status], map_profile_suggestion_row)?;
            for item in rows {
                out.push(item?);
            }
        } else {
            let mut stmt = conn.prepare(
                "SELECT id, kind, payload_json, source_ref, status, created_at
                 FROM profile_suggestions ORDER BY created_at DESC",
            )?;
            let rows = stmt.query_map([], map_profile_suggestion_row)?;
            for item in rows {
                out.push(item?);
            }
        }
        Ok(out)
    }

    pub fn update_profile_suggestion_status(&self, id: &str, status: &str) -> Result<()> {
        let conn = self.lock_conn()?;
        let affected = conn.execute(
            "UPDATE profile_suggestions SET status = ?2 WHERE id = ?1",
            params![id, status],
        )?;
        if affected == 0 {
            return Err(CoreError::NotFound(format!("profile_suggestion {id}")));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewProfileSuggestion {
    pub id: Option<String>,
    pub kind: String,
    pub payload_json: String,
    pub source_ref: String,
    pub created_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProfileSuggestionRow {
    pub id: String,
    pub kind: String,
    pub payload_json: String,
    pub source_ref: String,
    pub status: String,
    pub created_at: String,
}


fn map_profile_suggestion_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ProfileSuggestionRow> {
    Ok(ProfileSuggestionRow {
        id: row.get(0)?,
        kind: row.get(1)?,
        payload_json: row.get(2)?,
        source_ref: row.get(3)?,
        status: row.get(4)?,
        created_at: row.get(5)?,
    })
}
