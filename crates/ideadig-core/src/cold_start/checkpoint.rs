//! `ColdStartCheckpoint` fingerprinting and resumable `job_runs` persistence.

use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::pipeline::P01DocMapOutput;
use super::{ColdStartService, DEFAULT_MAP_BATCH_SIZE};
use crate::db::{CorpusDocRow, JobRunRow};
use crate::error::Result;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ColdStartCheckpoint {
    pub step_a_done: bool,
    #[serde(default)]
    pub batch_size: usize,
    #[serde(default)]
    pub corpus_fingerprint: String,
    pub completed_doc_batches: usize,
    pub doc_maps: Vec<Value>,
    #[serde(default)]
    pub reduce_round: usize,
    #[serde(default)]
    pub reduce_inputs: Vec<Value>,
    #[serde(default)]
    pub reduce_outputs: Vec<Value>,
    #[serde(default)]
    pub reduce_completed_chunks: usize,
    pub bookmark_clusters: Vec<Value>,
    pub step_b_done: bool,
    pub wiki_seeded_count: usize,
    #[serde(default)]
    pub processed_doc_ids: Vec<String>,
    #[serde(default)]
    pub step_b_bookmark_batches_done: usize,
    pub step_c_done: bool,
}

impl ColdStartCheckpoint {
    /// Computes a deterministic SHA-256 hex digest over ordered `(id, sha256)` pairs of `docs`.
    pub fn fingerprint_docs(docs: &[CorpusDocRow]) -> String {
        let mut hasher = Sha256::new();
        for doc in docs {
            hasher.update(doc.id.as_bytes());
            hasher.update(b"\0");
            hasher.update(doc.sha256.as_bytes());
            hasher.update(b"\n");
        }
        hex::encode(hasher.finalize())
    }
}

impl ColdStartService {
    /// Finds the incomplete `cold_start` job run since the last completed run that carries
    /// the highest valid checkpoint progress, preventing a subsequent instant-fail run
    /// (0 batches) from shadowing an earlier checkpoint with completed P01 batches.
    pub fn find_best_resumable_job_id(&self) -> Result<Option<String>> {
        let runs = self.db.list_job_runs(Some("cold_start"), 20)?;
        let mut best: Option<(String, usize)> = None;
        for run in runs {
            if run.status == "completed" {
                break;
            }
            if !matches!(
                run.status.as_str(),
                "running" | "interrupted" | "failed" | "cancelled"
            ) {
                continue;
            }
            let score = run
                .checkpoint_json
                .as_deref()
                .and_then(|raw| serde_json::from_str::<ColdStartCheckpoint>(raw).ok())
                .map(|cp| {
                    let maps_valid = cp.batch_size == DEFAULT_MAP_BATCH_SIZE
                        && cp.doc_maps.len() == cp.completed_doc_batches
                        && cp
                            .doc_maps
                            .iter()
                            .all(|m| serde_json::from_value::<P01DocMapOutput>(m.clone()).is_ok());
                    if cp.step_a_done {
                        10_000 + cp.wiki_seeded_count
                    } else if maps_valid && cp.completed_doc_batches > 0 {
                        100 + cp.completed_doc_batches
                            + cp.reduce_round * 20
                            + cp.reduce_completed_chunks
                    } else if !cp.bookmark_clusters.is_empty() {
                        1
                    } else {
                        0
                    }
                })
                .unwrap_or(0);
            if best.as_ref().is_none_or(|(_, best_score)| score > *best_score) {
                best = Some((run.id, score));
            }
        }
        Ok(best.map(|(id, _)| id))
    }

    pub(super) fn load_or_init_checkpoint(
        &self,
        resume_job_id: Option<&str>,
    ) -> Result<(String, ColdStartCheckpoint)> {
        if let Some(target_id) = resume_job_id {
            let runs = self.db.list_job_runs(Some("cold_start"), 20)?;
            if let Some(found) = runs.into_iter().find(|r| r.id == target_id) {
                let cp = found
                    .checkpoint_json
                    .as_deref()
                    .and_then(|raw| serde_json::from_str::<ColdStartCheckpoint>(raw).ok())
                    .unwrap_or_default();
                return Ok((found.id, cp));
            }
        }

        let job_id = format!("cold_start_{}", Uuid::new_v4().simple());
        Ok((job_id, ColdStartCheckpoint::default()))
    }

    pub(super) fn save_job_state(
        &self,
        job_id: &str,
        started_at: &str,
        status: &str,
        checkpoint: &ColdStartCheckpoint,
        stats_json: Option<String>,
        error_summary: Option<String>,
    ) -> Result<()> {
        let finished_at = if matches!(status, "completed" | "failed") {
            Some(Utc::now().to_rfc3339())
        } else {
            None
        };
        self.db.upsert_job_run(&JobRunRow {
            id: job_id.to_owned(),
            job_kind: "cold_start".to_owned(),
            checkpoint_json: Some(serde_json::to_string(checkpoint)?),
            started_at: started_at.to_owned(),
            finished_at,
            status: status.to_owned(),
            stats_json,
            error_summary,
        })
    }
}
