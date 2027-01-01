//! Domain storage operations for articles, **入选池** (`in_pool`), clusters, and external bookmarks.

use std::collections::{HashMap, HashSet};

use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params, types::Value};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::corpus::escape_like;
use super::{Database, FeedFilter, QuotaRow, UpsertOutcome, local_date_from_iso, normalize_db_platform};
use crate::error::Result;

const SQLITE_IN_CHUNK_SIZE: usize = 500;

const ARTICLE_SELECT_COLS: &str = "id, source_id, external_id, canonical_url, cluster_id,
    cluster_primary_id, simhash, title, author, platform, published_at, fetched_at, raw_text,
    full_text_fetched, translated_title, translated_text, feed_date, is_bookmark, in_pool,
    widget_clicked, profile_id, profile_score, profile_reason, tags_json, features_json,
    summary_one_liner, quality_score_10, importance_score_10, originality_score_10,
    info_gain_score_10, quality_10, score_quality, score_local_interest, score_llm_semantic,
    score_info_gain, score_explore, score_freshness, score_penalty, rank_score,
    recommend_reason, summary_md, methodology_notes_json, enrichment_blocks_json,
    read_state, vote_state, dwell_secs, scroll_progress, exposed_at, clicked_at, effective_read";

const ARTICLE_SELECT_COLS_FI: &str = "fi.id, fi.source_id, fi.external_id, fi.canonical_url, fi.cluster_id,
    fi.cluster_primary_id, fi.simhash, fi.title, fi.author, fi.platform, fi.published_at, fi.fetched_at, fi.raw_text,
    fi.full_text_fetched, fi.translated_title, fi.translated_text, fi.feed_date, fi.is_bookmark, fi.in_pool,
    fi.widget_clicked, fi.profile_id, fi.profile_score, fi.profile_reason, fi.tags_json, fi.features_json,
    fi.summary_one_liner, fi.quality_score_10, fi.importance_score_10, fi.originality_score_10,
    fi.info_gain_score_10, fi.quality_10, fi.score_quality, fi.score_local_interest, fi.score_llm_semantic,
    fi.score_info_gain, fi.score_explore, fi.score_freshness, fi.score_penalty, fi.rank_score,
    fi.recommend_reason, fi.summary_md, fi.methodology_notes_json, fi.enrichment_blocks_json,
    fi.read_state, fi.vote_state, fi.dwell_secs, fi.scroll_progress, fi.exposed_at, fi.clicked_at, fi.effective_read";

/// Input payload for inserting or merging a v2 article or external bookmark.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NewArticle {
    pub id: Option<String>,
    pub source_id: Option<String>,
    pub external_id: String,
    pub canonical_url: String,
    pub cluster_id: Option<String>,
    pub cluster_primary_id: Option<String>,
    pub simhash: Option<u64>,
    pub title: String,
    pub author: Option<String>,
    pub platform: String,
    pub published_at: Option<String>,
    pub fetched_at: Option<String>,
    pub raw_text: String,
    pub full_text_fetched: bool,
    pub translated_title: Option<String>,
    pub translated_text: Option<String>,
    pub feed_date: Option<String>,
    pub is_bookmark: bool,
    pub in_pool: bool,
    pub read_state: Option<String>,
}

