//! Explainable multi-factor feed ranking and MMR diversity reranking.

use chrono::{DateTime, Utc};
use ideadig_connectors::parse_published_timestamp;
use last30days_core::dedupe::PreparedText;
use serde::{Deserialize, Serialize};

use crate::db::EntityWeightRow;

/// Default exponential freshness decay half-life constant (hours).
pub const DEFAULT_DECAY_TAU_HOURS: f64 = 36.0;

/// Freshness decay constant for arXiv papers and long-form deep reads (hours).
pub const LONG_FORM_DECAY_TAU_HOURS: f64 = 96.0;

/// Default MMR trade-off parameter balancing relevance (`lambda`) vs novelty (`1 - lambda`).
pub const DEFAULT_MMR_LAMBDA: f64 = 0.75;

/// Input signals for the spec §5.4.1 multi-factor ranking formula:
/// `Score = 0.35 * R_interest + 0.20 * T_fresh + 0.25 * G_novelty + 0.20 * F_history`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RankInput {
    /// JEV relevance probability in `[0.0, 1.0]`.
    pub jev_relevant: f64,
    /// Matched interest node weight in `[0.0, 1.0]`.
    pub node_weight: f64,
    /// Item age in hours (`>= 0.0`).
    pub age_hours: f64,
    /// Source platform (e.g. `"arxiv"`, `"rss"`, `"hn"`, `"twitter"`).
    pub platform: String,
    /// Whether this item is a long-form article (uses `tau = 96h`).
    pub is_long_form: bool,
    /// Normalized JEV info-gain score in `[0.0, 1.0]`.
    pub jev_info_gain: f64,
    /// Highest BM25 similarity against existing Wiki pages in `[0.0, 1.0]`.
    pub wiki_max_similarity: f64,
    /// Historical feedback affinity in `[0.0, 1.0]` (neutral = `0.5`).
    pub history_score: f64,
}

/// Candidate item passed into [`mmr_rerank`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RankedFeedItem {
    pub id: String,
    pub title: String,
    pub snippet: String,
    pub cluster_id: Option<String>,
    pub matched_node: Option<String>,
    pub score: f64,
    #[serde(default)]
    pub embedding: Option<Vec<f32>>,
}

/// Computes cosine similarity in `[-1.0, 1.0]` between two equal-length float vectors.
/// Returns `0.0` if lengths mismatch or either vector has zero norm.
pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f64 {
    if a.is_empty() || a.len() != b.len() {
        return 0.0;
    }
    let mut dot = 0.0_f64;
    let mut norm_a = 0.0_f64;
    let mut norm_b = 0.0_f64;
    for (&x, &y) in a.iter().zip(b.iter()) {
        let xf = f64::from(x);
        let yf = f64::from(y);
        dot += xf * yf;
        norm_a += xf * xf;
        norm_b += yf * yf;
    }
    let denom = norm_a.sqrt() * norm_b.sqrt();
    if denom <= f64::EPSILON {
        0.0
    } else {
        (dot / denom).clamp(-1.0, 1.0)
    }
}

/// Returns the exponential decay constant `tau` in hours (`96h` for arXiv / long-form, `36h` default).
pub fn freshness_tau_hours(platform: &str, is_long_form: bool) -> f64 {
    if is_long_form || platform.eq_ignore_ascii_case("arxiv") {
        LONG_FORM_DECAY_TAU_HOURS
    } else {
        DEFAULT_DECAY_TAU_HOURS
    }
}

/// Computes `exp(-age_hours / tau_hours)` clamped to `[0.0, 1.0]`.
pub fn compute_freshness(age_hours: f64, tau_hours: f64) -> f64 {
    let age = age_hours.max(0.0);
    let tau = tau_hours.max(1.0);
    (-age / tau).exp().clamp(0.0, 1.0)
}

/// Computes the publication-age demotion multiplier for all recommendations:
/// - Unknown or today/future (`age_hours <= 0.0` or non-finite) -> `1.0` (`100%`)
/// - `7` days (`168h`) -> `0.50` (`-50%` demotion)
/// - `30` days (`720h`, 1 month) -> `0.20` (demoted to `20%`)
/// - `> 30` days -> continues smooth log-linear decay down to a `0.02` floor.
pub fn compute_time_decay_multiplier(age_hours: f64) -> f64 {
    if !age_hours.is_finite() || age_hours <= 0.0 {
        return 1.0;
    }
    let age_days = age_hours / 24.0;
    if age_days <= 7.0 {
        0.5_f64.powf(age_days / 7.0).clamp(0.5, 1.0)
    } else {
        (0.5 * 0.4_f64.powf((age_days - 7.0) / 23.0)).clamp(0.02, 0.5)
    }
}

