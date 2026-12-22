//! SQLite WAL + FTS5 persistence layer for IdeaDig (`<data_dir>/db/ideadig.db`).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use chrono::{DateTime, Local, Utc};
use rusqlite::{Connection, OptionalExtension, params, types::Value};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::{CoreError, Result};

const META_ACTIVE_SEARCH_INITIAL_30D_DONE: &str = "active_search_initial_30d_done";
const META_TIME_DECAY_RANK_V1: &str = "time_decay_rank_v1";
pub const META_INTEREST_INPUTS_DIRTY: &str = "interest_inputs_dirty";

const MIGRATION_V1: &str = r#"
CREATE TABLE IF NOT EXISTS corpus_docs (
    id TEXT PRIMARY KEY,
    path TEXT NOT NULL UNIQUE,
    sha256 TEXT NOT NULL,
    format TEXT NOT NULL,
    origin TEXT NOT NULL,
    title TEXT NOT NULL,
    extracted_text TEXT NOT NULL,
    word_count INTEGER NOT NULL,
    ingested_at TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'active'
);

CREATE INDEX IF NOT EXISTS idx_corpus_docs_status ON corpus_docs(status);

CREATE VIRTUAL TABLE IF NOT EXISTS corpus_docs_fts USING fts5(
    doc_id UNINDEXED,
    title,
    extracted_text,
    tokenize='unicode61'
);

CREATE TABLE IF NOT EXISTS sources (
    id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    platform TEXT NOT NULL,
    config_json TEXT NOT NULL,
    cursor TEXT,
    etag TEXT,
    last_modified TEXT,
    enabled INTEGER NOT NULL DEFAULT 1,
    last_sync_at TEXT,
    last_error TEXT,
    skip_until TEXT
);

CREATE TABLE IF NOT EXISTS feed_items (
    id TEXT PRIMARY KEY,
    source_id TEXT,
    external_id TEXT NOT NULL,
    canonical_url TEXT NOT NULL UNIQUE,
    cluster_id TEXT,
    title TEXT NOT NULL,
    author TEXT,
    platform TEXT NOT NULL,
    published_at TEXT,
    fetched_at TEXT NOT NULL,
    raw_text TEXT NOT NULL,
    full_text_fetched INTEGER NOT NULL DEFAULT 0,
    summary_md TEXT,
    recommend_reason TEXT,
    methodology_notes_json TEXT,
    jev_relevant REAL,
    jev_info_gain REAL,
    jev_matched_node TEXT,
    jev_novel_signal REAL,
    jev_degraded INTEGER NOT NULL DEFAULT 0,
    rank_score REAL NOT NULL DEFAULT 0.0,
    is_bookmark INTEGER NOT NULL DEFAULT 0,
    read_state TEXT NOT NULL DEFAULT 'unread',
    is_recommended INTEGER NOT NULL DEFAULT 1,
    feed_date TEXT,
    translated_title TEXT,
    translated_text TEXT,
    widget_clicked INTEGER NOT NULL DEFAULT 0
);

CREATE INDEX IF NOT EXISTS idx_feed_items_rank ON feed_items(rank_score DESC, fetched_at DESC);
CREATE INDEX IF NOT EXISTS idx_feed_items_read_state ON feed_items(read_state);
CREATE INDEX IF NOT EXISTS idx_feed_items_bookmark ON feed_items(is_bookmark);
CREATE INDEX IF NOT EXISTS idx_feed_items_node ON feed_items(jev_matched_node);
CREATE INDEX IF NOT EXISTS idx_feed_items_platform_ext ON feed_items(platform, external_id);

CREATE TABLE IF NOT EXISTS feed_item_sources (
    platform TEXT NOT NULL,
    external_id TEXT NOT NULL,
    feed_item_id TEXT NOT NULL,
    is_bookmark INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (platform, external_id)
);

CREATE INDEX IF NOT EXISTS idx_feed_item_sources_platform_bm ON feed_item_sources(platform, is_bookmark);

CREATE INDEX IF NOT EXISTS idx_bookmark_sources_item
    ON feed_item_sources(feed_item_id, platform) WHERE is_bookmark = 1;

