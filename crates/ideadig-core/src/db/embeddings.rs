//! Cached float32 text embedding vectors and binary blob codecs.

use std::collections::HashMap;

use chrono::Utc;
use rusqlite::{params, types::Value};

use super::Database;
use crate::error::Result;

impl Database {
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

}

pub(super) fn encode_f32_blob(vector: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(vector.len() * 4);
    for &v in vector {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out
}

pub(super) fn decode_f32_blob(blob: &[u8]) -> Vec<f32> {
    blob.as_chunks::<4>()
        .0
        .iter()
        .map(|chunk| f32::from_le_bytes(*chunk))
        .collect()
}
