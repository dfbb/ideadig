//! Feed item ingestion, translation updates, directory/tree queries, retention, and cleanup.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Local, Utc};
use free_translate::CancellationToken;
use rusqlite::{Connection, OptionalExtension, params, types::Value};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::corpus::escape_like;
use super::{Database, QueueDbWrite};
use crate::error::{CoreError, Result};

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
    pub score_info_gain: Option<f64>,
    pub matched_node: Option<String>,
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
    pub score_info_gain: Option<f64>,
    pub matched_node: Option<String>,
    pub rank_score: f64,
    pub is_bookmark: bool,
    pub read_state: String,
    pub is_recommended: bool,
    pub feed_date: Option<String>,
    pub translated_title: Option<String>,
    pub translated_text: Option<String>,
    pub widget_clicked: bool,
    pub profile_id: Option<String>,
    pub profile_score: Option<f64>,
    pub profile_reason: Option<String>,
    pub tags_json: Option<String>,
    pub enrichment_blocks_json: Option<String>,
    pub summary_one_liner: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct QuotaRow {
    pub profile_id: Option<String>,
    pub matched_node: Option<String>,
    pub tags_json: Option<String>,
    pub source_id: Option<String>,
    pub platform: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HistoryCandidate {
    pub id: String,
    pub title: String,
    pub url: String,
    pub feed_date: String,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RssDirectoryEntryRow {
    pub id: String,
    pub source_id: Option<String>,
    pub source_title: String,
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
    pub rank_score: f64,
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
    #[serde(default)]
    pub exclude_blocked_sources: bool,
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
    pub score_info_gain: Option<f64>,
    pub matched_node: Option<String>,
    pub rank_score: Option<f64>,
    pub profile_id: Option<String>,
    pub profile_score: Option<f64>,
    pub profile_reason: Option<String>,
    pub tags_json: Option<String>,
    pub enrichment_blocks_json: Option<String>,
    pub summary_one_liner: Option<String>,
}


impl Database {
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

    /// Lists recommended non-bookmark items (RSS + active search) on or after `since_date`
    /// for cross-day vector/BM25F deduplication, ordered newest-first.
    /// Returns `(id, platform, author, title, raw_text)` tuples.
    pub fn list_cross_day_dedup_snapshots(
        &self,
        since_date: &str,
        limit: usize,
    ) -> Result<Vec<(String, String, Option<String>, String, String)>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT id, platform, author, title, raw_text
             FROM feed_items
             WHERE is_bookmark = 0 AND in_pool = 1 AND feed_date >= ?1
             ORDER BY fetched_at DESC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![since_date, limit as i64], |row| {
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

    pub(super) fn query_quota_rows(conn: &Connection, feed_date: &str) -> Result<Vec<QuotaRow>> {
        let mut stmt = conn.prepare(
            "SELECT profile_id, matched_node, tags_json, source_id, platform
             FROM feed_items
             WHERE feed_date = ?1 AND in_pool = 1 AND is_bookmark = 0
               AND TRIM(COALESCE(source_id, '')) NOT IN (SELECT source_id FROM blocked_source_ids)",
        )?;
        let rows = stmt.query_map(params![feed_date], |row| {
            Ok(QuotaRow {
                profile_id: row.get(0)?,
                matched_node: row.get(1)?,
                tags_json: row.get(2)?,
                source_id: row.get(3)?,
                platform: row.get(4)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Lists already-recommended non-bookmark rows for `feed_date` to initialize quota counters.
    pub fn list_recommended_quota_rows(&self, feed_date: &str) -> Result<Vec<QuotaRow>> {
        let conn = self.lock_conn()?;
        Self::query_quota_rows(&conn, feed_date)
    }

    /// Lists historical recommended/bookmarked feed items in `[since_date, before_date)` excluding
    /// `exclude_url`, ordered newest-first for `history_search`.
    pub fn list_history_candidates(
        &self,
        before_date: &str,
        since_date: &str,
        exclude_url: &str,
        limit: usize,
    ) -> Result<Vec<HistoryCandidate>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT id, title, canonical_url, feed_date,
                    COALESCE(summary_one_liner, substr(summary_md, 1, 300), substr(raw_text, 1, 300))
             FROM feed_items
             WHERE feed_date < ?1
               AND feed_date >= ?2
               AND canonical_url != ?3
               AND (in_pool = 1 OR is_bookmark = 1)
             ORDER BY feed_date DESC
             LIMIT ?4",
        )?;
        let rows = stmt.query_map(
            params![before_date, since_date, exclude_url, limit as i64],
            |row| {
                Ok(HistoryCandidate {
                    id: row.get(0)?,
                    title: row.get(1)?,
                    url: row.get(2)?,
                    feed_date: row.get::<_, Option<String>>(3)?.unwrap_or_default(),
                    text: row.get::<_, Option<String>>(4)?.unwrap_or_default(),
                })
            },
        )?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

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
                "SELECT id, is_bookmark, in_pool FROM feed_items WHERE canonical_url = ?1",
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
                    "SELECT id, is_bookmark, in_pool, canonical_url
                     FROM feed_items
                     WHERE (platform = ?1 OR platform = ?2) AND external_id = ?3
                     LIMIT 1",
                    params![norm_plat, raw_plat, trimmed_ext],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                )
                .optional()?
                .or(tx
                    .query_row(
                        "SELECT f.id, f.is_bookmark, f.in_pool, f.canonical_url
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
        let is_recommended = if item.is_bookmark {
            false
        } else {
            item.is_recommended.unwrap_or(true)
        };
        let feed_date = item
            .feed_date
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| local_date_from_iso(&fetched_at));

        tx.execute(
            "INSERT INTO feed_items (
                id, source_id, external_id, canonical_url, cluster_id, title, author, platform,
                published_at, fetched_at, raw_text, full_text_fetched, summary_md, recommend_reason,
                methodology_notes_json, score_info_gain, matched_node,
                rank_score, is_bookmark, read_state,
                in_pool, feed_date, translated_title, translated_text
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8,
                ?9, ?10, ?11, ?12, ?13, ?14,
                ?15, ?16, ?17,
                ?18, ?19, ?20,
                ?21, ?22, ?23, ?24
             )
             ON CONFLICT(canonical_url) DO UPDATE SET
                source_id = COALESCE(feed_items.source_id, excluded.source_id),
                is_bookmark = CASE
                    WHEN feed_items.is_bookmark = 1 OR excluded.is_bookmark = 1 THEN 1
                    ELSE 0
                END,
                in_pool = CASE
                    WHEN feed_items.is_bookmark = 1 OR excluded.is_bookmark = 1 THEN 0
                    WHEN feed_items.in_pool = 1 OR excluded.in_pool = 1 THEN 1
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
                matched_node = COALESCE(
                    NULLIF(feed_items.matched_node, 'none'),
                    excluded.matched_node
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
                item.score_info_gain,
                item.matched_node,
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
                    methodology_notes_json, score_info_gain, matched_node,
                    rank_score, is_bookmark, read_state,
                    in_pool, feed_date, translated_title, translated_text
                 ) VALUES (
                    ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8,
                    ?9, ?10, ?11, ?12, ?13, ?14,
                    ?15, ?16, ?17,
                    ?18, ?19, ?20,
                    ?21, ?22, ?23, ?24
                 )
                 ON CONFLICT(canonical_url) DO UPDATE SET
                    source_id = COALESCE(feed_items.source_id, excluded.source_id),
                    in_pool = CASE
                        WHEN feed_items.is_bookmark = 1 OR excluded.is_bookmark = 1 THEN 0
                        WHEN feed_items.in_pool = 1 OR excluded.in_pool = 1 THEN 1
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
                    item.score_info_gain,
                    item.matched_node,
                    item.rank_score,
                    i64::from(item.is_bookmark),
                    read_state,
                    i64::from(is_rec && !item.is_bookmark),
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

    /// Scans an entire translation priority tier for rows that still need Chinese body and/or
    /// title translation, skipping already-Chinese rows, untranscribed YouTube bodies, and
    /// `exclude_ids`, returning lightweight [`crate::translation_queue::QueueEntry`] records.
    pub fn list_untranslated_items(
        &self,
        tier: crate::translation_queue::TranslationTier,
        exclude_ids: &std::collections::HashSet<String>,
    ) -> Result<Vec<crate::translation_queue::QueueEntry>> {
        use crate::translation_queue::{QueueEntry, TranslationTier};

        let (source_predicate, order_by) = match tier {
            TranslationTier::ActiveSearch => (
                "is_bookmark = 0 AND platform != 'rss'",
                "in_pool DESC, CASE WHEN in_pool = 1 THEN rank_score END DESC, fetched_at DESC",
            ),
            TranslationTier::RssPool => (
                "is_bookmark = 0 AND platform = 'rss' AND in_pool = 1",
                "COALESCE(feed_date, '') DESC, rank_score DESC, fetched_at DESC",
            ),
            TranslationTier::Bookmarks => (
                "is_bookmark = 1 AND read_state != 'useless'",
                "fetched_at DESC",
            ),
            TranslationTier::RssRest => (
                "is_bookmark = 0 AND platform = 'rss' AND in_pool = 0",
                "COALESCE(feed_date, '') DESC, fetched_at DESC",
            ),
        };
        let sql = format!(
            "SELECT id, source_id, external_id, canonical_url, cluster_id, title, author, platform,
                    published_at, fetched_at, raw_text, full_text_fetched, summary_md, recommend_reason,
                    methodology_notes_json, NULL, score_info_gain, matched_node,
                    NULL, 0, rank_score, is_bookmark, read_state,
                    in_pool, feed_date, translated_title, translated_text, widget_clicked,
                    profile_id, profile_score, profile_reason, tags_json, enrichment_blocks_json, summary_one_liner
             FROM feed_items
             WHERE {source_predicate}
               AND (
                    (trim(raw_text) != '' AND (translated_text IS NULL OR trim(translated_text) = ''))
                    OR (trim(title) != '' AND (translated_title IS NULL OR trim(translated_title) = ''))
               )
             ORDER BY {order_by}"
        );
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([], map_feed_item_row)?;
        let mut out = Vec::new();
        for row_res in rows {
            let row = row_res?;
            if exclude_ids.contains(&row.id) {
                continue;
            }
            let need = crate::translation::item_translation_need(&row);
            if need.any() {
                out.push(QueueEntry {
                    id: row.id,
                    tier,
                    title: row.title,
                    title_only: !need.needs_body && need.needs_title,
                });
            }
        }
        Ok(out)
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
             ORDER BY in_pool DESC, fetched_at DESC",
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

    /// Persists a single background-translated title after checking `cancel` inside the SQLite
    /// connection lock, avoiding writes after cancellation or overwriting existing titles.
    pub fn update_feed_item_translated_title_with_cancel(
        &self,
        id: &str,
        zh_title: &str,
        cancel: &CancellationToken,
    ) -> Result<QueueDbWrite> {
        let clean = zh_title.trim();
        if clean.is_empty() {
            return Ok(QueueDbWrite::Skipped);
        }
        let conn = self.lock_conn()?;
        if cancel.is_cancelled() {
            return Ok(QueueDbWrite::Cancelled);
        }
        let affected = conn.execute(
            "UPDATE feed_items
             SET translated_title = ?2
             WHERE id = ?1
               AND (translated_title IS NULL OR trim(translated_title) = '')",
            params![id, clean],
        )?;
        Ok(if affected > 0 {
            QueueDbWrite::Written
        } else {
            QueueDbWrite::Skipped
        })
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
        if filter.exclude_blocked_sources {
            clauses.push(
                "TRIM(COALESCE(source_id, '')) NOT IN (SELECT source_id FROM blocked_source_ids)"
                    .to_owned(),
            );
        }
        if let Some(is_bookmark) = filter.is_bookmark {
            clauses.push("is_bookmark = ?".to_owned());
            sql_params.push(Value::Integer(i64::from(is_bookmark)));
        }
        if let Some(is_recommended) = filter.is_recommended {
            if is_recommended && filter.include_non_recommended_active_search {
                clauses.push("(in_pool = 1 OR platform != 'rss')".to_owned());
            } else {
                clauses.push("in_pool = ?".to_owned());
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
            clauses.push("matched_node = ?".to_owned());
            sql_params.push(Value::Text(node_id.clone()));
        }
        if let Some(nodes) = &filter.matched_nodes {
            if nodes.is_empty() {
                clauses.push("1 = 0".to_owned());
            } else {
                let placeholders = vec!["?"; nodes.len()].join(", ");
                clauses.push(format!("matched_node IN ({placeholders})"));
                for node in nodes {
                    sql_params.push(Value::Text(node.clone()));
                }
            }
        }
        if let Some(min_gain) = filter.min_info_gain {
            clauses.push("score_info_gain >= ?".to_owned());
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
                        NULL, score_info_gain, matched_node,
                        NULL, 0, rank_score, is_bookmark, read_state,
                        in_pool, feed_date, translated_title, NULL AS translated_text, widget_clicked,
                        profile_id, profile_score, profile_reason, tags_json, NULL AS enrichment_blocks_json, summary_one_liner
                 FROM feed_items
                 {where_sql}"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(sql_params), map_feed_item_row)?;
            let mut out = Vec::new();
            for item in rows {
                out.push(item?);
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
                Ok(SortStub {
                    id: r.get(0)?,
                    read_state: r.get(1)?,
                    published_at: r.get(2)?,
                    fetched_at: r.get(3)?,
                    effective_rank: r.get(4)?,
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
                    NULL, score_info_gain, matched_node,
                    NULL, 0, rank_score, is_bookmark, read_state,
                    in_pool, feed_date, translated_title, translated_text, widget_clicked,
                    profile_id, profile_score, profile_reason, tags_json, enrichment_blocks_json, summary_one_liner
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
            if let Some(row) = by_id.remove(&stub.id) {
                out.push(row);
            }
        }
        Ok(out)
    }

    pub fn get_feed_item(&self, id: &str) -> Result<Option<FeedItemRow>> {
        let conn = self.lock_conn()?;
        let row = conn
            .query_row(
                "SELECT id, source_id, external_id, canonical_url, cluster_id, title, author, platform,
                        published_at, fetched_at, raw_text, full_text_fetched, summary_md, recommend_reason,
                        methodology_notes_json, NULL, score_info_gain, matched_node,
                        NULL, 0, rank_score, is_bookmark, read_state,
                        in_pool, feed_date, translated_title, translated_text, widget_clicked,
                        profile_id, profile_score, profile_reason, tags_json, enrichment_blocks_json, summary_one_liner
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
                 score_info_gain = COALESCE(?7, score_info_gain),
                 matched_node = COALESCE(?8, matched_node),
                 rank_score = COALESCE(?9, rank_score),
                 profile_id = COALESCE(?10, profile_id),
                 profile_score = COALESCE(?11, profile_score),
                 profile_reason = COALESCE(?12, profile_reason),
                 tags_json = COALESCE(?13, tags_json),
                 enrichment_blocks_json = COALESCE(?14, enrichment_blocks_json),
                 summary_one_liner = COALESCE(?15, summary_one_liner)
             WHERE id = ?1",
            params![
                id,
                update.raw_text,
                update.full_text_fetched.map(i64::from),
                update.summary_md,
                update.recommend_reason,
                update.methodology_notes_json,
                update.score_info_gain,
                update.matched_node,
                update.rank_score,
                update.profile_id,
                update.profile_score,
                update.profile_reason,
                update.tags_json,
                update.enrichment_blocks_json,
                update.summary_one_liner,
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
                    methodology_notes_json, NULL, score_info_gain, matched_node,
                    NULL, 0, rank_score, is_bookmark, read_state,
                    in_pool, feed_date, translated_title, translated_text, widget_clicked,
                    profile_id, profile_score, profile_reason, tags_json, enrichment_blocks_json, summary_one_liner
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

    /// Background queue body write: checks `cancel` inside the SQLite connection lock and writes
    /// only when `raw_text` still matches and `translated_text` is still empty, preserving any
    /// concurrent full translation or translated title.
    pub fn update_feed_item_translation_if_empty_with_cancel(
        &self,
        id: &str,
        expected_raw_text: &str,
        translated_title: Option<&str>,
        translated_text: &str,
        cancel: &CancellationToken,
    ) -> Result<QueueDbWrite> {
        let conn = self.lock_conn()?;
        if cancel.is_cancelled() {
            return Ok(QueueDbWrite::Cancelled);
        }
        let clean_title = translated_title
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let affected = conn.execute(
            "UPDATE feed_items
             SET translated_title = COALESCE(NULLIF(trim(translated_title), ''), ?2),
                 translated_text = ?3
             WHERE id = ?1
               AND raw_text = ?4
               AND (translated_text IS NULL OR trim(translated_text) = '')",
            params![id, clean_title, translated_text, expected_raw_text],
        )?;
        Ok(if affected > 0 {
            QueueDbWrite::Written
        } else {
            QueueDbWrite::Skipped
        })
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
                    f.in_pool,
                    f.translated_title,
                    f.canonical_url,
                    f.widget_clicked,
                    COALESCE(f.rank_score, 0.0)
             FROM feed_items f
             LEFT JOIN sources s ON f.source_id = s.id
             WHERE f.is_bookmark = 0 AND f.platform = 'rss' AND f.feed_date = ?1
               AND TRIM(COALESCE(f.source_id, '')) NOT IN (SELECT source_id FROM blocked_source_ids)";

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
            if let Some(raw_cfg) = cfg_json.as_deref()
                && let Ok(val) = serde_json::from_str::<serde_json::Value>(raw_cfg)
            {
                source_title = val
                    .get("title")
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
                rank_score: row.get::<_, f64>(13).unwrap_or(0.0),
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
        tx.execute("DELETE FROM wiki_ingest_ledger", [])?;
        tx.execute("DELETE FROM text_embeddings WHERE key LIKE 'wiki:%'", [])?;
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
        tx.execute("DELETE FROM wiki_ingest_ledger", [])?;
        tx.execute("DELETE FROM text_embeddings WHERE key LIKE 'wiki:%'", [])?;
        tx.commit()?;
        Ok(deleted_docs)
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
                    methodology_notes_json, NULL, score_info_gain, matched_node,
                    NULL, 0, rank_score, is_bookmark, read_state,
                    in_pool, feed_date, translated_title, translated_text, widget_clicked,
                    profile_id, profile_score, profile_reason, tags_json, enrichment_blocks_json, summary_one_liner
             FROM feed_items
             WHERE fetched_at >= ?1 AND in_pool = 1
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

pub(super) fn local_date_from_iso(iso: &str) -> String {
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
        score_info_gain: row.get(16)?,
        matched_node: row.get(17)?,
        rank_score: row.get(20)?,
        is_bookmark: is_bm != 0,
        read_state: row.get(22)?,
        is_recommended: is_rec != 0,
        feed_date: row.get(24)?,
        translated_title: row.get(25)?,
        translated_text: row.get(26)?,
        widget_clicked: widget_clicked != 0,
        profile_id: row.get(28)?,
        profile_score: row.get(29)?,
        profile_reason: row.get(30)?,
        tags_json: row.get(31)?,
        enrichment_blocks_json: row.get(32)?,
        summary_one_liner: row.get(33)?,
    })
}

pub(super) fn normalize_db_platform(platform: &str) -> String {
    match platform.trim().to_ascii_lowercase().as_str() {
        "x" => "twitter".to_owned(),
        "hn" | "hacker_news" => "hackernews".to_owned(),
        other => other.to_owned(),
    }
}