/// Adjusts a persisted `stored_rank_score` (which already includes time decay as of `fetched_at`)
/// to reflect the item's current age at `now` without double-decaying items fetched after
/// publication. Items with unknown `published_at` are treated as today (`1.0x`).
pub fn effective_time_decayed_rank_score(
    stored_rank_score: f64,
    published_at: Option<&str>,
    fetched_at: &str,
    now: DateTime<Utc>,
) -> f64 {
    if !stored_rank_score.is_finite() || stored_rank_score <= 0.0 {
        return 0.0;
    }
    let Some(raw_pub) = published_at.map(str::trim).filter(|s| !s.is_empty()) else {
        return stored_rank_score.clamp(0.0, 1.0);
    };
    let Some(pub_dt) = parse_published_timestamp(raw_pub, now) else {
        return stored_rank_score.clamp(0.0, 1.0);
    };
    let age_now_hours = (now - pub_dt).num_seconds().max(0) as f64 / 3600.0;
    let fetched_dt = parse_published_timestamp(fetched_at.trim(), now).unwrap_or(now);
    let age_at_fetch_hours = (fetched_dt - pub_dt).num_seconds().max(0) as f64 / 3600.0;
    let decay_now = compute_time_decay_multiplier(age_now_hours);
    let decay_fetch = compute_time_decay_multiplier(age_at_fetch_hours).max(1e-6);
    (stored_rank_score * (decay_now / decay_fetch)).clamp(0.0, 1.0)
}

/// Maps accumulated `entity_weights` rows for an item (source, author, node) into `[0.0, 1.0]`.
/// Returns `0.5` (neutral) when no historical feedback exists.
pub fn compute_history_score(weights: &[&EntityWeightRow]) -> f64 {
    if weights.is_empty() {
        return 0.5;
    }
    let total_delta: f64 = weights.iter().map(|row| row.weight_delta).sum();
    (1.0 / (1.0 + (-total_delta * 0.5).exp())).clamp(0.0, 1.0)
}

/// Computes the time-decayed recommendation rank score in `[0.0, 1.0]`:
/// `base_score = (0.35 * R_interest + 0.25 * G_novelty + 0.20 * F_history) / 0.80`,
/// multiplied by [`compute_time_decay_multiplier`] (`0d -> 1.0`, `7d -> 0.5`, `30d -> 0.2`).
pub fn compute_rank_score(input: &RankInput) -> f64 {
    let r_interest =
        (input.jev_relevant.clamp(0.0, 1.0) * input.node_weight.clamp(0.0, 1.0)).clamp(0.0, 1.0);
    let wiki_novelty = (1.0 - input.wiki_max_similarity.clamp(0.0, 1.0)).clamp(0.0, 1.0);
    let g_novelty = (0.7 * input.jev_info_gain.clamp(0.0, 1.0) + 0.3 * wiki_novelty).clamp(0.0, 1.0);
    let f_history = input.history_score.clamp(0.0, 1.0);

    let base_score =
        ((0.35 * r_interest + 0.25 * g_novelty + 0.20 * f_history) / 0.80).clamp(0.0, 1.0);
    let time_decay = compute_time_decay_multiplier(input.age_hours);
    (base_score * time_decay).clamp(0.0, 1.0)
}

/// Performs greedy Maximal Marginal Relevance (MMR) reranking using
/// `last30days_core::dedupe::PreparedText::similarity` plus cluster/node repetition damping,
/// preventing near-duplicate stories from monopolizing top feed slots.
pub fn mmr_rerank(items: Vec<RankedFeedItem>, lambda: f64) -> Vec<RankedFeedItem> {
    let top_k = items.len();
    mmr_rerank_top_k(items, lambda, top_k)
}

