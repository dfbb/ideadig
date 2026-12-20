//! Explainable multi-factor feed ranking and MMR diversity reranking.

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

/// Maps accumulated `entity_weights` rows for an item (source, author, node) into `[0.0, 1.0]`.
/// Returns `0.5` (neutral) when no historical feedback exists.
pub fn compute_history_score(weights: &[&EntityWeightRow]) -> f64 {
    if weights.is_empty() {
        return 0.5;
    }
    let total_delta: f64 = weights.iter().map(|row| row.weight_delta).sum();
    (1.0 / (1.0 + (-total_delta * 0.5).exp())).clamp(0.0, 1.0)
}

/// Computes the spec §5.4.1 weighted rank score in `[0.0, 1.0]`:
/// `0.35 * R_interest + 0.20 * T_fresh + 0.25 * G_novelty + 0.20 * F_history`.
pub fn compute_rank_score(input: &RankInput) -> f64 {
    let r_interest =
        (input.jev_relevant.clamp(0.0, 1.0) * input.node_weight.clamp(0.0, 1.0)).clamp(0.0, 1.0);
    let tau = freshness_tau_hours(&input.platform, input.is_long_form);
    let t_fresh = compute_freshness(input.age_hours, tau);
    let wiki_novelty = (1.0 - input.wiki_max_similarity.clamp(0.0, 1.0)).clamp(0.0, 1.0);
    let g_novelty = (0.7 * input.jev_info_gain.clamp(0.0, 1.0) + 0.3 * wiki_novelty).clamp(0.0, 1.0);
    let f_history = input.history_score.clamp(0.0, 1.0);

    (0.35 * r_interest + 0.20 * t_fresh + 0.25 * g_novelty + 0.20 * f_history).clamp(0.0, 1.0)
}

/// Performs greedy Maximal Marginal Relevance (MMR) reranking using
/// `last30days_core::dedupe::PreparedText::similarity` plus cluster/node repetition damping,
/// preventing near-duplicate stories from monopolizing top feed slots.
pub fn mmr_rerank(items: Vec<RankedFeedItem>, lambda: f64) -> Vec<RankedFeedItem> {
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

    let mut selected_indices: Vec<usize> = Vec::with_capacity(items.len());
    // Seed with the highest-scoring item.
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

        let chosen = remaining.remove(best_pos);
        selected_indices.push(chosen);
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
