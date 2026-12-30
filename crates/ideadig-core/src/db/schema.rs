//! SQLite schema definitions, v1→v2 clean-slate migration, and `app_meta` lifecycle flags.

use std::collections::HashSet;
use std::path::Path;

use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use super::Database;
use crate::error::Result;

/// Current SQLite schema version stored in `PRAGMA user_version`.
pub const TARGET_SCHEMA_VERSION: i32 = 2;

const META_ACTIVE_SEARCH_INITIAL_30D_DONE: &str = "active_search_initial_30d_done";
const META_FILTER_LOGS_CLEANUP_PENDING: &str = "filter_logs_cleanup_pending";
pub const META_INTEREST_INPUTS_DIRTY: &str = "interest_inputs_dirty";

const PRESERVED_BASE_TABLES_DDL: &str = r#"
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

const FEED_ITEMS_V2_DDL: &str = r#"
CREATE TABLE IF NOT EXISTS feed_items (
    id TEXT PRIMARY KEY,
    source_id TEXT,
    external_id TEXT NOT NULL,
    canonical_url TEXT NOT NULL UNIQUE,
    cluster_id TEXT,
    cluster_primary_id TEXT,
    simhash INTEGER,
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
    profile_id TEXT,
    profile_score REAL,
    profile_reason TEXT,
    tags_json TEXT,
    enrichment_blocks_json TEXT,
    summary_one_liner TEXT,
    features_json TEXT,
    quality_score_10 REAL,
    importance_score_10 REAL,
    originality_score_10 REAL,
    info_gain_score_10 REAL,
    quality_10 REAL,
    score_quality REAL,
    score_local_interest REAL,
    score_llm_semantic REAL,
    score_info_gain REAL,
    score_explore REAL,
    score_freshness REAL,
    score_penalty REAL,
    rank_score REAL NOT NULL DEFAULT 0.0,
    is_bookmark INTEGER NOT NULL DEFAULT 0,
    in_pool INTEGER NOT NULL DEFAULT 0,
    read_state TEXT NOT NULL DEFAULT 'unread',
    vote_state TEXT,
    dwell_secs REAL NOT NULL DEFAULT 0.0,
    scroll_progress REAL NOT NULL DEFAULT 0.0,
    exposed_at TEXT,
    clicked_at TEXT,
    effective_read INTEGER NOT NULL DEFAULT 0,
    feed_date TEXT,
    translated_title TEXT,
    translated_text TEXT,
    widget_clicked INTEGER NOT NULL DEFAULT 0,
    matched_node TEXT
);
"#;

const V2_DOMAIN_TABLES_AND_INDEXES_DDL: &str = r#"
CREATE INDEX IF NOT EXISTS idx_feed_items_rank ON feed_items(rank_score DESC, fetched_at DESC);
CREATE INDEX IF NOT EXISTS idx_feed_items_read_state ON feed_items(read_state);
CREATE INDEX IF NOT EXISTS idx_feed_items_bookmark ON feed_items(is_bookmark);
CREATE INDEX IF NOT EXISTS idx_feed_items_node ON feed_items(matched_node);
CREATE INDEX IF NOT EXISTS idx_feed_items_platform_ext ON feed_items(platform, external_id);
CREATE INDEX IF NOT EXISTS idx_feed_items_cluster_primary ON feed_items(cluster_primary_id);
CREATE INDEX IF NOT EXISTS idx_feed_items_date_pool ON feed_items(feed_date, in_pool, is_bookmark);
CREATE INDEX IF NOT EXISTS idx_feed_items_reading_order
    ON feed_items(feed_date, in_pool, is_bookmark,
        CASE WHEN read_state = 'unread' THEN 0 ELSE 1 END, rank_score DESC, fetched_at DESC);
CREATE INDEX IF NOT EXISTS idx_feed_items_unread
    ON feed_items(read_state, in_pool, is_bookmark)
    WHERE read_state = 'unread' AND in_pool = 1 AND is_bookmark = 0;