/// Full v2 article record including SimHash, cluster primary link, scores, and feedback terminal state.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ArticleRow {
    pub id: String,
    pub source_id: Option<String>,
    pub external_id: String,
    pub canonical_url: String,
    pub cluster_id: Option<String>,
    pub cluster_primary_id: Option<String>,
    pub simhash: Option<u64>,
    pub title: String,
    pub author: Option<String>,
    pub platform: String,
    pub published_at: Option<String>,
    pub fetched_at: String,
    pub raw_text: String,
    pub full_text_fetched: bool,
    pub translated_title: Option<String>,
    pub translated_text: Option<String>,
    pub feed_date: Option<String>,
    pub is_bookmark: bool,
    pub in_pool: bool,
    pub widget_clicked: bool,
    pub profile_id: Option<String>,
    pub profile_score: Option<f64>,
    pub profile_reason: Option<String>,
    pub tags_json: Option<String>,
    pub features_json: Option<String>,
    pub summary_one_liner: Option<String>,
    pub quality_score_10: Option<f64>,
    pub importance_score_10: Option<f64>,
    pub originality_score_10: Option<f64>,
    pub info_gain_score_10: Option<f64>,
    pub quality_10: Option<f64>,
    pub score_quality: Option<f64>,
    pub score_local_interest: Option<f64>,
    pub score_llm_semantic: Option<f64>,
    pub score_info_gain: Option<f64>,
    pub score_explore: Option<f64>,
    pub score_freshness: Option<f64>,
    pub score_penalty: Option<f64>,
    pub rank_score: f64,
    pub recommend_reason: Option<String>,
    pub summary_md: Option<String>,
    pub methodology_notes_json: Option<String>,
    pub enrichment_blocks_json: Option<String>,
    pub read_state: String,
    pub vote_state: Option<String>,
    pub dwell_secs: f64,
    pub scroll_progress: f64,
    pub exposed_at: Option<String>,
    pub clicked_at: Option<String>,
    pub effective_read: bool,
}

/// Partial update written after single-pass LLM understanding and 0-10 scoring (P25).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ArticleUnderstandingUpdate {
    pub profile_id: Option<String>,
    pub translated_title: Option<String>,
    pub features_json: Option<String>,
    pub tags_json: Option<String>,
    pub quality_score_10: Option<f64>,
    pub importance_score_10: Option<f64>,
    pub originality_score_10: Option<f64>,
    pub info_gain_score_10: Option<f64>,
    pub quality_10: Option<f64>,
}

/// Unified ranking score breakdown written after coarse/LLM rerank (P26).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ArticleRerankUpdate {
    pub score_quality: f64,
    pub score_local_interest: f64,
    pub score_llm_semantic: f64,
    pub score_info_gain: f64,
    pub score_explore: f64,
    pub score_freshness: f64,
    pub score_penalty: f64,
    pub rank_score: f64,
    pub recommend_reason: Option<String>,
}

/// Deep analysis artifacts written strictly for pool members (P06).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ArticleDeepAnalysisUpdate {
    pub summary_md: Option<String>,
    pub summary_one_liner: Option<String>,
    pub enrichment_blocks_json: Option<String>,
    pub methodology_notes_json: Option<String>,
    pub profile_score: Option<f64>,
    pub profile_reason: Option<String>,
}

/// Updated live-rerank scores for an unread pool member:
/// `(id, score_local_interest, score_explore, score_freshness, score_penalty, rank_score)`.
pub type PoolOrderScoreUpdate = (String, f64, f64, f64, f64, f64);

fn map_article_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ArticleRow> {
    let simhash: Option<i64> = row.get(6)?;
    Ok(ArticleRow {
        id: row.get(0)?,
        source_id: row.get(1)?,
        external_id: row.get(2)?,
        canonical_url: row.get(3)?,
        cluster_id: row.get(4)?,
        cluster_primary_id: row.get(5)?,
        simhash: simhash.map(|v| v as u64),
        title: row.get(7)?,
        author: row.get(8)?,
        platform: row.get(9)?,
        published_at: row.get(10)?,
        fetched_at: row.get(11)?,
        raw_text: row.get(12)?,
        full_text_fetched: row.get::<_, i64>(13)? != 0,
        translated_title: row.get(14)?,
        translated_text: row.get(15)?,
        feed_date: row.get(16)?,
        is_bookmark: row.get::<_, i64>(17)? != 0,
        in_pool: row.get::<_, i64>(18)? != 0,
        widget_clicked: row.get::<_, i64>(19)? != 0,
        profile_id: row.get(20)?,
        profile_score: row.get(21)?,
        profile_reason: row.get(22)?,
        tags_json: row.get(23)?,
        features_json: row.get(24)?,
        summary_one_liner: row.get(25)?,
        quality_score_10: row.get(26)?,
        importance_score_10: row.get(27)?,
        originality_score_10: row.get(28)?,
        info_gain_score_10: row.get(29)?,
        quality_10: row.get(30)?,
        score_quality: row.get(31)?,
        score_local_interest: row.get(32)?,
        score_llm_semantic: row.get(33)?,
        score_info_gain: row.get(34)?,
        score_explore: row.get(35)?,
        score_freshness: row.get(36)?,
        score_penalty: row.get(37)?,
        rank_score: row.get(38)?,
        recommend_reason: row.get(39)?,
        summary_md: row.get(40)?,
        methodology_notes_json: row.get(41)?,
        enrichment_blocks_json: row.get(42)?,
        read_state: row.get(43)?,
        vote_state: row.get(44)?,
        dwell_secs: row.get(45)?,
        scroll_progress: row.get(46)?,
        exposed_at: row.get(47)?,
        clicked_at: row.get(48)?,
        effective_read: row.get::<_, i64>(49)? != 0,
    })
}

