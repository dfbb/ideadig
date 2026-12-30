//! Personal corpus document storage, incremental hash tracking, and FTS5/LIKE search.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use chrono::Utc;
use rusqlite::{OptionalExtension, params, types::Value};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::Database;
use crate::error::Result;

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


impl Database {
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
                     WHERE read_state = 'unread' AND in_pool = 1 AND is_bookmark = 0
                       AND NOT EXISTS (
                           SELECT 1 FROM block_rules b
                           WHERE b.kind = 'source' AND b.value = TRIM(COALESCE(feed_items.source_id, ''))
                       ))",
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
}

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

pub(super) fn escape_like(raw: &str) -> String {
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