CREATE TABLE IF NOT EXISTS feedback_item_state (
    item_id TEXT PRIMARY KEY,
    vote_state TEXT,
    bookmarked_in_app INTEGER NOT NULL DEFAULT 0,
    exposed_at TEXT,
    last_exposed_date TEXT,
    clicked_at TEXT,
    widget_clicked INTEGER NOT NULL DEFAULT 0,
    dwell_secs REAL NOT NULL DEFAULT 0.0,
    scroll_progress REAL NOT NULL DEFAULT 0.0,
    effective_read INTEGER NOT NULL DEFAULT 0,
    has_linucb_update INTEGER NOT NULL DEFAULT 0,
    is_effective_interaction INTEGER NOT NULL DEFAULT 0,
    effective_at TEXT,
    updated_at TEXT NOT NULL,
    FOREIGN KEY(item_id) REFERENCES feed_items(id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_feedback_state_effective
    ON feedback_item_state(is_effective_interaction, effective_at);
CREATE INDEX IF NOT EXISTS idx_feedback_state_exposed
    ON feedback_item_state(exposed_at)
    WHERE exposed_at IS NOT NULL AND clicked_at IS NULL AND effective_read = 0 AND vote_state IS NULL;

CREATE TABLE IF NOT EXISTS feedback_events (
    id TEXT PRIMARY KEY,
    item_id TEXT NOT NULL,
    action TEXT NOT NULL,
    note TEXT,
    dwell_secs REAL,
    scroll_progress REAL,
    matched_node TEXT,
    author_key TEXT,
    topics_json TEXT,
    created_at TEXT NOT NULL,
    wiki_synced INTEGER NOT NULL DEFAULT 0,
    FOREIGN KEY(item_id) REFERENCES feed_items(id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_feedback_events_item ON feedback_events(item_id);
CREATE INDEX IF NOT EXISTS idx_feedback_events_created ON feedback_events(created_at DESC);

CREATE TABLE IF NOT EXISTS block_rules (
    id TEXT PRIMARY KEY,
    kind TEXT NOT NULL CHECK(kind IN ('source', 'topic')),
    value TEXT NOT NULL,
    label TEXT,
    created_at TEXT NOT NULL,
    UNIQUE(kind, value)
);

CREATE INDEX IF NOT EXISTS idx_block_rules_kind ON block_rules(kind);

CREATE TABLE IF NOT EXISTS local_model_state (
    id INTEGER PRIMARY KEY CHECK(id = 1),
    dim INTEGER NOT NULL,
    sparse_dim INTEGER NOT NULL,
    rocchio_s_pos BLOB NOT NULL,
    rocchio_s_neg BLOB NOT NULL,
    rocchio_prototype BLOB NOT NULL,
    effective_n INTEGER NOT NULL DEFAULT 0,
    adagrad_weights BLOB NOT NULL,
    adagrad_bias REAL NOT NULL DEFAULT 0.0,
    adagrad_grad_sq BLOB NOT NULL,
    adagrad_bias_grad_sq REAL NOT NULL DEFAULT 0.0,
    linucb_a_inv BLOB NOT NULL,
    topic_penalties_json TEXT NOT NULL DEFAULT '{}',
    last_full_retrain_at TEXT,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS interest_persona_versions (
    version INTEGER PRIMARY KEY AUTOINCREMENT,
    content_md TEXT NOT NULL,
    structured_json TEXT,
    effective_n_baseline INTEGER NOT NULL DEFAULT 0,
    trigger_reason TEXT NOT NULL DEFAULT 'auto',
    is_active INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_persona_active ON interest_persona_versions(is_active);

CREATE TABLE IF NOT EXISTS profile_scoring_rules_versions (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    profile_id TEXT NOT NULL,
    version INTEGER NOT NULL,
    rules_md TEXT NOT NULL,
    effective_n_baseline INTEGER NOT NULL DEFAULT 0,
    trigger_reason TEXT NOT NULL DEFAULT 'auto',
    is_active INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    UNIQUE(profile_id, version)
);

CREATE INDEX IF NOT EXISTS idx_profile_rules_lookup
    ON profile_scoring_rules_versions(profile_id, is_active, version DESC);

CREATE TABLE IF NOT EXISTS recommender_daily_metrics (
    metric_date TEXT PRIMARY KEY,
    pool_size INTEGER NOT NULL DEFAULT 0,
    exposures INTEGER NOT NULL DEFAULT 0,
    clicks INTEGER NOT NULL DEFAULT 0,
    effective_reads INTEGER NOT NULL DEFAULT 0,
    likes INTEGER NOT NULL DEFAULT 0,
    dislikes INTEGER NOT NULL DEFAULT 0,
    not_interested INTEGER NOT NULL DEFAULT 0,
    disagrees INTEGER NOT NULL DEFAULT 0,
    bookmarks INTEGER NOT NULL DEFAULT 0,
    topic_dedup_ratio REAL NOT NULL DEFAULT 0.0,
    avg_pairwise_cosine_distance REAL NOT NULL DEFAULT 0.0,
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

/// Removes legacy `<data_root>/filter-logs/` files created before schema v2.
pub fn clear_legacy_filter_logs(data_root: &Path) -> Result<usize> {
    let root = data_root.join("filter-logs");
    if !root.exists() {
        return Ok(0);
    }
    let mut removed = 0usize;
    let mut stack = vec![root.clone()];
    let mut dirs = Vec::new();
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            if entry.file_type()?.is_dir() {
                stack.push(path.clone());
                dirs.push(path);
            } else {
                std::fs::remove_file(&path)?;
                removed += 1;
            }
        }
    }
    for dir in dirs.into_iter().rev() {
        let _ = std::fs::remove_dir(dir);
    }
    Ok(removed)
}

impl Database {
    /// Returns whether a v1→v2 upgrade left `<data_root>/filter-logs/` pending cleanup,
    /// clearing the flag atomically once read.
    pub fn take_pending_filter_logs_cleanup(&self) -> Result<bool> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;
        let pending: Option<String> = tx
            .query_row(
                "SELECT value FROM app_meta WHERE key = ?1",
                params![META_FILTER_LOGS_CLEANUP_PENDING],
                |row| row.get(0),
            )
            .optional()?;
        let was_pending = matches!(pending.as_deref(), Some("1") | Some("true"));
        if pending.is_some() {
            tx.execute(
                "DELETE FROM app_meta WHERE key = ?1",
                params![META_FILTER_LOGS_CLEANUP_PENDING],
            )?;
        }
        tx.commit()?;
        Ok(was_pending)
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
}

fn table_exists(conn: &Connection, name: &str) -> Result<bool> {
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
        params![name],
        |r| r.get(0),
    )?;
    Ok(exists)
}

fn table_columns(conn: &Connection, table: &str) -> Result<HashSet<String>> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let cols = stmt
        .query_map([], |r| r.get::<_, String>(1))?
        .filter_map(std::result::Result::ok)
        .collect();
    Ok(cols)
}

pub(super) fn migrate_to_v2_clean_slate(conn: &mut Connection) -> Result<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    let had_feed_items = table_exists(&tx, "feed_items")?;
    let had_legacy_data = had_feed_items
        || table_exists(&tx, "entity_weights")?
        || table_exists(&tx, "feedback_events")?
        || table_exists(&tx, "job_runs")?
        || table_exists(&tx, "text_embeddings")?
        || table_exists(&tx, "app_meta")?;

    tx.execute_batch(PRESERVED_BASE_TABLES_DDL)?;

    let source_cols = table_columns(&tx, "sources")?;
    if !source_cols.contains("skip_until") {
        tx.execute("ALTER TABLE sources ADD COLUMN skip_until TEXT", [])?;
    }

    // Clear legacy recommendation state before rebuilding `feed_items` so FK constraints never block.
    tx.execute_batch(
        "DROP TABLE IF EXISTS feedback_events;
         DROP TABLE IF EXISTS entity_weights;",
    )?;
    if table_exists(&tx, "job_runs")? {
        tx.execute("DELETE FROM job_runs", [])?;
    }
    if table_exists(&tx, "text_embeddings")? {
        tx.execute("DELETE FROM text_embeddings", [])?;
    }
    tx.execute("DELETE FROM feed_item_sources WHERE is_bookmark = 0", [])?;
    tx.execute("DELETE FROM app_meta", [])?;

    if had_feed_items {
        tx.execute_batch("ALTER TABLE feed_items RENAME TO feed_items_legacy;")?;
        let old_cols = table_columns(&tx, "feed_items_legacy")?;
        tx.execute_batch(FEED_ITEMS_V2_DDL)?;

        let copy_cols: [(&str, &str); 27] = [
            ("id", "id"),
            ("source_id", "NULL"),
            ("external_id", "''"),
            ("canonical_url", "canonical_url"),
            ("cluster_id", "NULL"),
            ("title", "title"),
            ("author", "NULL"),
            ("platform", "platform"),
            ("published_at", "NULL"),
            ("fetched_at", "fetched_at"),
            ("raw_text", "''"),
            ("full_text_fetched", "0"),
            ("summary_md", "NULL"),
            ("recommend_reason", "NULL"),
            ("methodology_notes_json", "NULL"),
            ("profile_id", "NULL"),
            ("profile_score", "NULL"),
            ("profile_reason", "NULL"),
            ("tags_json", "NULL"),
            ("enrichment_blocks_json", "NULL"),
            ("summary_one_liner", "NULL"),
            ("rank_score", "0.0"),
            ("is_bookmark", "1"),
            ("read_state", "'unread'"),
            ("feed_date", "COALESCE(date(fetched_at, 'localtime'), substr(fetched_at, 1, 10))"),
            ("translated_title", "NULL"),
            ("translated_text", "NULL"),
        ];
        let mut target_names: Vec<&str> = copy_cols.iter().map(|(name, _)| *name).collect();
        target_names.push("in_pool");
        target_names.push("widget_clicked");
        let mut select_exprs: Vec<String> = copy_cols
            .iter()
            .map(|(name, fallback)| {
                if old_cols.contains(*name) {
                    (*name).to_owned()
                } else {
                    (*fallback).to_owned()
                }
            })
            .collect();
        select_exprs.push("0".to_owned());
        select_exprs.push(if old_cols.contains("widget_clicked") {
            "COALESCE(widget_clicked, 0)".to_owned()
        } else {
            "0".to_owned()
        });

        let copy_sql = format!(
            "INSERT INTO feed_items ({}) SELECT {} FROM feed_items_legacy WHERE is_bookmark = 1",
            target_names.join(", "),
            select_exprs.join(", ")
        );
        tx.execute(&copy_sql, [])?;
        tx.execute_batch("DROP TABLE feed_items_legacy;")?;
    } else {
        tx.execute_batch(FEED_ITEMS_V2_DDL)?;
    }

    // Reset RSS conditional request cache and backoff state so the first post-upgrade sync never hits 304 empty pool.
    tx.execute(
        "UPDATE sources
         SET etag = NULL,
             last_modified = NULL,
             last_error = NULL,
             skip_until = NULL
         WHERE kind = 'rss'",
        [],
    )?;

    tx.execute_batch(V2_DOMAIN_TABLES_AND_INDEXES_DDL)?;

    if had_legacy_data {
        tx.execute(
            "INSERT INTO app_meta (key, value, updated_at) VALUES (?1, '1', ?2)",
            params![META_FILTER_LOGS_CLEANUP_PENDING, Utc::now().to_rfc3339()],
        )?;
    }

    tx.execute_batch(&format!("PRAGMA user_version = {TARGET_SCHEMA_VERSION};"))?;
    tx.commit()?;
    Ok(())
}
