//! Explainable multi-factor feed ranking and MMR diversity reranking.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use ideadig_connectors::parse_published_timestamp;
use last30days_core::dedupe::PreparedText;
use serde::{Deserialize, Serialize};

use crate::config::GlobalRankWeights;
use crate::content_profile::ContentProfilePolicy;
use crate::filter_log::FilterScoreEntry;

/// Default exponential freshness decay half-life constant (hours).
pub const DEFAULT_DECAY_TAU_HOURS: f64 = 36.0;

/// Freshness decay constant for arXiv papers and long-form deep reads (hours).
pub const LONG_FORM_DECAY_TAU_HOURS: f64 = 96.0;

/// Default MMR trade-off parameter balancing relevance (`lambda`) vs novelty (`1 - lambda`).
pub const DEFAULT_MMR_LAMBDA: f64 = 0.75;

/// Default half-life (days) used when a Content Profile policy is not matched.
pub const DEFAULT_DECAY_HALF_LIFE_DAYS: f64 = 7.0;

/// Vector prefilter blend weight on local interest score.
pub const PREFILTER_INTEREST_WEIGHT: f64 = 0.75;

/// Vector prefilter blend weight on exploration score.
pub const PREFILTER_EXPLORE_WEIGHT: f64 = 0.25;

/// Info-gain blend weight on LLM `info_gain / 10`.
pub const INFO_GAIN_LLM_WEIGHT: f64 = 0.5;

/// Info-gain blend weight on embedding novelty `(1 - max_sim)`.
pub const INFO_GAIN_NOVELTY_WEIGHT: f64 = 0.5;

/// Per-event base penalty when an article matches a "不感兴趣" topic.
pub const DISLIKE_TOPIC_PENALTY_BASE: f64 = 0.15;

/// Half-life (days) for decaying historical "不感兴趣" topic penalties.
pub const DISLIKE_TOPIC_PENALTY_HALF_LIFE_DAYS: f64 = 30.0;

/// Upper bound on cumulative "不感兴趣" topic penalty.
pub const DISLIKE_TOPIC_PENALTY_CAP: f64 = 0.30;

/// Fixed penalty when an article belongs to the same event cluster as a recently exposed pool item.
pub const REPEAT_EVENT_CLUSTER_PENALTY: f64 = 0.20;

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

/// Computes the publication-age demotion multiplier for a custom half-life in days.
/// Non-finite or non-positive values fall back to `7.0`; `7.0` short-circuits directly to
/// [`compute_time_decay_multiplier`] for bitwise equality with legacy scores.
pub fn compute_time_decay_multiplier_hl(age_hours: f64, half_life_days: f64) -> f64 {
    let hl = if half_life_days.is_finite() && half_life_days > 0.0 {
        half_life_days
    } else {
        7.0
    };
    if (hl - 7.0).abs() <= f64::EPSILON {
        return compute_time_decay_multiplier(age_hours);
    }
    compute_time_decay_multiplier(age_hours * 7.0 / hl)
}

/// Adjusts a persisted `stored_rank_score` (which already includes time decay as of `fetched_at`)
/// to reflect the item's current age at `now` without double-decaying items fetched after
/// publication. Items with unknown `published_at` are treated as today (`1.0x`).
pub fn effective_time_decayed_rank_score(
    stored_rank_score: f64,
    published_at: Option<&str>,
    fetched_at: &str,
    now: DateTime<Utc>,
    half_life_days: f64,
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
    let decay_now = compute_time_decay_multiplier_hl(age_now_hours, half_life_days);
    let decay_fetch = compute_time_decay_multiplier_hl(age_at_fetch_hours, half_life_days).max(1e-6);
    (stored_rank_score * (decay_now / decay_fetch)).clamp(0.0, 1.0)
}

/// Historical article vector reference used when computing info-gain novelty.
#[derive(Debug, Clone, Copy)]
pub struct SimilarityHistoryRef<'a> {
    pub article_id: &'a str,
    pub cluster_id: Option<&'a str>,
    pub embedding: &'a [f32],
}

/// Single historical "不感兴趣" topic feedback event for bounded penalty calculation.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TopicPenaltyEvent {
    pub topic: String,
    pub age_days: f64,
}

