//! SQLite WAL + FTS5 persistence layer for IdeaDig (`<data_dir>/db/ideadig.db`).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, params, types::Value};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::error::{CoreError, Result};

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
    last_error TEXT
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
    read_state TEXT NOT NULL DEFAULT 'unread'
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

    fn init(conn: Connection) -> Result<Self> {
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 5000;",
        )?;
        conn.execute_batch(MIGRATION_V1)?;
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
                last_error = excluded.last_error",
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

        let existing: Option<(String, i64)> = tx
            .query_row(
                "SELECT id, is_bookmark FROM feed_items WHERE canonical_url = ?1",
                params![item.canonical_url],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;

        let new_id = item
            .id
            .clone()
            .unwrap_or_else(|| format!("item_{}", Uuid::new_v4().simple()));
        let fetched_at = item
            .fetched_at
            .clone()
            .unwrap_or_else(|| Utc::now().to_rfc3339());
        let read_state = item.read_state.as_deref().unwrap_or("unread");

        tx.execute(
            "INSERT INTO feed_items (
                id, source_id, external_id, canonical_url, cluster_id, title, author, platform,
                published_at, fetched_at, raw_text, full_text_fetched, summary_md, recommend_reason,
                methodology_notes_json, jev_relevant, jev_info_gain, jev_matched_node,
                jev_novel_signal, jev_degraded, rank_score, is_bookmark, read_state
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8,
                ?9, ?10, ?11, ?12, ?13, ?14,
                ?15, ?16, ?17, ?18,
                ?19, ?20, ?21, ?22, ?23
             )
             ON CONFLICT(canonical_url) DO UPDATE SET
                is_bookmark = CASE
                    WHEN feed_items.is_bookmark = 1 OR excluded.is_bookmark = 1 THEN 1
                    ELSE 0
                END,
                read_state = feed_items.read_state,
                cluster_id = COALESCE(feed_items.cluster_id, excluded.cluster_id),
                author = COALESCE(feed_items.author, excluded.author),
                published_at = COALESCE(feed_items.published_at, excluded.published_at),
                raw_text = CASE
                    WHEN length(excluded.raw_text) > length(feed_items.raw_text) THEN excluded.raw_text
                    ELSE feed_items.raw_text
                END,
                full_text_fetched = CASE
                    WHEN feed_items.full_text_fetched = 1 OR excluded.full_text_fetched = 1 THEN 1
                    ELSE 0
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
            ],
        )?;

        let effective_id = existing
            .as_ref()
            .map(|(id, _)| id.as_str())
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
            Some((existing_id, 0)) if item.is_bookmark => {
                Ok(UpsertOutcome::BookmarkMerged(existing_id))
            }
            Some((existing_id, _)) => Ok(UpsertOutcome::DuplicateSkipped(existing_id)),
        }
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
        if let Some(platform) = &filter.platform {
            clauses.push("platform = ?".to_owned());
            sql_params.push(Value::Text(platform.clone()));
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
                    "(title LIKE ? ESCAPE '\\' OR COALESCE(summary_md, '') LIKE ? ESCAPE '\\' OR raw_text LIKE ? ESCAPE '\\')"
                        .to_owned(),
                );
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

        let limit = filter.limit.unwrap_or(50) as i64;
        let offset = filter.offset.unwrap_or(0) as i64;
        sql_params.push(Value::Integer(limit));
        sql_params.push(Value::Integer(offset));

        let order_by = if filter.is_bookmark == Some(true) {
            "ORDER BY rank_score DESC, \
             CASE WHEN published_at GLOB '[0-9][0-9][0-9][0-9]-*' THEN 0 ELSE 1 END ASC, \
             CASE WHEN published_at GLOB '[0-9][0-9][0-9][0-9]-*' THEN published_at ELSE fetched_at END DESC, \
             fetched_at DESC"
        } else {
            "ORDER BY rank_score DESC, fetched_at DESC"
        };

        let sql = format!(
            "SELECT id, source_id, external_id, canonical_url, cluster_id, title, author, platform,
                    published_at, fetched_at, raw_text, full_text_fetched, summary_md, recommend_reason,
                    methodology_notes_json, jev_relevant, jev_info_gain, jev_matched_node,
                    jev_novel_signal, jev_degraded, rank_score, is_bookmark, read_state
             FROM feed_items
             {where_sql}
             {order_by}
             LIMIT ? OFFSET ?"
        );

        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(sql_params), map_feed_item_row)?;
        let mut out = Vec::new();
        for item in rows {
            out.push(item?);
        }
        Ok(out)
    }

    pub fn get_feed_item(&self, id: &str) -> Result<Option<FeedItemRow>> {
        let conn = self.lock_conn()?;
        let row = conn
            .query_row(
                "SELECT id, source_id, external_id, canonical_url, cluster_id, title, author, platform,
                        published_at, fetched_at, raw_text, full_text_fetched, summary_md, recommend_reason,
                        methodology_notes_json, jev_relevant, jev_info_gain, jev_matched_node,
                        jev_novel_signal, jev_degraded, rank_score, is_bookmark, read_state
                 FROM feed_items WHERE id = ?1",
                params![id],
                map_feed_item_row,
            )
            .optional()?;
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
            "UPDATE feed_items SET raw_text = ?2, full_text_fetched = 1 WHERE id = ?1",
            params![id, raw_text],
        )?;
        Ok(())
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

    pub fn get_seen_external_ids(
        &self,
        platform: &str,
        is_bookmark_only: bool,
    ) -> Result<HashSet<String>> {
        let conn = self.lock_conn()?;
        let mut seen = HashSet::new();
        if is_bookmark_only {
            let mut stmt = conn.prepare(
                "SELECT external_id FROM feed_items WHERE platform = ?1 AND is_bookmark = 1 AND external_id != ''
                 UNION
                 SELECT external_id FROM feed_item_sources WHERE platform = ?1 AND is_bookmark = 1 AND external_id != ''",
            )?;
            let rows = stmt.query_map(params![platform], |row| row.get::<_, String>(0))?;
            for item in rows {
                seen.insert(item?);
            }
        } else {
            let mut stmt = conn.prepare(
                "SELECT external_id FROM feed_items WHERE platform = ?1 AND external_id != ''
                 UNION
                 SELECT external_id FROM feed_item_sources WHERE platform = ?1 AND external_id != ''",
            )?;
            let rows = stmt.query_map(params![platform], |row| row.get::<_, String>(0))?;
            for item in rows {
                seen.insert(item?);
            }
        }
        Ok(seen)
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
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT id, topic, output_kind, pi_session_id, blueprint_json, draft_md, last_export_path, updated_at
             FROM studio_projects ORDER BY updated_at DESC",
        )?;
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
                 WHERE job_kind = ?1 AND status IN ('running', 'interrupted', 'failed')
                 ORDER BY started_at DESC LIMIT 1",
                params![kind],
                |row| row.get(0),
            )
            .optional()?;
        Ok(id)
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
                    jev_novel_signal, jev_degraded, rank_score, is_bookmark, read_state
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
                    jev_novel_signal, jev_degraded, rank_score, is_bookmark, read_state
             FROM feed_items
             WHERE fetched_at >= ?1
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
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FeedFilter {
    pub read_state: Option<String>,
    pub exclude_useless: bool,
    pub is_bookmark: Option<bool>,
    pub platform: Option<String>,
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

fn map_feed_item_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<FeedItemRow> {
    let full_text: i64 = row.get(11)?;
    let degraded: i64 = row.get(19)?;
    let is_bm: i64 = row.get(21)?;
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
