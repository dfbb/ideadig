//! Atomic persistence for local interest model state, 30-version persona & profile scoring rules,
//! and daily recommender effectiveness metrics.

use chrono::{Duration, NaiveDate, Utc};
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use super::{Database, decode_f32_blob, encode_f32_blob};
use crate::error::{CoreError, Result};

/// Maximum retained snapshot versions for interest persona and each profile's scoring rules.
pub const MAX_RETAINED_VERSION_SNAPSHOTS: usize = 30;

/// Singleton local interest model parameters (`local_model_state`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LocalModelStateRow {
    pub dim: usize,
    pub sparse_dim: usize,
    pub rocchio_s_pos: Vec<f32>,
    pub rocchio_s_neg: Vec<f32>,
    pub rocchio_prototype: Vec<f32>,
    pub effective_n: u64,
    pub adagrad_weights: Vec<f32>,
    pub adagrad_bias: f64,
    pub adagrad_grad_sq: Vec<f32>,
    pub adagrad_bias_grad_sq: f64,
    pub linucb_a_inv: Vec<f32>,
    pub topic_penalties_json: String,
    pub last_full_retrain_at: Option<String>,
    pub updated_at: String,
}

/// Versioned natural-language **兴趣画像** snapshot (`interest_persona_versions`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InterestPersonaVersionRow {
    pub version: i64,
    pub content_md: String,
    pub structured_json: Option<String>,
    pub effective_n_baseline: u64,
    pub trigger_reason: String,
    pub is_active: bool,
    pub created_at: String,
}

/// Versioned per-profile **个性化评分规则** snapshot (`profile_scoring_rules_versions`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileScoringRuleVersionRow {
    pub profile_id: String,
    pub version: i64,
    pub rules_md: String,
    pub effective_n_baseline: u64,
    pub trigger_reason: String,
    pub is_active: bool,
    pub created_at: String,
}

/// Daily aggregated **推荐效果** metrics (`recommender_daily_metrics`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DailyMetricsRow {
    pub metric_date: String,
    pub pool_size: u64,
    pub exposures: u64,
    pub clicks: u64,
    pub effective_reads: u64,
    pub likes: u64,
    pub dislikes: u64,
    pub not_interested: u64,
    pub disagrees: u64,
    pub bookmarks: u64,
    pub topic_dedup_ratio: f64,
    pub avg_pairwise_cosine_distance: f64,
    pub updated_at: String,
}

/// Windowed **推荐效果** summary (e.g. 7-day / 30-day) with daily trend rows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EffectivenessSummary {
    pub days: u32,
    pub start_date: String,
    pub end_date: String,
    pub pool_size: u64,
    pub exposures: u64,
    pub clicks: u64,
    pub effective_reads: u64,
    pub likes: u64,
    pub dislikes: u64,
    pub not_interested: u64,
    pub disagrees: u64,
    pub bookmarks: u64,
    pub like_rate: f64,
    pub dislike_rate: f64,
    pub effective_read_rate: f64,
    pub avg_topic_dedup_ratio: f64,
    pub avg_pairwise_cosine_distance: f64,
    pub daily: Vec<DailyMetricsRow>,
}

fn map_daily_metrics_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<DailyMetricsRow> {
    Ok(DailyMetricsRow {
        metric_date: row.get(0)?,
        pool_size: row.get::<_, i64>(1)?.max(0) as u64,
        exposures: row.get::<_, i64>(2)?.max(0) as u64,
        clicks: row.get::<_, i64>(3)?.max(0) as u64,
        effective_reads: row.get::<_, i64>(4)?.max(0) as u64,
        likes: row.get::<_, i64>(5)?.max(0) as u64,
        dislikes: row.get::<_, i64>(6)?.max(0) as u64,
        not_interested: row.get::<_, i64>(7)?.max(0) as u64,
        disagrees: row.get::<_, i64>(8)?.max(0) as u64,
        bookmarks: row.get::<_, i64>(9)?.max(0) as u64,
        topic_dedup_ratio: row.get(10)?,
        avg_pairwise_cosine_distance: row.get(11)?,
        updated_at: row.get(12)?,
    })
}

