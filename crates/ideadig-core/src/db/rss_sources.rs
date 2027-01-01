//! Built-in/user RSS tag model, URL identity normalization, 3-layer rule views,
//! query/filter/override APIs, and route update helpers.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use chrono::Utc;
use ideadig_connectors::OpmlFeed;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params, types::Value};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as JsonValue, json};
use sha2::{Digest, Sha256};
use url::Url;
use uuid::Uuid;

use super::{Database, SourceRow, map_source_row};
use crate::config::{RssSourceConfig, encode_rss_source_config};
use crate::content_profile::{ContentProfileCatalog, parse_profile_route};
use crate::error::{CoreError, Result};

/// Tag applied to RSS sources contributed by user OPML uploads or upgraded from v2.
pub const USER_UPLOADED_TAG: &str = "来源/用户上传";
/// Default starter bundle tag enabled on fresh installs.
pub const STARTER_BUNDLE_TAG: &str = "合集/精选入门包";
/// Prefix reserved for user-supplied OPML group/category tags.
pub const CUSTOM_TAG_PREFIX: &str = "自定义/";

const META_BUILTIN_OPML_SHA256: &str = "builtin_opml_sha256";
const MAX_RSS_PAGE_LIMIT: u32 = 200;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum BuiltinSyncOutcome {
    Unchanged,
    Synced {
        inserted: u32,
        updated: u32,
        retained: u32,
        deleted: u32,
    },
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ImportOpmlSummary {
    pub added: u32,
    pub merged: u32,
    pub already_uploaded: u32,
    pub invalid: u32,
    pub auto_allowed: u32,
    pub still_blocked: u32,
    pub silent: u32,
    pub total_sources: u32,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RssDeleteOutcome {
    Deleted,
    Reverted,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RssSourceStatus {
    Enabled,
    Blocked,
    Silent,
}

impl RssSourceStatus {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Enabled => "enabled",
            Self::Blocked => "blocked",
            Self::Silent => "silent",
        }
    }

    pub(super) fn from_db(raw: &str) -> Self {
        match raw {
            "enabled" => Self::Enabled,
            "blocked" => Self::Blocked,
            _ => Self::Silent,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RssSourceReason {
    SingleBlock,
    SingleAllow,
    UploadAllow,
    BlockedTag,
    EnabledTag,
    DefaultSilent,
}

impl RssSourceReason {
    pub(super) fn from_db(raw: &str) -> Self {
        match raw {
            "single_block" => Self::SingleBlock,
            "single_allow" => Self::SingleAllow,
            "upload_allow" => Self::UploadAllow,
            "blocked_tag" => Self::BlockedTag,
            "enabled_tag" => Self::EnabledTag,
            _ => Self::DefaultSilent,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RssTagEffect {
    Neutral,
    Enabled,
    Blocked,
}

impl RssTagEffect {
    fn from_db(raw: Option<&str>) -> Self {
        match raw {
            Some("enabled") => Self::Enabled,
            Some("blocked") => Self::Blocked,
            _ => Self::Neutral,
        }
    }

    fn as_db(self) -> Option<&'static str> {
        match self {
            Self::Neutral => None,
            Self::Enabled => Some("enabled"),
            Self::Blocked => Some("blocked"),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RssOverrideAction {
    Follow,
    Allow,
    Block,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RssTagSummary {
    pub tag: String,
    pub total: u32,
    pub effect: RssTagEffect,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RssOverview {
    pub total: u32,
    pub enabled: u32,
    pub blocked: u32,
    pub silent: u32,
    pub user_uploaded: u32,
    pub tags: Vec<RssTagSummary>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RssSourceFilter {
    pub query: Option<String>,
    pub tags: Vec<String>,
    pub status: Option<RssSourceStatus>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ListRssSourcesQuery {
    pub filter: RssSourceFilter,
    pub offset: u32,
    pub limit: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RssSourceRecord {
    pub id: String,
    pub title: String,
    pub xml_url: String,
    pub tags: Vec<String>,
    pub status: RssSourceStatus,
    pub reason: RssSourceReason,
    pub matched_tags: Vec<String>,
    pub is_builtin: bool,
    pub is_user_uploaded: bool,
    pub profile_route: Option<String>,
    pub last_sync_at: Option<String>,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RssSourcePage {
    pub total: u32,
    pub items: Vec<RssSourceRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RssSourceTarget {
    Ids(Vec<String>),
    Filter {
        filter: RssSourceFilter,
        expected_count: u32,
    },
}

/// Computes the canonical RSS feed identity key (`spec.md` §4.1).
///
/// Fetching always uses the raw `xml_url`; this key is solely for deduplication and merging.
pub fn rss_url_key(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parsed = Url::parse(trimmed).ok()?;
    let scheme = parsed.scheme();
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let host = parsed.host_str()?;
    let port = parsed.port();
    let path = parsed.path().trim_end_matches('/');

    let mut out = String::with_capacity(trimmed.len() + 8);
    out.push_str("https://");
    out.push_str(host);
    if let Some(p) = port {
        out.push(':');
        out.push_str(&p.to_string());
    }
    out.push_str(path);
    if let Some(q) = parsed.query() {
        out.push('?');
        out.push_str(q);
    }
    Some(out)
}

/// Extracts the dimension prefix before the first `/`, falling back to `"其他"`.
pub(super) fn tag_dimension(tag: &str) -> &str {
    tag.split_once('/').map(|(dim, _)| dim).unwrap_or("其他")
}

/// Splits a comma-separated OPML `category` attribute into trimmed, non-empty raw names
/// with leading `/` stripped (caller prepends [`CUSTOM_TAG_PREFIX`]).
pub(super) fn split_custom_categories(raw: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for part in raw.split(',') {
        let cleaned = part.trim().trim_start_matches('/').trim();
        if !cleaned.is_empty() && seen.insert(cleaned.to_owned()) {
            out.push(cleaned.to_owned());
        }
    }
    out
}

/// Returns the user-supplied title when it is non-empty and not equal to `xml_url`
/// (excluding placeholder backfills produced by `parse_opml` / `parse_rss_source_config`).
pub(super) fn non_placeholder_title(raw_title: Option<&str>, xml_url: &str) -> Option<String> {
    let title = raw_title?.trim();
    if title.is_empty() || title == xml_url.trim() {
        return None;
    }
    Some(title.to_owned())
}

pub(super) fn extract_xml_url(map: &Map<String, JsonValue>) -> String {
    map.get("xml_url")
        .or_else(|| map.get("url"))
        .and_then(JsonValue::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_owned()
}

pub(super) fn rss_display_title(config_json: &str) -> String {
    let cfg = crate::config::parse_rss_source_config(config_json);
    let title = cfg.title.trim();
    if !title.is_empty() {
        title.to_owned()
    } else {
        cfg.xml_url.trim().to_owned()
    }
}

fn build_rss_filter_sql(filter: &RssSourceFilter) -> (String, Vec<Value>) {
    let mut clauses = vec!["s.kind = 'rss'".to_owned()];
    let mut sql_params: Vec<Value> = Vec::new();

    if let Some(q) = filter.query.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        clauses.push(
            "(instr(lower(COALESCE(json_extract(s.config_json, '$.title'), '')), lower(?)) > 0 \
              OR instr(lower(COALESCE(json_extract(s.config_json, '$.xml_url'), json_extract(s.config_json, '$.url'), '')), lower(?)) > 0)"
                .to_owned(),
        );
        sql_params.push(Value::Text(q.to_owned()));
        sql_params.push(Value::Text(q.to_owned()));
    }

    if let Some(status) = filter.status {
        clauses.push("st.status = ?".to_owned());
        sql_params.push(Value::Text(status.as_str().to_owned()));
    }

    if !filter.tags.is_empty() {
        let mut by_dim: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
        for tag in &filter.tags {
            let trimmed = tag.trim();
            if !trimmed.is_empty() {
                by_dim.entry(tag_dimension(trimmed)).or_default().insert(trimmed);
            }
        }
        for tags in by_dim.into_values() {
            let placeholders = vec!["?"; tags.len()].join(", ");
            clauses.push(format!(
                "EXISTS (SELECT 1 FROM rss_source_tags t WHERE t.source_id = s.id AND t.tag IN ({placeholders}))"
            ));
            for tag in tags {
                sql_params.push(Value::Text(tag.to_owned()));
            }
        }
    }

    (clauses.join(" AND "), sql_params)
}

fn load_tags_batch_on_conn(
    conn: &Connection,
    source_ids: &[String],
) -> Result<HashMap<String, Vec<String>>> {
    let mut seen = HashSet::with_capacity(source_ids.len());
    let unique: Vec<&str> = source_ids
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty() && seen.insert(*s))
        .collect();
    let mut out: HashMap<String, Vec<String>> = HashMap::new();
    if unique.is_empty() {
        return Ok(out);
    }
    for chunk in unique.chunks(500) {
        let placeholders = vec!["?"; chunk.len()].join(", ");
        let sql = format!(
            "SELECT DISTINCT source_id, tag FROM rss_source_tags \
             WHERE source_id IN ({placeholders}) ORDER BY source_id ASC, tag ASC"
        );
        let sql_params: Vec<Value> = chunk.iter().map(|s| Value::Text((*s).to_owned())).collect();
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(sql_params), |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (sid, tag) = row?;
            out.entry(sid).or_default().push(tag);
        }
    }
    Ok(out)
}

fn load_matched_tags_on_conn(
    conn: &Connection,
    source_ids: &[String],
) -> Result<(HashMap<String, Vec<String>>, HashMap<String, Vec<String>>)> {
    let mut blocked_map: HashMap<String, Vec<String>> = HashMap::new();
    let mut enabled_map: HashMap<String, Vec<String>> = HashMap::new();
    if source_ids.is_empty() {
        return Ok((blocked_map, enabled_map));
    }
    for chunk in source_ids.chunks(500) {
        let placeholders = vec!["?"; chunk.len()].join(", ");
        let sql = format!(
            "SELECT DISTINCT t.source_id, t.tag, r.effect
             FROM rss_source_tags t
             JOIN rss_tag_rules r ON r.tag = t.tag
             WHERE t.source_id IN ({placeholders})
               AND (r.effect = 'enabled'
                    OR (r.effect = 'blocked'
                        AND NOT EXISTS (
                            SELECT 1 FROM rss_allow_overrides a
                            WHERE a.source_id = t.source_id AND a.tag = t.tag
                        )))
             ORDER BY t.source_id ASC, t.tag ASC"
        );
        let sql_params: Vec<Value> = chunk.iter().map(|s| Value::Text(s.clone())).collect();
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(sql_params), |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?;
        for row in rows {
            let (sid, tag, effect) = row?;
            if effect == "blocked" {
                blocked_map.entry(sid).or_default().push(tag);
            } else {
                enabled_map.entry(sid).or_default().push(tag);
            }
        }
    }
    Ok((blocked_map, enabled_map))
}

impl Database {
    /// Returns `(blocked_source_ids, blocked_topics)` in a **single** SQL statement
    /// so `query_view` stays within its O(1) statement budget (`count_50 <= 4`).
    pub fn load_effective_block_sets(&self) -> Result<(HashSet<String>, HashSet<String>)> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT 'source', source_id FROM blocked_source_ids
             UNION ALL
             SELECT kind, value FROM block_rules WHERE kind = 'topic'",
        )?;
        let mut blocked_sources = HashSet::new();
        let mut blocked_topics = HashSet::new();
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        for row in rows {
            let (kind, value) = row?;
            if kind == "source" {
                blocked_sources.insert(value);
            } else {
                blocked_topics.insert(value);
            }
        }
        Ok((blocked_sources, blocked_topics))
    }

    /// Returns all RSS sources whose effective state in `rss_source_state` is `'enabled'`.
    pub fn list_enabled_rss_sources(&self) -> Result<Vec<SourceRow>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT s.id, s.kind, s.platform, s.config_json, s.cursor, s.etag, s.last_modified, s.last_sync_at, s.last_error
             FROM sources s
             JOIN rss_source_state st ON st.source_id = s.id
             WHERE s.kind = 'rss' AND st.status = 'enabled'
             ORDER BY s.platform ASC, s.id ASC",
        )?;
        let rows = stmt.query_map([], map_source_row)?;
        let mut out = Vec::new();
        for item in rows {
            out.push(item?);
        }
        Ok(out)
    }

    /// Returns the number of RSS sources currently in `'enabled'` state.
    pub fn count_enabled_rss_sources(&self) -> Result<u32> {
        let conn = self.lock_conn()?;
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM rss_source_state WHERE status = 'enabled'",
            [],
            |r| r.get(0),
        )?;
        Ok(count.max(0) as u32)
    }

    /// Loads deduplicated scoped tags for a batch of RSS source IDs.
    pub fn list_rss_source_tags_batch(
        &self,
        source_ids: &[String],
    ) -> Result<HashMap<String, Vec<String>>> {
        let conn = self.lock_conn()?;
        load_tags_batch_on_conn(&conn, source_ids)
    }

    /// Removes `$.profile_route` from RSS rows pointing at `profile_id` with a single `UPDATE`.
    pub fn purge_rss_source_route(&self, profile_id: &str) -> Result<usize> {
        let trimmed = profile_id.trim();
        if trimmed.is_empty() {
            return Ok(0);
        }
        let conn = self.lock_conn()?;
        let affected = conn.execute(
            "UPDATE sources
             SET config_json = json_remove(config_json, '$.profile_route')
             WHERE kind = 'rss' AND TRIM(COALESCE(json_extract(config_json, '$.profile_route'), '')) = ?1",
            params![trimmed],
        )?;
        Ok(affected)
    }

    /// Updates only `$.profile_route` using compare-and-swap against `expected_old`.
    pub fn update_rss_source_route_if_unchanged(
        &self,
        id: &str,
        new_route: &str,
        expected_old: Option<&str>,
    ) -> Result<bool> {
        let conn = self.lock_conn()?;
        let affected = conn.execute(
            "UPDATE sources
             SET config_json = json_set(config_json, '$.profile_route', ?2)
             WHERE id = ?1 AND kind = 'rss' AND json_extract(config_json, '$.profile_route') IS ?3",
            params![id, new_route, expected_old],
        )?;
        Ok(affected > 0)
    }

    /// Summarizes effective RSS counts and all selectable/ruled tags (always including `来源/用户上传`).
    pub fn get_rss_overview(&self) -> Result<RssOverview> {
        let conn = self.lock_conn()?;
        let mut enabled = 0u32;
        let mut blocked = 0u32;
        let mut silent = 0u32;
        {
            let mut stmt = conn.prepare(
                "SELECT status, COUNT(*) FROM rss_source_state GROUP BY status",
            )?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
            for row in rows {
                let (status, n) = row?;
                let n = n.max(0) as u32;
                match status.as_str() {
                    "enabled" => enabled = n,
                    "blocked" => blocked = n,
                    _ => silent = n,
                }
            }
        }
        let total = enabled + blocked + silent;

        let user_uploaded: u32 = conn
            .query_row(
                "SELECT COUNT(DISTINCT source_id) FROM rss_source_tags WHERE tag = ?1",
                params![USER_UPLOADED_TAG],
                |r| r.get::<_, i64>(0),
            )?
            .max(0) as u32;

        let mut counts: BTreeMap<String, u32> = BTreeMap::new();
        counts.insert(USER_UPLOADED_TAG.to_owned(), 0);
        {
            let mut stmt = conn.prepare(
                "SELECT tag, COUNT(DISTINCT source_id) FROM rss_source_tags GROUP BY tag",
            )?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
            for row in rows {
                let (tag, n) = row?;
                counts.insert(tag, n.max(0) as u32);
            }
        }

        let mut rules: BTreeMap<String, RssTagEffect> = BTreeMap::new();
        {
            let mut stmt = conn.prepare("SELECT tag, effect FROM rss_tag_rules")?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            for row in rows {
                let (tag, effect_raw) = row?;
                counts.entry(tag.clone()).or_insert(0);
                rules.insert(tag, RssTagEffect::from_db(Some(&effect_raw)));
            }
        }

        let tags = counts
            .into_iter()
            .map(|(tag, tag_total)| {
                let effect = rules.get(&tag).copied().unwrap_or(RssTagEffect::Neutral);
                RssTagSummary {
                    tag,
                    total: tag_total,
                    effect,
                }
            })
            .collect();

        Ok(RssOverview {
            total,
            enabled,
            blocked,
            silent,
            user_uploaded,
            tags,
        })
    }

    /// Queries RSS sources with intra-dimension OR / cross-dimension AND tag filters,
    /// status filtering, case-insensitive title/URL substring search, and stable pagination.
    pub fn list_rss_sources(&self, req: &ListRssSourcesQuery) -> Result<RssSourcePage> {
        let conn = self.lock_conn()?;
        let (where_sql, filter_params) = build_rss_filter_sql(&req.filter);

        let count_sql = format!(
            "SELECT COUNT(*)
             FROM sources s
             JOIN rss_source_state st ON st.source_id = s.id
             WHERE {where_sql}"
        );
        let total: u32 = conn
            .query_row(&count_sql, rusqlite::params_from_iter(filter_params.clone()), |r| {
                r.get::<_, i64>(0)
            })?
            .max(0) as u32;

        let limit = req.limit.min(MAX_RSS_PAGE_LIMIT);
        let mut page_params = filter_params;
        page_params.push(Value::Integer(i64::from(limit)));
        page_params.push(Value::Integer(i64::from(req.offset)));

        let select_sql = format!(
            "SELECT s.id, s.config_json, s.builtin_title, s.last_sync_at, s.last_error,
                    st.status, st.reason
             FROM sources s
             JOIN rss_source_state st ON st.source_id = s.id
             WHERE {where_sql}
             ORDER BY COALESCE(json_extract(s.config_json, '$.title'), '') COLLATE NOCASE ASC, s.id ASC
             LIMIT ? OFFSET ?"
        );

        struct RawRow {
            id: String,
            config_json: String,
            builtin_title: Option<String>,
            last_sync_at: Option<String>,
            last_error: Option<String>,
            status: RssSourceStatus,
            reason: RssSourceReason,
        }

        let mut stmt = conn.prepare(&select_sql)?;
        let raw_rows: Vec<RawRow> = stmt
            .query_map(rusqlite::params_from_iter(page_params), |r| {
                let status_raw: String = r.get(5)?;
                let reason_raw: String = r.get(6)?;
                Ok(RawRow {
                    id: r.get(0)?,
                    config_json: r.get(1)?,
                    builtin_title: r.get(2)?,
                    last_sync_at: r.get(3)?,
                    last_error: r.get(4)?,
                    status: RssSourceStatus::from_db(&status_raw),
                    reason: RssSourceReason::from_db(&reason_raw),
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        let page_ids: Vec<String> = raw_rows.iter().map(|r| r.id.clone()).collect();
        let mut tags_by_id = load_tags_batch_on_conn(&conn, &page_ids)?;
        let (mut blocked_matches, mut enabled_matches) = load_matched_tags_on_conn(&conn, &page_ids)?;

        let items = raw_rows
            .into_iter()
            .map(|r| {
                let parsed = crate::config::parse_rss_source_config(&r.config_json);
                let tags = tags_by_id.remove(&r.id).unwrap_or_default();
                let is_user_uploaded = tags.iter().any(|t| t == USER_UPLOADED_TAG);
                let matched_tags = match r.reason {
                    RssSourceReason::BlockedTag => blocked_matches.remove(&r.id).unwrap_or_default(),
                    RssSourceReason::EnabledTag => enabled_matches.remove(&r.id).unwrap_or_default(),
                    _ => Vec::new(),
                };
                RssSourceRecord {
                    id: r.id,
                    title: parsed.title,
                    xml_url: parsed.xml_url,
                    tags,
                    status: r.status,
                    reason: r.reason,
                    matched_tags,
                    is_builtin: r.builtin_title.is_some(),
                    is_user_uploaded,
                    profile_route: parsed.profile_route,
                    last_sync_at: r.last_sync_at,
                    last_error: r.last_error,
                }
            })
            .collect();

        Ok(RssSourcePage { total, items })
    }

    /// Updates a tag rule inside a single transaction, clearing per-tag upload exemptions
    /// whenever the tag's effect changes (leaving `tag = ''` user overrides untouched).
    pub fn set_rss_tag_rule(&self, tag: &str, effect: RssTagEffect) -> Result<()> {
        let tag = tag.trim();
        if tag.is_empty() {
            return Err(CoreError::InvalidInput("RSS tag cannot be empty".to_owned()));
        }

        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current_raw: Option<String> = tx
            .query_row(
                "SELECT effect FROM rss_tag_rules WHERE tag = ?1",
                params![tag],
                |r| r.get(0),
            )
            .optional()?;
        let current = RssTagEffect::from_db(current_raw.as_deref());
        if current == effect {
            return Ok(());
        }

        if let Some(effect_str) = effect.as_db() {
            let known = tag == USER_UPLOADED_TAG
                || current_raw.is_some()
                || tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM rss_source_tags WHERE tag = ?1)",
                    params![tag],
                    |r| r.get::<_, bool>(0),
                )?;
            if !known {
                return Err(CoreError::InvalidInput(format!("unknown RSS tag: {tag}")));
            }
            tx.execute(
                "INSERT INTO rss_tag_rules (tag, effect) VALUES (?1, ?2)
                 ON CONFLICT(tag) DO UPDATE SET effect = excluded.effect",
                params![tag, effect_str],
            )?;
        } else {
            tx.execute("DELETE FROM rss_tag_rules WHERE tag = ?1", params![tag])?;
        }

        // Clear upload exemptions tied to this specific tag (`tag = ''` is unaffected).
        tx.execute(
            "DELETE FROM rss_allow_overrides WHERE tag = ?1",
            params![tag],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Applies single-source override rules (`spec.md` §4.4) by explicit IDs or by filter
    /// (with atomic `expected_count` guard inside the write transaction).
    pub fn set_rss_source_override(
        &self,
        target: &RssSourceTarget,
        action: RssOverrideAction,
    ) -> Result<u32> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let targets: Vec<(String, String)> = match target {
            RssSourceTarget::Ids(ids) => {
                let mut seen = HashSet::with_capacity(ids.len());
                let unique: Vec<&str> = ids
                    .iter()
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty() && seen.insert(*s))
                    .collect();
                if unique.is_empty() {
                    return Ok(0);
                }
                let mut found: HashMap<String, String> = HashMap::new();
                for chunk in unique.chunks(500) {
                    let placeholders = vec!["?"; chunk.len()].join(", ");
                    let sql = format!(
                        "SELECT id, config_json FROM sources WHERE kind = 'rss' AND id IN ({placeholders})"
                    );
                    let sql_params: Vec<Value> =
                        chunk.iter().map(|s| Value::Text((*s).to_owned())).collect();
                    let mut stmt = tx.prepare(&sql)?;
                    let rows = stmt.query_map(rusqlite::params_from_iter(sql_params), |r| {
                        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                    })?;
                    for row in rows {
                        let (id, cfg_json) = row?;
                        found.insert(id, rss_display_title(&cfg_json));
                    }
                }
                let mut out = Vec::with_capacity(unique.len());
                for id in unique {
                    let title = found
                        .remove(id)
                        .ok_or_else(|| CoreError::NotFound(format!("rss source {id}")))?;
                    out.push((id.to_owned(), title));
                }
                out
            }
            RssSourceTarget::Filter {
                filter,
                expected_count,
            } => {
                let (where_sql, sql_params) = build_rss_filter_sql(filter);
                let sql = format!(
                    "SELECT s.id, s.config_json
                     FROM sources s
                     JOIN rss_source_state st ON st.source_id = s.id
                     WHERE {where_sql}"
                );
                let mut stmt = tx.prepare(&sql)?;
                let matched: Vec<(String, String)> = stmt
                    .query_map(rusqlite::params_from_iter(sql_params), |r| {
                        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                    })?
                    .map(|res| res.map(|(id, cfg)| (id, rss_display_title(&cfg))))
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                if matched.len() != *expected_count as usize {
                    return Err(CoreError::InvalidInput(format!(
                        "RSS bulk selection changed: expected {expected_count} matching sources, found {}",
                        matched.len()
                    )));
                }
                matched
            }
        };

        let now = Utc::now().to_rfc3339();
        for (id, title) in &targets {
            match action {
                RssOverrideAction::Block => {
                    let rule_id = format!("br_{}", Uuid::new_v4().simple());
                    let label = (!title.trim().is_empty()).then_some(title.as_str());
                    tx.execute(
                        "INSERT OR IGNORE INTO block_rules (id, kind, value, label, created_at)
                         VALUES (?1, 'source', ?2, ?3, ?4)",
                        params![rule_id, id, label, now],
                    )?;
                }
                RssOverrideAction::Allow => {
                    tx.execute(
                        "DELETE FROM block_rules WHERE kind = 'source' AND value = ?1",
                        params![id],
                    )?;
                    tx.execute(
                        "INSERT OR IGNORE INTO rss_allow_overrides (source_id, tag)
                         VALUES (?1, '')",
                        params![id],
                    )?;
                }
                RssOverrideAction::Follow => {
                    tx.execute(
                        "DELETE FROM block_rules WHERE kind = 'source' AND value = ?1",
                        params![id],
                    )?;
                    tx.execute(
                        "DELETE FROM rss_allow_overrides WHERE source_id = ?1",
                        params![id],
                    )?;
                }
            }
        }
        tx.commit()?;
        Ok(targets.len() as u32)
    }

    /// Validates and updates only `$.profile_route` for a single RSS source.
    pub fn set_rss_source_route(
        &self,
        id: &str,
        profile_route: Option<&str>,
        catalog: &ContentProfileCatalog,
    ) -> Result<()> {
        let normalized = profile_route.map(str::trim).filter(|s| !s.is_empty());
        catalog.validate_route(normalized)?;
        let conn = self.lock_conn()?;
        let affected = if let Some(route) = normalized {
            conn.execute(
                "UPDATE sources
                 SET config_json = json_set(config_json, '$.profile_route', ?2)
                 WHERE id = ?1 AND kind = 'rss'",
                params![id, route],
            )?
        } else {
            conn.execute(
                "UPDATE sources
                 SET config_json = json_remove(config_json, '$.profile_route')
                 WHERE id = ?1 AND kind = 'rss'",
                params![id],
            )?
        };
        if affected == 0 {
            return Err(CoreError::NotFound(format!("rss source {id}")));
        }
        Ok(())
    }

    /// Incrementally synchronizes the bundled built-in OPML (`spec.md` §5) keyed by SHA-256.
    pub fn sync_builtin_opml(&self, xml: &str) -> Result<BuiltinSyncOutcome> {
        let mut hasher = Sha256::new();
        hasher.update(xml.as_bytes());
        let hash = hex::encode(hasher.finalize());

        {
            let conn = self.lock_conn()?;
            let existing_hash: Option<String> = conn
                .query_row(
                    "SELECT value FROM app_meta WHERE key = ?1",
                    params![META_BUILTIN_OPML_SHA256],
                    |r| r.get(0),
                )
                .optional()?;
            if existing_hash.as_deref() == Some(hash.as_str()) {
                return Ok(BuiltinSyncOutcome::Unchanged);
            }
        }

        let parsed_feeds = ideadig_connectors::parse_opml(xml)
            .map_err(|err| CoreError::InvalidInput(format!("failed to parse built-in OPML: {err}")))?;

        struct BuiltinEntry {
            title: String,
            xml_url: String,
            html_url: Option<String>,
            tags: BTreeSet<String>,
        }

        let mut dedup_order: Vec<String> = Vec::new();
        let mut incoming: HashMap<String, BuiltinEntry> = HashMap::new();
        for feed in parsed_feeds {
            let xml_url = feed.xml_url.trim().to_owned();
            let Some(url_key) = rss_url_key(&xml_url) else {
                continue;
            };
            let title = {
                let t = feed.title.trim();
                if t.is_empty() {
                    xml_url.clone()
                } else {
                    t.to_owned()
                }
            };
            let html_url = feed
                .html_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let tags: Vec<String> = feed
                .category
                .as_deref()
                .map(|raw| {
                    raw.split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();

            if let Some(entry) = incoming.get_mut(&url_key) {
                if entry.html_url.is_none() && html_url.is_some() {
                    entry.html_url = html_url;
                }
                entry.tags.extend(tags);
            } else {
                dedup_order.push(url_key.clone());
                incoming.insert(
                    url_key,
                    BuiltinEntry {
                        title,
                        xml_url,
                        html_url,
                        tags: tags.into_iter().collect(),
                    },
                );
            }
        }

        if incoming.is_empty() {
            return Err(CoreError::InvalidInput(
                "built-in OPML contains zero valid RSS feeds".to_owned(),
            ));
        }

        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let stored_hash: Option<String> = tx
            .query_row(
                "SELECT value FROM app_meta WHERE key = ?1",
                params![META_BUILTIN_OPML_SHA256],
                |r| r.get(0),
            )
            .optional()?;
        if stored_hash.as_deref() == Some(hash.as_str()) {
            return Ok(BuiltinSyncOutcome::Unchanged);
        }

        struct ExistingRow {
            id: String,
            config_json: String,
            builtin_title: Option<String>,
            user_title_set: bool,
        }

        let mut existing_by_key: HashMap<String, ExistingRow> = HashMap::new();
        {
            let mut stmt = tx.prepare(
                "SELECT id, url_key, config_json, builtin_title, user_title_set
                 FROM sources WHERE kind = 'rss' AND url_key IS NOT NULL",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, i64>(4)? != 0,
                ))
            })?;
            for row in rows {
                let (id, key, config_json, builtin_title, user_title_set) = row?;
                existing_by_key.insert(
                    key,
                    ExistingRow {
                        id,
                        config_json,
                        builtin_title,
                        user_title_set,
                    },
                );
            }
        }

        let mut seen_ids: HashSet<String> = HashSet::with_capacity(dedup_order.len());
        let mut inserted = 0u32;
        let mut updated = 0u32;
        let mut retained = 0u32;
        let mut deleted = 0u32;

        for url_key in dedup_order {
            let entry = incoming.remove(&url_key).expect("present in incoming map");
            if let Some(existing) = existing_by_key.get(&url_key) {
                seen_ids.insert(existing.id.clone());
                tx.execute(
                    "DELETE FROM rss_source_tags WHERE source_id = ?1 AND origin = 'builtin'",
                    params![existing.id],
                )?;
                for tag in &entry.tags {
                    tx.execute(
                        "INSERT OR IGNORE INTO rss_source_tags (source_id, tag, origin)
                         VALUES (?1, ?2, 'builtin')",
                        params![existing.id, tag],
                    )?;
                }

                let mut cfg_map = serde_json::from_str::<JsonValue>(&existing.config_json)
                    .ok()
                    .and_then(|v| v.as_object().cloned())
                    .unwrap_or_default();
                cfg_map.insert("xml_url".to_owned(), json!(entry.xml_url));
                if let Some(ref html_url) = entry.html_url {
                    cfg_map.insert("html_url".to_owned(), json!(html_url));
                }
                if !existing.user_title_set {
                    cfg_map.insert("title".to_owned(), json!(entry.title));
                }
                let updated_json = JsonValue::Object(cfg_map).to_string();
                tx.execute(
                    "UPDATE sources SET config_json = ?2, builtin_title = ?3 WHERE id = ?1",
                    params![existing.id, updated_json, entry.title],
                )?;
                updated += 1;
            } else {
                let id = format!("rss_{}", Uuid::new_v4().simple());
                let cfg_json = encode_rss_source_config(&RssSourceConfig {
                    title: entry.title.clone(),
                    xml_url: entry.xml_url,
                    html_url: entry.html_url,
                    profile_route: None,
                });
                tx.execute(
                    "INSERT INTO sources (id, kind, platform, config_json, url_key, builtin_title, user_title_set)
                     VALUES (?1, 'rss', 'rss', ?2, ?3, ?4, 0)",
                    params![id, cfg_json, url_key, entry.title],
                )?;
                for tag in &entry.tags {
                    tx.execute(
                        "INSERT OR IGNORE INTO rss_source_tags (source_id, tag, origin)
                         VALUES (?1, ?2, 'builtin')",
                        params![id, tag],
                    )?;
                }
                seen_ids.insert(id);
                inserted += 1;
            }
        }

        for existing in existing_by_key.values() {
            if existing.builtin_title.is_none() || seen_ids.contains(&existing.id) {
                continue;
            }
            let has_route = serde_json::from_str::<JsonValue>(&existing.config_json)
                .ok()
                .and_then(|v| v.as_object().and_then(parse_route_from_map))
                .is_some();
            let keep: bool = has_route
                || tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM feed_items WHERE source_id = ?1)
                         OR EXISTS(SELECT 1 FROM rss_source_tags WHERE source_id = ?1 AND tag = ?2)
                         OR EXISTS(SELECT 1 FROM block_rules WHERE kind = 'source' AND value = ?1)
                         OR EXISTS(SELECT 1 FROM rss_allow_overrides WHERE source_id = ?1)",
                    params![existing.id, USER_UPLOADED_TAG],
                    |r| r.get(0),
                )?;
            if keep {
                tx.execute(
                    "UPDATE sources SET builtin_title = NULL WHERE id = ?1",
                    params![existing.id],
                )?;
                retained += 1;
            } else {
                tx.execute("DELETE FROM sources WHERE id = ?1", params![existing.id])?;
                deleted += 1;
            }
        }

        tx.execute(
            "INSERT INTO app_meta (key, value, updated_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(key) DO UPDATE SET
                value = excluded.value,
                updated_at = excluded.updated_at",
            params![META_BUILTIN_OPML_SHA256, hash, Utc::now().to_rfc3339()],
        )?;
        tx.commit()?;
        Ok(BuiltinSyncOutcome::Synced {
            inserted,
            updated,
            retained,
            deleted,
        })
    }

    /// Imports user OPML feeds in a single transaction, merging by `rss_url_key`,
    /// prefixing custom categories with `自定义/`, and creating per-tag anti-silent-swallow
    /// exemptions only for newly added or merged sources (`spec.md` §6.1–§6.3).
    pub fn import_user_opml(&self, feeds: &[OpmlFeed]) -> Result<ImportOpmlSummary> {
        struct UploadEntry {
            xml_url: String,
            html_url: Option<String>,
            real_title: Option<String>,
            custom_tags: BTreeSet<String>,
        }

        let mut invalid = 0u32;
        let mut order: Vec<String> = Vec::new();
        let mut dedup: HashMap<String, UploadEntry> = HashMap::new();
        for feed in feeds {
            let xml_url = feed.xml_url.trim().to_owned();
            let Some(url_key) = rss_url_key(&xml_url) else {
                invalid += 1;
                continue;
            };
            let real_title = non_placeholder_title(Some(&feed.title), &xml_url);
            let html_url = feed
                .html_url
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let custom_tags: Vec<String> = feed
                .category
                .as_deref()
                .map(split_custom_categories)
                .unwrap_or_default()
                .into_iter()
                .map(|c| format!("{CUSTOM_TAG_PREFIX}{c}"))
                .collect();

            if let Some(existing) = dedup.get_mut(&url_key) {
                if existing.real_title.is_none() && real_title.is_some() {
                    existing.real_title = real_title;
                }
                if existing.html_url.is_none() && html_url.is_some() {
                    existing.html_url = html_url;
                }
                existing.custom_tags.extend(custom_tags);
            } else {
                order.push(url_key.clone());
                dedup.insert(
                    url_key,
                    UploadEntry {
                        xml_url,
                        html_url,
                        real_title,
                        custom_tags: custom_tags.into_iter().collect(),
                    },
                );
            }
        }

        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let mut existing_by_key: HashMap<String, (String, String)> = HashMap::new();
        for chunk in order.chunks(500) {
            let placeholders = vec!["?"; chunk.len()].join(", ");
            let sql = format!(
                "SELECT id, url_key, config_json FROM sources
                 WHERE kind = 'rss' AND url_key IN ({placeholders})"
            );
            let sql_params: Vec<Value> = chunk.iter().cloned().map(Value::Text).collect();
            let mut stmt = tx.prepare(&sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(sql_params), |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?;
            for row in rows {
                let (id, key, cfg_json) = row?;
                existing_by_key.insert(key, (id, cfg_json));
            }
        }

        let mut added = 0u32;
        let mut merged = 0u32;
        let mut already_uploaded = 0u32;
        let mut newly_user_ids: Vec<String> = Vec::new();
        let mut all_valid_ids: Vec<String> = Vec::with_capacity(order.len());

        for url_key in order {
            let entry = dedup.remove(&url_key).expect("entry present");
            if let Some((source_id, cfg_raw)) = existing_by_key.remove(&url_key) {
                let had_user_tag: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM rss_source_tags WHERE source_id = ?1 AND tag = ?2)",
                    params![source_id, USER_UPLOADED_TAG],
                    |r| r.get(0),
                )?;

                let mut cfg_map = serde_json::from_str::<JsonValue>(&cfg_raw)
                    .ok()
                    .and_then(|v| v.as_object().cloned())
                    .unwrap_or_default();
                let mut changed_cfg = false;
                let mut set_user_title = false;
                if let Some(ref title) = entry.real_title {
                    cfg_map.insert("title".to_owned(), json!(title));
                    changed_cfg = true;
                    set_user_title = true;
                }
                if !cfg_map.contains_key("html_url")
                    && let Some(ref html_url) = entry.html_url
                {
                    cfg_map.insert("html_url".to_owned(), json!(html_url));
                    changed_cfg = true;
                }
                if changed_cfg {
                    let updated_json = JsonValue::Object(cfg_map).to_string();
                    if set_user_title {
                        tx.execute(
                            "UPDATE sources SET config_json = ?2, user_title_set = 1 WHERE id = ?1",
                            params![source_id, updated_json],
                        )?;
                    } else {
                        tx.execute(
                            "UPDATE sources SET config_json = ?2 WHERE id = ?1",
                            params![source_id, updated_json],
                        )?;
                    }
                }

                tx.execute(
                    "INSERT OR IGNORE INTO rss_source_tags (source_id, tag, origin)
                     VALUES (?1, ?2, 'user')",
                    params![source_id, USER_UPLOADED_TAG],
                )?;
                for tag in &entry.custom_tags {
                    tx.execute(
                        "INSERT OR IGNORE INTO rss_source_tags (source_id, tag, origin)
                         VALUES (?1, ?2, 'user')",
                        params![source_id, tag],
                    )?;
                }

                if had_user_tag {
                    already_uploaded += 1;
                } else {
                    merged += 1;
                    newly_user_ids.push(source_id.clone());
                }
                all_valid_ids.push(source_id);
            } else {
                let id = format!("rss_{}", Uuid::new_v4().simple());
                let user_title_set = entry.real_title.is_some();
                let display_title = entry
                    .real_title
                    .unwrap_or_else(|| entry.xml_url.clone());
                let cfg_json = encode_rss_source_config(&RssSourceConfig {
                    title: display_title,
                    xml_url: entry.xml_url,
                    html_url: entry.html_url,
                    profile_route: None,
                });
                tx.execute(
                    "INSERT INTO sources (id, kind, platform, config_json, url_key, builtin_title, user_title_set)
                     VALUES (?1, 'rss', 'rss', ?2, ?3, NULL, ?4)",
                    params![id, cfg_json, url_key, i64::from(user_title_set)],
                )?;
                tx.execute(
                    "INSERT OR IGNORE INTO rss_source_tags (source_id, tag, origin)
                     VALUES (?1, ?2, 'user')",
                    params![id, USER_UPLOADED_TAG],
                )?;
                for tag in &entry.custom_tags {
                    tx.execute(
                        "INSERT OR IGNORE INTO rss_source_tags (source_id, tag, origin)
                         VALUES (?1, ?2, 'user')",
                        params![id, tag],
                    )?;
                }
                added += 1;
                newly_user_ids.push(id.clone());
                all_valid_ids.push(id);
            }
        }

        // Anti-silent-swallow exemptions apply only to newly added/merged sources.
        for sid in &newly_user_ids {
            tx.execute(
                "INSERT OR IGNORE INTO rss_allow_overrides (source_id, tag)
                 SELECT t.source_id, t.tag
                 FROM rss_source_tags t
                 JOIN rss_tag_rules r ON r.tag = t.tag
                 WHERE t.source_id = ?1 AND r.effect = 'blocked'",
                params![sid],
            )?;
        }

        let mut auto_allowed = 0u32;
        let mut still_blocked = 0u32;
        let mut silent = 0u32;
        for chunk in all_valid_ids.chunks(500) {
            let placeholders = vec!["?"; chunk.len()].join(", ");
            let sql = format!(
                "SELECT status, reason FROM rss_source_state WHERE source_id IN ({placeholders})"
            );
            let sql_params: Vec<Value> = chunk.iter().cloned().map(Value::Text).collect();
            let mut stmt = tx.prepare(&sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(sql_params), |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?;
            for row in rows {
                let (status, reason) = row?;
                if reason == "upload_allow" {
                    auto_allowed += 1;
                }
                if status == "blocked" {
                    still_blocked += 1;
                } else if status == "silent" {
                    silent += 1;
                }
            }
        }

        let total_sources: u32 = tx
            .query_row("SELECT COUNT(*) FROM sources WHERE kind = 'rss'", [], |r| {
                r.get::<_, i64>(0)
            })?
            .max(0) as u32;

        tx.commit()?;
        Ok(ImportOpmlSummary {
            added,
            merged,
            already_uploaded,
            invalid,
            auto_allowed,
            still_blocked,
            silent,
            total_sources,
        })
    }

    /// Rejects deleting pure built-in sources, reverts fused sources to built-in state,
    /// and deletes non-built-in sources while solidifying any active block (`spec.md` §6.4).
    pub fn delete_rss_source(&self, id: &str) -> Result<RssDeleteOutcome> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (config_json, builtin_title): (String, Option<String>) = tx
            .query_row(
                "SELECT config_json, builtin_title FROM sources WHERE id = ?1 AND kind = 'rss'",
                params![id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
            .ok_or_else(|| CoreError::NotFound(format!("rss source {id}")))?;

        let has_user_tag: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM rss_source_tags WHERE source_id = ?1 AND tag = ?2)",
            params![id, USER_UPLOADED_TAG],
            |r| r.get(0),
        )?;

        match (builtin_title, has_user_tag) {
            (Some(_), false) => Err(CoreError::InvalidInput(
                "cannot delete a pure built-in RSS source".to_owned(),
            )),
            (Some(bt), true) => {
                tx.execute(
                    "DELETE FROM rss_source_tags WHERE source_id = ?1 AND origin = 'user'",
                    params![id],
                )?;
                tx.execute(
                    "DELETE FROM rss_allow_overrides WHERE source_id = ?1 AND tag <> ''",
                    params![id],
                )?;
                let mut cfg_map = serde_json::from_str::<JsonValue>(&config_json)
                    .ok()
                    .and_then(|v| v.as_object().cloned())
                    .unwrap_or_default();
                cfg_map.insert("title".to_owned(), json!(bt));
                let updated_json = JsonValue::Object(cfg_map).to_string();
                tx.execute(
                    "UPDATE sources SET config_json = ?2, user_title_set = 0 WHERE id = ?1",
                    params![id, updated_json],
                )?;
                tx.commit()?;
                Ok(RssDeleteOutcome::Reverted)
            }
            (None, _) => {
                let status: Option<String> = tx
                    .query_row(
                        "SELECT status FROM rss_source_state WHERE source_id = ?1",
                        params![id],
                        |r| r.get(0),
                    )
                    .optional()?;
                if status.as_deref() == Some("blocked") {
                    let rule_id = format!("br_{}", Uuid::new_v4().simple());
                    let title = rss_display_title(&config_json);
                    let label = (!title.trim().is_empty()).then_some(title.as_str());
                    tx.execute(
                        "INSERT OR IGNORE INTO block_rules (id, kind, value, label, created_at)
                         VALUES (?1, 'source', ?2, ?3, ?4)",
                        params![rule_id, id, label, Utc::now().to_rfc3339()],
                    )?;
                }
                tx.execute("DELETE FROM sources WHERE id = ?1", params![id])?;
                tx.commit()?;
                Ok(RssDeleteOutcome::Deleted)
            }
        }
    }
}

pub(super) fn parse_route_from_map(map: &Map<String, JsonValue>) -> Option<String> {
    parse_profile_route(map.get("profile_route"))
}