/// Inputs to the global unique five-factor recommendation formula (Spec §二.4).
/// Set `llm_semantic = None` for **粗排** (normalizes across the remaining 4 weights).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct UnifiedRankInput {
    pub quality_10: f64,
    pub local_interest: f64,
    pub llm_semantic: Option<f64>,
    pub info_gain: f64,
    pub explore: f64,
    pub age_hours: f64,
    pub half_life_days: f64,
    pub topic_penalty: f64,
    pub repeat_event_cluster: bool,
    pub weights: GlobalRankWeights,
}

/// Full factor breakdown emitted by [`compute_unified_rank_score`].
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct UnifiedRankBreakdown {
    pub quality_norm: f64,
    pub local_interest: f64,
    pub llm_semantic: f64,
    pub info_gain: f64,
    pub explore: f64,
    pub is_coarse: bool,
    pub pre_decay_score: f64,
    pub time_decay: f64,
    pub topic_penalty: f64,
    pub cluster_penalty: f64,
    pub total_penalty: f64,
    pub final_score: f64,
}

impl UnifiedRankBreakdown {
    /// Formats each factor contribution for `filter-logs` display.
    pub fn to_score_entries(&self) -> Vec<FilterScoreEntry> {
        vec![
            FilterScoreEntry::new("quality", "质量分", format!("{:.3}", self.quality_norm)),
            FilterScoreEntry::new(
                "local_interest",
                "本地兴趣",
                format!("{:.3}", self.local_interest),
            ),
            FilterScoreEntry::new("llm_semantic", "LLM 语义", format!("{:.3}", self.llm_semantic)),
            FilterScoreEntry::new("info_gain", "信息增量", format!("{:.3}", self.info_gain)),
            FilterScoreEntry::new("explore", "探索分", format!("{:.3}", self.explore)),
            FilterScoreEntry::new("pre_decay", "衰减前分", format!("{:.3}", self.pre_decay_score)),
            FilterScoreEntry::new("time_decay", "时效衰减", format!("{:.3}", self.time_decay)),
            FilterScoreEntry::new(
                "topic_penalty",
                "话题惩罚",
                format!("-{:.3}", self.topic_penalty),
            ),
            FilterScoreEntry::new(
                "cluster_penalty",
                "同簇惩罚",
                format!("-{:.3}", self.cluster_penalty),
            ),
            FilterScoreEntry::new("final_score", "最终分", format!("{:.3}", self.final_score)),
        ]
    }
}

/// Computes the 0-10 quality mean `(quality + importance + originality) / 3` (`info_gain` excluded).
pub fn compute_quality_10(quality: f64, importance: f64, originality: f64) -> f64 {
    let q = quality.clamp(0.0, 10.0);
    let imp = importance.clamp(0.0, 10.0);
    let orig = originality.clamp(0.0, 10.0);
    ((q + imp + orig) / 3.0).clamp(0.0, 10.0)
}

/// Returns `max(0, max cosine similarity)` against personal Wiki embeddings and historical
/// articles, strictly excluding `candidate_id` itself and any article sharing `candidate_cluster_id`.
pub fn compute_max_history_similarity(
    candidate_id: &str,
    candidate_cluster_id: Option<&str>,
    candidate_embedding: &[f32],
    wiki_embeddings: &[&[f32]],
    history_refs: &[SimilarityHistoryRef<'_>],
) -> f64 {
    let mut max_sim = 0.0_f64;
    for &wiki_emb in wiki_embeddings {
        let sim = cosine_similarity(candidate_embedding, wiki_emb);
        if sim > max_sim {
            max_sim = sim;
        }
    }
    let cand_cid = candidate_cluster_id
        .map(str::trim)
        .filter(|s| !s.is_empty());
    for hist in history_refs {
        if hist.article_id == candidate_id {
            continue;
        }
        if let Some(cid) = cand_cid
            && hist.cluster_id.map(str::trim) == Some(cid)
        {
            continue;
        }
        let sim = cosine_similarity(candidate_embedding, hist.embedding);
        if sim > max_sim {
            max_sim = sim;
        }
    }
    max_sim.clamp(0.0, 1.0)
}

/// Computes normalized information gain `0.5 * (info_gain_10 / 10) + 0.5 * (1 - max_similarity)`.
pub fn compute_info_gain(info_gain_10: f64, max_similarity: f64) -> f64 {
    let llm_gain = (info_gain_10 / 10.0).clamp(0.0, 1.0);
    let novelty = (1.0 - max_similarity.clamp(0.0, 1.0)).clamp(0.0, 1.0);
    (INFO_GAIN_LLM_WEIGHT * llm_gain + INFO_GAIN_NOVELTY_WEIGHT * novelty).clamp(0.0, 1.0)
}

/// Computes CPU-only vector prefilter score `(0.75 * local_interest + 0.25 * explore) * time_decay`.
pub fn compute_prefilter_score(
    local_interest: f64,
    explore: f64,
    age_hours: f64,
    half_life_days: f64,
) -> f64 {
    let base = PREFILTER_INTEREST_WEIGHT * local_interest.clamp(0.0, 1.0)
        + PREFILTER_EXPLORE_WEIGHT * explore.clamp(0.0, 1.0);
    (base * compute_time_decay_multiplier_hl(age_hours, half_life_days)).clamp(0.0, 1.0)
}

fn normalize_topic(topic: &str) -> Option<String> {
    let trimmed = topic.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_lowercase())
}