fn validate_model_dimensions(state: &LocalModelStateRow) -> Result<()> {
    let dim = state.dim;
    let total_dim = state.dim.checked_add(state.sparse_dim).ok_or_else(|| {
        CoreError::Internal("local model dimension overflow".to_owned())
    })?;
    let mat_len = dim.checked_mul(dim).ok_or_else(|| {
        CoreError::Internal("local model matrix dimension overflow".to_owned())
    })?;
    if state.rocchio_s_pos.len() != dim
        || state.rocchio_s_neg.len() != dim
        || state.rocchio_prototype.len() != dim
    {
        return Err(CoreError::Internal(format!(
            "rocchio vectors must match dim={dim}"
        )));
    }
    if state.adagrad_weights.len() != total_dim || state.adagrad_grad_sq.len() != total_dim {
        return Err(CoreError::Internal(format!(
            "adagrad vectors must match dim+sparse_dim={total_dim}"
        )));
    }
    if state.linucb_a_inv.len() != mat_len {
        return Err(CoreError::Internal(format!(
            "linucb_a_inv length must match dim*dim={mat_len}"
        )));
    }
    Ok(())
}

fn map_persona_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<InterestPersonaVersionRow> {
    Ok(InterestPersonaVersionRow {
        version: row.get(0)?,
        content_md: row.get(1)?,
        structured_json: row.get(2)?,
        effective_n_baseline: row.get::<_, i64>(3)?.max(0) as u64,
        trigger_reason: row.get(4)?,
        is_active: row.get::<_, i64>(5)? != 0,
        created_at: row.get(6)?,
    })
}

fn map_profile_rule_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ProfileScoringRuleVersionRow> {
    Ok(ProfileScoringRuleVersionRow {
        profile_id: row.get(0)?,
        version: row.get(1)?,
        rules_md: row.get(2)?,
        effective_n_baseline: row.get::<_, i64>(3)?.max(0) as u64,
        trigger_reason: row.get(4)?,
        is_active: row.get::<_, i64>(5)? != 0,
        created_at: row.get(6)?,
    })
}