fn map_article_with_bookmark_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<(ArticleRow, bool)> {
    let article = map_article_row(row)?;
    let bookmarked_in_app = row.get::<_, i64>(50)? != 0;
    Ok((article, bookmarked_in_app))
}

fn is_iso_date_prefix(s: Option<&str>) -> bool {
    let Some(bytes) = s.map(str::as_bytes) else {
        return false;
    };
    bytes.len() >= 10 && bytes[0..4].iter().all(u8::is_ascii_digit) && bytes[4] == b'-'
}

fn upsert_article_in_tx(tx: &Connection, article: &NewArticle) -> Result<UpsertOutcome> {
    let mut existing: Option<(String, i64, i64)> = tx
        .query_row(
            "SELECT id, is_bookmark, in_pool FROM feed_items WHERE canonical_url = ?1",
            params![article.canonical_url],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let mut effective_canonical_url = article.canonical_url.clone();
    let trimmed_ext = article.external_id.trim();
    if existing.is_none() && !trimmed_ext.is_empty() && !article.platform.eq_ignore_ascii_case("rss")
    {
        let norm_plat = normalize_db_platform(&article.platform);
        let raw_plat = article.platform.trim().to_ascii_lowercase();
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
        if let Some((ex_id, ex_bm, ex_pool, ex_canon)) = by_uid {
            existing = Some((ex_id, ex_bm, ex_pool));
            effective_canonical_url = ex_canon;
        }
    }

    let new_id = article
        .id
        .clone()
        .unwrap_or_else(|| format!("item_{}", Uuid::new_v4().simple()));
    let fetched_at = article
        .fetched_at
        .clone()
        .unwrap_or_else(|| Utc::now().to_rfc3339());
    let read_state = article.read_state.as_deref().unwrap_or("unread");
    let effective_in_pool = if article.is_bookmark {
        false
    } else {
        article.in_pool
    };
    let feed_date = article
        .feed_date
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| local_date_from_iso(&fetched_at));

    tx.execute(
        "INSERT INTO feed_items (
            id, source_id, external_id, canonical_url, cluster_id, cluster_primary_id, simhash,
            title, author, platform, published_at, fetched_at, raw_text, full_text_fetched,
            translated_title, translated_text, feed_date, is_bookmark, in_pool, read_state
         ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6, ?7,
            ?8, ?9, ?10, ?11, ?12, ?13, ?14,
            ?15, ?16, ?17, ?18, ?19, ?20
         )
         ON CONFLICT(canonical_url) DO UPDATE SET
            source_id = COALESCE(feed_items.source_id, excluded.source_id),
            cluster_id = COALESCE(feed_items.cluster_id, excluded.cluster_id),
            cluster_primary_id = COALESCE(feed_items.cluster_primary_id, excluded.cluster_primary_id),
            simhash = COALESCE(feed_items.simhash, excluded.simhash),
            author = COALESCE(feed_items.author, excluded.author),
            published_at = COALESCE(feed_items.published_at, excluded.published_at),
            feed_date = COALESCE(feed_items.feed_date, excluded.feed_date),
            is_bookmark = CASE
                WHEN feed_items.is_bookmark = 1 OR excluded.is_bookmark = 1 THEN 1
                ELSE 0
            END,
            in_pool = CASE
                WHEN feed_items.is_bookmark = 1 OR excluded.is_bookmark = 1 THEN 0
                WHEN feed_items.in_pool = 1 OR excluded.in_pool = 1 THEN 1
                ELSE 0
            END,
            read_state = feed_items.read_state,
            translated_title = COALESCE(excluded.translated_title, feed_items.translated_title),
            translated_text = CASE
                WHEN length(excluded.raw_text) > length(feed_items.raw_text)
                     AND excluded.raw_text <> feed_items.raw_text
                THEN excluded.translated_text
                ELSE COALESCE(excluded.translated_text, feed_items.translated_text)
            END,
            raw_text = CASE
                WHEN length(excluded.raw_text) > length(feed_items.raw_text)
                THEN excluded.raw_text
                ELSE feed_items.raw_text
            END,
            full_text_fetched = CASE
                WHEN feed_items.full_text_fetched = 1 OR excluded.full_text_fetched = 1 THEN 1
                ELSE 0
            END",
        params![
            new_id,
            article.source_id,
            article.external_id,
            effective_canonical_url,
            article.cluster_id,
            article.cluster_primary_id,
            article.simhash.map(|v| v as i64),
            article.title,
            article.author,
            article.platform,
            article.published_at,
            fetched_at,
            article.raw_text,
            i64::from(article.full_text_fetched),
            article.translated_title,
            article.translated_text,
            feed_date,
            i64::from(article.is_bookmark),
            i64::from(effective_in_pool),
            read_state,
        ],
    )?;

    let effective_id = existing
        .as_ref()
        .map(|(id, _, _)| id.as_str())
        .unwrap_or(new_id.as_str());
    if !trimmed_ext.is_empty() {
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
                article.platform,
                trimmed_ext,
                effective_id,
                i64::from(article.is_bookmark),
            ],
        )?;
    }

    match existing {
        None => Ok(UpsertOutcome::Inserted(new_id)),
        Some((existing_id, 0, _)) if article.is_bookmark => {
            Ok(UpsertOutcome::BookmarkMerged(existing_id))
        }
        Some((existing_id, _, 0)) if effective_in_pool => Ok(UpsertOutcome::Inserted(existing_id)),
        Some((existing_id, _, _)) => Ok(UpsertOutcome::DuplicateSkipped(existing_id)),
    }
}