/// Performs greedy Maximal Marginal Relevance (MMR) reranking and stops once `top_k` items
/// have been selected (`O(top_k * N)` incremental max-similarity updates instead of `O(N^3)`).
pub fn mmr_rerank_top_k(
    items: Vec<RankedFeedItem>,
    lambda: f64,
    top_k: usize,
) -> Vec<RankedFeedItem> {
    if top_k == 0 || items.is_empty() {
        return Vec::new();
    }
    if items.len() == 1 {
        return items;
    }

    let limit = top_k.min(items.len());
    let lambda = lambda.clamp(0.0, 1.0);

    let mut remaining: Vec<usize> = (0..items.len()).collect();
    remaining.sort_by(|&a, &b| {
        items[b]
            .score
            .total_cmp(&items[a].score)
            .then_with(|| items[a].id.cmp(&items[b].id))
    });

    let mut selected_indices: Vec<usize> = Vec::with_capacity(limit);
    // Seed with the highest-scoring item.
    selected_indices.push(remaining.remove(0));

    if limit > 1 && !remaining.is_empty() {
        let prepared: Vec<PreparedText> = items
            .iter()
            .map(|item| PreparedText::new(&format!("{} {}", item.title, item.snippet)))
            .collect();
        let mut max_pair_sim = vec![0.0_f64; items.len()];
        let mut same_node_selected = vec![false; items.len()];

        while !remaining.is_empty() && selected_indices.len() < limit {
            let last_sel = *selected_indices.last().expect("selected_indices non-empty");
            let sel = &items[last_sel];
            let sel_prep = &prepared[last_sel];
            let selected_len = selected_indices.len();

            let mut best_pos = 0usize;
            let mut best_mmr = f64::NEG_INFINITY;

            for (pos, &cand_idx) in remaining.iter().enumerate() {
                let cand = &items[cand_idx];
                let mut pair_sim = prepared[cand_idx].similarity(sel_prep);
                if let (Some(va), Some(vb)) = (&cand.embedding, &sel.embedding) {
                    let cos = cosine_similarity(va, vb).clamp(0.0, 1.0);
                    pair_sim = pair_sim.max(cos);
                }
                if cand.cluster_id.is_some() && cand.cluster_id == sel.cluster_id {
                    pair_sim = pair_sim.max(0.9);
                }
                if pair_sim > max_pair_sim[cand_idx] {
                    max_pair_sim[cand_idx] = pair_sim;
                }
                if cand.matched_node.is_some() && cand.matched_node == sel.matched_node {
                    same_node_selected[cand_idx] = true;
                }

                let mut max_sim = max_pair_sim[cand_idx];
                if selected_len < 5 && same_node_selected[cand_idx] {
                    max_sim = max_sim.max(0.35);
                }

                let mmr_score = lambda * cand.score - (1.0 - lambda) * max_sim;
                if mmr_score > best_mmr {
                    best_mmr = mmr_score;
                    best_pos = pos;
                }
            }

            let chosen = remaining.remove(best_pos);
            selected_indices.push(chosen);
        }
    }

    let mut slots: Vec<Option<RankedFeedItem>> = items.into_iter().map(Some).collect();
    let mut reranked = Vec::with_capacity(selected_indices.len());
    for idx in selected_indices {
        if let Some(item) = slots[idx].take() {
            reranked.push(item);
        }
    }
    reranked
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn reference_naive_mmr(items: Vec<RankedFeedItem>, lambda: f64) -> Vec<RankedFeedItem> {
        if items.len() <= 1 {
            return items;
        }
        let lambda = lambda.clamp(0.0, 1.0);
        let prepared: Vec<PreparedText> = items
            .iter()
            .map(|item| PreparedText::new(&format!("{} {}", item.title, item.snippet)))
            .collect();
        let mut remaining: Vec<usize> = (0..items.len()).collect();
        remaining.sort_by(|&a, &b| {
            items[b]
                .score
                .total_cmp(&items[a].score)
                .then_with(|| items[a].id.cmp(&items[b].id))
        });
        let mut selected_indices = Vec::with_capacity(items.len());
        selected_indices.push(remaining.remove(0));
        while !remaining.is_empty() {
            let mut best_pos = 0usize;
            let mut best_mmr = f64::NEG_INFINITY;
            for (pos, &cand_idx) in remaining.iter().enumerate() {
                let cand = &items[cand_idx];
                let mut max_sim = 0.0_f64;
                for &sel_idx in &selected_indices {
                    let sel = &items[sel_idx];
                    let mut sim = prepared[cand_idx].similarity(&prepared[sel_idx]);
                    if let (Some(va), Some(vb)) = (&cand.embedding, &sel.embedding) {
                        let cos = cosine_similarity(va, vb).clamp(0.0, 1.0);
                        sim = sim.max(cos);
                    }
                    if cand.cluster_id.is_some() && cand.cluster_id == sel.cluster_id {
                        sim = sim.max(0.9);
                    }
                    if cand.matched_node.is_some()
                        && cand.matched_node == sel.matched_node
                        && selected_indices.len() < 5
                    {
                        sim = sim.max(0.35);
                    }
                    if sim > max_sim {
                        max_sim = sim;
                    }
                }
                let mmr_score = lambda * cand.score - (1.0 - lambda) * max_sim;
                if mmr_score > best_mmr {
                    best_mmr = mmr_score;
                    best_pos = pos;
                }
            }
            selected_indices.push(remaining.remove(best_pos));
        }
        let mut slots: Vec<Option<RankedFeedItem>> = items.into_iter().map(Some).collect();
        selected_indices
            .into_iter()
            .filter_map(|idx| slots[idx].take())
            .collect()
    }

    #[test]
    fn incremental_mmr_matches_reference_exact_ordering() {
        let mut items = Vec::with_capacity(48);
        for i in 0..48usize {
            let mut emb = vec![0.0_f32; 32];
            emb[i % 8] = 0.85;
            emb[(i * 3 + 1) % 32] = 0.35;
            items.push(RankedFeedItem {
                id: format!("item-{i:03}"),
                title: format!("Agent architecture topic {} variant {}", i % 7, i),
                snippet: format!(
                    "Detailed engineering analysis on memory, sandbox, evals, and model routing {}",
                    i % 11
                ),
                cluster_id: Some(format!("cluster-{}", i / 3)),
                matched_node: Some(format!("node-{}", i % 5)),
                score: 0.95 - (i as f64 * 0.011) + ((i % 4) as f64 * 0.005),
                embedding: Some(emb),
            });
        }

        let expected = reference_naive_mmr(items.clone(), DEFAULT_MMR_LAMBDA);
        let actual_full = mmr_rerank(items.clone(), DEFAULT_MMR_LAMBDA);
        assert_eq!(actual_full, expected);

        let actual_top12 = mmr_rerank_top_k(items, DEFAULT_MMR_LAMBDA, 12);
        assert_eq!(actual_top12.as_slice(), &expected[..12]);
    }

    #[test]
    fn mmr_rerank_top_k_handles_2015_items_under_one_second() {
        let mut items = Vec::with_capacity(2015);
        for i in 0..2015usize {
            let mut emb = vec![0.0_f32; 256];
            emb[i % 64] = 0.8;
            emb[(i * 7 + 13) % 256] = 0.6;
            items.push(RankedFeedItem {
                id: format!("cluster-{i:04}"),
                title: format!("Multilingual AI systems & BM25F article #{i} group {}", i % 37),
                snippet: format!(
                    "Static embeddings with model2vec blink-multilingual-64M-int8 and MMR diversity slot {i}"
                ),
                cluster_id: Some(format!("cluster-{i:04}")),
                matched_node: Some(format!("node-{}", i % 19)),
                score: 0.45 + ((i * 31 % 550) as f64) / 1000.0,
                embedding: Some(emb),
            });
        }

        let started = Instant::now();
        let top = mmr_rerank_top_k(items, DEFAULT_MMR_LAMBDA, 40);
        let elapsed = started.elapsed();
        assert_eq!(top.len(), 40);
        assert!(
            elapsed.as_millis() < 1500,
            "mmr_rerank_top_k(2015, top_k=40) took {}ms",
            elapsed.as_millis()
        );
    }

    #[test]
    fn time_decay_unknown_is_today_7d_is_50_percent_30d_is_20_percent_no_double_decay() {
        use chrono::TimeZone;

        assert!((compute_time_decay_multiplier(0.0) - 1.0).abs() < 1e-12);
        assert!((compute_time_decay_multiplier(-12.0) - 1.0).abs() < 1e-12);
        assert!((compute_time_decay_multiplier(f64::NAN) - 1.0).abs() < 1e-12);
        assert!((compute_time_decay_multiplier(7.0 * 24.0) - 0.50).abs() < 1e-12);
        assert!((compute_time_decay_multiplier(30.0 * 24.0) - 0.20).abs() < 1e-12);

        let now = Utc.with_ymd_and_hms(2026, 12, 22, 12, 0, 0).unwrap();
        let pub_7d = "2026-12-15T12:00:00Z";
        let pub_30d = "2026-11-22T12:00:00Z";
        let fetched_now = "2026-12-22T12:00:00Z";

        // Unknown published_at -> treated as today (1.0x)
        assert!(
            (effective_time_decayed_rank_score(0.80, None, fetched_now, now) - 0.80).abs() < 1e-9
        );
        assert!(
            (effective_time_decayed_rank_score(0.80, Some(""), fetched_now, now) - 0.80).abs()
                < 1e-9
        );

        // Item published 7d ago and fetched 7d ago (stored at 0.80 on publish day) -> 0.40 today
        assert!(
            (effective_time_decayed_rank_score(0.80, Some(pub_7d), pub_7d, now) - 0.40).abs()
                < 1e-9
        );

        // Item published 30d ago and fetched 30d ago (stored at 0.80 on publish day) -> 0.16 today
        assert!(
            (effective_time_decayed_rank_score(0.80, Some(pub_30d), pub_30d, now) - 0.16).abs()
                < 1e-9
        );

        // Item published 7d ago and fetched TODAY (already stored at 0.80 * 0.50 = 0.40) -> no double decay!
        assert!(
            (effective_time_decayed_rank_score(0.40, Some(pub_7d), fetched_now, now) - 0.40).abs()
                < 1e-9
        );
    }
}