impl Database {
    /// Atomically persists the singleton local interest model state after dimension validation.
    pub fn save_local_model_state(&self, state: &LocalModelStateRow) -> Result<()> {
        validate_model_dimensions(state)?;
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO local_model_state (
                id, dim, sparse_dim, rocchio_s_pos, rocchio_s_neg, rocchio_prototype,
                effective_n, adagrad_weights, adagrad_bias, adagrad_grad_sq,
                adagrad_bias_grad_sq, linucb_a_inv, topic_penalties_json,
                last_full_retrain_at, updated_at
             ) VALUES (
                1, ?1, ?2, ?3, ?4, ?5,
                ?6, ?7, ?8, ?9,
                ?10, ?11, ?12,
                ?13, ?14
             )
             ON CONFLICT(id) DO UPDATE SET
                dim = excluded.dim,
                sparse_dim = excluded.sparse_dim,
                rocchio_s_pos = excluded.rocchio_s_pos,
                rocchio_s_neg = excluded.rocchio_s_neg,
                rocchio_prototype = excluded.rocchio_prototype,
                effective_n = excluded.effective_n,
                adagrad_weights = excluded.adagrad_weights,
                adagrad_bias = excluded.adagrad_bias,
                adagrad_grad_sq = excluded.adagrad_grad_sq,
                adagrad_bias_grad_sq = excluded.adagrad_bias_grad_sq,
                linucb_a_inv = excluded.linucb_a_inv,
                topic_penalties_json = excluded.topic_penalties_json,
                last_full_retrain_at = excluded.last_full_retrain_at,
                updated_at = excluded.updated_at",
            params![
                state.dim as i64,
                state.sparse_dim as i64,
                encode_f32_blob(&state.rocchio_s_pos),
                encode_f32_blob(&state.rocchio_s_neg),
                encode_f32_blob(&state.rocchio_prototype),
                state.effective_n as i64,
                encode_f32_blob(&state.adagrad_weights),
                state.adagrad_bias,
                encode_f32_blob(&state.adagrad_grad_sq),
                state.adagrad_bias_grad_sq,
                encode_f32_blob(&state.linucb_a_inv),
                state.topic_penalties_json,
                state.last_full_retrain_at,
                state.updated_at,
            ],
        )?;
        Ok(())
    }

    pub fn load_local_model_state(&self) -> Result<Option<LocalModelStateRow>> {
        let conn = self.lock_conn()?;
        conn.query_row(
            "SELECT dim, sparse_dim, rocchio_s_pos, rocchio_s_neg, rocchio_prototype,
                    effective_n, adagrad_weights, adagrad_bias, adagrad_grad_sq,
                    adagrad_bias_grad_sq, linucb_a_inv, topic_penalties_json,
                    last_full_retrain_at, updated_at
             FROM local_model_state WHERE id = 1",
            [],
            |row| {
                let s_pos: Vec<u8> = row.get(2)?;
                let s_neg: Vec<u8> = row.get(3)?;
                let proto: Vec<u8> = row.get(4)?;
                let weights: Vec<u8> = row.get(6)?;
                let grad_sq: Vec<u8> = row.get(8)?;
                let a_inv: Vec<u8> = row.get(10)?;
                Ok(LocalModelStateRow {
                    dim: row.get::<_, i64>(0)?.max(0) as usize,
                    sparse_dim: row.get::<_, i64>(1)?.max(0) as usize,
                    rocchio_s_pos: decode_f32_blob(&s_pos),
                    rocchio_s_neg: decode_f32_blob(&s_neg),
                    rocchio_prototype: decode_f32_blob(&proto),
                    effective_n: row.get::<_, i64>(5)?.max(0) as u64,
                    adagrad_weights: decode_f32_blob(&weights),
                    adagrad_bias: row.get(7)?,
                    adagrad_grad_sq: decode_f32_blob(&grad_sq),
                    adagrad_bias_grad_sq: row.get(9)?,
                    linucb_a_inv: decode_f32_blob(&a_inv),
                    topic_penalties_json: row.get(11)?,
                    last_full_retrain_at: row.get(12)?,
                    updated_at: row.get(13)?,
                })
            },
        )
        .optional()
        .map_err(Into::into)
    }

    /// Atomically appends a new active interest persona version and retains only the latest 30.
    pub fn save_interest_persona_version(
        &self,
        content_md: &str,
        structured_json: Option<&str>,
        effective_n_baseline: u64,
        trigger_reason: &str,
    ) -> Result<InterestPersonaVersionRow> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now = Utc::now().to_rfc3339();
        tx.execute(
            "UPDATE interest_persona_versions SET is_active = 0 WHERE is_active = 1",
            [],
        )?;
        tx.execute(
            "INSERT INTO interest_persona_versions (
                content_md, structured_json, effective_n_baseline, trigger_reason, is_active, created_at
             ) VALUES (?1, ?2, ?3, ?4, 1, ?5)",
            params![
                content_md,
                structured_json,
                effective_n_baseline as i64,
                trigger_reason,
                now
            ],
        )?;
        let version = tx.last_insert_rowid();
        tx.execute(
            "DELETE FROM interest_persona_versions
             WHERE version NOT IN (
                 SELECT version FROM interest_persona_versions
                 ORDER BY version DESC
                 LIMIT ?1
             )",
            params![MAX_RETAINED_VERSION_SNAPSHOTS as i64],
        )?;
        tx.commit()?;
        Ok(InterestPersonaVersionRow {
            version,
            content_md: content_md.to_owned(),
            structured_json: structured_json.map(str::to_owned),
            effective_n_baseline,
            trigger_reason: trigger_reason.to_owned(),
            is_active: true,
            created_at: now,
        })
    }

    pub fn get_active_interest_persona(&self) -> Result<Option<InterestPersonaVersionRow>> {
        let conn = self.lock_conn()?;
        conn.query_row(
            "SELECT version, content_md, structured_json, effective_n_baseline, trigger_reason, is_active, created_at
             FROM interest_persona_versions WHERE is_active = 1 LIMIT 1",
            [],
            map_persona_row,
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn list_interest_persona_versions(
        &self,
        limit: usize,
    ) -> Result<Vec<InterestPersonaVersionRow>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT version, content_md, structured_json, effective_n_baseline, trigger_reason, is_active, created_at
             FROM interest_persona_versions ORDER BY version DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], map_persona_row)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Atomically activates an existing interest persona version (rollback/roll-forward).
    pub fn activate_interest_persona_version(
        &self,
        version: i64,
    ) -> Result<InterestPersonaVersionRow> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM interest_persona_versions WHERE version = ?1)",
            params![version],
            |r| r.get(0),
        )?;
        if !exists {
            return Err(CoreError::NotFound(format!(
                "interest_persona_version {version}"
            )));
        }
        let current_effective_n: i64 = tx.query_row(
            "SELECT COUNT(*) FROM feedback_item_state WHERE is_effective_interaction = 1",
            [],
            |r| r.get(0),
        )?;
        tx.execute(
            "UPDATE interest_persona_versions SET is_active = 0 WHERE is_active = 1",
            [],
        )?;
        tx.execute(
            "UPDATE interest_persona_versions
             SET is_active = 1, effective_n_baseline = ?2
             WHERE version = ?1",
            params![version, current_effective_n.max(0)],
        )?;
        let row = tx.query_row(
            "SELECT version, content_md, structured_json, effective_n_baseline, trigger_reason, is_active, created_at
             FROM interest_persona_versions WHERE version = ?1",
            params![version],
            map_persona_row,
        )?;
        tx.commit()?;
        Ok(row)
    }

    /// Atomically appends a new active scoring rule version for `profile_id`, keeping latest 30 per profile.
    pub fn save_profile_scoring_rule_version(
        &self,
        profile_id: &str,
        rules_md: &str,
        effective_n_baseline: u64,
        trigger_reason: &str,
    ) -> Result<ProfileScoringRuleVersionRow> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now = Utc::now().to_rfc3339();
        let next_version: i64 = tx.query_row(
            "SELECT COALESCE(MAX(version), 0) + 1
             FROM profile_scoring_rules_versions WHERE profile_id = ?1",
            params![profile_id],
            |r| r.get(0),
        )?;
        tx.execute(
            "UPDATE profile_scoring_rules_versions
             SET is_active = 0
             WHERE profile_id = ?1 AND is_active = 1",
            params![profile_id],
        )?;
        tx.execute(
            "INSERT INTO profile_scoring_rules_versions (
                profile_id, version, rules_md, effective_n_baseline, trigger_reason, is_active, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6)",
            params![
                profile_id,
                next_version,
                rules_md,
                effective_n_baseline as i64,
                trigger_reason,
                now
            ],
        )?;
        tx.execute(
            "DELETE FROM profile_scoring_rules_versions
             WHERE profile_id = ?1
               AND version NOT IN (
                   SELECT version FROM profile_scoring_rules_versions
                   WHERE profile_id = ?1
                   ORDER BY version DESC
                   LIMIT ?2
               )",
            params![profile_id, MAX_RETAINED_VERSION_SNAPSHOTS as i64],
        )?;
        tx.commit()?;
        Ok(ProfileScoringRuleVersionRow {
            profile_id: profile_id.to_owned(),
            version: next_version,
            rules_md: rules_md.to_owned(),
            effective_n_baseline,
            trigger_reason: trigger_reason.to_owned(),
            is_active: true,
            created_at: now,
        })
    }

    pub fn get_active_profile_scoring_rule(
        &self,
        profile_id: &str,
    ) -> Result<Option<ProfileScoringRuleVersionRow>> {
        let conn = self.lock_conn()?;
        conn.query_row(
            "SELECT profile_id, version, rules_md, effective_n_baseline, trigger_reason, is_active, created_at
             FROM profile_scoring_rules_versions
             WHERE profile_id = ?1 AND is_active = 1 LIMIT 1",
            params![profile_id],
            map_profile_rule_row,
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn list_active_profile_scoring_rules(&self) -> Result<Vec<ProfileScoringRuleVersionRow>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT profile_id, version, rules_md, effective_n_baseline, trigger_reason, is_active, created_at
             FROM profile_scoring_rules_versions
             WHERE is_active = 1
             ORDER BY profile_id ASC",
        )?;
        let rows = stmt.query_map([], map_profile_rule_row)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn list_profile_scoring_rule_versions(
        &self,
        profile_id: &str,
        limit: usize,
    ) -> Result<Vec<ProfileScoringRuleVersionRow>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT profile_id, version, rules_md, effective_n_baseline, trigger_reason, is_active, created_at
             FROM profile_scoring_rules_versions
             WHERE profile_id = ?1
             ORDER BY version DESC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![profile_id, limit as i64], map_profile_rule_row)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn activate_profile_scoring_rule_version(
        &self,
        profile_id: &str,
        version: i64,
    ) -> Result<ProfileScoringRuleVersionRow> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let exists: bool = tx.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM profile_scoring_rules_versions
                WHERE profile_id = ?1 AND version = ?2
             )",
            params![profile_id, version],
            |r| r.get(0),
        )?;
        if !exists {
            return Err(CoreError::NotFound(format!(
                "profile_scoring_rule {profile_id} v{version}"
            )));
        }
        let current_effective_n: i64 = tx.query_row(
            "SELECT COUNT(*) FROM feedback_item_state WHERE is_effective_interaction = 1",
            [],
            |r| r.get(0),
        )?;
        tx.execute(
            "UPDATE profile_scoring_rules_versions
             SET is_active = 0
             WHERE profile_id = ?1 AND is_active = 1",
            params![profile_id],
        )?;
        tx.execute(
            "UPDATE profile_scoring_rules_versions
             SET is_active = 1, effective_n_baseline = ?3
             WHERE profile_id = ?1 AND version = ?2",
            params![profile_id, version, current_effective_n.max(0)],
        )?;
        let row = tx.query_row(
            "SELECT profile_id, version, rules_md, effective_n_baseline, trigger_reason, is_active, created_at
             FROM profile_scoring_rules_versions
             WHERE profile_id = ?1 AND version = ?2",
            params![profile_id, version],
            map_profile_rule_row,
        )?;
        tx.commit()?;
        Ok(row)
    }

    pub fn upsert_daily_metrics(&self, row: &DailyMetricsRow) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute(
            "INSERT INTO recommender_daily_metrics (
                metric_date, pool_size, exposures, clicks, effective_reads,
                likes, dislikes, not_interested, disagrees, bookmarks,
                topic_dedup_ratio, avg_pairwise_cosine_distance, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
             ON CONFLICT(metric_date) DO UPDATE SET
                pool_size = excluded.pool_size,
                exposures = excluded.exposures,
                clicks = excluded.clicks,
                effective_reads = excluded.effective_reads,
                likes = excluded.likes,
                dislikes = excluded.dislikes,
                not_interested = excluded.not_interested,
                disagrees = excluded.disagrees,
                bookmarks = excluded.bookmarks,
                topic_dedup_ratio = excluded.topic_dedup_ratio,
                avg_pairwise_cosine_distance = excluded.avg_pairwise_cosine_distance,
                updated_at = excluded.updated_at",
            params![
                row.metric_date,
                row.pool_size as i64,
                row.exposures as i64,
                row.clicks as i64,
                row.effective_reads as i64,
                row.likes as i64,
                row.dislikes as i64,
                row.not_interested as i64,
                row.disagrees as i64,
                row.bookmarks as i64,
                row.topic_dedup_ratio,
                row.avg_pairwise_cosine_distance,
                row.updated_at,
            ],
        )?;
        Ok(())
    }

    /// Recomputes daily engagement counts directly from pool articles and `feedback_item_state`
    /// in a single transaction, keeping existing diversity metrics when `None` is supplied.
    pub fn recompute_daily_metrics(
        &self,
        metric_date: &str,
        topic_dedup_ratio: Option<f64>,
        avg_pairwise_cosine_distance: Option<f64>,
    ) -> Result<DailyMetricsRow> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existing_div: Option<(f64, f64)> = tx
            .query_row(
                "SELECT topic_dedup_ratio, avg_pairwise_cosine_distance
                 FROM recommender_daily_metrics WHERE metric_date = ?1",
                params![metric_date],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;

        let (pool_size, exposures, clicks, effective_reads, likes, dislikes, not_interested, disagrees, bookmarks): (
            i64, i64, i64, i64, i64, i64, i64, i64, i64,
        ) = tx.query_row(
            "SELECT
                COUNT(*),
                COALESCE(SUM(CASE WHEN s.exposed_at IS NOT NULL THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN s.clicked_at IS NOT NULL OR s.widget_clicked = 1 THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN s.effective_read = 1 THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN s.vote_state = 'like' THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN s.vote_state = 'dislike' THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN s.vote_state = 'not_interested' THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN s.vote_state = 'disagree' THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN s.bookmarked_in_app = 1 THEN 1 ELSE 0 END), 0)
             FROM feed_items f
             LEFT JOIN feedback_item_state s ON s.item_id = f.id
             WHERE f.feed_date = ?1 AND f.in_pool = 1 AND f.is_bookmark = 0",
            params![metric_date],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                ))
            },
        )?;

        let row = DailyMetricsRow {
            metric_date: metric_date.to_owned(),
            pool_size: pool_size.max(0) as u64,
            exposures: exposures.max(0) as u64,
            clicks: clicks.max(0) as u64,
            effective_reads: effective_reads.max(0) as u64,
            likes: likes.max(0) as u64,
            dislikes: dislikes.max(0) as u64,
            not_interested: not_interested.max(0) as u64,
            disagrees: disagrees.max(0) as u64,
            bookmarks: bookmarks.max(0) as u64,
            topic_dedup_ratio: topic_dedup_ratio
                .or_else(|| existing_div.map(|(t, _)| t))
                .unwrap_or(0.0),
            avg_pairwise_cosine_distance: avg_pairwise_cosine_distance
                .or_else(|| existing_div.map(|(_, d)| d))
                .unwrap_or(0.0),
            updated_at: Utc::now().to_rfc3339(),
        };

        tx.execute(
            "INSERT INTO recommender_daily_metrics (
                metric_date, pool_size, exposures, clicks, effective_reads,
                likes, dislikes, not_interested, disagrees, bookmarks,
                topic_dedup_ratio, avg_pairwise_cosine_distance, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
             ON CONFLICT(metric_date) DO UPDATE SET
                pool_size = excluded.pool_size,
                exposures = excluded.exposures,
                clicks = excluded.clicks,
                effective_reads = excluded.effective_reads,
                likes = excluded.likes,
                dislikes = excluded.dislikes,
                not_interested = excluded.not_interested,
                disagrees = excluded.disagrees,
                bookmarks = excluded.bookmarks,
                topic_dedup_ratio = excluded.topic_dedup_ratio,
                avg_pairwise_cosine_distance = excluded.avg_pairwise_cosine_distance,
                updated_at = excluded.updated_at",
            params![
                row.metric_date,
                row.pool_size as i64,
                row.exposures as i64,
                row.clicks as i64,
                row.effective_reads as i64,
                row.likes as i64,
                row.dislikes as i64,
                row.not_interested as i64,
                row.disagrees as i64,
                row.bookmarks as i64,
                row.topic_dedup_ratio,
                row.avg_pairwise_cosine_distance,
                row.updated_at,
            ],
        )?;
        tx.commit()?;
        Ok(row)
    }

    pub fn list_daily_metrics(
        &self,
        since_date: &str,
        until_date: &str,
    ) -> Result<Vec<DailyMetricsRow>> {
        let conn = self.lock_conn()?;
        let mut stmt = conn.prepare(
            "SELECT metric_date, pool_size, exposures, clicks, effective_reads,
                    likes, dislikes, not_interested, disagrees, bookmarks,
                    topic_dedup_ratio, avg_pairwise_cosine_distance, updated_at
             FROM recommender_daily_metrics
             WHERE metric_date >= ?1 AND metric_date <= ?2
             ORDER BY metric_date ASC",
        )?;
        let rows = stmt.query_map(params![since_date, until_date], map_daily_metrics_row)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn summarize_daily_metrics(&self, days: u32, end_date: &str) -> Result<EffectivenessSummary> {
        let window_days = days.max(1);
        let parsed_end = NaiveDate::parse_from_str(end_date, "%Y-%m-%d").map_err(|err| {
            CoreError::Internal(format!("invalid metric end_date {end_date}: {err}"))
        })?;
        let start_date = (parsed_end - Duration::days(i64::from(window_days - 1)))
            .format("%Y-%m-%d")
            .to_string();
        let daily = self.list_daily_metrics(&start_date, end_date)?;

        let mut pool_size = 0u64;
        let mut exposures = 0u64;
        let mut clicks = 0u64;
        let mut effective_reads = 0u64;
        let mut likes = 0u64;
        let mut dislikes = 0u64;
        let mut not_interested = 0u64;
        let mut disagrees = 0u64;
        let mut bookmarks = 0u64;
        let mut dedup_sum = 0.0f64;
        let mut dist_sum = 0.0f64;

        for row in &daily {
            pool_size += row.pool_size;
            exposures += row.exposures;
            clicks += row.clicks;
            effective_reads += row.effective_reads;
            likes += row.likes;
            dislikes += row.dislikes;
            not_interested += row.not_interested;
            disagrees += row.disagrees;
            bookmarks += row.bookmarks;
            dedup_sum += row.topic_dedup_ratio;
            dist_sum += row.avg_pairwise_cosine_distance;
        }

        let denom = exposures as f64;
        let day_count = daily.len() as f64;
        Ok(EffectivenessSummary {
            days: window_days,
            start_date,
            end_date: end_date.to_owned(),
            pool_size,
            exposures,
            clicks,
            effective_reads,
            likes,
            dislikes,
            not_interested,
            disagrees,
            bookmarks,
            like_rate: if denom > 0.0 { likes as f64 / denom } else { 0.0 },
            dislike_rate: if denom > 0.0 { dislikes as f64 / denom } else { 0.0 },
            effective_read_rate: if denom > 0.0 { effective_reads as f64 / denom } else { 0.0 },
            avg_topic_dedup_ratio: if day_count > 0.0 { dedup_sum / day_count } else { 0.0 },
            avg_pairwise_cosine_distance: if day_count > 0.0 { dist_sum / day_count } else { 0.0 },
            daily,
        })
    }
}