CREATE TABLE IF NOT EXISTS feedback_events (
    id TEXT PRIMARY KEY,
    item_id TEXT NOT NULL,
    action TEXT NOT NULL,
    matched_node TEXT,
    author_key TEXT,
    created_at TEXT NOT NULL,
    wiki_synced INTEGER NOT NULL DEFAULT 0,
    FOREIGN KEY(item_id) REFERENCES feed_items(id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_feedback_events_item ON feedback_events(item_id);

CREATE TABLE IF NOT EXISTS entity_weights (
    key TEXT PRIMARY KEY,
    positive_count INTEGER NOT NULL DEFAULT 0,
    negative_count INTEGER NOT NULL DEFAULT 0,
    weight_delta REAL NOT NULL DEFAULT 0.0,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS profile_suggestions (
    id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    source_ref TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'pending',
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS studio_projects (
    id TEXT PRIMARY KEY,
    topic TEXT NOT NULL,
    output_kind TEXT NOT NULL,
    pi_session_id TEXT,
    blueprint_json TEXT,
    draft_md TEXT,
    last_export_path TEXT,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS job_runs (
    id TEXT PRIMARY KEY,
    job_kind TEXT NOT NULL,
    checkpoint_json TEXT,
    started_at TEXT NOT NULL,
    finished_at TEXT,
    status TEXT NOT NULL,
    stats_json TEXT,
    error_summary TEXT
);

CREATE INDEX IF NOT EXISTS idx_job_runs_kind_started ON job_runs(job_kind, started_at DESC);

CREATE TABLE IF NOT EXISTS text_embeddings (
    key TEXT PRIMARY KEY,
    model_id TEXT NOT NULL,
    content_hash TEXT NOT NULL,
    dim INTEGER NOT NULL,
    vector BLOB NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_text_embeddings_model ON text_embeddings(model_id);

CREATE TABLE IF NOT EXISTS platform_search_usage (
    platform TEXT NOT NULL,
    hour_bucket TEXT NOT NULL,
    search_count INTEGER NOT NULL DEFAULT 0,
    last_search_at TEXT,
    PRIMARY KEY (platform, hour_bucket)
);

CREATE TABLE IF NOT EXISTS bookmark_platform_stats (
    platform TEXT PRIMARY KEY,
    remote_total INTEGER,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS app_meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
"#;

/// Thread-safe SQLite database handle backed by WAL mode and FTS5.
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
        conn.execute_batch(MIGRATION_V1)?;
        // Additive migration for databases created before `sources.skip_until` existed.
        let has_skip_until: bool = {
            let mut stmt = conn.prepare("PRAGMA table_info(sources)")?;
            let cols = stmt.query_map([], |row| row.get::<_, String>(1))?;
            cols.filter_map(std::result::Result::ok)
                .any(|c| c == "skip_until")
        };
        if !has_skip_until {
            conn.execute("ALTER TABLE sources ADD COLUMN skip_until TEXT", [])?;
        }

        // Additive migrations for `feed_items.is_recommended` and `feed_items.feed_date`.
        let feed_cols: HashSet<String> = {
            let mut stmt = conn.prepare("PRAGMA table_info(feed_items)")?;
            let cols = stmt.query_map([], |row| row.get::<_, String>(1))?;
            cols.filter_map(std::result::Result::ok).collect()
        };
        if !feed_cols.contains("is_recommended") {
            conn.execute(
                "ALTER TABLE feed_items ADD COLUMN is_recommended INTEGER NOT NULL DEFAULT 1",
                [],
            )?;
        }
        if !feed_cols.contains("feed_date") {
            conn.execute("ALTER TABLE feed_items ADD COLUMN feed_date TEXT", [])?;
        }
        if !feed_cols.contains("translated_title") {
            conn.execute("ALTER TABLE feed_items ADD COLUMN translated_title TEXT", [])?;
        }
        if !feed_cols.contains("translated_text") {
            conn.execute("ALTER TABLE feed_items ADD COLUMN translated_text TEXT", [])?;
        }
        if !feed_cols.contains("widget_clicked") {
            conn.execute(
                "ALTER TABLE feed_items ADD COLUMN widget_clicked INTEGER NOT NULL DEFAULT 0",
                [],
            )?;
        }
        conn.execute(
            "UPDATE feed_items SET author = replace(replace(author, '<em>', ''), '</em>', '')
             WHERE author LIKE '%<em>%' OR author LIKE '%</em>%'",
            [],
        )?;
        conn.execute(
            "UPDATE feed_items
             SET feed_date = COALESCE(date(fetched_at, 'localtime'), substr(fetched_at, 1, 10))
             WHERE feed_date IS NULL OR trim(feed_date) = ''",
            [],
        )?;
        // 旧库补齐列后才能创建依赖这些列的索引。
        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_feed_items_date_rec
                ON feed_items(feed_date, is_recommended, is_bookmark);
             CREATE INDEX IF NOT EXISTS idx_feed_items_reading_order
                ON feed_items(feed_date, is_recommended, is_bookmark,
                    CASE WHEN read_state = 'unread' THEN 0 ELSE 1 END, rank_score DESC, fetched_at DESC);
             CREATE INDEX IF NOT EXISTS idx_feed_items_unread
                ON feed_items(read_state, is_recommended, is_bookmark)
                WHERE read_state = 'unread' AND is_recommended = 1 AND is_bookmark = 0;",
        )?;

        repair_legacy_twitter_formatting(&mut conn)?;
        migrate_time_decay_rank_scores(&mut conn)?;

        let has_initial_flag: Option<String> = conn
            .query_row(
                "SELECT value FROM app_meta WHERE key = ?1",
                params![META_ACTIVE_SEARCH_INITIAL_30D_DONE],
                |row| row.get(0),
            )
            .optional()?;
        if has_initial_flag.is_none() {
            let already_ran_active_search: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM feed_items WHERE is_bookmark = 0 AND platform != 'rss')
                     OR EXISTS(SELECT 1 FROM platform_search_usage)",
                [],
                |row| row.get(0),
            )?;
            if already_ran_active_search {
                conn.execute(
                    "INSERT INTO app_meta (key, value, updated_at) VALUES (?1, '1', ?2)",
                    params![META_ACTIVE_SEARCH_INITIAL_30D_DONE, Utc::now().to_rfc3339()],
                )?;
            }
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

    /// Returns whether the one-time first-boot 30-day active search has already completed.
    pub fn has_completed_initial_active_search(&self) -> Result<bool> {
        let conn = self.lock_conn()?;
        let val: Option<String> = conn
            .query_row(
                "SELECT value FROM app_meta WHERE key = ?1",
                params![META_ACTIVE_SEARCH_INITIAL_30D_DONE],
                |row| row.get(0),
            )
            .optional()?;
        Ok(matches!(val.as_deref(), Some("1") | Some("true")))
    }

    /// Marks the one-time first-boot 30-day active search as completed so future runs use 3 days.
    pub fn mark_initial_active_search_completed(&self) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO app_meta (key, value, updated_at)
             VALUES (?1, '1', ?2)
             ON CONFLICT(key) DO UPDATE SET
                value = excluded.value,
                updated_at = excluded.updated_at",
            params![META_ACTIVE_SEARCH_INITIAL_30D_DONE, Utc::now().to_rfc3339()],
        )?;
        Ok(())
    }

    /// Persists `'0'` for the initial 30-day active search flag when not already completed,
    /// preventing `Database::open` migration from flipping it to `'1'` after an HN/arXiv-only run.
    pub fn defer_initial_active_search_completed(&self) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO app_meta (key, value, updated_at)
             VALUES (?1, '0', ?2)
             ON CONFLICT(key) DO UPDATE SET
                value = '0',
                updated_at = excluded.updated_at
             WHERE app_meta.value NOT IN ('1', 'true')",
            params![META_ACTIVE_SEARCH_INITIAL_30D_DONE, Utc::now().to_rfc3339()],
        )?;
        Ok(())
    }

    /// Returns whether interest inputs changed since the last interest generation attempt.
    /// Defaults to `true` when the key is missing (fresh install or upgrade).
    pub fn is_interest_inputs_dirty(&self) -> Result<bool> {
        let conn = self.lock_conn()?;
        let val: Option<String> = conn
            .query_row(
                "SELECT value FROM app_meta WHERE key = ?1",
                params![META_INTEREST_INPUTS_DIRTY],
                |row| row.get(0),
            )
            .optional()?;
        Ok(!matches!(val.as_deref(), Some("0") | Some("false")))
    }

    /// Persists `META_INTEREST_INPUTS_DIRTY` as `'1'` or `'0'`.
    pub fn set_interest_inputs_dirty(&self, dirty: bool) -> Result<()> {
        let conn = self.lock_conn()?;
        let value = if dirty { "1" } else { "0" };
        conn.execute(
            "INSERT INTO app_meta (key, value, updated_at)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(key) DO UPDATE SET
                value = excluded.value,
                updated_at = excluded.updated_at",
            params![META_INTEREST_INPUTS_DIRTY, value, Utc::now().to_rfc3339()],
        )?;
        Ok(())
    }

    /// Prunes non-bookmark active-search items that are still `unread`, have no feedback events,
    /// and were fetched more than 7 days before `now`.
    /// Read/interacted items, RSS items, and bookmarks are strictly retained.
    pub fn prune_expired_unread_active_search_items(&self, now: DateTime<Utc>) -> Result<usize> {
        let cutoff = now - chrono::Duration::days(7);
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;

        let expired_ids: Vec<String> = {
            let mut stmt = tx.prepare(
                "SELECT id, fetched_at
                 FROM feed_items
                 WHERE is_bookmark = 0
                   AND platform != 'rss'
                   AND read_state = 'unread'
                   AND COALESCE(widget_clicked, 0) = 0
                   AND id NOT IN (SELECT item_id FROM feedback_events)",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            let mut ids = Vec::new();
            for row in rows {
                let (id, fetched_at) = row?;
                let is_expired = DateTime::parse_from_rfc3339(&fetched_at)
                    .map(|dt| dt.with_timezone(&Utc) < cutoff)
                    .unwrap_or(false);
                if is_expired {
                    ids.push(id);
                }
            }
            ids
        };

        let mut deleted_items = 0usize;
        for chunk in expired_ids.chunks(400) {
            let placeholders = vec!["?"; chunk.len()].join(", ");
            let del_feed_sql = format!("DELETE FROM feed_items WHERE id IN ({placeholders})");
            let feed_params: Vec<Value> = chunk.iter().cloned().map(Value::Text).collect();
            deleted_items += tx.execute(&del_feed_sql, rusqlite::params_from_iter(feed_params))?;

            let del_emb_sql = format!("DELETE FROM text_embeddings WHERE key IN ({placeholders})");
            let emb_params: Vec<Value> = chunk
                .iter()
                .map(|id| Value::Text(format!("feed:{id}")))
                .collect();
            tx.execute(&del_emb_sql, rusqlite::params_from_iter(emb_params))?;
        }

        tx.execute(
            "DELETE FROM feed_item_sources
             WHERE is_bookmark = 0
               AND platform != 'rss'
               AND feed_item_id NOT IN (SELECT id FROM feed_items)",
            [],
        )?;

        tx.commit()?;
        Ok(deleted_items)
    }

    /// Lists retained non-bookmark active-search items for high-similarity deduplication.
    /// Returns `(id, platform, author, title, raw_text)` tuples ordered newest-first.
    pub fn list_active_search_dedup_snapshots(
        &self,
        limit: usize,
    ) -> Result<Vec<(String, String, Option<String>, String, String)>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT id, platform, author, title, raw_text
             FROM feed_items
             WHERE is_bookmark = 0 AND platform != 'rss'
             ORDER BY fetched_at DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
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

    // -----------------------------------------------------------------------
    // corpus_docs & FTS5 search
    // -----------------------------------------------------------------------

    /// Inserts or updates a personal corpus document and keeps `corpus_docs_fts` synchronized.
    pub fn upsert_corpus_doc(&self, doc: &NewCorpusDoc) -> Result<String> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;

        let existing_id: Option<String> = tx
            .query_row(
                "SELECT id FROM corpus_docs WHERE path = ?1",
                params![doc.path],
                |row| row.get(0),
            )
            .optional()?;

        let doc_id = existing_id
            .or_else(|| doc.id.clone())
            .unwrap_or_else(|| format!("doc_{}", Uuid::new_v4().simple()));
        let ingested_at = doc
            .ingested_at
            .clone()
            .unwrap_or_else(|| Utc::now().to_rfc3339());
        let status = doc.status.as_deref().unwrap_or("active");

        tx.execute(
            "INSERT INTO corpus_docs (
                id, path, sha256, format, origin, title, extracted_text, word_count, ingested_at, status
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
             ON CONFLICT(path) DO UPDATE SET
                sha256 = excluded.sha256,
                format = excluded.format,
                origin = excluded.origin,
                title = excluded.title,
                extracted_text = excluded.extracted_text,
                word_count = excluded.word_count,
                ingested_at = excluded.ingested_at,
                status = excluded.status",
            params![
                doc_id,
                doc.path,
                doc.sha256,
                doc.format,
                doc.origin,
                doc.title,
                doc.extracted_text,
                doc.word_count as i64,
                ingested_at,
                status,
            ],
        )?;

        tx.execute(
            "DELETE FROM corpus_docs_fts WHERE doc_id = ?1",
            params![doc_id],
        )?;
        tx.execute(
            "INSERT INTO corpus_docs_fts (doc_id, title, extracted_text) VALUES (?1, ?2, ?3)",
            params![doc_id, doc.title, doc.extracted_text],
        )?;

        tx.commit()?;
        Ok(doc_id)
    }

    /// 侧栏只需要计数，避免在数据库锁内加载、排序和复制全部正文。
    pub fn sidebar_counts(&self) -> Result<(u32, u32)> {
        Ok(self.lock_conn()?.query_row(
            "SELECT (SELECT count(*) FROM corpus_docs WHERE status = 'active'),
                    (SELECT count(*) FROM feed_items
                     WHERE read_state = 'unread' AND is_recommended = 1 AND is_bookmark = 0)",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?)
    }

    pub fn list_corpus_docs(&self, status_filter: Option<&str>) -> Result<Vec<CorpusDocRow>> {
        let conn = self.lock_conn()?;
        let mut rows_out = Vec::new();
        if let Some(status) = status_filter {
            let mut stmt = conn.prepare(
                "SELECT id, path, sha256, format, origin, title, extracted_text, word_count, ingested_at, status
                 FROM corpus_docs
                 WHERE status = ?1
                 ORDER BY ingested_at DESC, id ASC",
            )?;
            let mapped = stmt.query_map(params![status], map_corpus_doc_row)?;
            for item in mapped {
                rows_out.push(item?);
            }
        } else {
            let mut stmt = conn.prepare(
                "SELECT id, path, sha256, format, origin, title, extracted_text, word_count, ingested_at, status
                 FROM corpus_docs
                 ORDER BY ingested_at DESC, id ASC",
            )?;
            let mapped = stmt.query_map([], map_corpus_doc_row)?;
            for item in mapped {
                rows_out.push(item?);
            }
        }
        Ok(rows_out)
    }

    pub fn get_corpus_doc(&self, id: &str) -> Result<Option<CorpusDocRow>> {
        let conn = self.lock_conn()?;
        let row = conn
            .query_row(
                "SELECT id, path, sha256, format, origin, title, extracted_text, word_count, ingested_at, status
                 FROM corpus_docs WHERE id = ?1",
                params![id],
                map_corpus_doc_row,
            )
            .optional()?;
        Ok(row)
    }

    /// Returns `{path -> sha256}` for active corpus documents (used for incremental scanning).
    pub fn corpus_hash_map(&self) -> Result<HashMap<PathBuf, String>> {
        let conn = self.lock_conn()?;
        let mut stmt =
            conn.prepare("SELECT path, sha256 FROM corpus_docs WHERE status = 'active'")?;
        let mut map = HashMap::new();
        let rows = stmt.query_map([], |row| {
            let path: String = row.get(0)?;
            let hash: String = row.get(1)?;
            Ok((PathBuf::from(path), hash))
        })?;
        for pair in rows {
            let (p, h) = pair?;
            map.insert(p, h);
        }
        Ok(map)
    }

    /// Searches personal corpus via FTS5, falling back to CJK-friendly `LIKE` substring
    /// matching if FTS5 `unicode61` returns fewer than `limit` hits.
    pub fn search_corpus(&self, query: &str, limit: usize) -> Result<Vec<CorpusHit>> {
        let trimmed = query.trim();
        if trimmed.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }

        let conn = self.lock_conn()?;
        let mut hits = Vec::new();
        let mut seen_ids = HashSet::new();

        if let Some(fts_query) = build_safe_fts_query(trimmed) {
            let mut stmt = conn.prepare(
                "SELECT d.id, d.path, d.title,
                        snippet(corpus_docs_fts, 2, '[', ']', '...', 24) AS snip,
                        bm25(corpus_docs_fts) AS rank,
                        d.status
                 FROM corpus_docs_fts
                 JOIN corpus_docs d ON d.id = corpus_docs_fts.doc_id
                 WHERE corpus_docs_fts MATCH ?1
                 ORDER BY rank ASC
                 LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![fts_query, limit as i64], |row| {
                let raw_rank: f64 = row.get(4)?;
                Ok(CorpusHit {
                    doc_id: row.get(0)?,
                    path: row.get(1)?,
                    title: row.get(2)?,
                    snippet: row.get(3)?,
                    score: (-raw_rank).max(0.0),
                    status: row.get(5)?,
                })
            })?;
            for item in rows {
                let hit = item?;
                seen_ids.insert(hit.doc_id.clone());
                hits.push(hit);
            }
        }

        // CJK / substring fallback when unicode61 FTS5 misses substrings inside Chinese phrases.
        if hits.len() < limit {
            let terms: Vec<String> = trimmed
                .split_whitespace()
                .filter(|t| !t.is_empty())
                .map(|t| format!("%{}%", escape_like(t)))
                .collect();

            if !terms.is_empty() {
                let remaining = limit - hits.len();
                let mut conditions = Vec::with_capacity(terms.len());
                let mut sql_params: Vec<Value> = Vec::with_capacity(terms.len() * 3 + 1);
                for term in &terms {
                    conditions.push("(title LIKE ? ESCAPE '\\' OR path LIKE ? ESCAPE '\\' OR extracted_text LIKE ? ESCAPE '\\')");
                    sql_params.push(Value::Text(term.clone()));
                    sql_params.push(Value::Text(term.clone()));
                    sql_params.push(Value::Text(term.clone()));
                }
                let sql = format!(
                    "SELECT id, path, title, extracted_text, status
                     FROM corpus_docs
                     WHERE {}
                     ORDER BY ingested_at DESC
                     LIMIT ?",
                    conditions.join(" AND ")
                );
                sql_params.push(Value::Integer((remaining + seen_ids.len()) as i64));

                let mut stmt = conn.prepare(&sql)?;
                let rows = stmt.query_map(rusqlite::params_from_iter(sql_params), |row| {
                    let text: String = row.get(3)?;
                    Ok(CorpusHit {
                        doc_id: row.get(0)?,
                        path: row.get(1)?,
                        title: row.get(2)?,
                        snippet: make_excerpt(&text, trimmed, 160),
                        score: 0.5,
                        status: row.get(4)?,
                    })
                })?;

                for item in rows {
                    let hit = item?;
                    if seen_ids.insert(hit.doc_id.clone()) {
                        hits.push(hit);
                        if hits.len() >= limit {
                            break;
                        }
                    }
                }
            }
        }

        Ok(hits)
    }

    /// Marks missing local corpus paths as `status = 'source_missing'` while preserving
    /// their rows and any downstream Wiki pages/citations.
    pub fn mark_corpus_missing(&self, paths: &[PathBuf]) -> Result<usize> {
        if paths.is_empty() {
            return Ok(0);
        }
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;
        let mut updated = 0usize;
        for path in paths {
            let path_str = path.to_string_lossy();
            updated += tx.execute(
                "UPDATE corpus_docs SET status = 'source_missing' WHERE path = ?1 AND status != 'source_missing'",
                params![path_str.as_ref()],
            )?;
        }
        tx.commit()?;
        Ok(updated)
    }

    // -----------------------------------------------------------------------
    // sources
    // -----------------------------------------------------------------------

    pub fn upsert_source(&self, source: &SourceRow) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO sources (
                id, kind, platform, config_json, cursor, etag, last_modified, enabled, last_sync_at, last_error
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
             ON CONFLICT(id) DO UPDATE SET
                kind = excluded.kind,
                platform = excluded.platform,
                config_json = excluded.config_json,
                cursor = COALESCE(excluded.cursor, sources.cursor),
                etag = COALESCE(excluded.etag, sources.etag),
                last_modified = COALESCE(excluded.last_modified, sources.last_modified),
                enabled = excluded.enabled,
                last_sync_at = COALESCE(excluded.last_sync_at, sources.last_sync_at),
                last_error = COALESCE(excluded.last_error, sources.last_error)",
            params![
                source.id,
                source.kind,
                source.platform,
                source.config_json,
                source.cursor,
                source.etag,
                source.last_modified,
                i64::from(source.enabled),
                source.last_sync_at,
                source.last_error,
            ],
        )?;
        Ok(())
    }

    pub fn list_sources(&self, kind: Option<&str>) -> Result<Vec<SourceRow>> {
        let conn = self.lock_conn()?;
        let mut out = Vec::new();
        if let Some(k) = kind {
            let mut stmt = conn.prepare(
                "SELECT id, kind, platform, config_json, cursor, etag, last_modified, enabled, last_sync_at, last_error
                 FROM sources WHERE kind = ?1 ORDER BY platform ASC, id ASC",
            )?;
            let rows = stmt.query_map(params![k], map_source_row)?;
            for item in rows {
                out.push(item?);
            }
        } else {
            let mut stmt = conn.prepare(
                "SELECT id, kind, platform, config_json, cursor, etag, last_modified, enabled, last_sync_at, last_error
                 FROM sources ORDER BY kind ASC, platform ASC, id ASC",
            )?;
            let rows = stmt.query_map([], map_source_row)?;
            for item in rows {
                out.push(item?);
            }
        }
        Ok(out)
    }

    pub fn update_source_sync_state(
        &self,
        id: &str,
        cursor: Option<&str>,
        etag: Option<&str>,
        last_modified: Option<&str>,
        last_sync_at: &str,
        last_error: Option<&str>,
    ) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute(
            "UPDATE sources
             SET cursor = COALESCE(?2, cursor),
                 etag = COALESCE(?3, etag),
                 last_modified = COALESCE(?4, last_modified),
                 last_sync_at = ?5,
                 last_error = ?6
             WHERE id = ?1",
            params![id, cursor, etag, last_modified, last_sync_at, last_error],
        )?;
        Ok(())
    }

    pub fn delete_rss_sources_except(&self, keep_ids: &HashSet<String>) -> Result<usize> {
        let conn = self.lock_conn()?;
        if keep_ids.is_empty() {
            let deleted = conn.execute("DELETE FROM sources WHERE kind = 'rss'", [])?;
            return Ok(deleted);
        }
        let placeholders = vec!["?"; keep_ids.len()].join(", ");
        let sql = format!("DELETE FROM sources WHERE kind = 'rss' AND id NOT IN ({placeholders})");
        let sql_params: Vec<Value> = keep_ids.iter().cloned().map(Value::Text).collect();
        let deleted = conn.execute(&sql, rusqlite::params_from_iter(sql_params))?;
        Ok(deleted)
    }

    pub fn set_source_skip_until(&self, id: &str, skip_until: Option<&str>) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute(
            "UPDATE sources SET skip_until = ?2 WHERE id = ?1",
            params![id, skip_until],
        )?;
        Ok(())
    }

    pub fn list_source_skip_until(&self, kind: &str) -> Result<HashMap<String, String>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT id, skip_until FROM sources WHERE kind = ?1 AND skip_until IS NOT NULL AND skip_until != ''",
        )?;
        let rows = stmt.query_map(params![kind], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut map = HashMap::new();
        for row in rows {
            let (id, until) = row?;
            map.insert(id, until);
        }
        Ok(map)
    }

    /// Returns `(search_count_in_bucket, latest_last_search_at_for_platform)` for active-search throttling.
    pub fn get_platform_search_usage(
        &self,
        platform: &str,
        hour_bucket: &str,
    ) -> Result<(u32, Option<String>)> {
        let conn = self.lock_conn()?;
        let count: i64 = conn
            .query_row(
                "SELECT search_count FROM platform_search_usage WHERE platform = ?1 AND hour_bucket = ?2",
                params![platform, hour_bucket],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or(0);
        let last_search_at: Option<String> = conn
            .query_row(
                "SELECT last_search_at FROM platform_search_usage
                 WHERE platform = ?1 AND last_search_at IS NOT NULL
                 ORDER BY last_search_at DESC LIMIT 1",
                params![platform],
                |row| row.get(0),
            )
            .optional()?
            .flatten();
        Ok((count.max(0) as u32, last_search_at))
    }

    /// Increments the hourly search counter and records `last_search_at` for `platform`.
    pub fn record_platform_search(
        &self,
        platform: &str,
        hour_bucket: &str,
        now_rfc3339: &str,
    ) -> Result<u32> {
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO platform_search_usage (platform, hour_bucket, search_count, last_search_at)
             VALUES (?1, ?2, 1, ?3)
             ON CONFLICT(platform, hour_bucket) DO UPDATE SET
                search_count = platform_search_usage.search_count + 1,
                last_search_at = excluded.last_search_at",
            params![platform, hour_bucket, now_rfc3339],
        )?;
        let count: i64 = conn.query_row(
            "SELECT search_count FROM platform_search_usage WHERE platform = ?1 AND hour_bucket = ?2",
            params![platform, hour_bucket],
            |row| row.get(0),
        )?;
        Ok(count.max(0) as u32)
    }

    // -----------------------------------------------------------------------
    // feed_items
    // -----------------------------------------------------------------------

    /// Upserts a feed item by `canonical_url` using `ON CONFLICT(canonical_url) DO UPDATE`.
    ///
    /// Review Focus #1: When an incoming bookmark (`is_bookmark == true`) collides with an
    /// existing non-bookmark RSS/search item (`is_bookmark == 0`), this flips `is_bookmark = 1`,
    /// preserves existing `read_state`, and returns `UpsertOutcome::BookmarkMerged(existing_id)`.
    pub fn upsert_feed_item(&self, item: &NewFeedItem) -> Result<UpsertOutcome> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;

        let mut existing: Option<(String, i64, i64)> = tx
            .query_row(
                "SELECT id, is_bookmark, is_recommended FROM feed_items WHERE canonical_url = ?1",
                params![item.canonical_url],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let mut effective_canonical_url = item.canonical_url.clone();
        let trimmed_ext = item.external_id.trim();
        if existing.is_none()
            && !trimmed_ext.is_empty()
            && !item.platform.eq_ignore_ascii_case("rss")
        {
            let norm_plat = normalize_db_platform(&item.platform);
            let raw_plat = item.platform.trim().to_ascii_lowercase();
            let by_uid: Option<(String, i64, i64, String)> = tx
                .query_row(
                    "SELECT id, is_bookmark, is_recommended, canonical_url
                     FROM feed_items
                     WHERE (platform = ?1 OR platform = ?2) AND external_id = ?3
                     LIMIT 1",
                    params![norm_plat, raw_plat, trimmed_ext],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                )
                .optional()?
                .or(tx
                    .query_row(
                        "SELECT f.id, f.is_bookmark, f.is_recommended, f.canonical_url
                         FROM feed_item_sources s
                         JOIN feed_items f ON f.id = s.feed_item_id
                         WHERE (s.platform = ?1 OR s.platform = ?2) AND s.external_id = ?3
                         LIMIT 1",
                        params![norm_plat, raw_plat, trimmed_ext],
                        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                    )
                    .optional()?);
            if let Some((ex_id, ex_bm, ex_rec, ex_canon)) = by_uid {
                existing = Some((ex_id, ex_bm, ex_rec));
                effective_canonical_url = ex_canon;
            }
        }

        let new_id = item
            .id
            .clone()
            .unwrap_or_else(|| format!("item_{}", Uuid::new_v4().simple()));
        let fetched_at = item
            .fetched_at
            .clone()
            .unwrap_or_else(|| Utc::now().to_rfc3339());
        let read_state = item.read_state.as_deref().unwrap_or("unread");
        let is_recommended = item.is_recommended.unwrap_or(true);
        let feed_date = item
            .feed_date
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| local_date_from_iso(&fetched_at));

        tx.execute(
            "INSERT INTO feed_items (
                id, source_id, external_id, canonical_url, cluster_id, title, author, platform,
                published_at, fetched_at, raw_text, full_text_fetched, summary_md, recommend_reason,
                methodology_notes_json, jev_relevant, jev_info_gain, jev_matched_node,
                jev_novel_signal, jev_degraded, rank_score, is_bookmark, read_state,
                is_recommended, feed_date, translated_title, translated_text
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8,
                ?9, ?10, ?11, ?12, ?13, ?14,
                ?15, ?16, ?17, ?18,
                ?19, ?20, ?21, ?22, ?23,
                ?24, ?25, ?26, ?27
             )
             ON CONFLICT(canonical_url) DO UPDATE SET
                source_id = COALESCE(feed_items.source_id, excluded.source_id),
                is_bookmark = CASE
                    WHEN feed_items.is_bookmark = 1 OR excluded.is_bookmark = 1 THEN 1
                    ELSE 0
                END,
                is_recommended = CASE
                    WHEN feed_items.is_recommended = 1 OR excluded.is_recommended = 1 THEN 1
                    ELSE 0
                END,
                feed_date = COALESCE(feed_items.feed_date, excluded.feed_date),
                read_state = feed_items.read_state,
                cluster_id = COALESCE(feed_items.cluster_id, excluded.cluster_id),
                author = COALESCE(feed_items.author, excluded.author),
                published_at = COALESCE(feed_items.published_at, excluded.published_at),
                translated_title = COALESCE(excluded.translated_title, feed_items.translated_title),
                translated_text = CASE
                    WHEN (
                        length(excluded.raw_text) > length(feed_items.raw_text)
                        OR (instr(feed_items.raw_text, char(10)) = 0 AND instr(excluded.raw_text, char(10)) > 0)
                    ) AND excluded.raw_text <> feed_items.raw_text
                    THEN excluded.translated_text
                    ELSE COALESCE(excluded.translated_text, feed_items.translated_text)
                END,
                raw_text = CASE
                    WHEN length(excluded.raw_text) > length(feed_items.raw_text)
                        OR (instr(feed_items.raw_text, char(10)) = 0 AND instr(excluded.raw_text, char(10)) > 0)
                    THEN excluded.raw_text
                    ELSE feed_items.raw_text
                END,
                full_text_fetched = CASE
                    WHEN feed_items.full_text_fetched = 1 OR excluded.full_text_fetched = 1 THEN 1
                    ELSE 0
                END,
                jev_matched_node = COALESCE(
                    NULLIF(feed_items.jev_matched_node, 'none'),
                    excluded.jev_matched_node
                ),
                rank_score = CASE
                    WHEN feed_items.rank_score > 0.0 THEN feed_items.rank_score
                    ELSE excluded.rank_score
                END",
            params![
                new_id,
                item.source_id,
                item.external_id,
                effective_canonical_url,
                item.cluster_id,
                item.title,
                item.author,
                item.platform,
                item.published_at,
                fetched_at,
                item.raw_text,
                i64::from(item.full_text_fetched),
                item.summary_md,
                item.recommend_reason,
                item.methodology_notes_json,
                item.jev_relevant,
                item.jev_info_gain,
                item.jev_matched_node,
                item.jev_novel_signal,
                i64::from(item.jev_degraded),
                item.rank_score,
                i64::from(item.is_bookmark),
                read_state,
                i64::from(is_recommended),
                feed_date,
                item.translated_title,
                item.translated_text,
            ],
        )?;

        let effective_id = existing
            .as_ref()
            .map(|(id, _, _)| id.as_str())
            .unwrap_or(new_id.as_str());
        if !item.external_id.trim().is_empty() {
            tx.execute(
                "INSERT INTO feed_item_sources (platform, external_id, feed_item_id, is_bookmark)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(platform, external_id) DO UPDATE SET
                    feed_item_id = excluded.feed_item_id,
                    is_bookmark = CASE
                        WHEN feed_item_sources.is_bookmark = 1 OR excluded.is_bookmark = 1 THEN 1
                        ELSE 0
                    END",
                params![
                    item.platform,
                    item.external_id,
                    effective_id,
                    i64::from(item.is_bookmark),
                ],
            )?;
        }

        tx.commit()?;

        match existing {
            None => Ok(UpsertOutcome::Inserted(new_id)),
            Some((existing_id, 0, _)) if item.is_bookmark => {
                Ok(UpsertOutcome::BookmarkMerged(existing_id))
            }
            Some((existing_id, _, 0)) if is_recommended => {
                Ok(UpsertOutcome::Inserted(existing_id))
            }
            Some((existing_id, _, _)) => Ok(UpsertOutcome::DuplicateSkipped(existing_id)),
        }
    }

    /// Batch-upserts raw (non-recommended) fetched RSS items in a single SQLite transaction.
    pub fn upsert_raw_rss_batch(&self, items: &[NewFeedItem]) -> Result<usize> {
        if items.is_empty() {
            return Ok(0);
        }
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;
        let now_iso = Utc::now().to_rfc3339();
        let today_local = Local::now().format("%Y-%m-%d").to_string();
        let mut count = 0usize;

        for item in items {
            let new_id = item
                .id
                .clone()
                .unwrap_or_else(|| format!("item_{}", Uuid::new_v4().simple()));
            let fetched_at = item.fetched_at.as_deref().unwrap_or(&now_iso);
            let feed_date = item
                .feed_date
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(&today_local);
            let read_state = item.read_state.as_deref().unwrap_or("unread");
            let is_rec = item.is_recommended.unwrap_or(false);

            tx.execute(
                "INSERT INTO feed_items (
                    id, source_id, external_id, canonical_url, cluster_id, title, author, platform,
                    published_at, fetched_at, raw_text, full_text_fetched, summary_md, recommend_reason,
                    methodology_notes_json, jev_relevant, jev_info_gain, jev_matched_node,
                    jev_novel_signal, jev_degraded, rank_score, is_bookmark, read_state,
                    is_recommended, feed_date, translated_title, translated_text
                 ) VALUES (
                    ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8,
                    ?9, ?10, ?11, ?12, ?13, ?14,
                    ?15, ?16, ?17, ?18,
                    ?19, ?20, ?21, ?22, ?23,
                    ?24, ?25, ?26, ?27
                 )
                 ON CONFLICT(canonical_url) DO UPDATE SET
                    source_id = COALESCE(feed_items.source_id, excluded.source_id),
                    is_recommended = CASE
                        WHEN feed_items.is_recommended = 1 OR excluded.is_recommended = 1 THEN 1
                        ELSE 0
                    END,
                    feed_date = COALESCE(feed_items.feed_date, excluded.feed_date),
                    author = COALESCE(feed_items.author, excluded.author),
                    published_at = COALESCE(feed_items.published_at, excluded.published_at),
                    translated_title = COALESCE(excluded.translated_title, feed_items.translated_title),
                    translated_text = CASE
                        WHEN (
                            length(excluded.raw_text) > length(feed_items.raw_text)
                            OR (instr(feed_items.raw_text, char(10)) = 0 AND instr(excluded.raw_text, char(10)) > 0)
                        ) AND excluded.raw_text <> feed_items.raw_text
                        THEN excluded.translated_text
                        ELSE COALESCE(excluded.translated_text, feed_items.translated_text)
                    END,
                    raw_text = CASE
                        WHEN length(excluded.raw_text) > length(feed_items.raw_text)
                            OR (instr(feed_items.raw_text, char(10)) = 0 AND instr(excluded.raw_text, char(10)) > 0)
                        THEN excluded.raw_text
                        ELSE feed_items.raw_text
                    END",
                params![
                    new_id,
                    item.source_id,
                    item.external_id,
                    item.canonical_url,
                    item.cluster_id,
                    item.title,
                    item.author,
                    item.platform,
                    item.published_at,
                    fetched_at,
                    item.raw_text,
                    i64::from(item.full_text_fetched),
                    item.summary_md,
                    item.recommend_reason,
                    item.methodology_notes_json,
                    item.jev_relevant,
                    item.jev_info_gain,
                    item.jev_matched_node,
                    item.jev_novel_signal,
                    i64::from(item.jev_degraded),
                    item.rank_score,
                    i64::from(item.is_bookmark),
                    read_state,
                    i64::from(is_rec),
                    feed_date,
                    item.translated_title,
                    item.translated_text,
                ],
            )?;

            if !item.external_id.trim().is_empty()
                && let Ok(Some(effective_id)) = tx
                    .query_row(
                        "SELECT id FROM feed_items WHERE canonical_url = ?1",
                        params![item.canonical_url],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()
            {
                tx.execute(
                    "INSERT INTO feed_item_sources (platform, external_id, feed_item_id, is_bookmark)
                     VALUES (?1, ?2, ?3, 0)
                     ON CONFLICT(platform, external_id) DO NOTHING",
                    params![item.platform, item.external_id, effective_id],
                )?;
            }
            count += 1;
        }

        tx.commit()?;
        Ok(count)
    }

    /// Returns the subset of canonical URLs that already exist in `feed_items`.
    pub fn find_existing_canonical_urls(&self, urls: &[String]) -> Result<HashSet<String>> {
        if urls.is_empty() {
            return Ok(HashSet::new());
        }
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare("SELECT 1 FROM feed_items WHERE canonical_url = ?1 LIMIT 1")?;
        let mut existing = HashSet::new();
        for url in urls {
            if stmt.exists(params![url])? {
                existing.insert(url.clone());
            }
        }
        Ok(existing)
    }

    pub fn record_feed_item_source(
        &self,
        platform: &str,
        external_id: &str,
        feed_item_id: &str,
        is_bookmark: bool,
    ) -> Result<()> {
        if external_id.trim().is_empty() {
            return Ok(());
        }
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO feed_item_sources (platform, external_id, feed_item_id, is_bookmark)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(platform, external_id) DO UPDATE SET
                feed_item_id = excluded.feed_item_id,
                is_bookmark = CASE
                    WHEN feed_item_sources.is_bookmark = 1 OR excluded.is_bookmark = 1 THEN 1
                    ELSE 0
                END",
            params![platform, external_id, feed_item_id, i64::from(is_bookmark)],
        )?;
        Ok(())
    }

    pub fn get_feed_item_bookmark_state(
        &self,
        canonical_url: &str,
    ) -> Result<Option<(String, bool)>> {
        let conn = self.lock_conn()?;
        let row = conn
            .query_row(
                "SELECT id, is_bookmark FROM feed_items WHERE canonical_url = ?1",
                params![canonical_url],
                |row| {
                    let id: String = row.get(0)?;
                    let bm: i64 = row.get(1)?;
                    Ok((id, bm != 0))
                },
            )
            .optional()?;
        Ok(row)
    }

    /// Looks up an existing feed item by canonical URL or platform UID (`external_id` in
    /// `feed_items` or `feed_item_sources`), never matching on text title.
    pub fn find_existing_feed_item_by_url_or_uid(
        &self,
        canonical_url: &str,
        platform: &str,
        external_id: &str,
    ) -> Result<Option<(String, bool)>> {
        if !canonical_url.trim().is_empty()
            && let Some(found) = self.get_feed_item_bookmark_state(canonical_url)?
        {
            return Ok(Some(found));
        }
        let trimmed_ext = external_id.trim();
        if trimmed_ext.is_empty() || platform.eq_ignore_ascii_case("rss") {
            return Ok(None);
        }
        let norm_plat = normalize_db_platform(platform);
        let raw_plat = platform.trim().to_ascii_lowercase();
        let conn = self.lock_conn()?;
        if let Some(found) = conn
            .query_row(
                "SELECT id, is_bookmark
                 FROM feed_items
                 WHERE (platform = ?1 OR platform = ?2) AND external_id = ?3
                 LIMIT 1",
                params![norm_plat, raw_plat, trimmed_ext],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)? != 0)),
            )
            .optional()?
        {
            return Ok(Some(found));
        }
        conn.query_row(
            "SELECT f.id, f.is_bookmark
             FROM feed_item_sources s
             JOIN feed_items f ON f.id = s.feed_item_id
             WHERE (s.platform = ?1 OR s.platform = ?2) AND s.external_id = ?3
             LIMIT 1",
            params![norm_plat, raw_plat, trimmed_ext],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)? != 0)),
        )
        .optional()
        .map_err(Into::into)
    }

    /// Lists retained active-search items (`is_bookmark = 0 AND platform != 'rss'`) whose
    /// `translated_title` is not yet populated, ordered with recommended and newest items first.
    pub fn list_untranslated_active_search_title_items(
        &self,
    ) -> Result<Vec<ActiveSearchTitleCandidate>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT id, platform, external_id, canonical_url, title
             FROM feed_items
             WHERE is_bookmark = 0
               AND platform != 'rss'
               AND (translated_title IS NULL OR trim(translated_title) = '')
               AND trim(title) != ''
             ORDER BY is_recommended DESC, fetched_at DESC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(ActiveSearchTitleCandidate {
                id: row.get(0)?,
                platform: row.get(1)?,
                external_id: row.get(2)?,
                canonical_url: row.get(3)?,
                title: row.get(4)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Batch-persists translated Chinese titles onto `feed_items.translated_title` by item `id`
    /// without altering the underlying original `title`.
    pub fn update_feed_item_translated_titles_batch(
        &self,
        updates: &[(String, String)],
    ) -> Result<usize> {
        if updates.is_empty() {
            return Ok(0);
        }
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;
        let mut updated = 0usize;
        for (id, zh_title) in updates {
            let clean = zh_title.trim();
            if clean.is_empty() {
                continue;
            }
            let affected = tx.execute(
                "UPDATE feed_items
                 SET translated_title = ?2
                 WHERE id = ?1
                   AND (translated_title IS NULL OR trim(translated_title) = '')",
                params![id, clean],
            )?;
            updated += affected;
        }
        tx.commit()?;
        Ok(updated)
    }

    pub fn query_feed(&self, filter: &FeedFilter) -> Result<Vec<FeedItemRow>> {
        let conn = self.lock_conn()?;
        let mut clauses: Vec<String> = Vec::new();
        let mut sql_params: Vec<Value> = Vec::new();

        if let Some(read_state) = &filter.read_state {
            clauses.push("read_state = ?".to_owned());
            sql_params.push(Value::Text(read_state.clone()));
        }
        if filter.exclude_useless {
            clauses.push("read_state != 'useless'".to_owned());
        }
        if let Some(is_bookmark) = filter.is_bookmark {
            clauses.push("is_bookmark = ?".to_owned());
            sql_params.push(Value::Integer(i64::from(is_bookmark)));
        }
        if let Some(is_recommended) = filter.is_recommended {
            if is_recommended && filter.include_non_recommended_active_search {
                clauses.push("(is_recommended = 1 OR platform != 'rss')".to_owned());
            } else {
                clauses.push("is_recommended = ?".to_owned());
                sql_params.push(Value::Integer(i64::from(is_recommended)));
            }
        }
        if let Some(feed_date) = &filter.feed_date {
            if filter.merge_retained_active_search {
                clauses.push(
                    "((platform = 'rss' AND feed_date = ?) OR (platform != 'rss' AND feed_date <= ?))"
                        .to_owned(),
                );
                sql_params.push(Value::Text(feed_date.clone()));
                sql_params.push(Value::Text(feed_date.clone()));
            } else {
                clauses.push("feed_date = ?".to_owned());
                sql_params.push(Value::Text(feed_date.clone()));
            }
        }
        if let Some(platform) = &filter.platform {
            clauses.push("platform = ?".to_owned());
            sql_params.push(Value::Text(platform.clone()));
        }
        if let Some(excl) = &filter.exclude_platform {
            clauses.push("platform != ?".to_owned());
            sql_params.push(Value::Text(excl.clone()));
        }
        if let Some(node_id) = &filter.matched_node {
            clauses.push("jev_matched_node = ?".to_owned());
            sql_params.push(Value::Text(node_id.clone()));
        }
        if let Some(nodes) = &filter.matched_nodes {
            if nodes.is_empty() {
                clauses.push("1 = 0".to_owned());
            } else {
                let placeholders = vec!["?"; nodes.len()].join(", ");
                clauses.push(format!("jev_matched_node IN ({placeholders})"));
                for node in nodes {
                    sql_params.push(Value::Text(node.clone()));
                }
            }
        }
        if let Some(min_gain) = filter.min_info_gain {
            clauses.push("jev_info_gain >= ?".to_owned());
            sql_params.push(Value::Real(min_gain));
        }
        if let Some(search) = &filter.search_query {
            let trimmed = search.trim();
            if !trimmed.is_empty() {
                let pat = format!("%{}%", escape_like(trimmed));
                clauses.push(
                    "(title LIKE ? ESCAPE '\\' OR COALESCE(translated_title, '') LIKE ? ESCAPE '\\' OR COALESCE(summary_md, '') LIKE ? ESCAPE '\\' OR raw_text LIKE ? ESCAPE '\\' OR COALESCE(translated_text, '') LIKE ? ESCAPE '\\')"
                        .to_owned(),
                );
                sql_params.push(Value::Text(pat.clone()));
                sql_params.push(Value::Text(pat.clone()));
                sql_params.push(Value::Text(pat.clone()));
                sql_params.push(Value::Text(pat.clone()));
                sql_params.push(Value::Text(pat));
            }
        }

        let where_sql = if clauses.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", clauses.join(" AND "))
        };

        let limit = filter.limit.unwrap_or(50);
        let offset = filter.offset.unwrap_or(0);
        let now = Utc::now();

        let is_iso_date_prefix = |s: Option<&str>| -> bool {
            let Some(bytes) = s.map(str::as_bytes) else {
                return false;
            };
            bytes.len() >= 10
                && bytes[0..4].iter().all(u8::is_ascii_digit)
                && bytes[4] == b'-'
        };

        if filter.preview_only {
            let sql = format!(
                "SELECT id, source_id, external_id, canonical_url, cluster_id, title, author, platform,
                        published_at, fetched_at, '' AS raw_text, full_text_fetched, substr(summary_md, 1, 180), recommend_reason, NULL,
                        jev_relevant, jev_info_gain, jev_matched_node,
                        jev_novel_signal, jev_degraded, rank_score, is_bookmark, read_state,
                        is_recommended, feed_date, translated_title, NULL AS translated_text, widget_clicked
                 FROM feed_items
                 {where_sql}"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(sql_params), map_feed_item_row)?;
            let mut out = Vec::new();
            for item in rows {
                let mut row = item?;
                row.rank_score = crate::ranking::effective_time_decayed_rank_score(
                    row.rank_score,
                    row.published_at.as_deref(),
                    &row.fetched_at,
                    now,
                );
                out.push(row);
            }
            out.sort_by(|a, b| {
                if filter.is_bookmark == Some(true) {
                    b.rank_score
                        .total_cmp(&a.rank_score)
                        .then_with(|| {
                            (!is_iso_date_prefix(a.published_at.as_deref()))
                                .cmp(&(!is_iso_date_prefix(b.published_at.as_deref())))
                        })
                        .then_with(|| {
                            let ka = if is_iso_date_prefix(a.published_at.as_deref()) {
                                a.published_at.as_deref().unwrap_or(&a.fetched_at)
                            } else {
                                a.fetched_at.as_str()
                            };
                            let kb = if is_iso_date_prefix(b.published_at.as_deref()) {
                                b.published_at.as_deref().unwrap_or(&b.fetched_at)
                            } else {
                                b.fetched_at.as_str()
                            };
                            kb.cmp(ka)
                        })
                        .then_with(|| b.fetched_at.cmp(&a.fetched_at))
                } else if filter.unread_first {
                    (a.read_state != "unread")
                        .cmp(&(b.read_state != "unread"))
                        .then_with(|| b.rank_score.total_cmp(&a.rank_score))
                        .then_with(|| b.fetched_at.cmp(&a.fetched_at))
                } else {
                    b.rank_score
                        .total_cmp(&a.rank_score)
                        .then_with(|| b.fetched_at.cmp(&a.fetched_at))
                }
            });
            return Ok(out.into_iter().skip(offset).take(limit).collect());
        }

        // Full-row mode: sort lightweight metadata first so full `raw_text` is loaded only for the final page.
        struct SortStub {
            id: String,
            read_state: String,
            published_at: Option<String>,
            fetched_at: String,
            effective_rank: f64,
        }
        let stub_sql = format!(
            "SELECT id, read_state, published_at, fetched_at, rank_score
             FROM feed_items
             {where_sql}"
        );
        let mut stubs = Vec::new();
        {
            let mut stmt = conn.prepare(&stub_sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(sql_params), |r| {
                let id: String = r.get(0)?;
                let read_state: String = r.get(1)?;
                let published_at: Option<String> = r.get(2)?;
                let fetched_at: String = r.get(3)?;
                let stored_rank: f64 = r.get(4)?;
                let effective_rank = crate::ranking::effective_time_decayed_rank_score(
                    stored_rank,
                    published_at.as_deref(),
                    &fetched_at,
                    now,
                );
                Ok(SortStub {
                    id,
                    read_state,
                    published_at,
                    fetched_at,
                    effective_rank,
                })
            })?;
            for s in rows {
                stubs.push(s?);
            }
        }
        stubs.sort_by(|a, b| {
            if filter.is_bookmark == Some(true) {
                b.effective_rank
                    .total_cmp(&a.effective_rank)
                    .then_with(|| {
                        (!is_iso_date_prefix(a.published_at.as_deref()))
                            .cmp(&(!is_iso_date_prefix(b.published_at.as_deref())))
                    })
                    .then_with(|| {
                        let ka = if is_iso_date_prefix(a.published_at.as_deref()) {
                            a.published_at.as_deref().unwrap_or(&a.fetched_at)
                        } else {
                            a.fetched_at.as_str()
                        };
                        let kb = if is_iso_date_prefix(b.published_at.as_deref()) {
                            b.published_at.as_deref().unwrap_or(&b.fetched_at)
                        } else {
                            b.fetched_at.as_str()
                        };
                        kb.cmp(ka)
                    })
                    .then_with(|| b.fetched_at.cmp(&a.fetched_at))
            } else if filter.unread_first {
                (a.read_state != "unread")
                    .cmp(&(b.read_state != "unread"))
                    .then_with(|| b.effective_rank.total_cmp(&a.effective_rank))
                    .then_with(|| b.fetched_at.cmp(&a.fetched_at))
            } else {
                b.effective_rank
                    .total_cmp(&a.effective_rank)
                    .then_with(|| b.fetched_at.cmp(&a.fetched_at))
            }
        });
        let page_stubs: Vec<SortStub> = stubs.into_iter().skip(offset).take(limit).collect();
        if page_stubs.is_empty() {
            return Ok(Vec::new());
        }
        let placeholders = std::iter::repeat_n("?", page_stubs.len())
            .collect::<Vec<_>>()
            .join(", ");
        let full_sql = format!(
            "SELECT id, source_id, external_id, canonical_url, cluster_id, title, author, platform,
                    published_at, fetched_at, raw_text, full_text_fetched, summary_md, recommend_reason, methodology_notes_json,
                    jev_relevant, jev_info_gain, jev_matched_node,
                    jev_novel_signal, jev_degraded, rank_score, is_bookmark, read_state,
                    is_recommended, feed_date, translated_title, translated_text, widget_clicked
             FROM feed_items
             WHERE id IN ({placeholders})"
        );
        let id_params: Vec<Value> = page_stubs
            .iter()
            .map(|s| Value::Text(s.id.clone()))
            .collect();
        let mut by_id: HashMap<String, FeedItemRow> = HashMap::with_capacity(page_stubs.len());
        {
            let mut stmt = conn.prepare(&full_sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(id_params), map_feed_item_row)?;
            for item in rows {
                let row = item?;
                by_id.insert(row.id.clone(), row);
            }
        }
        let mut out = Vec::with_capacity(page_stubs.len());
        for stub in page_stubs {
            if let Some(mut row) = by_id.remove(&stub.id) {
                row.rank_score = stub.effective_rank;
                out.push(row);
            }
        }
        Ok(out)
    }

    pub fn get_feed_item(&self, id: &str) -> Result<Option<FeedItemRow>> {
        let conn = self.lock_conn()?;
        let mut row = conn
            .query_row(
                "SELECT id, source_id, external_id, canonical_url, cluster_id, title, author, platform,
                        published_at, fetched_at, raw_text, full_text_fetched, summary_md, recommend_reason,
                        methodology_notes_json, jev_relevant, jev_info_gain, jev_matched_node,
                        jev_novel_signal, jev_degraded, rank_score, is_bookmark, read_state,
                        is_recommended, feed_date, translated_title, translated_text, widget_clicked
                 FROM feed_items WHERE id = ?1",
                params![id],
                map_feed_item_row,
            )
            .optional()?;
        if let Some(ref mut item) = row {
            item.rank_score = crate::ranking::effective_time_decayed_rank_score(
                item.rank_score,
                item.published_at.as_deref(),
                &item.fetched_at,
                Utc::now(),
            );
        }
        Ok(row)
    }

    pub fn update_feed_item_enrichment(
        &self,
        id: &str,
        update: &FeedEnrichmentUpdate,
    ) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute(
            "UPDATE feed_items
             SET raw_text = COALESCE(?2, raw_text),
                 full_text_fetched = COALESCE(?3, full_text_fetched),
                 summary_md = COALESCE(?4, summary_md),
                 recommend_reason = COALESCE(?5, recommend_reason),
                 methodology_notes_json = COALESCE(?6, methodology_notes_json),
                 jev_relevant = COALESCE(?7, jev_relevant),
                 jev_info_gain = COALESCE(?8, jev_info_gain),
                 jev_matched_node = COALESCE(?9, jev_matched_node),
                 jev_novel_signal = COALESCE(?10, jev_novel_signal),
                 jev_degraded = COALESCE(?11, jev_degraded),
                 rank_score = COALESCE(?12, rank_score)
             WHERE id = ?1",
            params![
                id,
                update.raw_text,
                update.full_text_fetched.map(i64::from),
                update.summary_md,
                update.recommend_reason,
                update.methodology_notes_json,
                update.jev_relevant,
                update.jev_info_gain,
                update.jev_matched_node,
                update.jev_novel_signal,
                update.jev_degraded.map(i64::from),
                update.rank_score,
            ],
        )?;
        Ok(())
    }

    pub fn update_feed_item_full_text(&self, id: &str, raw_text: &str) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute(
            "UPDATE feed_items
             SET translated_text = CASE WHEN raw_text <> ?2 THEN NULL ELSE translated_text END,
                 raw_text = ?2,
                 full_text_fetched = 1
             WHERE id = ?1",
            params![id, raw_text],
        )?;
        Ok(())
    }

    pub fn update_feed_item_title_and_full_text(
        &self,
        id: &str,
        new_title: &str,
        raw_text: &str,
    ) -> Result<()> {
        let clean_title = new_title.trim();
        let conn = self.lock_conn()?;
        conn.execute(
            "UPDATE feed_items
             SET translated_title = CASE
                     WHEN ?2 <> '' AND title <> ?2 THEN NULL
                     ELSE translated_title
                 END,
                 title = CASE WHEN ?2 <> '' THEN ?2 ELSE title END,
                 translated_text = CASE WHEN raw_text <> ?3 THEN NULL ELSE translated_text END,
                 raw_text = ?3,
                 full_text_fetched = 1
             WHERE id = ?1",
            params![id, clean_title, raw_text],
        )?;
        Ok(())
    }

    /// Lists unhydrated Twitter/X items (including RSS wrappers like `xgo.ing`) whose `title` is
    /// still a bare URL (e.g. `https://t.co/...`).
    pub fn list_unhydrated_url_titled_twitter_items(&self, limit: usize) -> Result<Vec<FeedItemRow>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT id, source_id, external_id, canonical_url, cluster_id, title, author, platform,
                    published_at, fetched_at, raw_text, full_text_fetched, summary_md, recommend_reason,
                    methodology_notes_json, jev_relevant, jev_info_gain, jev_matched_node,
                    jev_novel_signal, jev_degraded, rank_score, is_bookmark, read_state,
                    is_recommended, feed_date, translated_title, translated_text, widget_clicked
             FROM feed_items
             WHERE full_text_fetched = 0
               AND (trim(title) LIKE 'https://%' OR trim(title) LIKE 'http://%')
               AND instr(trim(title), ' ') = 0
               AND (
                   platform = 'twitter'
                   OR canonical_url LIKE 'https://x.com/%'
                   OR canonical_url LIKE 'https://twitter.com/%'
                   OR trim(title) LIKE 'https://t.co/%'
                   OR trim(title) LIKE 'http://t.co/%'
               )
             ORDER BY fetched_at DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit.max(1) as i64], map_feed_item_row)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn upgrade_feed_item_full_text_if_longer(&self, id: &str, raw_text: &str) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute(
            "UPDATE feed_items
             SET translated_text = CASE WHEN raw_text <> ?2 THEN NULL ELSE translated_text END,
                 raw_text = ?2,
                 full_text_fetched = 1
             WHERE id = ?1 AND length(?2) > length(raw_text)",
            params![id, raw_text],
        )?;
        Ok(())
    }

    /// Writes `translated_title` / `translated_text` only if `raw_text` still equals
    /// `expected_raw_text`. Returns `Ok(true)` when persisted, `Ok(false)` when `raw_text` was
    /// concurrently upgraded while translation was in flight, or `Err(CoreError::NotFound)` when
    /// `id` does not exist.
    pub fn update_feed_item_translation(
        &self,
        id: &str,
        expected_raw_text: &str,
        translated_title: Option<&str>,
        translated_text: &str,
    ) -> Result<bool> {
        let conn = self.lock_conn()?;
        let clean_title = translated_title
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let affected = conn.execute(
            "UPDATE feed_items
             SET translated_title = COALESCE(?2, translated_title),
                 translated_text = ?3
             WHERE id = ?1 AND raw_text = ?4",
            params![id, clean_title, translated_text, expected_raw_text],
        )?;
        if affected == 0 {
            let exists: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM feed_items WHERE id = ?1)",
                params![id],
                |r| r.get(0),
            )?;
            if !exists {
                return Err(CoreError::NotFound(format!("feed_item {id}")));
            }
            return Ok(false);
        }
        Ok(true)
    }

    pub fn update_feed_item_rank(&self, id: &str, rank_score: f64) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute(
            "UPDATE feed_items SET rank_score = ?2 WHERE id = ?1",
            params![id, rank_score],
        )?;
        Ok(())
    }

    pub fn update_feed_item_read_state(&self, id: &str, read_state: &str) -> Result<()> {
        let conn = self.lock_conn()?;
        let affected = conn.execute(
            "UPDATE feed_items SET read_state = ?2 WHERE id = ?1",
            params![id, read_state],
        )?;
        if affected == 0 {
            return Err(CoreError::NotFound(format!("feed_item {id}")));
        }
        Ok(())
    }

    /// Transitions a feed item from `'unread'` to `'read'` without overwriting explicit user
    /// feedback (`'agreed'`, `'disagreed'`, `'useless'`). Returns `Ok(true)` if transitioned.
    pub fn mark_feed_item_read_if_unread(&self, id: &str) -> Result<bool> {
        let conn = self.lock_conn()?;
        let affected = conn.execute(
            "UPDATE feed_items SET read_state = 'read' WHERE id = ?1 AND read_state = 'unread'",
            params![id],
        )?;
        if affected > 0 {
            return Ok(true);
        }
        let exists: Option<i64> = conn
            .query_row("SELECT 1 FROM feed_items WHERE id = ?1", params![id], |r| {
                r.get(0)
            })
            .optional()?;
        if exists.is_none() {
            return Err(CoreError::NotFound(format!("feed_item {id}")));
        }
        Ok(false)
    }

    /// Marks an item as clicked inside the Desktop Widget without altering GUI `read_state`.
    /// Returns `Ok(true)` if transitioned from 0 to 1, `Ok(false)` if already clicked.
    pub fn mark_feed_item_widget_clicked(&self, id: &str) -> Result<bool> {
        let conn = self.lock_conn()?;
        let affected = conn.execute(
            "UPDATE feed_items SET widget_clicked = 1 WHERE id = ?1 AND COALESCE(widget_clicked, 0) = 0",
            params![id],
        )?;
        if affected > 0 {
            return Ok(true);
        }
        let exists: Option<i64> = conn
            .query_row("SELECT 1 FROM feed_items WHERE id = ?1", params![id], |r| {
                r.get(0)
            })
            .optional()?;
        if exists.is_none() {
            return Err(CoreError::NotFound(format!("feed_item {id}")));
        }
        Ok(false)
    }

    /// Returns all cross-variant active-search deduplication keys (`ext:*`, `tw:*`, `yt:*`,
    /// `arxiv:*`, `rd:*`, `url:*`) already present in `feed_items` and `feed_item_sources`.
    pub fn get_active_search_seen_lookup_keys(&self) -> Result<HashSet<String>> {
        let conn = self.lock_conn()?;
        let mut keys = HashSet::new();
        {
            let mut stmt = conn.prepare(
                "SELECT platform, external_id, canonical_url FROM feed_items",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?;
            for row in rows {
                let (plat, ext, url) = row?;
                keys.extend(ideadig_connectors::active_search_item_keys(&plat, &ext, &url));
            }
        }
        {
            let mut stmt = conn.prepare(
                "SELECT platform, external_id FROM feed_item_sources WHERE external_id != ''",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            for row in rows {
                let (plat, ext) = row?;
                keys.extend(ideadig_connectors::active_search_item_keys(&plat, &ext, ""));
            }
        }
        Ok(keys)
    }

    pub fn get_seen_external_ids(
        &self,
        platform: &str,
        is_bookmark_only: bool,
    ) -> Result<HashSet<String>> {
        let norm_platform = normalize_db_platform(platform);
        let conn = self.lock_conn()?;
        let mut seen = HashSet::new();
        if is_bookmark_only {
            let mut stmt = conn.prepare(
                "SELECT external_id FROM feed_items WHERE platform = ?1 AND is_bookmark = 1 AND external_id != ''
                 UNION
                 SELECT external_id FROM feed_item_sources WHERE platform = ?1 AND is_bookmark = 1 AND external_id != ''",
            )?;
            let rows = stmt.query_map(params![norm_platform], |row| row.get::<_, String>(0))?;
            for item in rows {
                seen.insert(item?);
            }
        } else {
            let mut stmt = conn.prepare(
                "SELECT external_id FROM feed_items WHERE platform = ?1 AND external_id != ''
                 UNION
                 SELECT external_id FROM feed_item_sources WHERE platform = ?1 AND external_id != ''",
            )?;
            let rows = stmt.query_map(params![norm_platform], |row| row.get::<_, String>(0))?;
            for item in rows {
                seen.insert(item?);
            }
        }
        Ok(seen)
    }

    pub fn get_seen_bookmark_urls(&self, platform: &str) -> Result<HashSet<String>> {
        let norm_platform = normalize_db_platform(platform);
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT canonical_url FROM feed_items
             WHERE is_bookmark = 1 AND canonical_url != ''
               AND (
                   platform = ?1
                   OR id IN (
                       SELECT feed_item_id FROM feed_item_sources
                       WHERE platform = ?1 AND is_bookmark = 1
                   )
               )",
        )?;
        let rows = stmt.query_map(params![norm_platform], |row| row.get::<_, String>(0))?;
        let mut seen = HashSet::new();
        for item in rows {
            seen.insert(item?);
        }
        Ok(seen)
    }

    pub fn record_seen_bookmark_ids(&self, platform: &str, external_ids: &[String]) -> Result<()> {
        if external_ids.is_empty() {
            return Ok(());
        }
        let norm_platform = normalize_db_platform(platform);
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;
        for ext_id in external_ids {
            let trimmed = ext_id.trim();
            if trimmed.is_empty() {
                continue;
            }
            tx.execute(
                "INSERT INTO feed_item_sources (platform, external_id, feed_item_id, is_bookmark)
                 VALUES (?1, ?2, '__bookmark_seen__', 1)
                 ON CONFLICT(platform, external_id) DO UPDATE SET
                    is_bookmark = 1",
                params![norm_platform, trimmed],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn count_bookmarks_by_platform(&self) -> Result<std::collections::BTreeMap<String, usize>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT platform, COUNT(*) FROM feed_items WHERE is_bookmark = 1 GROUP BY platform",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)? as usize))
        })?;
        let mut counts = std::collections::BTreeMap::new();
        for row in rows {
            let (platform, count) = row?;
            counts.insert(platform, count);
        }
        Ok(counts)
    }

    pub fn set_bookmark_remote_total(
        &self,
        platform: &str,
        remote_total: Option<usize>,
    ) -> Result<()> {
        let conn = self.lock_conn()?;
        let now = Utc::now().to_rfc3339();
        conn.execute(
            "INSERT INTO bookmark_platform_stats (platform, remote_total, updated_at)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(platform) DO UPDATE SET
                remote_total = excluded.remote_total,
                updated_at = excluded.updated_at",
            params![platform, remote_total.map(|n| n as i64), now],
        )?;
        Ok(())
    }

    pub fn list_bookmark_remote_totals(&self) -> Result<std::collections::BTreeMap<String, usize>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT platform, remote_total FROM bookmark_platform_stats WHERE remote_total IS NOT NULL",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?.max(0) as usize))
        })?;
        let mut map = std::collections::BTreeMap::new();
        for row in rows {
            let (platform, total) = row?;
            map.insert(platform, total);
        }
        Ok(map)
    }

    /// Lists lightweight directory rows for external bookmarks (excluding `read_state = 'useless'`),
    /// resolving platform from `feed_item_sources` (`is_bookmark = 1`) when merged onto an RSS item.
    pub fn list_bookmark_tree(
        &self,
        search_query: Option<&str>,
    ) -> Result<Vec<BookmarkTreeEntryRow>> {
        let conn = self.lock_conn()?;
        let trimmed = search_query.map(str::trim).filter(|s| !s.is_empty());

        let base_select = "SELECT f.id,
                    COALESCE(
                        (SELECT s.platform
                         FROM feed_item_sources s
                         WHERE s.feed_item_id = f.id AND s.is_bookmark = 1
                         ORDER BY s.platform ASC
                         LIMIT 1),
                        f.platform
                    ) AS platform,
                    f.title,
                    f.author,
                    f.published_at,
                    f.fetched_at,
                    f.read_state,
                    f.translated_title
             FROM feed_items f
             WHERE f.is_bookmark = 1 AND f.read_state != 'useless'";

        let order_by = "ORDER BY
            CASE WHEN f.published_at GLOB '[0-9][0-9][0-9][0-9]-*' THEN 0 ELSE 1 END ASC,
            CASE WHEN f.published_at GLOB '[0-9][0-9][0-9][0-9]-*' THEN f.published_at ELSE f.fetched_at END DESC,
            f.fetched_at DESC";

        let map_row = |row: &rusqlite::Row<'_>| -> rusqlite::Result<BookmarkTreeEntryRow> {
            Ok(BookmarkTreeEntryRow {
                id: row.get(0)?,
                platform: row.get(1)?,
                title: row.get(2)?,
                author: row.get(3)?,
                published_at: row.get(4)?,
                fetched_at: row.get(5)?,
                read_state: row.get(6)?,
                translated_title: row.get(7)?,
            })
        };

        let mut out = Vec::new();
        if let Some(q) = trimmed {
            let pat = format!("%{}%", escape_like(q));
            let sql = format!(
                "{base_select}
                 AND (f.title LIKE ?1 ESCAPE '\\'
                      OR COALESCE(f.translated_title, '') LIKE ?1 ESCAPE '\\'
                      OR COALESCE(f.summary_md, '') LIKE ?1 ESCAPE '\\'
                      OR f.raw_text LIKE ?1 ESCAPE '\\'
                      OR COALESCE(f.author, '') LIKE ?1 ESCAPE '\\')
                 {order_by}"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(params![pat], map_row)?;
            for item in rows {
                out.push(item?);
            }
        } else {
            let sql = format!("{base_select} {order_by}");
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map([], map_row)?;
            for item in rows {
                out.push(item?);
            }
        }
        Ok(out)
    }

    /// Lists ALL fetched RSS entries for a given `feed_date` (`YYYY-MM-DD`) grouped by feed source
    /// directory (`sources.config_json.title`, falling back to `author` or `"RSS 订阅"`).
    pub fn list_rss_directory(
        &self,
        feed_date: &str,
        search_query: Option<&str>,
    ) -> Result<Vec<RssDirectoryEntryRow>> {
        let conn = self.lock_conn()?;
        let trimmed = search_query.map(str::trim).filter(|s| !s.is_empty());

        let base_select = "SELECT f.id,
                    f.source_id,
                    s.config_json,
                    COALESCE(f.feed_date, ''),
                    f.title,
                    f.author,
                    f.published_at,
                    f.fetched_at,
                    f.read_state,
                    f.is_recommended,
                    f.translated_title,
                    f.canonical_url,
                    f.widget_clicked
             FROM feed_items f
             LEFT JOIN sources s ON f.source_id = s.id
             WHERE f.is_bookmark = 0 AND f.platform = 'rss' AND f.feed_date = ?1";

        let order_by = "ORDER BY
            CASE WHEN f.published_at GLOB '[0-9][0-9][0-9][0-9]-*' THEN 0 ELSE 1 END ASC,
            CASE WHEN f.published_at GLOB '[0-9][0-9][0-9][0-9]-*' THEN f.published_at ELSE f.fetched_at END DESC,
            f.fetched_at DESC";

        let map_row = |row: &rusqlite::Row<'_>| -> rusqlite::Result<RssDirectoryEntryRow> {
            let source_id: Option<String> = row.get(1)?;
            let cfg_json: Option<String> = row.get(2)?;
            let author: Option<String> = row.get(5)?;
            let is_rec: i64 = row.get(9)?;

            let mut source_title = None;
            let mut source_category = None;
            if let Some(raw_cfg) = cfg_json.as_deref()
                && let Ok(val) = serde_json::from_str::<serde_json::Value>(raw_cfg)
            {
                source_title = val
                    .get("title")
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                source_category = val
                    .get("category")
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
            }
            let resolved_source = source_title
                .or_else(|| {
                    author
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                })
                .unwrap_or_else(|| "RSS 订阅".to_owned());

            Ok(RssDirectoryEntryRow {
                id: row.get(0)?,
                source_id,
                source_title: resolved_source,
                source_category,
                feed_date: row.get(3)?,
                title: row.get(4)?,
                author,
                published_at: row.get(6)?,
                fetched_at: row.get(7)?,
                read_state: row.get(8)?,
                is_recommended: is_rec != 0,
                translated_title: row.get(10)?,
                url: row.get(11)?,
                widget_clicked: row.get::<_, i64>(12)? != 0,
            })
        };

        let mut out = Vec::new();
        if let Some(q) = trimmed {
            let pat = format!("%{}%", escape_like(q));
            let sql = format!(
                "{base_select}
                 AND (f.title LIKE ?2 ESCAPE '\\'
                      OR COALESCE(f.translated_title, '') LIKE ?2 ESCAPE '\\'
                      OR COALESCE(f.summary_md, '') LIKE ?2 ESCAPE '\\'
                      OR f.raw_text LIKE ?2 ESCAPE '\\'
                      OR COALESCE(f.author, '') LIKE ?2 ESCAPE '\\'
                      OR COALESCE(s.config_json, '') LIKE ?2 ESCAPE '\\')
                 {order_by}"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(params![feed_date, pat], map_row)?;
            for item in rows {
                out.push(item?);
            }
        } else {
            let sql = format!("{base_select} {order_by}");
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(params![feed_date], map_row)?;
            for item in rows {
                out.push(item?);
            }
        }
        Ok(out)
    }

    /// Clears all non-bookmark fetched RSS items, their non-bookmark RSS source aliases, and
    /// resets RSS conditional-fetch cache & backoff state in a single transaction.
    /// Active search items (`platform != 'rss'`) and external bookmarks (`is_bookmark = 1`)
    /// are strictly preserved.
    pub fn clear_fetched_rss_items(&self) -> Result<ClearFetchedResult> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;
        let deleted_items = tx.execute(
            "DELETE FROM feed_items WHERE is_bookmark = 0 AND platform = 'rss'",
            [],
        )?;
        tx.execute(
            "DELETE FROM feed_item_sources
             WHERE is_bookmark = 0
               AND (platform = 'rss' OR feed_item_id NOT IN (SELECT id FROM feed_items))",
            [],
        )?;
        let reset_rss_sources = tx.execute(
            "UPDATE sources
             SET etag = NULL,
                 last_modified = NULL,
                 last_sync_at = NULL,
                 last_error = NULL,
                 skip_until = NULL
             WHERE kind = 'rss'",
            [],
        )?;
        tx.commit()?;
        Ok(ClearFetchedResult {
            deleted_items,
            reset_rss_sources,
        })
    }

    /// Clears all non-bookmark fetched 6-platform active search items (`platform != 'rss'`)
    /// and their non-bookmark source aliases in a single transaction.
    /// Fetched RSS items, RSS conditional-fetch cache, and external bookmarks (`is_bookmark = 1`)
    /// are strictly preserved.
    pub fn clear_fetched_active_search_items(&self) -> Result<usize> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;
        let deleted_items = tx.execute(
            "DELETE FROM feed_items WHERE is_bookmark = 0 AND platform != 'rss'",
            [],
        )?;
        tx.execute(
            "DELETE FROM feed_item_sources
             WHERE is_bookmark = 0
               AND (platform != 'rss' OR feed_item_id NOT IN (SELECT id FROM feed_items))",
            [],
        )?;
        tx.commit()?;
        Ok(deleted_items)
    }

    /// Clears all non-bookmark fetched feed items (RSS + active search), their non-bookmark source
    /// aliases, and resets RSS conditional-fetch cache & backoff state in a single transaction.
    /// External bookmarks (`is_bookmark = 1`), bookmark dedup aliases (including orphan rows),
    /// and `platform_search_usage` are intentionally preserved.
    pub fn clear_fetched_feed_items(&self) -> Result<ClearFetchedResult> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;
        let deleted_items = tx.execute("DELETE FROM feed_items WHERE is_bookmark = 0", [])?;
        tx.execute("DELETE FROM feed_item_sources WHERE is_bookmark = 0", [])?;
        let reset_rss_sources = tx.execute(
            "UPDATE sources
             SET etag = NULL,
                 last_modified = NULL,
                 last_sync_at = NULL,
                 last_error = NULL,
                 skip_until = NULL
             WHERE kind = 'rss'",
            [],
        )?;
        tx.commit()?;
        Ok(ClearFetchedResult {
            deleted_items,
            reset_rss_sources,
        })
    }

    /// Clears all persisted social bookmarks, bookmark dedup aliases, and cached remote totals.
    pub fn clear_social_bookmarks(&self) -> Result<usize> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;
        let deleted_items = tx.execute("DELETE FROM feed_items WHERE is_bookmark = 1", [])?;
        tx.execute(
            "DELETE FROM feed_item_sources WHERE is_bookmark = 1 OR feed_item_id NOT IN (SELECT id FROM feed_items)",
            [],
        )?;
        tx.execute("DELETE FROM bookmark_platform_stats", [])?;
        tx.commit()?;
        Ok(deleted_items)
    }

    /// Clears fetched social bookmarks, watched-dir ingested corpus cache, and cold-start checkpoints
    /// so a fresh cold start re-scans personal dirs and re-fetches bookmarks from scratch.
    pub fn clear_for_cold_start_reset(&self) -> Result<(usize, usize)> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;
        let deleted_bookmarks = tx.execute("DELETE FROM feed_items WHERE is_bookmark = 1", [])?;
        tx.execute(
            "DELETE FROM feed_item_sources WHERE is_bookmark = 1 OR feed_item_id NOT IN (SELECT id FROM feed_items)",
            [],
        )?;
        tx.execute("DELETE FROM bookmark_platform_stats", [])?;
        tx.execute(
            "DELETE FROM corpus_docs_fts WHERE doc_id IN (SELECT id FROM corpus_docs WHERE origin = 'watched_dir')",
            [],
        )?;
        let deleted_docs =
            tx.execute("DELETE FROM corpus_docs WHERE origin = 'watched_dir'", [])?;
        tx.execute("DELETE FROM profile_suggestions", [])?;
        tx.execute("DELETE FROM job_runs WHERE job_kind = 'cold_start'", [])?;
        tx.execute("UPDATE feedback_events SET wiki_synced = 0", [])?;
        tx.commit()?;
        Ok((deleted_bookmarks, deleted_docs))
    }

    /// Clears generated cold-start profile state while preserving uploaded personal corpus docs
    /// (`origin = 'uploaded'`) and all feed items / social bookmarks (`is_bookmark = 1`).
    pub fn clear_generated_profile_db_state(&self) -> Result<usize> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;
        tx.execute(
            "DELETE FROM corpus_docs_fts WHERE doc_id IN (SELECT id FROM corpus_docs WHERE origin = 'watched_dir')",
            [],
        )?;
        let deleted_docs =
            tx.execute("DELETE FROM corpus_docs WHERE origin = 'watched_dir'", [])?;
        tx.execute("DELETE FROM profile_suggestions", [])?;
        tx.execute("DELETE FROM job_runs WHERE job_kind = 'cold_start'", [])?;
        tx.execute("UPDATE feedback_events SET wiki_synced = 0", [])?;
        tx.commit()?;
        Ok(deleted_docs)
    }

    // -----------------------------------------------------------------------
    // feedback_events & entity_weights
    // -----------------------------------------------------------------------

    pub fn record_feedback(&self, event: &NewFeedbackEvent) -> Result<String> {
        let conn = self.lock_conn()?;
        let id = event
            .id
            .clone()
            .unwrap_or_else(|| format!("fb_{}", Uuid::new_v4().simple()));
        let created_at = event
            .created_at
            .clone()
            .unwrap_or_else(|| Utc::now().to_rfc3339());
        conn.execute(
            "INSERT INTO feedback_events (id, item_id, action, matched_node, author_key, created_at, wiki_synced)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                id,
                event.item_id,
                event.action,
                event.matched_node,
                event.author_key,
                created_at,
                i64::from(event.wiki_synced),
            ],
        )?;
        Ok(id)
    }

    pub fn mark_feedback_wiki_synced(&self, event_id: &str) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute(
            "UPDATE feedback_events SET wiki_synced = 1 WHERE id = ?1",
            params![event_id],
        )?;
        Ok(())
    }

    pub fn has_feedback_event(&self, item_id: &str, action: &str) -> Result<bool> {
        let conn = self.lock_conn()?;
        let exists: Option<i64> = conn
            .query_row(
                "SELECT 1 FROM feedback_events WHERE item_id = ?1 AND action = ?2 LIMIT 1",
                params![item_id, action],
                |row| row.get(0),
            )
            .optional()?;
        Ok(exists.is_some())
    }

    pub fn list_feedback_events(
        &self,
        item_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<FeedbackEventRow>> {
        let conn = self.lock_conn()?;
        let mut out = Vec::new();
        if let Some(iid) = item_id {
            let mut stmt = conn.prepare(
                "SELECT id, item_id, action, matched_node, author_key, created_at, wiki_synced
                 FROM feedback_events WHERE item_id = ?1 ORDER BY created_at DESC LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![iid, limit as i64], map_feedback_event_row)?;
            for row in rows {
                out.push(row?);
            }
        } else {
            let mut stmt = conn.prepare(
                "SELECT id, item_id, action, matched_node, author_key, created_at, wiki_synced
                 FROM feedback_events ORDER BY created_at DESC LIMIT ?1",
            )?;
            let rows = stmt.query_map(params![limit as i64], map_feedback_event_row)?;
            for row in rows {
                out.push(row?);
            }
        }
        Ok(out)
    }

    pub fn adjust_entity_weight(
        &self,
        key: &str,
        positive_inc: i64,
        negative_inc: i64,
        weight_delta_inc: f64,
    ) -> Result<EntityWeightRow> {
        let conn = self.lock_conn()?;
        let now = Utc::now().to_rfc3339();
        conn.execute(
            "INSERT INTO entity_weights (key, positive_count, negative_count, weight_delta, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(key) DO UPDATE SET
                positive_count = entity_weights.positive_count + excluded.positive_count,
                negative_count = entity_weights.negative_count + excluded.negative_count,
                weight_delta = entity_weights.weight_delta + excluded.weight_delta,
                updated_at = excluded.updated_at",
            params![key, positive_inc, negative_inc, weight_delta_inc, now],
        )?;
        let row = conn.query_row(
            "SELECT key, positive_count, negative_count, weight_delta, updated_at
             FROM entity_weights WHERE key = ?1",
            params![key],
            map_entity_weight_row,
        )?;
        Ok(row)
    }

    pub fn get_entity_weight_map(&self) -> Result<HashMap<String, EntityWeightRow>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT key, positive_count, negative_count, weight_delta, updated_at FROM entity_weights",
        )?;
        let rows = stmt.query_map([], map_entity_weight_row)?;
        let mut map = HashMap::new();
        for item in rows {
            let row = item?;
            map.insert(row.key.clone(), row);
        }
        Ok(map)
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

    // -----------------------------------------------------------------------
    // studio_projects
    // -----------------------------------------------------------------------

    pub fn upsert_studio_project(&self, project: &StudioProjectRow) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO studio_projects (
                id, topic, output_kind, pi_session_id, blueprint_json, draft_md, last_export_path, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(id) DO UPDATE SET
                topic = excluded.topic,
                output_kind = excluded.output_kind,
                pi_session_id = COALESCE(excluded.pi_session_id, studio_projects.pi_session_id),
                blueprint_json = COALESCE(excluded.blueprint_json, studio_projects.blueprint_json),
                draft_md = COALESCE(excluded.draft_md, studio_projects.draft_md),
                last_export_path = COALESCE(excluded.last_export_path, studio_projects.last_export_path),
                updated_at = excluded.updated_at",
            params![
                project.id,
                project.topic,
                project.output_kind,
                project.pi_session_id,
                project.blueprint_json,
                project.draft_md,
                project.last_export_path,
                project.updated_at,
            ],
        )?;
        Ok(())
    }

    pub fn list_studio_projects(&self) -> Result<Vec<StudioProjectRow>> {
        self.query_studio_projects(false)
    }

    pub fn query_studio_projects(&self, summaries_only: bool) -> Result<Vec<StudioProjectRow>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(if summaries_only {
            "SELECT id, topic, output_kind, NULL, NULL, NULL, NULL, updated_at
             FROM studio_projects ORDER BY updated_at DESC, id"
        } else {
            "SELECT id, topic, output_kind, pi_session_id, blueprint_json, draft_md, last_export_path, updated_at
             FROM studio_projects ORDER BY updated_at DESC, id"
        })?;
        let rows = stmt.query_map([], map_studio_project_row)?;
        let mut out = Vec::new();
        for item in rows {
            out.push(item?);
        }
        Ok(out)
    }

    pub fn get_studio_project(&self, id: &str) -> Result<Option<StudioProjectRow>> {
        let conn = self.lock_conn()?;
        let row = conn
            .query_row(
                "SELECT id, topic, output_kind, pi_session_id, blueprint_json, draft_md, last_export_path, updated_at
                 FROM studio_projects WHERE id = ?1",
                params![id],
                map_studio_project_row,
            )
            .optional()?;
        Ok(row)
    }

    /// Remaps `studio_projects.last_export_path` entries residing under `old_exports_dir`
    /// onto `new_exports_dir`, returning the number of updated rows.
    pub fn remap_studio_export_paths(
        &self,
        old_exports_dir: &Path,
        new_exports_dir: &Path,
    ) -> Result<usize> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;
        let rows: Vec<(String, String)> = {
            let mut stmt = tx.prepare(
                "SELECT id, last_export_path FROM studio_projects WHERE last_export_path IS NOT NULL",
            )?;
            let mapped = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            let mut list = Vec::new();
            for item in mapped {
                list.push(item?);
            }
            list
        };
        let mut updated = 0usize;
        for (id, old_path_str) in rows {
            if let Some(new_path) =
                remap_path_prefix(Path::new(&old_path_str), old_exports_dir, new_exports_dir)
            {
                let new_str = new_path.display().to_string();
                tx.execute(
                    "UPDATE studio_projects SET last_export_path = ?1 WHERE id = ?2",
                    params![new_str, id],
                )?;
                updated += 1;
            }
        }
        tx.commit()?;
        Ok(updated)
    }

    /// Remaps `corpus_docs.path` entries for uploaded documents residing under `old_uploads_dir`
    /// onto `new_uploads_dir`, returning the number of updated rows.
    pub fn remap_uploaded_corpus_paths(
        &self,
        old_uploads_dir: &Path,
        new_uploads_dir: &Path,
    ) -> Result<usize> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;
        let rows: Vec<(String, String)> = {
            let mut stmt =
                tx.prepare("SELECT id, path FROM corpus_docs WHERE origin = 'uploaded'")?;
            let mapped = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            let mut list = Vec::new();
            for item in mapped {
                list.push(item?);
            }
            list
        };
        let mut updated = 0usize;
        for (id, old_path_str) in rows {
            if let Some(new_path) =
                remap_path_prefix(Path::new(&old_path_str), old_uploads_dir, new_uploads_dir)
            {
                let new_str = new_path.display().to_string();
                tx.execute(
                    "UPDATE corpus_docs SET path = ?1 WHERE id = ?2",
                    params![new_str, id],
                )?;
                updated += 1;
            }
        }
        tx.commit()?;
        Ok(updated)
    }

    // -----------------------------------------------------------------------
    // job_runs
    // -----------------------------------------------------------------------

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

    // -----------------------------------------------------------------------
    // text_embeddings & ranking history queries
    // -----------------------------------------------------------------------

    /// Loads cached embeddings matching `model_id` for the requested `keys`.
    /// Returns `key -> (content_hash, f32 vector)`.
    pub fn get_embeddings_batch(
        &self,
        model_id: &str,
        keys: &[String],
    ) -> Result<HashMap<String, (String, Vec<f32>)>> {
        if keys.is_empty() {
            return Ok(HashMap::new());
        }
        let conn = self.lock_conn()?;
        let mut out = HashMap::with_capacity(keys.len());
        for chunk in keys.chunks(400) {
            let placeholders = vec!["?"; chunk.len()].join(", ");
            let sql = format!(
                "SELECT key, content_hash, dim, vector
                 FROM text_embeddings
                 WHERE model_id = ? AND key IN ({placeholders})"
            );
            let mut sql_params: Vec<Value> = Vec::with_capacity(chunk.len() + 1);
            sql_params.push(Value::Text(model_id.to_owned()));
            for key in chunk {
                sql_params.push(Value::Text(key.clone()));
            }
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(sql_params), |row| {
                let key: String = row.get(0)?;
                let hash: String = row.get(1)?;
                let dim: i64 = row.get(2)?;
                let blob: Vec<u8> = row.get(3)?;
                Ok((key, hash, dim, blob))
            })?;
            for row in rows {
                let (key, hash, dim, blob) = row?;
                if dim > 0 && blob.len() == (dim as usize) * 4 {
                    let vec = decode_f32_blob(&blob);
                    out.insert(key, (hash, vec));
                }
            }
        }
        Ok(out)
    }

    /// Upserts `(key, content_hash, vector)` embeddings transactionally for `model_id`.
    pub fn upsert_embeddings_batch(
        &self,
        model_id: &str,
        entries: &[(String, String, Vec<f32>)],
    ) -> Result<()> {
        if entries.is_empty() {
            return Ok(());
        }
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;
        let now = Utc::now().to_rfc3339();
        {
            let mut stmt = tx.prepare(
                "INSERT INTO text_embeddings (key, model_id, content_hash, dim, vector, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(key) DO UPDATE SET
                    model_id = excluded.model_id,
                    content_hash = excluded.content_hash,
                    dim = excluded.dim,
                    vector = excluded.vector,
                    updated_at = excluded.updated_at",
            )?;
            for (key, hash, vector) in entries {
                let blob = encode_f32_blob(vector);
                stmt.execute(params![
                    key,
                    model_id,
                    hash,
                    vector.len() as i64,
                    blob,
                    now
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Lists feed items labeled with positive (`agreed` / `is_bookmark = 1`) or negative (`useless`)
    /// user feedback, ordered newest-first for Rocchio prototype construction.
    pub fn list_feedback_labeled_feed_items(&self, limit: usize) -> Result<Vec<FeedItemRow>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT id, source_id, external_id, canonical_url, cluster_id, title, author, platform,
                    published_at, fetched_at, raw_text, full_text_fetched, summary_md, recommend_reason,
                    methodology_notes_json, jev_relevant, jev_info_gain, jev_matched_node,
                    jev_novel_signal, jev_degraded, rank_score, is_bookmark, read_state,
                    is_recommended, feed_date, translated_title, translated_text, widget_clicked
             FROM feed_items
             WHERE read_state IN ('agreed', 'useless') OR is_bookmark = 1
             ORDER BY fetched_at DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], map_feed_item_row)?;
        let mut out = Vec::new();
        for item in rows {
            out.push(item?);
        }
        Ok(out)
    }

    /// Lists recent persisted feed items fetched at or after `since_iso` for novelty comparison.
    pub fn list_recent_feed_items_since(
        &self,
        since_iso: &str,
        limit: usize,
    ) -> Result<Vec<FeedItemRow>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT id, source_id, external_id, canonical_url, cluster_id, title, author, platform,
                    published_at, fetched_at, raw_text, full_text_fetched, summary_md, recommend_reason,
                    methodology_notes_json, jev_relevant, jev_info_gain, jev_matched_node,
                    jev_novel_signal, jev_degraded, rank_score, is_bookmark, read_state,
                    is_recommended, feed_date, translated_title, translated_text, widget_clicked
             FROM feed_items
             WHERE fetched_at >= ?1 AND is_recommended = 1
             ORDER BY fetched_at DESC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![since_iso, limit as i64], map_feed_item_row)?;
        let mut out = Vec::new();
        for item in rows {
            out.push(item?);
        }
        Ok(out)
    }
}

