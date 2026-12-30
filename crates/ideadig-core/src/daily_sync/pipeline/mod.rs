//! Unified recommendation ranking pipeline and pool-only deep analysis orchestration (C1).

mod data_loaders;
mod deep_analyze;
mod helpers;

pub(crate) use helpers::run_llm_queue;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use chrono::{DateTime, Utc};
use ideadig_connectors::{RawFeedItem, SocialConnector};
use serde_json::json;
use tokio::sync::mpsc;
use tracing::warn;
use uuid::Uuid;

use self::helpers::{
    compute_age_hours, feed_cache_entry, first_blocked_topic, is_source_blocked,
    quota_rows_to_existing_members, quota_source_key, upsert_id,
};
use crate::config::{GlobalRankWeights, RecommendationConfig, load_settings};
use crate::content_profile::ContentProfileCatalog;
use crate::db::{ArticleRerankUpdate, ArticleUnderstandingUpdate, Database};
use crate::dedupe::{
    DedupeLayer, ThreeLayerCandidate, canonicalize_url, dedupe_and_cluster_three_layer,
};
use crate::error::{CoreError, Result};
use crate::feedback::FeedPoolAndFeedback;
use crate::filter_log::{
    FilterBatchArtifact, FilterLogSession, FilterScoreEntry, FilterStage, FilterTrack,
};
use crate::llm::{LlmClient, LlmJsonTrace};
use crate::local_ranker::{EmbedCacheItem, LocalInterestModel};
use crate::paths::AppPaths;
use crate::prompts::{
    P25_BATCH_SIZE, P25Candidate, P25ItemOutput, P26_BATCH_SIZE, P26Candidate, P26ItemOutput,
    p25_understand_and_score_batch, p26_rerank_batch, parse_p25_response, parse_p26_response,
};
use crate::ranking::{
    OrderedPoolItem, PoolOrderItem, PoolQuotaPolicy, PoolSelectionCandidate, PoolSelectionDecision,
    SimilarityHistoryRef, TopicPenaltyEvent, UnifiedRankBreakdown, UnifiedRankInput,
    compute_info_gain, compute_max_history_similarity, compute_prefilter_score, compute_quality_10,
    compute_topic_penalty, compute_unified_rank_score, is_repeat_event_cluster, order_pool,
    select_pool_candidates,
};
use crate::wiki::WikiStore;
use super::SyncProgress;

const CROSS_DAY_DEDUPE_HOURS: i64 = 72;
const CROSS_DAY_CANDIDATE_SCAN_LIMIT: usize = 1000;
const HISTORY_SIMILARITY_DAYS: i64 = 7;
const HISTORY_WIKI_MAX_PAGES: usize = 200;
const HYDRATE_CONCURRENCY: usize = 2;
const MAX_TOOL_REQUESTS_CAP: usize = 3;
const ENRICHMENT_WEB_TIMEOUT_SECS: u64 = 10;
const NOVEL_INFO_GAIN_THRESHOLD: f64 = 0.75;


#[derive(Debug, Clone)]
pub struct PipelineCandidate {
    pub source_id: Option<String>,
    pub source_title: Option<String>,
    pub raw: RawFeedItem,
    pub static_route_profile_id: Option<String>,
    pub is_just_persisted_rss: bool,
}

/// Execution context for one [`RecommenderPipeline::run`] batch.
#[derive(Debug, Clone)]
pub struct PipelineInput {
    pub feed_date: String,
    pub now: DateTime<Utc>,
    pub candidates: Vec<PipelineCandidate>,
    pub run_id: String,
    pub debug_log: bool,
}

/// Observability summary returned by [`RecommenderPipeline::run`].
#[derive(Debug, Clone, Default)]
pub struct PipelineStats {
    pub clusters_total: usize,
    pub exact_duplicates_skipped: usize,
    pub prefilter_kept: usize,
    pub remaining_today: usize,
    pub k_round: usize,
    pub m_round: usize,
    pub llm_skipped_pool_full: bool,
    pub understood_count: usize,
    pub blocked_topic_filtered: usize,
    pub reranked_count: usize,
    pub selected_count: usize,
    pub hydrated_count: usize,
    pub deep_analyzed_count: usize,
    pub novel_candidates_added: usize,
    pub selected_ids: Vec<String>,
    pub errors: Vec<String>,
}

struct PreparedCandidate {
    canonical_url: String,
    cand: PipelineCandidate,
    embedding: Vec<f32>,
    local_interest: f64,
    explore: f64,
    age_hours: f64,
    half_life_days: f64,
    prefilter_score: f64,
    cluster_id: Option<String>,
}

struct UnderstoodItem {
    key: String,
    article_id: String,
    p25: P25ItemOutput,
    quality_10: f64,
    info_gain: f64,
    topic_penalty: f64,
    repeat_event_cluster: bool,
    half_life_days: f64,
    coarse_breakdown: UnifiedRankBreakdown,
    final_breakdown: Option<UnifiedRankBreakdown>,
    recommend_reason: Option<String>,
}

/// Deep module owning three-layer dedupe, zero-LLM vector prefiltering, `P25` understanding
/// and scoring, coarse ranking, `P26` LLM reranking, quota/MMR pool commit, and pool-only
/// deep analysis (`P24` + slimmed `P06`).
#[derive(Clone)]
pub struct RecommenderPipeline {
    paths: AppPaths,
    db: Arc<Database>,
    llm: LlmClient,
    local_model: Arc<LocalInterestModel>,
    profile_catalog: Arc<ContentProfileCatalog>,
    social: Option<SocialConnector>,
    wiki_store: Option<Arc<WikiStore>>,
    recommendation: Option<RecommendationConfig>,
}