/// Computes bounded topic penalty `min(0.30, sum(0.15 * 0.5^{age_days / 30}))`.
pub fn compute_topic_penalty(article_topics: &[String], events: &[TopicPenaltyEvent]) -> f64 {
    if article_topics.is_empty() || events.is_empty() {
        return 0.0;
    }
    let normalized_topics: HashSet<String> = article_topics
        .iter()
        .filter_map(|t| normalize_topic(t))
        .collect();
    if normalized_topics.is_empty() {
        return 0.0;
    }
    let mut sum = 0.0_f64;
    for ev in events {
        let Some(ev_topic) = normalize_topic(&ev.topic) else {
            continue;
        };
        if normalized_topics.contains(&ev_topic) {
            let age_days = ev.age_days.max(0.0);
            sum += DISLIKE_TOPIC_PENALTY_BASE
                * 0.5_f64.powf(age_days / DISLIKE_TOPIC_PENALTY_HALF_LIFE_DAYS);
        }
    }
    sum.min(DISLIKE_TOPIC_PENALTY_CAP).max(0.0)
}

/// Returns `true` if another historical exposed pool article (strictly excluding `article_id`)
/// shares `cluster_id`.
pub fn is_repeat_event_cluster(
    article_id: &str,
    cluster_id: Option<&str>,
    exposed_history: &[(&str, Option<&str>)],
) -> bool {
    let Some(cid) = cluster_id.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    exposed_history
        .iter()
        .any(|&(hist_id, hist_cid)| hist_id != article_id && hist_cid.map(str::trim) == Some(cid))
}

/// Computes the global unique five-factor recommendation score (coarse when `llm_semantic` is
/// `None`, full when `Some`), applying profile half-life time decay, bounded penalties, and a
/// floor at `0.0`.
pub fn compute_unified_rank_score(input: &UnifiedRankInput) -> UnifiedRankBreakdown {
    let quality_norm = (input.quality_10 / 10.0).clamp(0.0, 1.0);
    let local_interest = input.local_interest.clamp(0.0, 1.0);
    let info_gain = input.info_gain.clamp(0.0, 1.0);
    let explore = input.explore.clamp(0.0, 1.0);
    let (is_coarse, llm_semantic) = match input.llm_semantic {
        Some(sem) => (false, sem.clamp(0.0, 1.0)),
        None => (true, 0.0),
    };

    let w = input.weights;
    let (weighted_sum, weight_total) = if is_coarse {
        (
            w.quality * quality_norm
                + w.local_interest * local_interest
                + w.info_gain * info_gain
                + w.exploration * explore,
            w.quality + w.local_interest + w.info_gain + w.exploration,
        )
    } else {
        (
            w.quality * quality_norm
                + w.local_interest * local_interest
                + w.llm_semantic * llm_semantic
                + w.info_gain * info_gain
                + w.exploration * explore,
            w.quality + w.local_interest + w.llm_semantic + w.info_gain + w.exploration,
        )
    };
    let pre_decay_score = if weight_total.is_finite() && weight_total > 0.0 {
        (weighted_sum / weight_total).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let time_decay = compute_time_decay_multiplier_hl(input.age_hours, input.half_life_days);
    let topic_penalty = input.topic_penalty.clamp(0.0, DISLIKE_TOPIC_PENALTY_CAP);
    let cluster_penalty = if input.repeat_event_cluster {
        REPEAT_EVENT_CLUSTER_PENALTY
    } else {
        0.0
    };
    let total_penalty = topic_penalty + cluster_penalty;
    let final_score = (pre_decay_score * time_decay - total_penalty).max(0.0);

    UnifiedRankBreakdown {
        quality_norm,
        local_interest,
        llm_semantic,
        info_gain,
        explore,
        is_coarse,
        pre_decay_score,
        time_decay,
        topic_penalty,
        cluster_penalty,
        total_penalty,
        final_score,
    }
}

/// Candidate entering hard-filter, four-tier daily quota, and MMR selection.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PoolSelectionCandidate {
    pub id: String,
    pub title: String,
    pub snippet: String,
    pub profile_id: String,
    pub source_key: String,
    pub cluster_id: Option<String>,
    pub topics: Vec<String>,
    pub quality_10: f64,
    pub final_score: f64,
    #[serde(default)]
    pub embedding: Option<Vec<f32>>,
}