fn encode_f32_blob(vector: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(vector.len() * 4);
    for &v in vector {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out
}

fn decode_f32_blob(blob: &[u8]) -> Vec<f32> {
    blob.as_chunks::<4>()
        .0
        .iter()
        .map(|chunk| f32::from_le_bytes(*chunk))
        .collect()
}

// ---------------------------------------------------------------------------
// Data transfer structs
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewCorpusDoc {
    pub id: Option<String>,
    pub path: String,
    pub sha256: String,
    pub format: String,
    pub origin: String,
    pub title: String,
    pub extracted_text: String,
    pub word_count: usize,
    pub ingested_at: Option<String>,
    pub status: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CorpusDocRow {
    pub id: String,
    pub path: String,
    pub sha256: String,
    pub format: String,
    pub origin: String,
    pub title: String,
    pub extracted_text: String,
    pub word_count: usize,
    pub ingested_at: String,
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CorpusHit {
    pub doc_id: String,
    pub path: String,
    pub title: String,
    pub snippet: String,
    pub score: f64,
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SourceRow {
    pub id: String,
    pub kind: String,
    pub platform: String,
    pub config_json: String,
    pub cursor: Option<String>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub enabled: bool,
    pub last_sync_at: Option<String>,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NewFeedItem {
    pub id: Option<String>,
    pub source_id: Option<String>,
    pub external_id: String,
    pub canonical_url: String,
    pub cluster_id: Option<String>,
    pub title: String,
    pub author: Option<String>,
    pub platform: String,
    pub published_at: Option<String>,
    pub fetched_at: Option<String>,
    pub raw_text: String,
    pub full_text_fetched: bool,
    pub summary_md: Option<String>,
    pub recommend_reason: Option<String>,
    pub methodology_notes_json: Option<String>,
    pub jev_relevant: Option<f64>,
    pub jev_info_gain: Option<f64>,
    pub jev_matched_node: Option<String>,
    pub jev_novel_signal: Option<f64>,
    pub jev_degraded: bool,
    pub rank_score: f64,
    pub is_bookmark: bool,
    pub read_state: Option<String>,
    pub is_recommended: Option<bool>,
    pub feed_date: Option<String>,
    pub translated_title: Option<String>,
    pub translated_text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum UpsertOutcome {
    Inserted(String),
    BookmarkMerged(String),
    DuplicateSkipped(String),
}

impl UpsertOutcome {
    pub fn item_id(&self) -> &str {
        match self {
            Self::Inserted(id) | Self::BookmarkMerged(id) | Self::DuplicateSkipped(id) => id,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FeedItemRow {
    pub id: String,
    pub source_id: Option<String>,
    pub external_id: String,
    pub canonical_url: String,
    pub cluster_id: Option<String>,
    pub title: String,
    pub author: Option<String>,
    pub platform: String,
    pub published_at: Option<String>,
    pub fetched_at: String,
    pub raw_text: String,
    pub full_text_fetched: bool,
    pub summary_md: Option<String>,
    pub recommend_reason: Option<String>,
    pub methodology_notes_json: Option<String>,
    pub jev_relevant: Option<f64>,
    pub jev_info_gain: Option<f64>,
    pub jev_matched_node: Option<String>,
    pub jev_novel_signal: Option<f64>,
    pub jev_degraded: bool,
    pub rank_score: f64,
    pub is_bookmark: bool,
    pub read_state: String,
    pub is_recommended: bool,
    pub feed_date: Option<String>,
    pub translated_title: Option<String>,
    pub translated_text: Option<String>,
    pub widget_clicked: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RssDirectoryEntryRow {
    pub id: String,
    pub source_id: Option<String>,
    pub source_title: String,
    pub source_category: Option<String>,
    pub feed_date: String,
    pub title: String,
    pub author: Option<String>,
    pub published_at: Option<String>,
    pub fetched_at: String,
    pub read_state: String,
    pub is_recommended: bool,
    pub translated_title: Option<String>,
    pub url: String,
    pub widget_clicked: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BookmarkTreeEntryRow {
    pub id: String,
    pub platform: String,
    pub title: String,
    pub author: Option<String>,
    pub published_at: Option<String>,
    pub fetched_at: String,
    pub read_state: String,
    pub translated_title: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ActiveSearchTitleCandidate {
    pub id: String,
    pub platform: String,
    pub external_id: String,
    pub canonical_url: String,
    pub title: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct ClearFetchedResult {
    pub deleted_items: usize,
    pub reset_rss_sources: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FeedFilter {
    pub read_state: Option<String>,
    pub exclude_useless: bool,
    pub is_bookmark: Option<bool>,
    pub is_recommended: Option<bool>,
    #[serde(default)]
    pub include_non_recommended_active_search: bool,
    pub feed_date: Option<String>,
    #[serde(default)]
    pub merge_retained_active_search: bool,
    pub unread_first: bool,
    #[serde(default)]
    pub preview_only: bool,
    pub platform: Option<String>,
    pub exclude_platform: Option<String>,
    pub matched_node: Option<String>,
    #[serde(default)]
    pub matched_nodes: Option<Vec<String>>,
    pub min_info_gain: Option<f64>,
    pub search_query: Option<String>,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FeedEnrichmentUpdate {
    pub raw_text: Option<String>,
    pub full_text_fetched: Option<bool>,
    pub summary_md: Option<String>,
    pub recommend_reason: Option<String>,
    pub methodology_notes_json: Option<String>,
    pub jev_relevant: Option<f64>,
    pub jev_info_gain: Option<f64>,
    pub jev_matched_node: Option<String>,
    pub jev_novel_signal: Option<f64>,
    pub jev_degraded: Option<bool>,
    pub rank_score: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewFeedbackEvent {
    pub id: Option<String>,
    pub item_id: String,
    pub action: String,
    pub matched_node: Option<String>,
    pub author_key: Option<String>,
    pub created_at: Option<String>,
    pub wiki_synced: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FeedbackEventRow {
    pub id: String,
    pub item_id: String,
    pub action: String,
    pub matched_node: Option<String>,
    pub author_key: Option<String>,
    pub created_at: String,
    pub wiki_synced: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EntityWeightRow {
    pub key: String,
    pub positive_count: i64,
    pub negative_count: i64,
    pub weight_delta: f64,
    pub updated_at: String,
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

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StudioProjectRow {
    pub id: String,
    pub topic: String,
    pub output_kind: String,
    pub pi_session_id: Option<String>,
    pub blueprint_json: Option<String>,
    pub draft_md: Option<String>,
    pub last_export_path: Option<String>,
    pub updated_at: String,
}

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

// ---------------------------------------------------------------------------
// Row mappers & query helpers
// ---------------------------------------------------------------------------

fn map_corpus_doc_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<CorpusDocRow> {
    let wc: i64 = row.get(7)?;
    Ok(CorpusDocRow {
        id: row.get(0)?,
        path: row.get(1)?,
        sha256: row.get(2)?,
        format: row.get(3)?,
        origin: row.get(4)?,
        title: row.get(5)?,
        extracted_text: row.get(6)?,
        word_count: wc.max(0) as usize,
        ingested_at: row.get(8)?,
        status: row.get(9)?,
    })
}

fn map_source_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<SourceRow> {
    let enabled: i64 = row.get(7)?;
    Ok(SourceRow {
        id: row.get(0)?,
        kind: row.get(1)?,
        platform: row.get(2)?,
        config_json: row.get(3)?,
        cursor: row.get(4)?,
        etag: row.get(5)?,
        last_modified: row.get(6)?,
        enabled: enabled != 0,
        last_sync_at: row.get(8)?,
        last_error: row.get(9)?,
    })
}

fn local_date_from_iso(iso: &str) -> String {
    if let Ok(dt) = DateTime::parse_from_rfc3339(iso) {
        return dt.with_timezone(&Local).format("%Y-%m-%d").to_string();
    }
    if iso.len() >= 10 && iso.as_bytes()[4] == b'-' && iso.as_bytes()[7] == b'-' {
        return iso[..10].to_owned();
    }
    Local::now().format("%Y-%m-%d").to_string()
}

fn map_feed_item_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<FeedItemRow> {
    let full_text: i64 = row.get(11)?;
    let degraded: i64 = row.get(19)?;
    let is_bm: i64 = row.get(21)?;
    let is_rec: i64 = row.get(23)?;
    let widget_clicked: i64 = row.get(27)?;
    Ok(FeedItemRow {
        id: row.get(0)?,
        source_id: row.get(1)?,
        external_id: row.get(2)?,
        canonical_url: row.get(3)?,
        cluster_id: row.get(4)?,
        title: row.get(5)?,
        author: row.get(6)?,
        platform: row.get(7)?,
        published_at: row.get(8)?,
        fetched_at: row.get(9)?,
        raw_text: row.get(10)?,
        full_text_fetched: full_text != 0,
        summary_md: row.get(12)?,
        recommend_reason: row.get(13)?,
        methodology_notes_json: row.get(14)?,
        jev_relevant: row.get(15)?,
        jev_info_gain: row.get(16)?,
        jev_matched_node: row.get(17)?,
        jev_novel_signal: row.get(18)?,
        jev_degraded: degraded != 0,
        rank_score: row.get(20)?,
        is_bookmark: is_bm != 0,
        read_state: row.get(22)?,
        is_recommended: is_rec != 0,
        feed_date: row.get(24)?,
        translated_title: row.get(25)?,
        translated_text: row.get(26)?,
        widget_clicked: widget_clicked != 0,
    })
}

fn map_feedback_event_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<FeedbackEventRow> {
    let synced: i64 = row.get(6)?;
    Ok(FeedbackEventRow {
        id: row.get(0)?,
        item_id: row.get(1)?,
        action: row.get(2)?,
        matched_node: row.get(3)?,
        author_key: row.get(4)?,
        created_at: row.get(5)?,
        wiki_synced: synced != 0,
    })
}

fn map_entity_weight_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<EntityWeightRow> {
    Ok(EntityWeightRow {
        key: row.get(0)?,
        positive_count: row.get(1)?,
        negative_count: row.get(2)?,
        weight_delta: row.get(3)?,
        updated_at: row.get(4)?,
    })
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

fn map_studio_project_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<StudioProjectRow> {
    Ok(StudioProjectRow {
        id: row.get(0)?,
        topic: row.get(1)?,
        output_kind: row.get(2)?,
        pi_session_id: row.get(3)?,
        blueprint_json: row.get(4)?,
        draft_md: row.get(5)?,
        last_export_path: row.get(6)?,
        updated_at: row.get(7)?,
    })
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

fn build_safe_fts_query(raw: &str) -> Option<String> {
    let tokens: Vec<String> = raw
        .split_whitespace()
        .filter(|t| !t.is_empty())
        .map(|t| format!("\"{}\"", t.replace('"', "\"\"")))
        .collect();
    if tokens.is_empty() {
        None
    } else {
        Some(tokens.join(" "))
    }
}

fn escape_like(raw: &str) -> String {
    raw.replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_")
}

fn make_excerpt(text: &str, needle: &str, max_chars: usize) -> String {
    let first_term = needle.split_whitespace().next().unwrap_or(needle);
    if let Some(byte_pos) = text.find(first_term) {
        let char_pos = text[..byte_pos].chars().count();
        let start_char = char_pos.saturating_sub(max_chars / 3);
        let excerpt: String = text.chars().skip(start_char).take(max_chars).collect();
        return excerpt;
    }
    text.chars().take(max_chars).collect()
}

fn strip_verbatim_prefix(path: PathBuf) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(stripped) = s.strip_prefix(r"\\?\") {
        PathBuf::from(stripped)
    } else {
        path
    }
}

fn normalize_db_platform(platform: &str) -> String {
    match platform.trim().to_ascii_lowercase().as_str() {
        "x" => "twitter".to_owned(),
        "hn" | "hacker_news" => "hackernews".to_owned(),
        other => other.to_owned(),
    }
}

fn concise_twitter_title_from_text(text: &str, fallback_title: &str) -> String {
    for raw_line in text.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty()
            || trimmed == "---"
            || trimmed == "***"
            || (trimmed.starts_with("![") && trimmed.ends_with(')'))
        {
            continue;
        }
        let cleaned = trimmed
            .trim_start_matches(['>', '#', ' '])
            .replace("**", "")
            .replace("__", "");
        let mut unwrapped = String::with_capacity(cleaned.len());
        let mut rest = cleaned.as_str();
        while let Some(open) = rest.find('[') {
            unwrapped.push_str(&rest[..open]);
            let after_open = &rest[open + 1..];
            if let Some(close) = after_open.find("](") {
                let label = &after_open[..close];
                let after_mid = &after_open[close + 2..];
                if let Some(end_paren) = after_mid.find(')') {
                    unwrapped.push_str(label);
                    rest = &after_mid[end_paren + 1..];
                    continue;
                }
            }
            unwrapped.push('[');
            rest = after_open;
        }
        unwrapped.push_str(rest);
        let line = unwrapped.trim();
        if !line.is_empty() {
            let mut clipped: String = line.chars().take(80).collect();
            if line.chars().count() > 80 {
                clipped.push_str("...");
            }
            return clipped;
        }
    }
    fallback_title.lines().next().unwrap_or(fallback_title).trim().to_owned()
}

fn migrate_time_decay_rank_scores(conn: &mut Connection) -> Result<()> {
    let already_done: Option<String> = conn
        .query_row(
            "SELECT value FROM app_meta WHERE key = ?1",
            params![META_TIME_DECAY_RANK_V1],
            |row| row.get(0),
        )
        .optional()?;
    if already_done.as_deref() == Some("1") {
        return Ok(());
    }

    let now = Utc::now();
    let mut updates: Vec<(String, f64)> = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT id, platform, published_at, fetched_at, length(raw_text), rank_score
             FROM feed_items
             WHERE rank_score > 0.0 AND jev_relevant IS NOT NULL",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, f64>(5)?,
            ))
        })?;
        for r in rows {
            let (id, platform, published_at, fetched_at, raw_len, old_score) = r?;
            let fetched_dt =
                ideadig_connectors::parse_published_timestamp(fetched_at.trim(), now).unwrap_or(now);
            let age_at_fetch_hours = published_at
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .and_then(|s| ideadig_connectors::parse_published_timestamp(s, fetched_dt))
                .map(|pub_dt| (fetched_dt - pub_dt).num_seconds().max(0) as f64 / 3600.0)
                .unwrap_or(0.0);
            let tau = crate::ranking::freshness_tau_hours(&platform, raw_len >= 4000);
            let old_t_fresh = crate::ranking::compute_freshness(age_at_fetch_hours, tau);
            let base = ((old_score - 0.20 * old_t_fresh) / 0.80).clamp(0.0, 1.0);
            let new_score =
                (base * crate::ranking::compute_time_decay_multiplier(age_at_fetch_hours))
                    .clamp(0.0, 1.0);
            if (new_score - old_score).abs() > 1e-9 {
                updates.push((id, new_score));
            }
        }
    }

    let tx = conn.transaction()?;
    for (id, score) in updates {
        tx.execute(
            "UPDATE feed_items SET rank_score = ?2 WHERE id = ?1",
            params![id, score],
        )?;
    }
    tx.execute(
        "INSERT INTO app_meta (key, value, updated_at)
         VALUES (?1, '1', ?2)
         ON CONFLICT(key) DO UPDATE SET value = '1', updated_at = excluded.updated_at",
        params![META_TIME_DECAY_RANK_V1, now.to_rfc3339()],
    )?;
    tx.commit()?;
    Ok(())
}

fn repair_legacy_twitter_formatting(conn: &mut Connection) -> Result<()> {
    let mut updates: Vec<(String, String, Option<String>)> = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT id, title, raw_text, translated_text
             FROM feed_items
             WHERE platform = 'twitter'
               AND (
                   instr(title, char(10)) > 0
                   OR length(title) > 160
                   OR instr(raw_text, char(10)) > 0
                   OR translated_text IS NOT NULL
               )",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?,
            ))
        })?;
        for row in rows {
            let (id, title, raw_text, translated_text) = row?;
            let new_title = if title.contains('\n') || title.chars().count() > 110 {
                let source = if !raw_text.trim().is_empty() {
                    &raw_text
                } else {
                    &title
                };
                concise_twitter_title_from_text(source, &title)
            } else {
                title.clone()
            };
            let new_zh = translated_text.as_deref().map(|zh| {
                if zh.trim().is_empty() {
                    zh.to_owned()
                } else {
                    ideadig_connectors::format_paragraphs_with_hard_breaks(zh)
                }
            });
            if new_title != title || new_zh != translated_text {
                updates.push((id, new_title, new_zh));
            }
        }
    }
    if updates.is_empty() {
        return Ok(());
    }
    let tx = conn.transaction()?;
    {
        let mut upd = tx.prepare(
            "UPDATE feed_items SET title = ?2, translated_text = ?3 WHERE id = ?1",
        )?;
        for (id, new_title, new_zh) in updates {
            upd.execute(params![id, new_title, new_zh])?;
        }
    }
    tx.commit()?;
    Ok(())
}

fn remap_path_prefix(path: &Path, old_dir: &Path, new_dir: &Path) -> Option<PathBuf> {
    if let Ok(rel) = path.strip_prefix(old_dir) {
        return Some(new_dir.join(rel));
    }
    let old_canon = strip_verbatim_prefix(std::fs::canonicalize(old_dir).ok()?);
    let path_clean = strip_verbatim_prefix(path.to_path_buf());
    if let Ok(rel) = path_clean.strip_prefix(&old_canon) {
        return Some(new_dir.join(rel));
    }
    if let Ok(path_canon) = std::fs::canonicalize(path) {
        let path_canon = strip_verbatim_prefix(path_canon);
        if let Ok(rel) = path_canon.strip_prefix(&old_canon) {
            return Some(new_dir.join(rel));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_translation_invalidated_only_when_raw_text_upgraded() {
        let db = Database::open_in_memory().expect("db");
        let id = db
            .upsert_feed_item(&NewFeedItem {
                external_id: "arxiv-1".to_owned(),
                canonical_url: "https://arxiv.org/abs/2612.00001".to_owned(),
                title: "Fast KV Cache Quantization".to_owned(),
                platform: "rss".to_owned(),
                raw_text: "Short abstract.".to_owned(),
                feed_date: Some("2026-12-21".to_owned()),
                ..Default::default()
            })
            .expect("insert")
            .item_id()
            .to_owned();

        assert!(
            db.update_feed_item_translation(
                &id,
                "Short abstract.",
                Some("快速 KV 缓存量化"),
                "简短摘要译文。",
            )
            .expect("save translation")
        );

        // Re-upserting identical raw_text keeps translated_title & translated_text intact.
        db.upsert_feed_item(&NewFeedItem {
            external_id: "arxiv-1".to_owned(),
            canonical_url: "https://arxiv.org/abs/2612.00001".to_owned(),
            title: "Fast KV Cache Quantization".to_owned(),
            platform: "rss".to_owned(),
            raw_text: "Short abstract.".to_owned(),
            feed_date: Some("2026-12-21".to_owned()),
            ..Default::default()
        })
        .expect("re-upsert same");
        let row = db.get_feed_item(&id).unwrap().unwrap();
        assert_eq!(row.translated_title.as_deref(), Some("快速 KV 缓存量化"));
        assert_eq!(row.translated_text.as_deref(), Some("简短摘要译文。"));

        // Upgrading raw_text via upsert_feed_item invalidates stale translated_text.
        db.upsert_feed_item(&NewFeedItem {
            external_id: "arxiv-1".to_owned(),
            canonical_url: "https://arxiv.org/abs/2612.00001".to_owned(),
            title: "Fast KV Cache Quantization".to_owned(),
            platform: "rss".to_owned(),
            raw_text: "Full paper text much longer than the short abstract.".to_owned(),
            full_text_fetched: true,
            feed_date: Some("2026-12-21".to_owned()),
            ..Default::default()
        })
        .expect("upsert upgrade");
        let row = db.get_feed_item(&id).unwrap().unwrap();
        assert_eq!(row.translated_title.as_deref(), Some("快速 KV 缓存量化"));
        assert_eq!(row.translated_text, None);

        // Stale translation write against outdated raw_text is discarded (returns Ok(false)).
        assert!(
            !db.update_feed_item_translation(
                &id,
                "Short abstract.",
                Some("过期标题"),
                "过期摘要译文。",
            )
            .expect("stale guard")
        );
        assert_eq!(db.get_feed_item(&id).unwrap().unwrap().translated_text, None);

        // Save full translation, then confirm update_feed_item_full_text invalidates only on change.
        assert!(
            db.update_feed_item_translation(
                &id,
                "Full paper text much longer than the short abstract.",
                None,
                "完整论文译文。",
            )
            .expect("save full translation")
        );
        db.update_feed_item_full_text(&id, "Full paper text much longer than the short abstract.")
            .expect("same full text");
        assert_eq!(
            db.get_feed_item(&id).unwrap().unwrap().translated_text.as_deref(),
            Some("完整论文译文。")
        );
        db.update_feed_item_full_text(
            &id,
            "Even newer full paper text with updated equations and benchmarks.",
        )
        .expect("changed full text");
        assert_eq!(db.get_feed_item(&id).unwrap().unwrap().translated_text, None);

        // Same check for upsert_raw_rss_batch.
        assert!(
            db.update_feed_item_translation(
                &id,
                "Even newer full paper text with updated equations and benchmarks.",
                None,
                "最新译文。",
            )
            .expect("save translation again")
        );
        db.upsert_raw_rss_batch(&[NewFeedItem {
            external_id: "arxiv-1".to_owned(),
            canonical_url: "https://arxiv.org/abs/2612.00001".to_owned(),
            title: "Fast KV Cache Quantization".to_owned(),
            platform: "rss".to_owned(),
            raw_text: "Even newer full paper text with updated equations and benchmarks."
                .to_owned(),
            feed_date: Some("2026-12-21".to_owned()),
            ..Default::default()
        }])
        .expect("batch same");
        assert_eq!(
            db.get_feed_item(&id).unwrap().unwrap().translated_text.as_deref(),
            Some("最新译文。")
        );
        db.upsert_raw_rss_batch(&[NewFeedItem {
            external_id: "arxiv-1".to_owned(),
            canonical_url: "https://arxiv.org/abs/2612.00001".to_owned(),
            title: "Fast KV Cache Quantization".to_owned(),
            platform: "rss".to_owned(),
            raw_text: "Expanded full paper text from RSS batch that is even longer than before."
                .to_owned(),
            feed_date: Some("2026-12-21".to_owned()),
            ..Default::default()
        }])
        .expect("batch upgrade");
        assert_eq!(db.get_feed_item(&id).unwrap().unwrap().translated_text, None);
    }

    #[test]
    fn test_query_feed_preview_omits_translated_text_and_searches_translated_title() {
        let db = Database::open_in_memory().expect("db");
        let rss_id = db
            .upsert_feed_item(&NewFeedItem {
                external_id: "yt-1".to_owned(),
                canonical_url: "https://www.youtube.com/watch?v=abc12345678".to_owned(),
                title: "Building Fast Rust Audio Pipelines".to_owned(),
                platform: "rss".to_owned(),
                raw_text: "English transcript body".to_owned(),
                feed_date: Some("2026-12-21".to_owned()),
                is_recommended: Some(true),
                ..Default::default()
            })
            .expect("insert rss")
            .item_id()
            .to_owned();
        db.update_feed_item_translation(
            &rss_id,
            "English transcript body",
            Some("构建极速 Rust 音频流水线"),
            "完整中文转写译文正文",
        )
        .expect("translate rss");

        let bm_id = db
            .upsert_feed_item(&NewFeedItem {
                external_id: "tw-1".to_owned(),
                canonical_url: "https://x.com/user/status/999".to_owned(),
                title: "Thread on Agent Memory".to_owned(),
                platform: "twitter".to_owned(),
                raw_text: "English tweet thread".to_owned(),
                is_bookmark: true,
                ..Default::default()
            })
            .expect("insert bm")
            .item_id()
            .to_owned();
        db.update_feed_item_translation(
            &bm_id,
            "English tweet thread",
            Some("关于智能体记忆的长推"),
            "长推中文译文",
        )
        .expect("translate bm");

        // preview_only keeps translated_title but omits translated_text, while searching translated_title.
        let preview_rows = db
            .query_feed(&FeedFilter {
                preview_only: true,
                search_query: Some("极速 Rust 音频".to_owned()),
                ..Default::default()
            })
            .expect("query preview");
        assert_eq!(preview_rows.len(), 1);
        assert_eq!(
            preview_rows[0].translated_title.as_deref(),
            Some("构建极速 Rust 音频流水线")
        );
        assert_eq!(preview_rows[0].translated_text, None);

        // Full query returns translated_text and matches translated_text search.
        let full_rows = db
            .query_feed(&FeedFilter {
                preview_only: false,
                search_query: Some("完整中文转写译文".to_owned()),
                ..Default::default()
            })
            .expect("query full");
        assert_eq!(full_rows.len(), 1);
        assert_eq!(
            full_rows[0].translated_text.as_deref(),
            Some("完整中文转写译文正文")
        );

        // Directory & bookmark trees project and search translated_title.
        let rss_dir = db
            .list_rss_directory("2026-12-21", Some("音频流水线"))
            .expect("rss dir");
        assert_eq!(rss_dir.len(), 1);
        assert_eq!(
            rss_dir[0].translated_title.as_deref(),
            Some("构建极速 Rust 音频流水线")
        );

        let bm_tree = db
            .list_bookmark_tree(Some("智能体记忆"))
            .expect("bm tree");
        assert_eq!(bm_tree.len(), 1);
        assert_eq!(
            bm_tree[0].translated_title.as_deref(),
            Some("关于智能体记忆的长推")
        );
    }

    #[test]
    fn test_list_rss_directory_includes_url_and_quiet_read_preserves_feedback() {
        let db = Database::open_in_memory().expect("db");
        let id = db
            .upsert_feed_item(&NewFeedItem {
                external_id: "rss-quiet-1".to_owned(),
                canonical_url: "https://example.com/post-1".to_owned(),
                title: "Quiet Read Test".to_owned(),
                platform: "rss".to_owned(),
                raw_text: "body".to_owned(),
                feed_date: Some("2026-12-21".to_owned()),
                ..Default::default()
            })
            .expect("insert")
            .item_id()
            .to_owned();

        let rows = db
            .list_rss_directory("2026-12-21", None)
            .expect("list_rss_directory");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].url, "https://example.com/post-1");

        assert!(
            db.mark_feed_item_read_if_unread(&id)
                .expect("first quiet read")
        );
        assert_eq!(
            db.get_feed_item(&id).unwrap().unwrap().read_state,
            "read"
        );
        assert!(
            !db.mark_feed_item_read_if_unread(&id)
                .expect("second quiet read")
        );

        db.update_feed_item_read_state(&id, "agreed")
            .expect("set agreed");
        assert!(
            !db.mark_feed_item_read_if_unread(&id)
                .expect("quiet read after agreed")
        );
        assert_eq!(
            db.get_feed_item(&id).unwrap().unwrap().read_state,
            "agreed"
        );

        let missing = db.mark_feed_item_read_if_unread("missing-id");
        assert!(matches!(missing, Err(CoreError::NotFound(_))));
    }

    #[test]
    fn test_clear_generated_profile_db_preserves_uploaded_and_bookmarks() {
        let db = Database::open_in_memory().expect("db");

        db.upsert_corpus_doc(&NewCorpusDoc {
            id: Some("doc_watched".to_owned()),
            path: "/tmp/watched/a.md".to_owned(),
            sha256: "sha_w".to_owned(),
            format: "markdown".to_owned(),
            origin: "watched_dir".to_owned(),
            title: "Watched Note".to_owned(),
            extracted_text: "watched content".to_owned(),
            word_count: 2,
            ingested_at: None,
            status: Some("active".to_owned()),
        })
        .expect("watched doc");
        db.upsert_corpus_doc(&NewCorpusDoc {
            id: Some("doc_uploaded".to_owned()),
            path: "/tmp/uploads/b.md".to_owned(),
            sha256: "sha_u".to_owned(),
            format: "markdown".to_owned(),
            origin: "uploaded".to_owned(),
            title: "Uploaded Essay".to_owned(),
            extracted_text: "uploaded content".to_owned(),
            word_count: 2,
            ingested_at: None,
            status: Some("active".to_owned()),
        })
        .expect("uploaded doc");

        let bm_id = db
            .upsert_feed_item(&NewFeedItem {
                external_id: "bm-1".to_owned(),
                canonical_url: "https://x.com/u/status/1".to_owned(),
                title: "Saved Tweet".to_owned(),
                platform: "twitter".to_owned(),
                raw_text: "bookmark body".to_owned(),
                is_bookmark: true,
                ..Default::default()
            })
            .expect("bookmark")
            .item_id()
            .to_owned();

        db.record_feedback(&NewFeedbackEvent {
            id: None,
            item_id: bm_id.clone(),
            action: "agreed".to_owned(),
            matched_node: None,
            author_key: None,
            created_at: None,
            wiki_synced: true,
        })
        .expect("feedback");

        db.insert_profile_suggestion(&NewProfileSuggestion {
            id: None,
            kind: "stance".to_owned(),
            payload_json: "{}".to_owned(),
            source_ref: "wiki".to_owned(),
            created_at: None,
        })
        .expect("suggestion");

        db.upsert_job_run(&JobRunRow {
            id: "cs_1".to_owned(),
            job_kind: "cold_start".to_owned(),
            checkpoint_json: None,
            started_at: Utc::now().to_rfc3339(),
            finished_at: None,
            status: "running".to_owned(),
            stats_json: None,
            error_summary: None,
        })
        .expect("cs job");
        db.upsert_job_run(&JobRunRow {
            id: "sync_1".to_owned(),
            job_kind: "daily_sync".to_owned(),
            checkpoint_json: None,
            started_at: Utc::now().to_rfc3339(),
            finished_at: None,
            status: "running".to_owned(),
            stats_json: None,
            error_summary: None,
        })
        .expect("sync job");

        // Cancel running daily_sync jobs first and verify status/error_summary.
        let cancelled = db
            .cancel_running_job_runs_by_kind("daily_sync", "用户手动中断")
            .expect("cancel");
        assert_eq!(cancelled, 1);
        let sync_job = db.get_latest_job_run("daily_sync").unwrap().unwrap();
        assert_eq!(sync_job.status, "cancelled");
        assert_eq!(sync_job.error_summary.as_deref(), Some("用户手动中断"));

        // Clear generated profile DB state.
        let deleted = db.clear_generated_profile_db_state().expect("clear");
        assert_eq!(deleted, 1);

        let docs = db.list_corpus_docs(None).expect("list docs");
        assert_eq!(docs.len(), 1);
        assert_eq!(docs[0].id, "doc_uploaded");
        assert_eq!(docs[0].origin, "uploaded");

        assert!(db.get_feed_item(&bm_id).unwrap().is_some());
        assert!(db.list_profile_suggestions(None).unwrap().is_empty());
        assert!(db.list_job_runs(Some("cold_start"), 10).unwrap().is_empty());
        assert_eq!(db.list_job_runs(Some("daily_sync"), 10).unwrap().len(), 1);
        let events = db.list_feedback_events(Some(&bm_id), 10).unwrap();
        assert_eq!(events.len(), 1);
        assert!(!events[0].wiki_synced);
    }

    #[test]
    fn test_repair_legacy_twitter_titles_and_translated_hard_breaks() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("legacy_tw.db");
        {
            let db = Database::open(&db_path).expect("open db");
            let long_raw = "🧱 DeepSeek-V4 is not just 1M context.\n\n1️⃣ The real problem is cost.\n🔹 more attention compute\n🔹 larger KV cache";
            let item_id = db
                .upsert_feed_item(&NewFeedItem {
                    external_id: "2076653008616825251".to_owned(),
                    canonical_url: "https://x.com/i/status/2076653008616825251".to_owned(),
                    title: long_raw.to_owned(),
                    platform: "twitter".to_owned(),
                    raw_text: long_raw.to_owned(),
                    full_text_fetched: true,
                    ..Default::default()
                })
                .expect("insert")
                .item_id()
                .to_owned();
            db.update_feed_item_translation(
                &item_id,
                long_raw,
                Some("🧱 DeepSeek-V4 不只是 100 万上下文"),
                "1️⃣ 真正的问题是成本。\n🔹 更多的注意力计算\n🔹 更大的 KV Cache",
            )
            .expect("save zh");
        }

        // Re-open database to trigger startup repair_legacy_twitter_formatting
        let reopened = Database::open(&db_path).expect("reopen db");
        let rows = reopened
            .query_feed(&FeedFilter {
                platform: Some("twitter".to_owned()),
                ..Default::default()
            })
            .expect("query twitter");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].title, "🧱 DeepSeek-V4 is not just 1M context.");
        assert!(
            rows[0]
                .translated_text
                .as_deref()
                .unwrap()
                .contains("1️⃣ 真正的问题是成本。  \n🔹 更多的注意力计算  \n🔹 更大的 KV Cache"),
            "got: {:?}",
            rows[0].translated_text
        );
        let keys = reopened.get_active_search_seen_lookup_keys().expect("keys");
        assert!(keys.contains("tw:2076653008616825251"));
    }

    #[test]
    fn test_initial_active_search_flag_migration_and_clear_preservation() {
        // Brand-new empty DB starts with initial 30d window not yet completed.
        let fresh = Database::open_in_memory().expect("fresh db");
        assert!(!fresh.has_completed_initial_active_search().expect("flag"));

        // Mark completed, then clear active search items: flag must persist.
        fresh
            .upsert_feed_item(&NewFeedItem {
                external_id: "hn_1".to_owned(),
                canonical_url: "https://example.com/hn-1".to_owned(),
                title: "Initial search hit".to_owned(),
                platform: "hackernews".to_owned(),
                raw_text: "body".to_owned(),
                ..Default::default()
            })
            .expect("insert hn");
        fresh
            .mark_initial_active_search_completed()
            .expect("mark done");
        assert!(fresh.has_completed_initial_active_search().expect("flag"));
        assert_eq!(fresh.clear_fetched_active_search_items().expect("clear"), 1);
        assert!(
            fresh.has_completed_initial_active_search().expect("flag"),
            "clearing fetched active search items must preserve initial 30d flag"
        );

        // Existing DB with prior active search item (no app_meta row yet) auto-migrates to done.
        let tmp = tempfile::tempdir().expect("tempdir");
        let existing_path = tmp.path().join("existing_items.db");
        {
            let db = Database::open(&existing_path).expect("open existing");
            db.upsert_feed_item(&NewFeedItem {
                external_id: "rd_1".to_owned(),
                canonical_url: "https://reddit.com/r/rust/1".to_owned(),
                title: "Old search item".to_owned(),
                platform: "reddit".to_owned(),
                raw_text: "body".to_owned(),
                ..Default::default()
            })
            .expect("insert");
            db.lock_conn()
                .expect("lock")
                .execute("DELETE FROM app_meta", [])
                .expect("drop meta");
        }
        let reopened = Database::open(&existing_path).expect("reopen");
        assert!(
            reopened
                .has_completed_initial_active_search()
                .expect("migrated flag")
        );

        // Existing DB with only platform_search_usage history also auto-migrates to done.
        let usage_path = tmp.path().join("existing_usage.db");
        {
            let db = Database::open(&usage_path).expect("open usage");
            db.record_platform_search("twitter", "2026-12-20T00", "2026-12-20T00:01:00Z")
                .expect("usage");
            db.lock_conn()
                .expect("lock")
                .execute("DELETE FROM app_meta", [])
                .expect("drop meta");
        }
        let reopened_usage = Database::open(&usage_path).expect("reopen usage");
        assert!(
            reopened_usage
                .has_completed_initial_active_search()
                .expect("migrated usage flag")
        );

        // Existing DB with only RSS/bookmarks stays on initial 30d window.
        let rss_only_path = tmp.path().join("rss_only.db");
        {
            let db = Database::open(&rss_only_path).expect("open rss only");
            db.upsert_feed_item(&NewFeedItem {
                external_id: "rss_1".to_owned(),
                canonical_url: "https://blog.example.com/1".to_owned(),
                title: "RSS item".to_owned(),
                platform: "rss".to_owned(),
                raw_text: "body".to_owned(),
                ..Default::default()
            })
            .expect("insert rss");
            db.upsert_feed_item(&NewFeedItem {
                external_id: "tw_bm".to_owned(),
                canonical_url: "https://x.com/i/status/1".to_owned(),
                title: "Bookmark".to_owned(),
                platform: "twitter".to_owned(),
                raw_text: "body".to_owned(),
                is_bookmark: true,
                ..Default::default()
            })
            .expect("insert bm");
        }
        let reopened_rss = Database::open(&rss_only_path).expect("reopen rss");
        assert!(
            !reopened_rss
                .has_completed_initial_active_search()
                .expect("not completed")
        );
    }

    #[test]
    fn test_prune_expired_unread_active_search_items_retention() {
        let db = Database::open_in_memory().expect("db");
        let now = DateTime::parse_from_rfc3339("2026-12-22T12:00:00Z")
            .expect("now")
            .with_timezone(&Utc);
        let old_ts = (now - chrono::Duration::days(8)).to_rfc3339();
        let fresh_ts = (now - chrono::Duration::days(6)).to_rfc3339();

        let expired_unread_id = db
            .upsert_feed_item(&NewFeedItem {
                external_id: "exp_1".to_owned(),
                canonical_url: "https://example.com/exp-unread".to_owned(),
                title: "Expired unread search".to_owned(),
                platform: "hackernews".to_owned(),
                fetched_at: Some(old_ts.clone()),
                read_state: Some("unread".to_owned()),
                ..Default::default()
            })
            .expect("insert")
            .item_id()
            .to_owned();
        db.upsert_embeddings_batch(
            "blink-multilingual-64M-int8",
            &[(
                format!("feed:{expired_unread_id}"),
                "hash1".to_owned(),
                vec![0.1_f32, 0.2_f32],
            )],
        )
        .expect("embed");

        let expired_read_id = db
            .upsert_feed_item(&NewFeedItem {
                external_id: "exp_read".to_owned(),
                canonical_url: "https://example.com/exp-read".to_owned(),
                title: "Expired read search".to_owned(),
                platform: "reddit".to_owned(),
                fetched_at: Some(old_ts.clone()),
                read_state: Some("read".to_owned()),
                ..Default::default()
            })
            .expect("insert")
            .item_id()
            .to_owned();

        let expired_fb_id = db
            .upsert_feed_item(&NewFeedItem {
                external_id: "exp_fb".to_owned(),
                canonical_url: "https://example.com/exp-fb".to_owned(),
                title: "Expired feedback search".to_owned(),
                platform: "arxiv".to_owned(),
                fetched_at: Some(old_ts.clone()),
                read_state: Some("unread".to_owned()),
                ..Default::default()
            })
            .expect("insert")
            .item_id()
            .to_owned();
        db.record_feedback(&NewFeedbackEvent {
            id: None,
            item_id: expired_fb_id.clone(),
            action: "agreed".to_owned(),
            matched_node: None,
            author_key: None,
            created_at: None,
            wiki_synced: false,
        })
        .expect("feedback");

        let fresh_unread_id = db
            .upsert_feed_item(&NewFeedItem {
                external_id: "fresh_1".to_owned(),
                canonical_url: "https://example.com/fresh-unread".to_owned(),
                title: "Fresh unread search".to_owned(),
                platform: "youtube".to_owned(),
                fetched_at: Some(fresh_ts),
                read_state: Some("unread".to_owned()),
                ..Default::default()
            })
            .expect("insert")
            .item_id()
            .to_owned();

        let old_rss_id = db
            .upsert_feed_item(&NewFeedItem {
                external_id: "rss_old".to_owned(),
                canonical_url: "https://example.com/rss-old".to_owned(),
                title: "Old unread RSS".to_owned(),
                platform: "rss".to_owned(),
                fetched_at: Some(old_ts.clone()),
                read_state: Some("unread".to_owned()),
                ..Default::default()
            })
            .expect("insert")
            .item_id()
            .to_owned();

        let old_bm_id = db
            .upsert_feed_item(&NewFeedItem {
                external_id: "bm_old".to_owned(),
                canonical_url: "https://example.com/bm-old".to_owned(),
                title: "Old unread bookmark".to_owned(),
                platform: "twitter".to_owned(),
                fetched_at: Some(old_ts),
                read_state: Some("unread".to_owned()),
                is_bookmark: true,
                ..Default::default()
            })
            .expect("insert")
            .item_id()
            .to_owned();

        let pruned = db
            .prune_expired_unread_active_search_items(now)
            .expect("prune");
        assert_eq!(pruned, 1);

        assert!(db.get_feed_item(&expired_unread_id).unwrap().is_none());
        assert!(db.get_feed_item(&expired_read_id).unwrap().is_some());
        assert!(db.get_feed_item(&expired_fb_id).unwrap().is_some());
        assert!(db.get_feed_item(&fresh_unread_id).unwrap().is_some());
        assert!(db.get_feed_item(&old_rss_id).unwrap().is_some());
        assert!(db.get_feed_item(&old_bm_id).unwrap().is_some());

        let emb = db
            .get_embeddings_batch(
                "blink-multilingual-64M-int8",
                &[format!("feed:{expired_unread_id}")],
            )
            .expect("get emb");
        assert!(emb.is_empty(), "deleted item embedding must be cleaned up");

        let snapshots = db.list_active_search_dedup_snapshots(10).expect("snapshots");
        let snap_ids: HashSet<String> = snapshots.into_iter().map(|s| s.0).collect();
        assert!(!snap_ids.contains(&expired_unread_id));
        assert!(snap_ids.contains(&expired_read_id));
        assert!(snap_ids.contains(&expired_fb_id));
        assert!(snap_ids.contains(&fresh_unread_id));
        assert!(!snap_ids.contains(&old_rss_id));
        assert!(!snap_ids.contains(&old_bm_id));
    }

    #[test]
    fn test_query_feed_merge_retained_active_search_and_exclude_platform() {
        let db = Database::open_in_memory().expect("db");
        db.upsert_feed_item(&NewFeedItem {
            external_id: "rss_y".to_owned(),
            canonical_url: "https://example.com/rss-y".to_owned(),
            title: "Yesterday RSS".to_owned(),
            platform: "rss".to_owned(),
            feed_date: Some("2026-12-21".to_owned()),
            ..Default::default()
        })
        .expect("insert");
        db.upsert_feed_item(&NewFeedItem {
            external_id: "rss_t".to_owned(),
            canonical_url: "https://example.com/rss-t".to_owned(),
            title: "Today RSS".to_owned(),
            platform: "rss".to_owned(),
            feed_date: Some("2026-12-22".to_owned()),
            ..Default::default()
        })
        .expect("insert");
        db.upsert_feed_item(&NewFeedItem {
            external_id: "hn_y".to_owned(),
            canonical_url: "https://example.com/hn-y".to_owned(),
            title: "Yesterday HN".to_owned(),
            platform: "hackernews".to_owned(),
            feed_date: Some("2026-12-21".to_owned()),
            ..Default::default()
        })
        .expect("insert");
        db.upsert_feed_item(&NewFeedItem {
            external_id: "tw_t".to_owned(),
            canonical_url: "https://example.com/tw-t".to_owned(),
            title: "Today Twitter".to_owned(),
            platform: "twitter".to_owned(),
            feed_date: Some("2026-12-22".to_owned()),
            ..Default::default()
        })
        .expect("insert");

        // Strict date view (merge_retained_active_search = false)
        let strict = db
            .query_feed(&FeedFilter {
                feed_date: Some("2026-12-22".to_owned()),
                ..Default::default()
            })
            .expect("strict query");
        let strict_ids: HashSet<&str> = strict.iter().map(|r| r.external_id.as_str()).collect();
        assert_eq!(strict_ids, HashSet::from(["rss_t", "tw_t"]));

        // Merged view (merge_retained_active_search = true)
        let merged = db
            .query_feed(&FeedFilter {
                feed_date: Some("2026-12-22".to_owned()),
                merge_retained_active_search: true,
                ..Default::default()
            })
            .expect("merged query");
        let merged_ids: HashSet<&str> = merged.iter().map(|r| r.external_id.as_str()).collect();
        assert_eq!(merged_ids, HashSet::from(["rss_t", "hn_y", "tw_t"]));

        // Active-search-only via exclude_platform = "rss"
        let non_rss = db
            .query_feed(&FeedFilter {
                feed_date: Some("2026-12-22".to_owned()),
                merge_retained_active_search: true,
                exclude_platform: Some("rss".to_owned()),
                ..Default::default()
            })
            .expect("exclude rss query");
        let non_rss_ids: HashSet<&str> = non_rss.iter().map(|r| r.external_id.as_str()).collect();
        assert_eq!(non_rss_ids, HashSet::from(["hn_y", "tw_t"]));
    }

    #[test]
    fn test_widget_clicked_isolated_from_read_state_and_pruning_and_em_cleanup() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("widget_clicked.db");
        let now = DateTime::parse_from_rfc3339("2026-12-22T12:00:00Z")
            .expect("now")
            .with_timezone(&Utc);
        let old_ts = (now - chrono::Duration::days(10)).to_rfc3339();

        let (rss_id, search_id) = {
            let db = Database::open(&db_path).expect("open db");
            let rss_id = db
                .upsert_feed_item(&NewFeedItem {
                    external_id: "rss_w".to_owned(),
                    canonical_url: "https://example.com/rss-w".to_owned(),
                    title: "Widget RSS".to_owned(),
                    platform: "rss".to_owned(),
                    feed_date: Some("2026-12-22".to_owned()),
                    read_state: Some("unread".to_owned()),
                    ..Default::default()
                })
                .expect("insert rss")
                .item_id()
                .to_owned();
            let search_id = db
                .upsert_feed_item(&NewFeedItem {
                    external_id: "zh_w".to_owned(),
                    canonical_url: "https://zhihu.com/question/1".to_owned(),
                    title: "Widget Zhihu".to_owned(),
                    author: Some("<em>Ai</em>虎哥".to_owned()),
                    platform: "zhihu".to_owned(),
                    fetched_at: Some(old_ts),
                    feed_date: Some("2026-12-12".to_owned()),
                    read_state: Some("unread".to_owned()),
                    ..Default::default()
                })
                .expect("insert zhihu")
                .item_id()
                .to_owned();
            (rss_id, search_id)
        };

        // Re-open triggers Database::init `<em>` author cleanup.
        let db = Database::open(&db_path).expect("reopen");
        let search_before = db.get_feed_item(&search_id).expect("get").expect("exists");
        assert_eq!(search_before.author.as_deref(), Some("Ai虎哥"));
        assert!(!search_before.widget_clicked);
        assert_eq!(search_before.read_state, "unread");

        assert!(db.mark_feed_item_widget_clicked(&rss_id).expect("click rss"));
        assert!(!db.mark_feed_item_widget_clicked(&rss_id).expect("re-click rss"));
        assert!(db.mark_feed_item_widget_clicked(&search_id).expect("click search"));
        assert!(db.mark_feed_item_widget_clicked("missing_id").is_err());

        let rss_after = db.get_feed_item(&rss_id).expect("get rss").expect("exists");
        assert!(rss_after.widget_clicked);
        assert_eq!(rss_after.read_state, "unread");

        let dir_rows = db.list_rss_directory("2026-12-22", None).expect("dir");
        assert_eq!(dir_rows.len(), 1);
        assert!(dir_rows[0].widget_clicked);
        assert_eq!(dir_rows[0].read_state, "unread");

        // Re-upsert must preserve widget_clicked.
        db.upsert_feed_item(&NewFeedItem {
            external_id: "zh_w".to_owned(),
            canonical_url: "https://zhihu.com/question/1".to_owned(),
            title: "Widget Zhihu".to_owned(),
            platform: "zhihu".to_owned(),
            raw_text: "longer updated body".to_owned(),
            ..Default::default()
        })
        .expect("re-upsert");

        let search_after = db.get_feed_item(&search_id).expect("get").expect("exists");
        assert!(search_after.widget_clicked);
        assert_eq!(search_after.read_state, "unread");

        // Widget-clicked active-search item older than 7d must survive pruning.
        let pruned = db
            .prune_expired_unread_active_search_items(now)
            .expect("prune");
        assert_eq!(pruned, 0);
        assert!(db.get_feed_item(&search_id).expect("get").is_some());
    }

    #[test]
    fn test_deferred_initial_active_search_30d_survives_db_reopen() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db_path = tmp.path().join("deferred.db");
        {
            let db = Database::open(&db_path).expect("open");
            db.defer_initial_active_search_completed()
                .expect("defer flag");
            db.upsert_feed_item(&NewFeedItem {
                external_id: "hn_only_1".to_owned(),
                canonical_url: "https://news.ycombinator.com/item?id=1".to_owned(),
                title: "HN item while Chrome offline".to_owned(),
                platform: "hackernews".to_owned(),
                raw_text: "body".to_owned(),
                ..Default::default()
            })
            .expect("insert hn");
            assert!(!db.has_completed_initial_active_search().expect("still false"));
        }
        let reopened = Database::open(&db_path).expect("reopen");
        assert!(
            !reopened
                .has_completed_initial_active_search()
                .expect("reopened still false"),
            "deferred '0' flag must survive DB reopen migration"
        );
        // Once completed, deferring must not revert '1' back to '0'.
        reopened
            .mark_initial_active_search_completed()
            .expect("mark done");
        reopened
            .defer_initial_active_search_completed()
            .expect("defer after done");
        assert!(
            reopened
                .has_completed_initial_active_search()
                .expect("remains true")
        );
    }

    #[test]
    fn test_interest_inputs_dirty_defaults_true_and_tracks_latest_started_at_across_all_statuses() {
        let db = Database::open_in_memory().expect("db");
        assert!(db.is_interest_inputs_dirty().expect("missing defaults true"));
        db.set_interest_inputs_dirty(false).expect("set false");
        assert!(!db.is_interest_inputs_dirty().expect("is false"));
        db.set_interest_inputs_dirty(true).expect("set true");
        assert!(db.is_interest_inputs_dirty().expect("is true"));

        let statuses = [
            ("r1", "completed", "2026-12-22T01:00:00Z"),
            ("r2", "running", "2026-12-22T02:00:00Z"),
            ("r3", "failed", "2026-12-22T03:00:00Z"),
            ("r4", "cancelled", "2026-12-22T04:00:00Z"),
        ];
        for (id, status, started_at) in statuses {
            db.upsert_job_run(&JobRunRow {
                id: id.to_owned(),
                job_kind: "active_search".to_owned(),
                checkpoint_json: None,
                started_at: started_at.to_owned(),
                finished_at: None,
                status: status.to_owned(),
                stats_json: None,
                error_summary: None,
            })
            .expect("upsert run");
        }
        let latest = db
            .latest_track_run_timestamp("active_search")
            .expect("latest")
            .expect("some timestamp");
        assert_eq!(latest.to_rfc3339(), "2026-12-22T04:00:00+00:00");
        assert_eq!(
            db.fail_running_job_runs_by_kind("active_search", "boom")
                .expect("fail running"),
            1
        );
        let r2 = db
            .list_job_runs(Some("active_search"), 10)
            .expect("list")
            .into_iter()
            .find(|r| r.id == "r2")
            .expect("r2");
        assert_eq!(r2.status, "failed");
        assert_eq!(r2.error_summary.as_deref(), Some("boom"));
        assert!(r2.finished_at.is_some());
    }
}