impl RecommenderPipeline {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        paths: AppPaths,
        db: Arc<Database>,
        llm: LlmClient,
        local_model: Arc<LocalInterestModel>,
        profile_catalog: Arc<ContentProfileCatalog>,
        social: Option<SocialConnector>,
        wiki_store: Option<Arc<WikiStore>>,
    ) -> Self {
        Self {
            paths,
            db,
            llm,
            local_model,
            profile_catalog,
            social,
            wiki_store,
            recommendation: None,
        }
    }

    pub fn with_recommendation(mut self, recommendation: RecommendationConfig) -> Self {
        self.recommendation = Some(recommendation);
        self
    }

    /// Pure in-memory unread **入选池** reordering operator delegated by `FeedPoolAndFeedback`.
    pub fn order_pool(
        unread_items: &[PoolOrderItem],
        topic_penalties: &[TopicPenaltyEvent],
        weights: GlobalRankWeights,
    ) -> Vec<OrderedPoolItem> {
        order_pool(unread_items, topic_penalties, weights)
    }

    /// Runs the unified ranking pipeline over a batch of non-bookmark candidates.
    pub async fn run(
        &self,
        input: PipelineInput,
        _progress_tx: Option<mpsc::Sender<SyncProgress>>,
    ) -> Result<PipelineStats> {
        let recommendation = match &self.recommendation {
            Some(cfg) => cfg.clone(),
            None => load_settings(&self.paths)
                .map(|s| s.recommendation)
                .unwrap_or_default(),
        };
        let catalog_snap = self.profile_catalog.snapshot();
        let daily_max = catalog_snap.config.daily_max_items.max(1);
        let existing_today_rows = self.db.list_pool_articles(&input.feed_date)?;
        let remaining_today = daily_max.saturating_sub(existing_today_rows.len());
        let k_budget = recommendation.effective_prefilter_budget_k(daily_max);
        let m_budget = recommendation.rerank_budget_m.max(1);
        let k_round = if remaining_today == 0 {
            0
        } else {
            k_budget
                .saturating_mul(remaining_today)
                .div_ceil(daily_max)
        };
        let m_round = if remaining_today == 0 {
            0
        } else {
            m_budget
                .saturating_mul(remaining_today)
                .div_ceil(daily_max)
                .min(k_round)
        };

        let mut stats = PipelineStats {
            remaining_today,
            k_round,
            m_round,
            ..Default::default()
        };

        // External bookmarks never enter the recommendation pipeline.
        let candidates: Vec<PipelineCandidate> = input
            .candidates
            .into_iter()
            .filter(|c| !c.raw.is_bookmark && !canonicalize_url(&c.raw.url).is_empty())
            .collect();
        if candidates.is_empty() {
            return Ok(stats);
        }

        let mut filter_log = FilterLogSession::new(
            &self.paths,
            input.debug_log,
            &input.run_id,
            &input.feed_date,
        );

        let blocked_sources = self.load_blocked_sources()?;

        // Precompute 256-dim embeddings via canonical EmbedCacheItem::article truncation without
        // writing orphan `cand:` rows or clobbering existing `feed:{id}` entries before dedupe.
        let mut prepared = Vec::with_capacity(candidates.len());
        let mut existing_cache_lookups: Vec<(String, EmbedCacheItem)> = Vec::new();
        let mut unique_items: Vec<(String, EmbedCacheItem)> = Vec::new();
        let mut seen_urls = HashSet::new();
        let mut just_persisted_rss_urls = HashSet::new();
        for (idx, cand) in candidates.into_iter().enumerate() {
            let canon = canonicalize_url(&cand.raw.url);
            if cand.is_just_persisted_rss {
                just_persisted_rss_urls.insert(canon.clone());
            }
            if seen_urls.insert(canon.clone()) {
                if let Some((existing_id, false)) = self.db.find_existing_feed_item_by_url_or_uid(
                    &cand.raw.platform,
                    &cand.raw.external_id,
                    &canon,
                )? {
                    let cache_item =
                        EmbedCacheItem::article(&existing_id, &cand.raw.title, &cand.raw.content);
                    existing_cache_lookups.push((canon.clone(), cache_item));
                } else {
                    let cache_item =
                        EmbedCacheItem::article(&canon, &cand.raw.title, &cand.raw.content);
                    unique_items.push((canon.clone(), cache_item));
                }
            }
            let key = format!("c{idx}");
            prepared.push((key, canon, cand));
        }

        let dim = self.local_model.dim();
        let mut emb_by_url: HashMap<String, Vec<f32>> = HashMap::with_capacity(seen_urls.len());
        let mut miss_urls: Vec<String> = Vec::new();
        let mut miss_items: Vec<EmbedCacheItem> = Vec::new();
        if !existing_cache_lookups.is_empty() {
            let keys: Vec<String> = existing_cache_lookups
                .iter()
                .map(|(_, item)| item.key.clone())
                .collect();
            let cached = self
                .db
                .get_embeddings_batch(self.local_model.model_id(), &keys)?;
            for (canon, item) in existing_cache_lookups {
                let hash = crate::local_ranker::canonical_embedding_hash(
                    &item.tag,
                    &item.title,
                    &item.body,
                );
                if let Some((cached_hash, vec)) = cached.get(&item.key)
                    && cached_hash == &hash
                    && vec.len() == dim
                {
                    emb_by_url.insert(canon, vec.clone());
                } else {
                    miss_urls.push(canon);
                    miss_items.push(item);
                }
            }
        }
        for (canon, item) in unique_items {
            miss_urls.push(canon);
            miss_items.push(item);
        }
        if !miss_items.is_empty() {
            let ephemeral_db = Database::open_in_memory()?;
            let encoded = self
                .local_model
                .embed_title_body_cached(&ephemeral_db, &miss_items)?;
            for (canon, vec) in miss_urls.into_iter().zip(encoded) {
                emb_by_url.insert(canon, vec);
            }
        }

        let mut prep_by_key: HashMap<String, PreparedCandidate> =
            HashMap::with_capacity(prepared.len());
        let mut three_layer_cands = Vec::with_capacity(prepared.len());
        for (key, canon, cand) in prepared {
            let embedding = emb_by_url
                .get(&canon)
                .cloned()
                .unwrap_or_else(|| vec![0.0; dim]);
            let score = self.local_model.score_embedding(
                &embedding,
                cand.source_id.as_deref(),
                &cand.raw.platform,
                cand.raw.author.as_deref(),
            );
            let age_hours = compute_age_hours(cand.raw.published_at.as_deref(), input.now);
            let half_life_days = self
                .profile_catalog
                .half_life_days(cand.static_route_profile_id.as_deref());
            let prefilter_score = compute_prefilter_score(
                score.local_interest,
                score.explore,
                age_hours,
                half_life_days,
            );
            three_layer_cands.push(ThreeLayerCandidate {
                key: key.clone(),
                canonical_url: canon.clone(),
                platform: cand.raw.platform.clone(),
                external_id: cand.raw.external_id.clone(),
                title: cand.raw.title.clone(),
                content: cand.raw.content.clone(),
                published_at: cand.raw.published_at.clone(),
                fetched_at: Some(input.now.to_rfc3339()),
                prefilter_score,
                embedding: Some(embedding.clone()),
                simhash: None,
            });
            if filter_log.is_enabled() {
                let track = if cand.is_just_persisted_rss {
                    FilterTrack::Rss
                } else {
                    FilterTrack::from_item(&cand.raw.platform, false)
                };
                filter_log.ensure_item(
                    &canon,
                    track,
                    &cand.raw.title,
                    &cand.raw.platform,
                    cand.source_title.as_deref(),
                );
            }
            prep_by_key.insert(
                key,
                PreparedCandidate {
                    canonical_url: canon,
                    cand,
                    embedding,
                    local_interest: score.local_interest,
                    explore: score.explore,
                    age_hours,
                    half_life_days,
                    prefilter_score,
                    cluster_id: None,
                },
            );
        }

        // Cross-day L1/L2/L3 reference set (excluding rows just inserted by Stage 1a in this run).
        let existing_refs =
            self.load_cross_day_refs(input.now, &just_persisted_rss_urls, &three_layer_cands)?;
        let dedupe_now = input.now;
        let report = tokio::task::spawn_blocking(move || {
            dedupe_and_cluster_three_layer(&three_layer_cands, &existing_refs, dedupe_now)
        })
        .await
        .map_err(|e| CoreError::Internal(format!("three-layer dedupe panicked: {e}")))?;

        stats.clusters_total = report.clusters.len();
        let mut surviving_primary_ids: Vec<(String, String)> = Vec::new(); // (key, article_id)
        let mut embeddings_to_cache: Vec<(String, String, Vec<f32>)> = Vec::new();

        // Persist exact cross-day matches (L1/L2 skip LLM; L3 links to existing cluster).
        for m in &report.existing_matches {
            let Some(item) = prep_by_key.get_mut(&m.candidate_key) else {
                continue;
            };
            let simhash = report.simhashes.get(&m.candidate_key).copied();
            match m.layer {
                DedupeLayer::L1CanonicalUrl | DedupeLayer::L2SimHash => {
                    stats.exact_duplicates_skipped += 1;
                    if matches!(m.layer, DedupeLayer::L2SimHash) {
                        let outcome = self.upsert_non_pool_article(
                            item,
                            simhash,
                            m.cluster_id.as_deref(),
                            m.cluster_primary_id
                                .as_deref()
                                .or(Some(m.existing_article_id.as_str())),
                            &input.feed_date,
                            input.now,
                        )?;
                        let aid = upsert_id(&outcome);
                        filter_log.set_item_id(&item.canonical_url, &aid);
                    }
                    let reason = format!(
                        "跨日 {:?} 命中已有文章 {}",
                        m.layer, m.existing_article_id
                    );
                    filter_log.record_stage_step(
                        &item.canonical_url,
                        FilterStage::DedupeCluster,
                        "skipped",
                        "three-layer dedupe (L1/L2/L3)",
                        None,
                        Vec::new(),
                        reason.clone(),
                        None,
                        None,
                    );
                    filter_log.set_final(&item.canonical_url, "duplicate_skipped", reason, None, None);
                }
                DedupeLayer::L3EventCluster => {
                    let primary_ref = m
                        .cluster_primary_id
                        .as_deref()
                        .unwrap_or(m.existing_article_id.as_str());
                    item.cluster_id = m.cluster_id.clone();
                    let outcome = self.upsert_non_pool_article(
                        item,
                        simhash,
                        m.cluster_id.as_deref(),
                        Some(primary_ref),
                        &input.feed_date,
                        input.now,
                    )?;
                    let aid = upsert_id(&outcome);
                    filter_log.set_item_id(&item.canonical_url, &aid);
                    embeddings_to_cache.push(feed_cache_entry(&aid, item));
                    let reason = format!("归入跨日事件簇，挂载至主文 {primary_ref}");
                    filter_log.record_stage_step(
                        &item.canonical_url,
                        FilterStage::DedupeCluster,
                        "filtered",
                        "L3 cross-day event cluster",
                        None,
                        m.cosine_similarity
                            .map(|sim| {
                                vec![FilterScoreEntry::new(
                                    "cluster_cos",
                                    "事件余弦相似度",
                                    format!("{sim:.4}"),
                                )]
                            })
                            .unwrap_or_default(),
                        reason.clone(),
                        None,
                        None,
                    );
                    filter_log.set_final(&item.canonical_url, "cluster_secondary", reason, None, None);
                }
            }
        }

        // Persist new clusters: primary first, then related coverage with cluster_primary_id.
        for cluster in &report.clusters {
            let primary_id = {
                let Some(primary) = prep_by_key.get_mut(&cluster.primary_key) else {
                    continue;
                };
                primary.cluster_id = Some(cluster.cluster_id.clone());
                let outcome = self.upsert_non_pool_article(
                    primary,
                    Some(cluster.primary_simhash),
                    Some(&cluster.cluster_id),
                    None,
                    &input.feed_date,
                    input.now,
                )?;
                let pid = upsert_id(&outcome);
                filter_log.set_item_id(&primary.canonical_url, &pid);
                embeddings_to_cache.push(feed_cache_entry(&pid, primary));
                filter_log.record_stage_step(
                    &primary.canonical_url,
                    FilterStage::DedupeCluster,
                    "passed",
                    "three-layer dedupe (L1/L2/L3)",
                    None,
                    vec![FilterScoreEntry::new(
                        "cluster_related_count",
                        "其他报道数",
                        cluster.related_keys.len().to_string(),
                    )],
                    format!(
                        "保留为事件簇主文（其他报道 {} 篇）",
                        cluster.related_keys.len()
                    ),
                    None,
                    None,
                );
                pid
            };
            surviving_primary_ids.push((cluster.primary_key.clone(), primary_id.clone()));

            for rel_key in &cluster.related_keys {
                let Some(rel) = prep_by_key.get_mut(rel_key) else {
                    continue;
                };
                rel.cluster_id = Some(cluster.cluster_id.clone());
                let rel_simhash = report.simhashes.get(rel_key).copied();
                let rel_outcome = self.upsert_non_pool_article(
                    rel,
                    rel_simhash,
                    Some(&cluster.cluster_id),
                    Some(&primary_id),
                    &input.feed_date,
                    input.now,
                )?;
                let rel_id = upsert_id(&rel_outcome);
                filter_log.set_item_id(&rel.canonical_url, &rel_id);
                embeddings_to_cache.push(feed_cache_entry(&rel_id, rel));
                let reason = format!("同事件簇其他报道，挂载至主文 {primary_id}");
                filter_log.record_stage_step(
                    &rel.canonical_url,
                    FilterStage::DedupeCluster,
                    "filtered",
                    "L3 same-event clustering",
                    None,
                    Vec::new(),
                    reason.clone(),
                    None,
                    None,
                );
                filter_log.set_final(&rel.canonical_url, "cluster_secondary", reason, None, None);
            }

            for (dup_key, kept_key, layer) in &cluster.exact_duplicates {
                stats.exact_duplicates_skipped += 1;
                if let Some(dup) = prep_by_key.get(dup_key) {
                    let reason = format!("批内 {layer:?} 重复，保留 {kept_key}");
                    filter_log.record_stage_step(
                        &dup.canonical_url,
                        FilterStage::DedupeCluster,
                        "skipped",
                        "three-layer dedupe (L1/L2)",
                        None,
                        Vec::new(),
                        reason.clone(),
                        None,
                        None,
                    );
                    filter_log.set_final(&dup.canonical_url, "duplicate_skipped", reason, None, None);
                }
            }
        }

        if !embeddings_to_cache.is_empty() {
            if let Err(err) = self
                .db
                .upsert_embeddings_batch(self.local_model.model_id(), &embeddings_to_cache)
            {
                warn!("failed to cache feed embeddings: {err}");
            }
        }

        // Pool already full: skip ALL LLM stages cleanly after persisting non-bookmark articles.
        if remaining_today == 0 {
            stats.llm_skipped_pool_full = true;
            for (key, _) in &surviving_primary_ids {
                if let Some(item) = prep_by_key.get(key) {
                    let reason = "当日入选池配额已满，跳过向量初筛与全部 LLM 阶段";
                    filter_log.record_stage_step(
                        &item.canonical_url,
                        FilterStage::VectorPrefilter,
                        "skipped",
                        "daily_pool_quota_gate",
                        None,
                        vec![FilterScoreEntry::new("remaining_today", "当日剩余配额", "0")],
                        reason,
                        None,
                        None,
                    );
                    filter_log.set_final(&item.canonical_url, "skipped_pool_full", reason, None, None);
                }
            }
            filter_log.flush();
            return Ok(stats);
        }

        // Stage 2: Source hard-block + zero-LLM vector prefilter truncated to K_round.
        let mut eligible: Vec<(String, String, f64)> = Vec::new();
        for (key, article_id) in surviving_primary_ids {
            let Some(item) = prep_by_key.get(&key) else {
                continue;
            };
            if is_source_blocked(item.cand.source_id.as_deref(), &blocked_sources) {
                let reason = "命中来源屏蔽规则";
                filter_log.record_stage_step(
                    &item.canonical_url,
                    FilterStage::VectorPrefilter,
                    "filtered",
                    "block_rules(source)",
                    None,
                    Vec::new(),
                    reason,
                    None,
                    None,
                );
                filter_log.set_final(&item.canonical_url, "blocked_source", reason, None, None);
                continue;
            }
            eligible.push((key, article_id, item.prefilter_score));
        }
        eligible.sort_by(|a, b| b.2.total_cmp(&a.2).then_with(|| a.1.cmp(&b.1)));

        let mut kept: Vec<(String, String)> = Vec::new();
        for (rank, (key, article_id, pf)) in eligible.into_iter().enumerate() {
            let Some(item) = prep_by_key.get(&key) else {
                continue;
            };
            let scores = vec![
                FilterScoreEntry::new("local_interest", "本地兴趣", format!("{:.4}", item.local_interest)),
                FilterScoreEntry::new("explore", "探索价值", format!("{:.4}", item.explore)),
                FilterScoreEntry::new("prefilter_score", "初筛分", format!("{pf:.4}")),
            ];
            if rank < k_round {
                filter_log.record_stage_step(
                    &item.canonical_url,
                    FilterStage::VectorPrefilter,
                    "passed",
                    "local_interest + explore * decay",
                    Some(self.local_model.model_id().to_owned()),
                    scores,
                    format!("初筛位次 {}/{k_round} 进入理解与评分", rank + 1),
                    None,
                    None,
                );
                kept.push((key, article_id));
            } else {
                let reason = format!("初筛位次 {} 超出当轮上限 K_round={k_round}", rank + 1);
                filter_log.record_stage_step(
                    &item.canonical_url,
                    FilterStage::VectorPrefilter,
                    "filtered",
                    "local_interest + explore * decay",
                    Some(self.local_model.model_id().to_owned()),
                    scores,
                    reason.clone(),
                    None,
                    None,
                );
                filter_log.set_final(&item.canonical_url, "filtered_prefilter", reason, None, None);
            }
        }
        stats.prefilter_kept = kept.len();
        if kept.is_empty() || !self.llm.is_usable() {
            filter_log.flush();
            return Ok(stats);
        }

        // Stage 3: Batched P25 understanding & scoring (8 per batch) + post-P25 topic block filter.
        let blocked_topics = self.load_blocked_topics()?;
        let profile_specs = self.build_p25_profile_specs(&catalog_snap)?;
        let valid_profile_ids: Vec<&str> = profile_specs.iter().map(|s| s.id.as_str()).collect();
        let default_profile_id = catalog_snap.config.default_profile.clone();

        let mut pending_p25: Vec<(String, Vec<(String, String)>, bool)> = kept
            .chunks(P25_BATCH_SIZE)
            .enumerate()
            .map(|(bi, c)| (format!("b{bi}"), c.to_vec(), false))
            .collect();
        let llm_ref = &self.llm;
        let mut understood: Vec<UnderstoodItem> = Vec::new();

        while !pending_p25.is_empty() {
            let current_wave = std::mem::take(&mut pending_p25);
            let mut p25_jobs = Vec::with_capacity(current_wave.len());
            for (_, batch, _) in &current_wave {
                let batch_cands: Vec<P25Candidate> = batch
                    .iter()
                    .map(|(key, aid)| {
                        let item = &prep_by_key[key];
                        P25Candidate {
                            item_id: aid.clone(),
                            platform: item.cand.raw.platform.clone(),
                            source: item
                                .cand
                                .source_title
                                .clone()
                                .or_else(|| item.cand.source_id.clone())
                                .unwrap_or_else(|| item.cand.raw.platform.clone()),
                            author: item.cand.raw.author.clone(),
                            url: item.canonical_url.clone(),
                            published_at: item.cand.raw.published_at.clone(),
                            title: item.cand.raw.title.clone(),
                            content: item.cand.raw.content.chars().take(2400).collect(),
                            locked_profile_id: item.cand.static_route_profile_id.clone(),
                        }
                    })
                    .collect();
                let prompt = p25_understand_and_score_batch(&profile_specs, &batch_cands)?;
                p25_jobs.push((batch_cands, prompt));
            }

            let mut p25_results: Vec<(usize, Result<(String, LlmJsonTrace)>)> = Vec::new();
            run_llm_queue(
                llm_ref,
                p25_jobs.len(),
                |bi| {
                    let llm = llm_ref.clone();
                    let prompt = p25_jobs[bi].1.clone();
                    async move {
                        let (val, trace) = llm
                            .chat_json_with_trace::<serde_json::Value>(&prompt.system, &prompt.user)
                            .await?;
                        Ok((val.to_string(), trace))
                    }
                },
                |bi, res| p25_results.push((bi, res)),
            )
            .await;

            for (bi, res) in p25_results {
                let (ref label, ref batch, retried) = current_wave[bi];
                let (ref batch_cands, ref prompt) = p25_jobs[bi];
                let batch_id = format!("p25_{label}_{}", Uuid::new_v4().simple());
                let batch_tracks: Vec<FilterTrack> = batch
                    .iter()
                    .filter_map(|(k, _)| filter_log.track_for(&prep_by_key[k].canonical_url))
                    .collect();
                match res {
                    Ok((_, trace)) => {
                        let parsed = match parse_p25_response(
                            &trace.raw_output,
                            batch_cands,
                            &valid_profile_ids,
                        ) {
                            Ok(list) => list,
                            Err(err) => {
                                let msg = format!("P25 batch {label} parse failed: {err}");
                                warn!("{msg}");
                                if filter_log.is_enabled() {
                                    filter_log.write_batch_artifact(
                                        &batch_tracks,
                                        &FilterBatchArtifact {
                                            batch_id: batch_id.clone(),
                                            stage: FilterStage::UnderstandScore.as_str().to_owned(),
                                            model: Some(trace.model.clone()),
                                            algorithm: "P25 understand_and_score_batch".to_owned(),
                                            prompt_system: Some(prompt.system.clone()),
                                            prompt_user: Some(prompt.user.clone()),
                                            raw_output: Some(trace.raw_output.clone()),
                                            retried,
                                            error: Some(err.to_string()),
                                            created_at: Utc::now().to_rfc3339(),
                                        },
                                    );
                                }
                                if batch.len() > 1 {
                                    let mid = batch.len() / 2;
                                    pending_p25.push((
                                        format!("{label}a"),
                                        batch[..mid].to_vec(),
                                        true,
                                    ));
                                    pending_p25.push((
                                        format!("{label}b"),
                                        batch[mid..].to_vec(),
                                        true,
                                    ));
                                } else {
                                    stats.errors.push(msg);
                                    for (key, _) in batch {
                                        let item = &prep_by_key[key];
                                        filter_log.record_stage_step(
                                            &item.canonical_url,
                                            FilterStage::UnderstandScore,
                                            "degraded",
                                            "P25 understand_and_score_batch",
                                            Some(trace.model.clone()),
                                            Vec::new(),
                                            format!("P25 解析失败：{err}"),
                                            Some(batch_id.clone()),
                                            None,
                                        );
                                    }
                                }
                                continue;
                            }
                        };
                        if filter_log.is_enabled() {
                            filter_log.write_batch_artifact(
                                &batch_tracks,
                                &FilterBatchArtifact {
                                    batch_id: batch_id.clone(),
                                    stage: FilterStage::UnderstandScore.as_str().to_owned(),
                                    model: Some(trace.model.clone()),
                                    algorithm: "P25 understand_and_score_batch".to_owned(),
                                    prompt_system: Some(prompt.system.clone()),
                                    prompt_user: Some(prompt.user.clone()),
                                    raw_output: Some(trace.raw_output.clone()),
                                    retried,
                                    error: None,
                                    created_at: Utc::now().to_rfc3339(),
                                },
                            );
                        }
                        for out in parsed {
                            let Some((key, aid)) = batch.get(out.index) else {
                                continue;
                            };
                            let item = &prep_by_key[key];
                            let effective_profile = item
                                .cand
                                .static_route_profile_id
                                .clone()
                                .unwrap_or_else(|| {
                                    if valid_profile_ids.contains(&out.profile_id.as_str()) {
                                        out.profile_id.clone()
                                    } else {
                                        default_profile_id.clone()
                                    }
                                });
                            let quality_10 = compute_quality_10(
                                out.scores.quality,
                                out.scores.importance,
                                out.scores.originality,
                            );
                            let features_json = json!({
                                "topics": out.topics,
                                "keywords": out.keywords,
                                "claims": out.claims,
                                "innovation": out.innovation,
                            })
                            .to_string();
                            let tags_json = serde_json::to_string(&out.topics)
                                .unwrap_or_else(|_| "[]".to_owned());
                            let translated_title = {
                                let t = out.zh_title.trim();
                                (!t.is_empty()).then(|| t.to_owned())
                            };
                            self.db.update_article_understanding(
                                aid,
                                &ArticleUnderstandingUpdate {
                                    profile_id: Some(effective_profile.clone()),
                                    translated_title,
                                    features_json: Some(features_json),
                                    tags_json: Some(tags_json),
                                    quality_score_10: Some(out.scores.quality),
                                    importance_score_10: Some(out.scores.importance),
                                    originality_score_10: Some(out.scores.originality),
                                    info_gain_score_10: Some(out.scores.info_gain),
                                    quality_10: Some(quality_10),
                                },
                            )?;
                            stats.understood_count += 1;

                            let scores = vec![
                                FilterScoreEntry::new("profile_id", "Profile", &effective_profile),
                                FilterScoreEntry::new("quality_10", "质量均值(0-10)", format!("{quality_10:.2}")),
                                FilterScoreEntry::new("info_gain_10", "信息增量(0-10)", format!("{:.2}", out.scores.info_gain)),
                            ];
                            if let Some(hit_topic) = first_blocked_topic(&out.topics, &blocked_topics) {
                                stats.blocked_topic_filtered += 1;
                                let reason = format!("命中话题屏蔽规则：{hit_topic}");
                                filter_log.record_stage_step(
                                    &item.canonical_url,
                                    FilterStage::UnderstandScore,
                                    "filtered",
                                    "P25 + block_rules(topic)",
                                    Some(trace.model.clone()),
                                    scores,
                                    reason.clone(),
                                    Some(batch_id.clone()),
                                    None,
                                );
                                filter_log.set_final(&item.canonical_url, "blocked_topic", reason, Some(&effective_profile), None);
                                continue;
                            }
                            filter_log.record_stage_step(
                                &item.canonical_url,
                                FilterStage::UnderstandScore,
                                "passed",
                                "P25 understand_and_score_batch",
                                Some(trace.model.clone()),
                                scores,
                                format!("路由至 {effective_profile}，质量 {quality_10:.2}/10"),
                                Some(batch_id.clone()),
                                None,
                            );
                            let mut fixed_out = out;
                            fixed_out.profile_id = effective_profile;
                            understood.push(UnderstoodItem {
                                key: key.clone(),
                                article_id: aid.clone(),
                                p25: fixed_out,
                                quality_10,
                                info_gain: 0.0,
                                topic_penalty: 0.0,
                                repeat_event_cluster: false,
                                half_life_days: item.half_life_days,
                                coarse_breakdown: UnifiedRankBreakdown {
                                    quality_norm: 0.0,
                                    local_interest: item.local_interest,
                                    llm_semantic: 0.0,
                                    info_gain: 0.0,
                                    explore: item.explore,
                                    is_coarse: true,
                                    pre_decay_score: 0.0,
                                    time_decay: 1.0,
                                    topic_penalty: 0.0,
                                    cluster_penalty: 0.0,
                                    total_penalty: 0.0,
                                    final_score: 0.0,
                                },
                                final_breakdown: None,
                                recommend_reason: None,
                            });
                        }
                    }
                    Err(err) => {
                        let msg = format!("P25 batch {label} failed: {err}");
                        warn!("{msg}");
                        stats.errors.push(msg);
                        for (key, _) in batch {
                            let item = &prep_by_key[key];
                            filter_log.record_stage_step(
                                &item.canonical_url,
                                FilterStage::UnderstandScore,
                                "degraded",
                                "P25 understand_and_score_batch",
                                None,
                                Vec::new(),
                                format!("P25 调用失败：{err}"),
                                Some(batch_id.clone()),
                                None,
                            );
                        }
                    }
                }
            }
        }

        if understood.is_empty() {
            filter_log.flush();
            return Ok(stats);
        }

        // Stage 4: Coarse rank (unique formula with llm_semantic = None) -> top M_round.
        let batch_ids: HashSet<String> = understood.iter().map(|u| u.article_id.clone()).collect();
        let (history_articles, wiki_vecs, exposed_articles) =
            self.load_history_refs(input.now, &batch_ids)?;
        let history_refs: Vec<SimilarityHistoryRef<'_>> = history_articles
            .iter()
            .map(|(aid, cid, vec)| SimilarityHistoryRef {
                article_id: aid.as_str(),
                cluster_id: cid.as_deref(),
                embedding: vec.as_slice(),
            })
            .collect();
        let wiki_refs: Vec<&[f32]> = wiki_vecs.iter().map(Vec::as_slice).collect();
        let exposed_refs: Vec<(&str, Option<&str>)> = exposed_articles
            .iter()
            .map(|(aid, cid)| (aid.as_str(), cid.as_deref()))
            .collect();
        let topic_penalties = self.load_topic_penalty_events(input.now)?;
        let weights = recommendation.rank_weights;

        for u in &mut understood {
            let item = &prep_by_key[&u.key];
            let max_sim = compute_max_history_similarity(
                &u.article_id,
                item.cluster_id.as_deref(),
                &item.embedding,
                &wiki_refs,
                &history_refs,
            );
            u.info_gain = compute_info_gain(u.p25.scores.info_gain, max_sim);
            u.topic_penalty = compute_topic_penalty(&u.p25.topics, &topic_penalties);
            u.repeat_event_cluster =
                is_repeat_event_cluster(&u.article_id, item.cluster_id.as_deref(), &exposed_refs);
            u.half_life_days = self
                .profile_catalog
                .half_life_days(Some(&u.p25.profile_id));
            u.coarse_breakdown = compute_unified_rank_score(&UnifiedRankInput {
                quality_10: u.quality_10,
                local_interest: item.local_interest,
                llm_semantic: None,
                info_gain: u.info_gain,
                explore: item.explore,
                age_hours: item.age_hours,
                half_life_days: u.half_life_days,
                topic_penalty: u.topic_penalty,
                repeat_event_cluster: u.repeat_event_cluster,
                weights,
            });
        }

        understood.sort_by(|a, b| {
            b.coarse_breakdown
                .final_score
                .total_cmp(&a.coarse_breakdown.final_score)
                .then_with(|| a.article_id.cmp(&b.article_id))
        });

        let mut coarse_kept: Vec<UnderstoodItem> = Vec::with_capacity(understood.len().min(m_round));
        for (rank, u) in understood.into_iter().enumerate() {
            let item = &prep_by_key[&u.key];
            let entries = u.coarse_breakdown.to_score_entries();
            if rank < m_round {
                filter_log.record_stage_step(
                    &item.canonical_url,
                    FilterStage::CoarseRank,
                    "passed",
                    "unified_rank_score (coarse)",
                    None,
                    entries,
                    format!("粗排位次 {}/{m_round} 进入精排", rank + 1),
                    None,
                    None,
                );
                coarse_kept.push(u);
            } else {
                let reason = format!("粗排位次 {} 超出 M_round={m_round}", rank + 1);
                filter_log.record_stage_step(
                    &item.canonical_url,
                    FilterStage::CoarseRank,
                    "filtered",
                    "unified_rank_score (coarse)",
                    None,
                    entries,
                    reason.clone(),
                    None,
                    None,
                );
                filter_log.set_final(
                    &item.canonical_url,
                    "filtered_coarse",
                    reason,
                    Some(&u.p25.profile_id),
                    Some(u.coarse_breakdown.final_score),
                );
            }
        }

        // Stage 5: Batched P26 LLM rerank (15 per batch) with active natural-language persona.
        let persona_md = self
            .db
            .get_active_interest_persona()?
            .map(|r| r.content_md)
            .unwrap_or_default();
        let mut pending_p26: Vec<(String, Vec<usize>, bool)> = (0..coarse_kept.len())
            .collect::<Vec<_>>()
            .chunks(P26_BATCH_SIZE)
            .enumerate()
            .map(|(bi, c)| (format!("b{bi}"), c.to_vec(), false))
            .collect();
        let mut reranked_map: HashMap<usize, (P26ItemOutput, String, String)> = HashMap::new();

        while !pending_p26.is_empty() {
            let current_wave = std::mem::take(&mut pending_p26);
            let mut p26_jobs = Vec::with_capacity(current_wave.len());
            for (_, indices, _) in &current_wave {
                let batch_cands: Vec<P26Candidate> = indices
                    .iter()
                    .map(|&idx| {
                        let u = &coarse_kept[idx];
                        let item = &prep_by_key[&u.key];
                        let zh_title = {
                            let t = u.p25.zh_title.trim();
                            (!t.is_empty()).then(|| t.to_owned())
                        };
                        P26Candidate {
                            item_id: u.article_id.clone(),
                            title: item.cand.raw.title.clone(),
                            zh_title,
                            profile_id: u.p25.profile_id.clone(),
                            topics: u.p25.topics.clone(),
                            keywords: u.p25.keywords.clone(),
                            claims: u.p25.claims.clone(),
                            innovation: u.p25.innovation.clone(),
                        }
                    })
                    .collect();
                let prompt = p26_rerank_batch(&persona_md, &batch_cands)?;
                p26_jobs.push((batch_cands, prompt));
            }

            let mut p26_results: Vec<(usize, Result<(String, LlmJsonTrace)>)> = Vec::new();
            run_llm_queue(
                llm_ref,
                p26_jobs.len(),
                |bi| {
                    let llm = llm_ref.clone();
                    let prompt = p26_jobs[bi].1.clone();
                    async move {
                        let (val, trace) = llm
                            .chat_json_with_trace::<serde_json::Value>(&prompt.system, &prompt.user)
                            .await?;
                        Ok((val.to_string(), trace))
                    }
                },
                |bi, res| p26_results.push((bi, res)),
            )
            .await;

            for (bi, res) in p26_results {
                let (ref label, ref indices, retried) = current_wave[bi];
                let (ref batch_cands, ref prompt) = p26_jobs[bi];
                let batch_id = format!("p26_{label}_{}", Uuid::new_v4().simple());
                let batch_tracks: Vec<FilterTrack> = indices
                    .iter()
                    .filter_map(|&idx| {
                        filter_log.track_for(&prep_by_key[&coarse_kept[idx].key].canonical_url)
                    })
                    .collect();
                match res {
                    Ok((_, trace)) => {
                        let parsed = match parse_p26_response(&trace.raw_output, batch_cands) {
                            Ok(list) => list,
                            Err(err) => {
                                let msg = format!("P26 batch {label} parse failed: {err}");
                                warn!("{msg}");
                                if filter_log.is_enabled() {
                                    filter_log.write_batch_artifact(
                                        &batch_tracks,
                                        &FilterBatchArtifact {
                                            batch_id: batch_id.clone(),
                                            stage: FilterStage::LlmRerank.as_str().to_owned(),
                                            model: Some(trace.model.clone()),
                                            algorithm: "P26 llm_rerank_batch".to_owned(),
                                            prompt_system: Some(prompt.system.clone()),
                                            prompt_user: Some(prompt.user.clone()),
                                            raw_output: Some(trace.raw_output.clone()),
                                            retried,
                                            error: Some(err.to_string()),
                                            created_at: Utc::now().to_rfc3339(),
                                        },
                                    );
                                }
                                if indices.len() > 1 {
                                    let mid = indices.len() / 2;
                                    pending_p26.push((
                                        format!("{label}a"),
                                        indices[..mid].to_vec(),
                                        true,
                                    ));
                                    pending_p26.push((
                                        format!("{label}b"),
                                        indices[mid..].to_vec(),
                                        true,
                                    ));
                                } else {
                                    stats.errors.push(msg);
                                }
                                continue;
                            }
                        };
                        if filter_log.is_enabled() {
                            filter_log.write_batch_artifact(
                                &batch_tracks,
                                &FilterBatchArtifact {
                                    batch_id: batch_id.clone(),
                                    stage: FilterStage::LlmRerank.as_str().to_owned(),
                                    model: Some(trace.model.clone()),
                                    algorithm: "P26 llm_rerank_batch".to_owned(),
                                    prompt_system: Some(prompt.system.clone()),
                                    prompt_user: Some(prompt.user.clone()),
                                    raw_output: Some(trace.raw_output.clone()),
                                    retried,
                                    error: None,
                                    created_at: Utc::now().to_rfc3339(),
                                },
                            );
                        }
                        for out in parsed {
                            if let Some(&global_idx) = indices.get(out.index) {
                                reranked_map
                                    .insert(global_idx, (out, trace.model.clone(), batch_id.clone()));
                            }
                        }
                    }
                    Err(err) => {
                        let msg = format!("P26 batch {label} failed: {err}");
                        warn!("{msg}");
                        stats.errors.push(msg);
                    }
                }
            }
        }

        for (idx, u) in coarse_kept.iter_mut().enumerate() {
            let item = &prep_by_key[&u.key];
            let (semantic_opt, reason_opt, model_opt, batch_ref) =
                match reranked_map.remove(&idx) {
                    Some((out, model, bid)) => {
                        stats.reranked_count += 1;
                        (Some(out.semantic), Some(out.recommend_reason), Some(model), Some(bid))
                    }
                    None => (None, None, None, None),
                };
            let breakdown = compute_unified_rank_score(&UnifiedRankInput {
                quality_10: u.quality_10,
                local_interest: item.local_interest,
                llm_semantic: semantic_opt,
                info_gain: u.info_gain,
                explore: item.explore,
                age_hours: item.age_hours,
                half_life_days: u.half_life_days,
                topic_penalty: u.topic_penalty,
                repeat_event_cluster: u.repeat_event_cluster,
                weights,
            });
            self.db.update_article_rerank(
                &u.article_id,
                &ArticleRerankUpdate {
                    score_quality: breakdown.quality_norm,
                    score_local_interest: breakdown.local_interest,
                    score_llm_semantic: breakdown.llm_semantic,
                    score_info_gain: breakdown.info_gain,
                    score_explore: breakdown.explore,
                    score_freshness: breakdown.time_decay,
                    score_penalty: breakdown.total_penalty,
                    rank_score: breakdown.final_score,
                    recommend_reason: reason_opt.clone(),
                },
            )?;
            let outcome = if semantic_opt.is_some() {
                "passed"
            } else {
                "degraded"
            };
            filter_log.record_stage_step(
                &item.canonical_url,
                FilterStage::LlmRerank,
                outcome,
                "P26 llm_rerank_batch + unified_rank_score",
                model_opt,
                breakdown.to_score_entries(),
                reason_opt
                    .clone()
                    .unwrap_or_else(|| "精排缺失，保留粗排归一化分".to_owned()),
                batch_ref,
                None,
            );
            u.final_breakdown = Some(breakdown);
            u.recommend_reason = reason_opt;
        }

        // Stage 6: Hard filter (quality_10 >= min_score) + 4-tier quota + MMR (λ=0.75) atomic commit.
        let pool_cands: Vec<PoolSelectionCandidate> = coarse_kept
            .iter()
            .map(|u| {
                let item = &prep_by_key[&u.key];
                let source_key = quota_source_key(item.cand.source_id.as_deref(), &item.cand.raw.platform);
                PoolSelectionCandidate {
                    id: u.article_id.clone(),
                    title: item.cand.raw.title.clone(),
                    snippet: item.cand.raw.content.chars().take(300).collect(),
                    profile_id: u.p25.profile_id.clone(),
                    source_key,
                    cluster_id: item.cluster_id.clone(),
                    topics: u.p25.topics.clone(),
                    quality_10: u.quality_10,
                    final_score: u
                        .final_breakdown
                        .as_ref()
                        .map(|b| b.final_score)
                        .unwrap_or(u.coarse_breakdown.final_score),
                    embedding: Some(item.embedding.clone()),
                }
            })
            .collect();
        let quota_policy = PoolQuotaPolicy {
            daily_max_items: daily_max,
            default_max_topic_ratio: catalog_snap.config.max_topic_ratio,
            profile_policies: catalog_snap
                .profiles
                .iter()
                .map(|p| {
                    let id = p.definition.id.clone();
                    let pol = catalog_snap.config.policy_for(&id);
                    (id, pol)
                })
                .collect(),
        };

        let mut selection_holder = None;
        let committed_ids = self
            .db
            .commit_daily_pool_selection(&input.feed_date, |today_rows| {
                let existing_members = quota_rows_to_existing_members(today_rows);
                let result = select_pool_candidates(&pool_cands, &existing_members, &quota_policy);
                let ids = result.selected_ids.clone();
                selection_holder = Some(result);
                ids
            })?;

        let selected_set: HashSet<String> = committed_ids.iter().cloned().collect();
        if let Some(sel_result) = selection_holder {
            for u in &coarse_kept {
                let item = &prep_by_key[&u.key];
                let final_score = u
                    .final_breakdown
                    .as_ref()
                    .map(|b| b.final_score)
                    .unwrap_or(u.coarse_breakdown.final_score);
                match sel_result.decisions.get(&u.article_id) {
                    Some(PoolSelectionDecision::Selected { rank, total_cap })
                        if selected_set.contains(&u.article_id) =>
                    {
                        filter_log.record_stage_step(
                            &item.canonical_url,
                            FilterStage::SelectQuotaMmr,
                            "passed",
                            "quality_10 + 4-tier quota + MMR (λ=0.75)",
                            None,
                            vec![
                                FilterScoreEntry::new("pool_rank", "入选位次", format!("{rank}/{total_cap}")),
                                FilterScoreEntry::new("final_score", "最终分", format!("{final_score:.4}")),
                            ],
                            format!("进入当日入选池（位次 {rank}/{total_cap}）"),
                            None,
                            None,
                        );
                        filter_log.set_final(
                            &item.canonical_url,
                            "recommended",
                            u.recommend_reason
                                .clone()
                                .unwrap_or_else(|| "进入当日入选池".to_owned()),
                            Some(&u.p25.profile_id),
                            Some(final_score),
                        );
                    }
                    Some(PoolSelectionDecision::Rejected { stage, reason }) => {
                        filter_log.record_stage_step(
                            &item.canonical_url,
                            FilterStage::SelectQuotaMmr,
                            "filtered",
                            format!("pool_filter ({stage:?})"),
                            None,
                            vec![FilterScoreEntry::new("final_score", "最终分", format!("{final_score:.4}"))],
                            reason.clone(),
                            None,
                            None,
                        );
                        filter_log.set_final(
                            &item.canonical_url,
                            "filtered_quota",
                            reason.clone(),
                            Some(&u.p25.profile_id),
                            Some(final_score),
                        );
                    }
                    _ => {}
                }
            }
        }
        stats.selected_count = committed_ids.len();
        stats.selected_ids = committed_ids;

        // Stage 7: Pool-only full-text hydration + P24 web/history planning + slimmed P06 analysis.
        if !stats.selected_ids.is_empty() {
            let selected_indices: Vec<usize> = coarse_kept
                .iter()
                .enumerate()
                .filter_map(|(idx, u)| selected_set.contains(&u.article_id).then_some(idx))
                .collect();
            self.hydrate_selected_items(
                &selected_indices,
                &coarse_kept,
                &mut prep_by_key,
                &mut stats,
            )
            .await;
            self.deep_analyze_selected_items(
                &selected_indices,
                &coarse_kept,
                &prep_by_key,
                &catalog_snap,
                &input.feed_date,
                &mut stats,
                &mut filter_log,
            )
            .await?;
        }

        // Refresh daily recommender metrics (engagement + pool diversity).
        let feed_pool = FeedPoolAndFeedback::new(
            Arc::clone(&self.db),
            Arc::clone(&self.local_model),
            None,
        );
        if let Err(err) = feed_pool.refresh_daily_metrics(&input.feed_date) {
            warn!(date = %input.feed_date, "failed to refresh daily recommender metrics: {err}");
        }

        filter_log.flush();
        Ok(stats)
    }

}