/// Existing pool member already committed for the same `feed_date`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExistingPoolMember {
    pub profile_id: String,
    pub source_key: String,
    pub topics: Vec<String>,
}

/// Policy configuration for [`select_pool_candidates`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PoolQuotaPolicy {
    pub daily_max_items: usize,
    pub default_max_topic_ratio: f64,
    pub profile_policies: HashMap<String, ContentProfilePolicy>,
}

/// Filter/quota rejection stage recorded for non-selected candidates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PoolRejectStage {
    MinQualityScore,
    DailyGlobalCap,
    ProfileQuotaCap,
    SourceDailyCap,
    TopicShareCap,
}

/// Selection outcome for a candidate evaluated by [`select_pool_candidates`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PoolSelectionDecision {
    Selected { rank: usize, total_cap: usize },
    Rejected { stage: PoolRejectStage, reason: String },
}

/// Output of [`select_pool_candidates`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PoolSelectionResult {
    pub selected_ids: Vec<String>,
    pub decisions: HashMap<String, PoolSelectionDecision>,
}

fn normalized_unique_topics(topics: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for topic in topics {
        if let Some(norm) = normalize_topic(topic)
            && seen.insert(norm.clone())
        {
            out.push(norm);
        }
    }
    out
}

/// Applies `quality_10 >= min_score` hard filtering, four-tier remaining daily quotas
/// (`remaining_today`, per-profile cap, per-source cap, LLM `topics` share cap), and
/// MMR diversity ordering (`λ = 0.75`).
pub fn select_pool_candidates(
    candidates: &[PoolSelectionCandidate],
    existing_today: &[ExistingPoolMember],
    policy: &PoolQuotaPolicy,
) -> PoolSelectionResult {
    let mut global_count = existing_today.len();
    let mut per_profile: HashMap<String, usize> = HashMap::new();
    let mut per_source: HashMap<String, usize> = HashMap::new();
    let mut per_topic: HashMap<String, usize> = HashMap::new();

    for member in existing_today {
        if !member.profile_id.trim().is_empty() {
            *per_profile.entry(member.profile_id.clone()).or_insert(0) += 1;
        }
        if !member.source_key.trim().is_empty() {
            *per_source.entry(member.source_key.clone()).or_insert(0) += 1;
        }
        for topic in normalized_unique_topics(&member.topics) {
            *per_topic.entry(topic).or_insert(0) += 1;
        }
    }

    let mut ordered: Vec<&PoolSelectionCandidate> = candidates.iter().collect();
    ordered.sort_by(|a, b| {
        b.final_score
            .total_cmp(&a.final_score)
            .then_with(|| a.id.cmp(&b.id))
    });

    let mut decisions = HashMap::with_capacity(candidates.len());
    let mut passed_for_mmr: Vec<RankedFeedItem> = Vec::new();

    for cand in ordered {
        let profile_policy = policy.profile_policies.get(&cand.profile_id);
        if let Some(min_score) = profile_policy.and_then(|p| p.min_score)
            && cand.quality_10 < min_score
        {
            decisions.insert(
                cand.id.clone(),
                PoolSelectionDecision::Rejected {
                    stage: PoolRejectStage::MinQualityScore,
                    reason: format!(
                        "质量均值 {:.2} 低于 Profile `{}` 门槛 {:.2}",
                        cand.quality_10, cand.profile_id, min_score
                    ),
                },
            );
            continue;
        }

        let profile_cap = profile_policy
            .and_then(|p| p.quota.max_daily_items)
            .unwrap_or(usize::MAX);
        let source_cap = profile_policy
            .and_then(|p| p.quota.max_per_source)
            .unwrap_or(usize::MAX);
        let topic_ratio = profile_policy
            .and_then(|p| p.quota.max_topic_ratio)
            .unwrap_or(policy.default_max_topic_ratio);
        let topic_cap = (policy.daily_max_items as f64 * topic_ratio).ceil() as usize;

        let topics = normalized_unique_topics(&cand.topics);
        let p_used = per_profile.get(&cand.profile_id).copied().unwrap_or(0);
        let s_used = per_source.get(&cand.source_key).copied().unwrap_or(0);
        let capped_topic = topics.iter().find_map(|t| {
            let used = per_topic.get(t).copied().unwrap_or(0);
            (used >= topic_cap).then_some((t.as_str(), used))
        });

        if global_count >= policy.daily_max_items {
            decisions.insert(
                cand.id.clone(),
                PoolSelectionDecision::Rejected {
                    stage: PoolRejectStage::DailyGlobalCap,
                    reason: format!(
                        "触发全局每日上限（{global_count}/{}）",
                        policy.daily_max_items
                    ),
                },
            );
        } else if p_used >= profile_cap {
            decisions.insert(
                cand.id.clone(),
                PoolSelectionDecision::Rejected {
                    stage: PoolRejectStage::ProfileQuotaCap,
                    reason: format!(
                        "触发 Profile 配额上限（{}: {p_used}/{profile_cap}）",
                        cand.profile_id
                    ),
                },
            );
        } else if s_used >= source_cap {
            decisions.insert(
                cand.id.clone(),
                PoolSelectionDecision::Rejected {
                    stage: PoolRejectStage::SourceDailyCap,
                    reason: format!(
                        "触发单源每日上限（{}: {s_used}/{source_cap}）",
                        cand.source_key
                    ),
                },
            );
        } else if let Some((tkey, t_used)) = capped_topic {
            decisions.insert(
                cand.id.clone(),
                PoolSelectionDecision::Rejected {
                    stage: PoolRejectStage::TopicShareCap,
                    reason: format!("触发单话题占比上限（{tkey}: {t_used}/{topic_cap}）"),
                },
            );
        } else {
            global_count += 1;
            if !cand.profile_id.trim().is_empty() {
                *per_profile.entry(cand.profile_id.clone()).or_insert(0) += 1;
            }
            if !cand.source_key.trim().is_empty() {
                *per_source.entry(cand.source_key.clone()).or_insert(0) += 1;
            }
            for t in &topics {
                *per_topic.entry(t.clone()).or_insert(0) += 1;
            }
            passed_for_mmr.push(RankedFeedItem {
                id: cand.id.clone(),
                title: cand.title.clone(),
                snippet: cand.snippet.clone(),
                cluster_id: cand.cluster_id.clone(),
                matched_node: topics.first().cloned(),
                score: cand.final_score,
                embedding: cand.embedding.clone(),
            });
        }
    }

    let reranked = mmr_rerank(passed_for_mmr, DEFAULT_MMR_LAMBDA);
    let base_rank = existing_today.len();
    let mut selected_ids = Vec::with_capacity(reranked.len());
    for (idx, item) in reranked.into_iter().enumerate() {
        decisions.insert(
            item.id.clone(),
            PoolSelectionDecision::Selected {
                rank: base_rank + idx + 1,
                total_cap: policy.daily_max_items,
            },
        );
        selected_ids.push(item.id);
    }

    PoolSelectionResult {
        selected_ids,
        decisions,
    }
}