impl Database {
    /// Atomically inserts or merges a single v2 article or external bookmark.
    pub fn upsert_article(&self, article: &NewArticle) -> Result<UpsertOutcome> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;
        let outcome = upsert_article_in_tx(&tx, article)?;
        tx.commit()?;
        Ok(outcome)
    }

    /// Atomically inserts or merges a batch of v2 articles in one transaction.
    pub fn upsert_articles_batch(&self, articles: &[NewArticle]) -> Result<Vec<UpsertOutcome>> {
        if articles.is_empty() {
            return Ok(Vec::new());
        }
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;
        let mut outcomes = Vec::with_capacity(articles.len());
        for article in articles {
            outcomes.push(upsert_article_in_tx(&tx, article)?);
        }
        tx.commit()?;
        Ok(outcomes)
    }

    pub fn get_article(&self, id: &str) -> Result<Option<ArticleRow>> {
        let conn = self.lock_conn()?;
        let sql = format!("SELECT {ARTICLE_SELECT_COLS} FROM feed_items WHERE id = ?1");
        conn.query_row(&sql, params![id], map_article_row)
            .optional()
            .map_err(Into::into)
    }

    /// Loads a single full [`ArticleRow`] paired with `feedback_item_state.bookmarked_in_app`.
    pub fn get_article_with_bookmark_state(&self, id: &str) -> Result<Option<(ArticleRow, bool)>> {
        let conn = self.lock_conn()?;
        let sql = format!(
            "SELECT {ARTICLE_SELECT_COLS_FI}, COALESCE(fs.bookmarked_in_app, 0)
             FROM feed_items fi
             LEFT JOIN feedback_item_state fs ON fs.item_id = fi.id
             WHERE fi.id = ?1"
        );
        conn.query_row(&sql, params![id], map_article_with_bookmark_row)
            .optional()
            .map_err(Into::into)
    }

    /// Lists all pool members (`in_pool = 1 AND is_bookmark = 0`) for `feed_date`
    /// paired with `bookmarked_in_app` in a single `LEFT JOIN` query.
    pub fn list_pool_articles_with_bookmark_state(
        &self,
        feed_date: &str,
    ) -> Result<Vec<(ArticleRow, bool)>> {
        let conn = self.lock_conn()?;
        let sql = format!(
            "SELECT {ARTICLE_SELECT_COLS_FI}, COALESCE(fs.bookmarked_in_app, 0)
             FROM feed_items fi
             LEFT JOIN feedback_item_state fs ON fs.item_id = fi.id
             WHERE fi.feed_date = ?1 AND fi.in_pool = 1 AND fi.is_bookmark = 0
               AND TRIM(COALESCE(fi.source_id, '')) NOT IN (SELECT source_id FROM blocked_source_ids)
             ORDER BY CASE WHEN fi.read_state = 'unread' THEN 0 ELSE 1 END ASC,
                      fi.rank_score DESC,
                      fi.fetched_at DESC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![feed_date], map_article_with_bookmark_row)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Queries full [`ArticleRow`] records paired with `bookmarked_in_app` in a single
    /// `LEFT JOIN` SQL statement, sorted with the same semantics as `query_feed`.
    pub fn query_articles_with_bookmark_state(
        &self,
        filter: &FeedFilter,
    ) -> Result<Vec<(ArticleRow, bool)>> {
        let conn = self.lock_conn()?;
        let mut clauses: Vec<String> = Vec::new();
        let mut sql_params: Vec<Value> = Vec::new();

        if let Some(read_state) = &filter.read_state {
            clauses.push("fi.read_state = ?".to_owned());
            sql_params.push(Value::Text(read_state.clone()));
        }
        if filter.exclude_useless {
            clauses.push("fi.read_state != 'useless'".to_owned());
        }
        if filter.exclude_blocked_sources {
            clauses.push(
                "TRIM(COALESCE(fi.source_id, '')) NOT IN (SELECT source_id FROM blocked_source_ids)"
                    .to_owned(),
            );
        }
        if let Some(is_bookmark) = filter.is_bookmark {
            clauses.push("fi.is_bookmark = ?".to_owned());
            sql_params.push(Value::Integer(i64::from(is_bookmark)));
        }
        if let Some(is_recommended) = filter.is_recommended {
            if is_recommended && filter.include_non_recommended_active_search {
                clauses.push("(fi.in_pool = 1 OR fi.platform != 'rss')".to_owned());
            } else {
                clauses.push("fi.in_pool = ?".to_owned());
                sql_params.push(Value::Integer(i64::from(is_recommended)));
            }
        }
        if let Some(feed_date) = &filter.feed_date {
            if filter.merge_retained_active_search {
                clauses.push(
                    "((fi.platform = 'rss' AND fi.feed_date = ?) OR (fi.platform != 'rss' AND fi.feed_date <= ?))"
                        .to_owned(),
                );
                sql_params.push(Value::Text(feed_date.clone()));
                sql_params.push(Value::Text(feed_date.clone()));
            } else {
                clauses.push("fi.feed_date = ?".to_owned());
                sql_params.push(Value::Text(feed_date.clone()));
            }
        }
        if let Some(platform) = &filter.platform {
            clauses.push("fi.platform = ?".to_owned());
            sql_params.push(Value::Text(platform.clone()));
        }
        if let Some(excl) = &filter.exclude_platform {
            clauses.push("fi.platform != ?".to_owned());
            sql_params.push(Value::Text(excl.clone()));
        }
        if let Some(node_id) = &filter.matched_node {
            clauses.push("fi.matched_node = ?".to_owned());
            sql_params.push(Value::Text(node_id.clone()));
        }
        if let Some(nodes) = &filter.matched_nodes {
            if nodes.is_empty() {
                clauses.push("1 = 0".to_owned());
            } else {
                let placeholders = vec!["?"; nodes.len()].join(", ");
                clauses.push(format!("fi.matched_node IN ({placeholders})"));
                for node in nodes {
                    sql_params.push(Value::Text(node.clone()));
                }
            }
        }
        if let Some(min_gain) = filter.min_info_gain {
            clauses.push("fi.score_info_gain >= ?".to_owned());
            sql_params.push(Value::Real(min_gain));
        }
        if let Some(search) = &filter.search_query {
            let trimmed = search.trim();
            if !trimmed.is_empty() {
                let pat = format!("%{}%", escape_like(trimmed));
                clauses.push(
                    "(fi.title LIKE ? ESCAPE '\\' OR COALESCE(fi.translated_title, '') LIKE ? ESCAPE '\\' OR COALESCE(fi.summary_md, '') LIKE ? ESCAPE '\\' OR fi.raw_text LIKE ? ESCAPE '\\' OR COALESCE(fi.translated_text, '') LIKE ? ESCAPE '\\')"
                        .to_owned(),
                );
                for _ in 0..5 {
                    sql_params.push(Value::Text(pat.clone()));
                }
            }
        }

        let where_sql = if clauses.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", clauses.join(" AND "))
        };
        let sql = format!(
            "SELECT {ARTICLE_SELECT_COLS_FI}, COALESCE(fs.bookmarked_in_app, 0)
             FROM feed_items fi
             LEFT JOIN feedback_item_state fs ON fs.item_id = fi.id
             {where_sql}"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(
            rusqlite::params_from_iter(sql_params),
            map_article_with_bookmark_row,
        )?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        out.sort_by(|(a, _), (b, _)| {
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
        let limit = filter.limit.unwrap_or(50);
        let offset = filter.offset.unwrap_or(0);
        Ok(out.into_iter().skip(offset).take(limit).collect())
    }

    /// Lists secondary coverage rows attached to a batch of cluster primary IDs, chunked
    /// safely under SQLite's bind-parameter limit.
    pub fn list_cluster_related_articles_batch(
        &self,
        primary_ids: &[String],
    ) -> Result<HashMap<String, Vec<ArticleRow>>> {
        let mut seen = HashSet::with_capacity(primary_ids.len());
        let unique: Vec<&str> = primary_ids
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty() && seen.insert(*s))
            .collect();
        let mut out: HashMap<String, Vec<ArticleRow>> = HashMap::new();
        if unique.is_empty() {
            return Ok(out);
        }
        let conn = self.lock_conn()?;
        for chunk in unique.chunks(SQLITE_IN_CHUNK_SIZE) {
            let placeholders = vec!["?"; chunk.len()].join(", ");
            let sql = format!(
                "SELECT {ARTICLE_SELECT_COLS}
                 FROM feed_items
                 WHERE cluster_primary_id IN ({placeholders})
                   AND TRIM(COALESCE(source_id, '')) NOT IN (SELECT source_id FROM blocked_source_ids)
                 ORDER BY fetched_at DESC"
            );
            let sql_params: Vec<Value> = chunk.iter().map(|s| Value::Text((*s).to_owned())).collect();
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(sql_params), map_article_row)?;
            for row in rows {
                let article = row?;
                if let Some(pid) = article.cluster_primary_id.clone() {
                    out.entry(pid).or_default().push(article);
                }
            }
        }
        Ok(out)
    }

    /// Lists all pool members (`in_pool = 1 AND is_bookmark = 0`) for `feed_date`,
    /// ordered unread first then authoritative persisted `rank_score DESC, fetched_at DESC`.
    pub fn list_pool_articles(&self, feed_date: &str) -> Result<Vec<ArticleRow>> {
        let conn = self.lock_conn()?;
        let sql = format!(
            "SELECT {ARTICLE_SELECT_COLS}
             FROM feed_items
             WHERE feed_date = ?1 AND in_pool = 1 AND is_bookmark = 0
               AND TRIM(COALESCE(source_id, '')) NOT IN (SELECT source_id FROM blocked_source_ids)
             ORDER BY CASE WHEN read_state = 'unread' THEN 0 ELSE 1 END ASC,
                      rank_score DESC,
                      fetched_at DESC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![feed_date], map_article_row)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Lists secondary coverage rows attached to a cluster primary article ("其他报道").
    pub fn list_cluster_related_articles(&self, primary_id: &str) -> Result<Vec<ArticleRow>> {
        let conn = self.lock_conn()?;
        let sql = format!(
            "SELECT {ARTICLE_SELECT_COLS}
             FROM feed_items
             WHERE cluster_primary_id = ?1
             ORDER BY fetched_at DESC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![primary_id], map_article_row)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn update_article_understanding(
        &self,
        id: &str,
        update: &ArticleUnderstandingUpdate,
    ) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute(
            "UPDATE feed_items
             SET profile_id = COALESCE(?2, profile_id),
                 translated_title = COALESCE(?3, translated_title),
                 features_json = COALESCE(?4, features_json),
                 tags_json = COALESCE(?5, tags_json),
                 quality_score_10 = COALESCE(?6, quality_score_10),
                 importance_score_10 = COALESCE(?7, importance_score_10),
                 originality_score_10 = COALESCE(?8, originality_score_10),
                 info_gain_score_10 = COALESCE(?9, info_gain_score_10),
                 quality_10 = COALESCE(?10, quality_10)
             WHERE id = ?1",
            params![
                id,
                update.profile_id,
                update.translated_title,
                update.features_json,
                update.tags_json,
                update.quality_score_10,
                update.importance_score_10,
                update.originality_score_10,
                update.info_gain_score_10,
                update.quality_10,
            ],
        )?;
        Ok(())
    }

    pub fn update_article_rerank(&self, id: &str, update: &ArticleRerankUpdate) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute(
            "UPDATE feed_items
             SET score_quality = ?2,
                 score_local_interest = ?3,
                 score_llm_semantic = ?4,
                 score_info_gain = ?5,
                 score_explore = ?6,
                 score_freshness = ?7,
                 score_penalty = ?8,
                 rank_score = ?9,
                 recommend_reason = COALESCE(?10, recommend_reason)
             WHERE id = ?1",
            params![
                id,
                update.score_quality,
                update.score_local_interest,
                update.score_llm_semantic,
                update.score_info_gain,
                update.score_explore,
                update.score_freshness,
                update.score_penalty,
                update.rank_score,
                update.recommend_reason,
            ],
        )?;
        Ok(())
    }

    pub fn update_article_deep_analysis(
        &self,
        id: &str,
        update: &ArticleDeepAnalysisUpdate,
    ) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute(
            "UPDATE feed_items
             SET summary_md = COALESCE(?2, summary_md),
                 summary_one_liner = COALESCE(?3, summary_one_liner),
                 enrichment_blocks_json = COALESCE(?4, enrichment_blocks_json),
                 methodology_notes_json = COALESCE(?5, methodology_notes_json),
                 profile_score = COALESCE(?6, profile_score),
                 profile_reason = COALESCE(?7, profile_reason)
             WHERE id = ?1",
            params![
                id,
                update.summary_md,
                update.summary_one_liner,
                update.enrichment_blocks_json,
                update.methodology_notes_json,
                update.profile_score,
                update.profile_reason,
            ],
        )?;
        Ok(())
    }

    /// Atomically reloads today's pool members, invokes `select`, and marks returned non-bookmark
    /// items as `in_pool = 1` inside a single `IMMEDIATE` transaction.
    pub fn commit_daily_pool_selection<F>(&self, feed_date: &str, select: F) -> Result<Vec<String>>
    where
        F: FnOnce(&[QuotaRow]) -> Vec<String>,
    {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let today_rows = Self::query_quota_rows(&tx, feed_date)?;
        let selected_ids = select(&today_rows);
        let mut committed = Vec::new();
        if !selected_ids.is_empty() {
            let mut stmt = tx.prepare(
                "UPDATE feed_items SET in_pool = 1 WHERE id = ?1 AND is_bookmark = 0",
            )?;
            for id in selected_ids {
                if stmt.execute(params![id])? > 0 {
                    committed.push(id);
                }
            }
        }
        tx.commit()?;
        Ok(committed)
    }

    /// Atomically persists live-reranked scores for existing pool members without modifying membership.
    pub fn update_pool_order_scores(&self, updates: &[PoolOrderScoreUpdate]) -> Result<()> {
        if updates.is_empty() {
            return Ok(());
        }
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare(
                "UPDATE feed_items
                 SET score_local_interest = ?2,
                     score_explore = ?3,
                     score_freshness = ?4,
                     score_penalty = ?5,
                     rank_score = ?6
                 WHERE id = ?1 AND in_pool = 1 AND is_bookmark = 0",
            )?;
            for (id, local_i, explore, freshness, penalty, rank) in updates {
                stmt.execute(params![id, local_i, explore, freshness, penalty, rank])?;
            }
        }
        tx.commit()?;
        Ok(())
    }
}
