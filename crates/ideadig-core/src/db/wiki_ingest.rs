//! SQLite idempotency ledger (`wiki_ingest_ledger`) for incremental Wiki evolution.

use std::collections::BTreeMap;

use chrono::Utc;
use rusqlite::{OptionalExtension, params, types::Value};

use super::Database;
use crate::error::Result;

pub const META_WIKI_INGEST_BACKFILL_DONE: &str = "wiki_ingest_backfill_done";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WikiIngestLedgerRow {
    pub locator_norm: String,
    pub content_sha256: String,
    pub max_permission_tier: i32,
    pub last_commit_hash: String,
    pub touched_slugs: Vec<String>,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WikiIngestBackfillEntry {
    pub locator_norm: String,
    pub content_sha256: String,
    pub max_permission_tier: i32,
    pub touched_slugs: Vec<String>,
}

impl Database {
    pub fn get_wiki_ingest_ledger(
        &self,
        locator_norm: &str,
        content_sha256: &str,
    ) -> Result<Option<WikiIngestLedgerRow>> {
        let conn = self.lock_conn()?;
        let row = conn
            .query_row(
                "SELECT locator_norm, content_sha256, max_permission_tier, last_commit_hash, touched_slugs, updated_at
                 FROM wiki_ingest_ledger
                 WHERE locator_norm = ?1 AND content_sha256 = ?2",
                params![locator_norm, content_sha256],
                |r| {
                    let slugs_json: String = r.get(4)?;
                    let touched_slugs: Vec<String> =
                        serde_json::from_str(&slugs_json).unwrap_or_default();
                    Ok(WikiIngestLedgerRow {
                        locator_norm: r.get(0)?,
                        content_sha256: r.get(1)?,
                        max_permission_tier: r.get(2)?,
                        last_commit_hash: r.get(3)?,
                        touched_slugs,
                        updated_at: r.get(5)?,
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    /// Replaces a backfill wildcard row (`content_sha256 = ''`) with a concrete content hash
    /// when first matched by a non-feedback trigger, preserving `MAX(max_permission_tier)`.
    pub fn upgrade_wiki_ingest_wildcard_hash(
        &self,
        locator_norm: &str,
        new_content_sha256: &str,
    ) -> Result<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;
        let wildcard: Option<(i32, String, String)> = tx
            .query_row(
                "SELECT max_permission_tier, last_commit_hash, touched_slugs
                 FROM wiki_ingest_ledger
                 WHERE locator_norm = ?1 AND content_sha256 = ''",
                params![locator_norm],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        if let Some((tier, last_commit_hash, touched_slugs)) = wildcard {
            tx.execute(
                "DELETE FROM wiki_ingest_ledger WHERE locator_norm = ?1 AND content_sha256 = ''",
                params![locator_norm],
            )?;
            let now = Utc::now().to_rfc3339();
            tx.execute(
                "INSERT INTO wiki_ingest_ledger
                    (locator_norm, content_sha256, max_permission_tier, last_commit_hash, touched_slugs, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(locator_norm, content_sha256) DO UPDATE SET
                    max_permission_tier = MAX(wiki_ingest_ledger.max_permission_tier, excluded.max_permission_tier),
                    last_commit_hash = excluded.last_commit_hash,
                    touched_slugs = excluded.touched_slugs,
                    updated_at = excluded.updated_at",
                params![
                    locator_norm,
                    new_content_sha256,
                    tier,
                    last_commit_hash,
                    touched_slugs,
                    now
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Atomically records a successful Wiki evolution commit in `wiki_ingest_ledger`.
    /// For feedback triggers (`feedback_content_sha = Some(content_sha)`), removes any wildcard
    /// row and prior stance rows for the same content version, then upserts both the stance
    /// fingerprint row and the bare content hash row at permission tier `2`.
    #[allow(clippy::too_many_arguments)]
    pub fn record_wiki_ingest(
        &self,
        locator_norm: &str,
        content_sha256: &str,
        feedback_content_sha: Option<&str>,
        permission_tier: i32,
        commit_hash: &str,
        touched_slugs: &[String],
        updated_at: &str,
    ) -> Result<()> {
        let touched_json = serde_json::to_string(touched_slugs)?;
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;

        tx.execute(
            "DELETE FROM wiki_ingest_ledger WHERE locator_norm = ?1 AND content_sha256 = ''",
            params![locator_norm],
        )?;

        if let Some(content_sha) = feedback_content_sha {
            let prefix_like = format!("{content_sha}:%");
            tx.execute(
                "DELETE FROM wiki_ingest_ledger
                 WHERE locator_norm = ?1 AND content_sha256 LIKE ?2",
                params![locator_norm, prefix_like],
            )?;
            for key_hash in [content_sha256, content_sha] {
                tx.execute(
                    "INSERT INTO wiki_ingest_ledger
                        (locator_norm, content_sha256, max_permission_tier, last_commit_hash, touched_slugs, updated_at)
                     VALUES (?1, ?2, 2, ?3, ?4, ?5)
                     ON CONFLICT(locator_norm, content_sha256) DO UPDATE SET
                        max_permission_tier = MAX(wiki_ingest_ledger.max_permission_tier, excluded.max_permission_tier),
                        last_commit_hash = excluded.last_commit_hash,
                        touched_slugs = excluded.touched_slugs,
                        updated_at = excluded.updated_at",
                    params![locator_norm, key_hash, commit_hash, touched_json, updated_at],
                )?;
            }
        } else {
            tx.execute(
                "INSERT INTO wiki_ingest_ledger
                    (locator_norm, content_sha256, max_permission_tier, last_commit_hash, touched_slugs, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(locator_norm, content_sha256) DO UPDATE SET
                    max_permission_tier = MAX(wiki_ingest_ledger.max_permission_tier, excluded.max_permission_tier),
                    last_commit_hash = excluded.last_commit_hash,
                    touched_slugs = excluded.touched_slugs,
                    updated_at = excluded.updated_at",
                params![
                    locator_norm,
                    content_sha256,
                    permission_tier,
                    commit_hash,
                    touched_json,
                    updated_at
                ],
            )?;
        }

        tx.commit()?;
        Ok(())
    }

    pub fn wiki_ingest_backfill_done(&self) -> Result<bool> {
        let conn = self.lock_conn()?;
        let val: Option<String> = conn
            .query_row(
                "SELECT value FROM app_meta WHERE key = ?1",
                params![META_WIKI_INGEST_BACKFILL_DONE],
                |r| r.get(0),
            )
            .optional()?;
        Ok(val.as_deref() == Some("1"))
    }

    /// Commits initial backfill rows (or clears the ledger when `clear_existing` is true) and
    /// sets `app_meta['wiki_ingest_backfill_done'] = '1'` atomically.
    pub fn apply_wiki_ingest_backfill(
        &self,
        entries: &[WikiIngestBackfillEntry],
        clear_existing: bool,
    ) -> Result<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;
        let now = Utc::now().to_rfc3339();
        if clear_existing {
            tx.execute("DELETE FROM wiki_ingest_ledger", [])?;
        } else {
            let mut stmt = tx.prepare(
                "INSERT OR IGNORE INTO wiki_ingest_ledger
                    (locator_norm, content_sha256, max_permission_tier, last_commit_hash, touched_slugs, updated_at)
                 VALUES (?1, ?2, ?3, '', ?4, ?5)",
            )?;
            for entry in entries {
                let touched_json = serde_json::to_string(&entry.touched_slugs)?;
                stmt.execute(params![
                    entry.locator_norm,
                    entry.content_sha256,
                    entry.max_permission_tier,
                    touched_json,
                    now
                ])?;
            }
        }
        tx.execute(
            "INSERT OR REPLACE INTO app_meta (key, value, updated_at) VALUES (?1, '1', ?2)",
            params![META_WIKI_INGEST_BACKFILL_DONE, now],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Rewrites exact `profile_suggestions.source_ref` matches inside a single SQLite transaction
    /// alongside the caller's `commit` closure (which must NOT re-enter `Database`).
    pub fn rewrite_wiki_source_refs<T>(
        &self,
        renames: &BTreeMap<String, String>,
        commit: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;
        if !renames.is_empty() {
            let mut stmt = tx.prepare(
                "UPDATE profile_suggestions SET source_ref = ?1 WHERE source_ref = ?2",
            )?;
            for (old_slug, new_slug) in renames {
                stmt.execute(params![new_slug, old_slug])?;
            }
        }
        let result = commit()?;
        tx.commit()?;
        Ok(result)
    }

    /// Deletes cached `text_embeddings` rows for the specified keys.
    pub fn delete_text_embeddings_by_keys(&self, keys: &[String]) -> Result<()> {
        if keys.is_empty() {
            return Ok(());
        }
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction()?;
        for chunk in keys.chunks(400) {
            let placeholders = vec!["?"; chunk.len()].join(", ");
            let sql = format!("DELETE FROM text_embeddings WHERE key IN ({placeholders})");
            let sql_params: Vec<Value> = chunk.iter().map(|k| Value::Text(k.clone())).collect();
            tx.execute(&sql, rusqlite::params_from_iter(sql_params))?;
        }
        tx.commit()?;
        Ok(())
    }
}