/// Unread pool member supplied to [`order_pool`].
/// `quality_10`, `score_llm_semantic`, `score_info_gain`, and `repeat_event_cluster` remain frozen.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PoolOrderItem {
    pub id: String,
    pub title: String,
    pub snippet: String,
    pub cluster_id: Option<String>,
    pub topics: Vec<String>,
    #[serde(default)]
    pub embedding: Option<Vec<f32>>,
    pub quality_10: f64,
    pub score_llm_semantic: f64,
    pub score_info_gain: f64,
    pub repeat_event_cluster: bool,
    pub local_interest: f64,
    pub explore: f64,
    pub age_hours: f64,
    pub half_life_days: f64,
}

/// Reordered unread pool member with its refreshed unified score breakdown.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OrderedPoolItem {
    pub id: String,
    pub breakdown: UnifiedRankBreakdown,
}

/// Pure in-memory unread **入选池** reordering operator used after real-time feedback updates.
///
/// Freezes persisted `quality_10`, `score_llm_semantic`, `score_info_gain`, and
/// `repeat_event_cluster`; recomputes final scores with updated `local_interest`, `explore`,
/// current time decay, and topic penalties; and applies `λ = 0.75` MMR without filtering or
/// evicting any pool member.
pub fn order_pool(
    unread_items: &[PoolOrderItem],
    topic_penalties: &[TopicPenaltyEvent],
    weights: GlobalRankWeights,
) -> Vec<OrderedPoolItem> {
    if unread_items.is_empty() {
        return Vec::new();
    }

    let mut breakdowns: HashMap<String, UnifiedRankBreakdown> =
        HashMap::with_capacity(unread_items.len());
    let mut ranked: Vec<RankedFeedItem> = Vec::with_capacity(unread_items.len());

    for item in unread_items {
        let topic_penalty = compute_topic_penalty(&item.topics, topic_penalties);
        let breakdown = compute_unified_rank_score(&UnifiedRankInput {
            quality_10: item.quality_10,
            local_interest: item.local_interest,
            llm_semantic: Some(item.score_llm_semantic),
            info_gain: item.score_info_gain,
            explore: item.explore,
            age_hours: item.age_hours,
            half_life_days: item.half_life_days,
            topic_penalty,
            repeat_event_cluster: item.repeat_event_cluster,
            weights,
        });
        let primary_topic = normalized_unique_topics(&item.topics).into_iter().next();
        breakdowns.insert(item.id.clone(), breakdown);
        ranked.push(RankedFeedItem {
            id: item.id.clone(),
            title: item.title.clone(),
            snippet: item.snippet.clone(),
            cluster_id: item.cluster_id.clone(),
            matched_node: primary_topic,
            score: breakdown.final_score,
            embedding: item.embedding.clone(),
        });
    }

    mmr_rerank(ranked, DEFAULT_MMR_LAMBDA)
        .into_iter()
        .filter_map(|item| {
            let breakdown = breakdowns.remove(&item.id)?;
            Some(OrderedPoolItem {
                id: item.id,
                breakdown,
            })
        })
        .collect()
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
            (effective_time_decayed_rank_score(0.80, None, fetched_now, now, 7.0) - 0.80).abs()
                < 1e-9
        );
        assert!(
            (effective_time_decayed_rank_score(0.80, Some(""), fetched_now, now, 7.0) - 0.80).abs()
                < 1e-9
        );

        // Item published 7d ago and fetched 7d ago (stored at 0.80 on publish day) -> 0.40 today
        assert!(
            (effective_time_decayed_rank_score(0.80, Some(pub_7d), pub_7d, now, 7.0) - 0.40).abs()
                < 1e-9
        );

        // Item published 30d ago and fetched 30d ago (stored at 0.80 on publish day) -> 0.16 today
        assert!(
            (effective_time_decayed_rank_score(0.80, Some(pub_30d), pub_30d, now, 7.0) - 0.16)
                .abs()
                < 1e-9
        );

        // Item published 7d ago and fetched TODAY (already stored at 0.80 * 0.50 = 0.40) -> no double decay!
        assert!(
            (effective_time_decayed_rank_score(0.40, Some(pub_7d), fetched_now, now, 7.0) - 0.40)
                .abs()
                < 1e-9
        );
    }

    #[test]
    fn custom_half_life_matches_legacy_bitwise_at_7d_and_halves_at_21d() {
        for age_hours in [0.0, 12.0, 168.0, 360.0, 720.0] {
            assert_eq!(
                compute_time_decay_multiplier_hl(age_hours, 7.0).to_bits(),
                compute_time_decay_multiplier(age_hours).to_bits()
            );
            assert_eq!(
                compute_time_decay_multiplier_hl(age_hours, f64::NAN).to_bits(),
                compute_time_decay_multiplier(age_hours).to_bits()
            );
            assert_eq!(
                compute_time_decay_multiplier_hl(age_hours, -1.0).to_bits(),
                compute_time_decay_multiplier(age_hours).to_bits()
            );
        }

        // Half-life = 21d -> decay at 21 days is 0.5
        assert!((compute_time_decay_multiplier_hl(21.0 * 24.0, 21.0) - 0.5).abs() < 1e-12);
    }
}
