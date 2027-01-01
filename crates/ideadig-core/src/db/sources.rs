//! RSS/social source registry, sync cursor state, skip windows, and search throttling.

use std::collections::{HashMap, HashSet};

use rusqlite::{Connection, OptionalExtension, params, types::Value};
use serde::{Deserialize, Serialize};

use super::Database;
use crate::error::Result;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SourceRow {
    pub id: String,
    pub kind: String,
    pub platform: String,
    pub config_json: String,
    pub cursor: Option<String>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub last_sync_at: Option<String>,
    pub last_error: Option<String>,
}


impl Database {
    pub fn upsert_source(&self, source: &SourceRow) -> Result<()> {
        let conn = self.lock_conn()?;
        upsert_source_on_conn(&conn, source)
    }

    pub fn list_sources(&self, kind: Option<&str>) -> Result<Vec<SourceRow>> {
        let conn = self.lock_conn()?;
        let mut out = Vec::new();
        if let Some(k) = kind {
            let mut stmt = conn.prepare(
                "SELECT id, kind, platform, config_json, cursor, etag, last_modified, last_sync_at, last_error
                 FROM sources WHERE kind = ?1 ORDER BY platform ASC, id ASC",
            )?;
            let rows = stmt.query_map(params![k], map_source_row)?;
            for item in rows {
                out.push(item?);
            }
        } else {
            let mut stmt = conn.prepare(
                "SELECT id, kind, platform, config_json, cursor, etag, last_modified, last_sync_at, last_error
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

    /// Loads RSS source display titles for a batch of source IDs using the authoritative
    /// `parse_rss_source_config` codec (chunked safely under SQLite's bind limit).
    pub fn list_rss_source_titles_batch(
        &self,
        source_ids: &[String],
    ) -> Result<HashMap<String, String>> {
        let mut seen = HashSet::with_capacity(source_ids.len());
        let unique: Vec<&str> = source_ids
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty() && seen.insert(*s))
            .collect();
        let mut out = HashMap::new();
        if unique.is_empty() {
            return Ok(out);
        }
        let conn = self.lock_conn()?;
        for chunk in unique.chunks(500) {
            let placeholders = vec!["?"; chunk.len()].join(", ");
            let sql = format!(
                "SELECT id, config_json FROM sources WHERE kind = 'rss' AND id IN ({placeholders})"
            );
            let sql_params: Vec<Value> = chunk.iter().map(|s| Value::Text((*s).to_owned())).collect();
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(sql_params), |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            for row in rows {
                let (id, config_json) = row?;
                let parsed = crate::config::parse_rss_source_config(&config_json);
                let title = parsed.title.trim();
                if !title.is_empty() {
                    out.insert(id, title.to_owned());
                }
            }
        }
        Ok(out)
    }

    pub fn set_source_skip_until(&self, id: &str, skip_until: Option<&str>) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute(
            "UPDATE sources SET skip_until = ?2 WHERE id = ?1",
            params![id, skip_until],
        )?;
        Ok(())
    }

    /// Returns up to `per_source` recent non-empty article titles per source ID for source classification hints.
    pub fn list_recent_titles_for_sources(
        &self,
        source_ids: &[String],
        per_source: usize,
    ) -> Result<HashMap<String, Vec<String>>> {
        let mut out: HashMap<String, Vec<String>> = HashMap::new();
        if source_ids.is_empty() || per_source == 0 {
            return Ok(out);
        }
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT title FROM feed_items
             WHERE source_id = ?1 AND TRIM(title) != ''
             ORDER BY COALESCE(published_at, fetched_at) DESC
             LIMIT ?2",
        )?;
        for sid in source_ids {
            let rows = stmt.query_map(params![sid, per_source as i64], |r| r.get::<_, String>(0))?;
            let mut titles = Vec::new();
            for row in rows {
                let t = row?;
                let trimmed = t.trim();
                if !trimmed.is_empty() && !titles.iter().any(|existing| existing == trimmed) {
                    titles.push(trimmed.to_owned());
                }
            }
            if !titles.is_empty() {
                out.insert(sid.clone(), titles);
            }
        }
        Ok(out)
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
}

fn upsert_source_on_conn(conn: &Connection, source: &SourceRow) -> Result<()> {
    let url_key = if source.kind == "rss" {
        let cfg = crate::config::parse_rss_source_config(&source.config_json);
        super::rss_sources::rss_url_key(&cfg.xml_url)
    } else {
        None
    };
    conn.execute(
        "INSERT INTO sources (
            id, kind, platform, config_json, cursor, etag, last_modified, last_sync_at, last_error, url_key
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
         ON CONFLICT(id) DO UPDATE SET
            kind = excluded.kind,
            platform = excluded.platform,
            config_json = excluded.config_json,
            cursor = COALESCE(excluded.cursor, sources.cursor),
            etag = COALESCE(excluded.etag, sources.etag),
            last_modified = COALESCE(excluded.last_modified, sources.last_modified),
            last_sync_at = COALESCE(excluded.last_sync_at, sources.last_sync_at),
            last_error = COALESCE(excluded.last_error, sources.last_error),
            url_key = excluded.url_key",
        params![
            source.id,
            source.kind,
            source.platform,
            source.config_json,
            source.cursor,
            source.etag,
            source.last_modified,
            source.last_sync_at,
            source.last_error,
            url_key,
        ],
    )?;
    Ok(())
}

pub(super) fn map_source_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<SourceRow> {
    Ok(SourceRow {
        id: row.get(0)?,
        kind: row.get(1)?,
        platform: row.get(2)?,
        config_json: row.get(3)?,
        cursor: row.get(4)?,
        etag: row.get(5)?,
        last_modified: row.get(6)?,
        last_sync_at: row.get(7)?,
        last_error: row.get(8)?,
    })
}
