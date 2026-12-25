//! Unified recommendation ranking pipeline and pool-only deep analysis orchestration (C1).

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::future::Future;
use std::sync::Arc;

use std::time::Duration;

use chrono::{DateTime, Utc};
use ideadig_connectors::{
    RawFeedItem, SocialConnector, derive_non_url_title_from_markdown, is_bare_url_title,
    parse_published_timestamp,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{Semaphore, mpsc};
use tracing::warn;
use uuid::Uuid;

use crate::config::{
    GlobalRankWeights, PendingInterestCandidate, RecommendationConfig, load_interests,
    load_methodology, load_settings, update_interests,
};
use crate::content_profile::{
    ContentProfileCatalog, ContentProfileCatalogSnapshot, ContentSampling, LoadedContentProfile,
    ProfileToolRules, default_block_title, select_content,
};
use crate::content_tools::{ToolHit, history_search, web_search};
use crate::db::{
    ArticleDeepAnalysisUpdate, ArticleRerankUpdate, ArticleRow, ArticleUnderstandingUpdate,
    Database, FeedFilter, NewArticle, QuotaRow, UpsertOutcome,
};
use crate::dedupe::{
    DedupeLayer, ExistingArticleRef, ThreeLayerCandidate, canonicalize_url,
    dedupe_and_cluster_three_layer,
};
use crate::error::{CoreError, Result};
use crate::feedback::FeedPoolAndFeedback;
use crate::filter_log::{
    FilterBatchArtifact, FilterLogSession, FilterScoreEntry, FilterStage, FilterTrack,
};
use crate::llm::{ConcurrencyBackoff, LlmClient, LlmConcurrencyPermit, LlmJsonTrace};
use crate::local_ranker::{EmbedCacheItem, LocalInterestModel};
use crate::paths::AppPaths;
use crate::prompts::{
    P25_BATCH_SIZE, P25Candidate, P25ItemOutput, P25ProfileSpec, P26_BATCH_SIZE, P26Candidate,
    P26ItemOutput, p06_daily_item_summarize_analyze, p24_content_enrichment_tool_plan,
    p25_understand_and_score_batch, p26_rerank_batch, parse_p25_response, parse_p26_response,
};
use crate::ranking::{
    ExistingPoolMember, OrderedPoolItem, PoolOrderItem, PoolQuotaPolicy, PoolSelectionCandidate,
    PoolSelectionDecision, SimilarityHistoryRef, TopicPenaltyEvent, UnifiedRankBreakdown,
    UnifiedRankInput, compute_info_gain, compute_max_history_similarity, compute_prefilter_score,
    compute_quality_10, compute_topic_penalty, compute_unified_rank_score, is_repeat_event_cluster,
    order_pool, select_pool_candidates,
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

#[derive(Debug, Deserialize)]
struct P24ToolPlanOutput {
    #[serde(default)]
    tool_requests: Vec<P24ToolRequest>,
}

#[derive(Debug, Clone, Deserialize)]
struct P24ToolRequest {
    #[serde(default)]
    block_id: String,
    #[serde(default)]
    tool: String,
    #[serde(default)]
    arguments: Value,
}

#[derive(Debug, Clone)]
struct PlannedToolCall {
    request_id: String,
    block_id: String,
    tool: String,
    query: String,
    days: u32,
}

#[derive(Debug, Clone, Serialize)]
struct ExecutedToolSource {
    id: String,
    tool: String,
    block_id: String,
    title: String,
    url: String,
    text: String,
}

#[derive(Debug, Deserialize)]
struct P06Output {
    #[serde(default)]
    summary_one_liner: String,
    #[serde(default)]
    blocks: Vec<P06Block>,
    #[serde(default)]
    methodology_notes: Vec<Value>,
    #[serde(default)]
    novel_interest_candidate: Option<P06NovelCandidate>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
struct P06Block {
    id: String,
    #[serde(default)]
    title: String,
    content: String,
    #[serde(default)]
    source_refs: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct P06NovelCandidate {
    #[serde(default)]
    suggested_direction_id: Option<String>,
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    reason: String,
}

/// Single non-bookmark raw candidate handed from collection scheduling to [`RecommenderPipeline`].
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

#[derive(Debug, Clone, Deserialize, Serialize)]
struct TopicPenaltyRecord {
    #[serde(default)]
    item_id: Option<String>,
    ts: String,
}

type TopicPenaltyMap = BTreeMap<String, Vec<TopicPenaltyRecord>>;

/// Deep module owning three-layer dedupe, zero-LLM vector prefiltering, `P25` understanding
/// and scoring, coarse ranking, `P26` LLM reranking, quota/MMR pool commit, and pool-only
/// deep analysis (`P24` + slimmed `P06`).
#[derive(Clone)]
pub struct RecommenderPipeline {
    paths: AppPaths,
    db: Arc<Database>,
    #[allow(dead_code)]
    llm: LlmClient,
    local_model: Arc<LocalInterestModel>,
    profile_catalog: Arc<ContentProfileCatalog>,
    #[allow(dead_code)]
    social: Option<SocialConnector>,
    #[allow(dead_code)]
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

        let p25_batches: Vec<Vec<(String, String)>> = kept
            .chunks(P25_BATCH_SIZE)
            .map(|c| c.to_vec())
            .collect();
        let mut p25_jobs = Vec::with_capacity(p25_batches.len());
        for batch in &p25_batches {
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
        let llm_ref = &self.llm;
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

        let mut understood: Vec<UnderstoodItem> = Vec::new();
        for (bi, res) in p25_results {
            let batch = &p25_batches[bi];
            let (ref batch_cands, ref prompt) = p25_jobs[bi];
            let batch_id = format!("p25_b{bi}_{}", Uuid::new_v4().simple());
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
                            let msg = format!("P25 batch {bi} parse failed: {err}");
                            warn!("{msg}");
                            stats.errors.push(msg);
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
                                retried: false,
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
                    let msg = format!("P25 batch {bi} failed: {err}");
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
        let p26_batches: Vec<Vec<usize>> = (0..coarse_kept.len())
            .collect::<Vec<_>>()
            .chunks(P26_BATCH_SIZE)
            .map(|c| c.to_vec())
            .collect();
        let mut p26_jobs = Vec::with_capacity(p26_batches.len());
        for indices in &p26_batches {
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

        let mut reranked_map: HashMap<usize, (P26ItemOutput, String, String)> = HashMap::new();
        for (bi, res) in p26_results {
            let indices = &p26_batches[bi];
            let (ref batch_cands, ref prompt) = p26_jobs[bi];
            let batch_id = format!("p26_b{bi}_{}", Uuid::new_v4().simple());
            let batch_tracks: Vec<FilterTrack> = indices
                .iter()
                .filter_map(|&idx| filter_log.track_for(&prep_by_key[&coarse_kept[idx].key].canonical_url))
                .collect();
            match res {
                Ok((_, trace)) => {
                    let parsed = match parse_p26_response(&trace.raw_output, batch_cands) {
                        Ok(list) => list,
                        Err(err) => {
                            let msg = format!("P26 batch {bi} parse failed: {err}");
                            warn!("{msg}");
                            stats.errors.push(msg);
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
                                retried: false,
                                error: None,
                                created_at: Utc::now().to_rfc3339(),
                            },
                        );
                    }
                    for out in parsed {
                        if let Some(&global_idx) = indices.get(out.index) {
                            reranked_map.insert(global_idx, (out, trace.model.clone(), batch_id.clone()));
                        }
                    }
                }
                Err(err) => {
                    let msg = format!("P26 batch {bi} failed: {err}");
                    warn!("{msg}");
                    stats.errors.push(msg);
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

    async fn hydrate_selected_items(
        &self,
        selected_indices: &[usize],
        coarse_kept: &[UnderstoodItem],
        prep_by_key: &mut HashMap<String, PreparedCandidate>,
        stats: &mut PipelineStats,
    ) {
        let Some(social) = &self.social else {
            return;
        };
        let sem = Arc::new(Semaphore::new(HYDRATE_CONCURRENCY));
        let mut set = tokio::task::JoinSet::new();
        for &idx in selected_indices {
            let u = &coarse_kept[idx];
            let Some(item) = prep_by_key.get(&u.key) else {
                continue;
            };
            if !item.cand.raw.needs_full_text {
                continue;
            }
            let sem = Arc::clone(&sem);
            let social = social.clone();
            let key = u.key.clone();
            let aid = u.article_id.clone();
            let url = item.canonical_url.clone();
            let platform = item.cand.raw.platform.clone();
            let prio = crate::llm::current_llm_priority();
            set.spawn(crate::llm::with_llm_priority(prio, async move {
                let _permit = sem.acquire_owned().await.ok();
                let res = social.hydrate_full_text(&url, &platform).await;
                (key, aid, res)
            }));
        }
        while let Some(joined) = set.join_next().await {
            if let Ok((key, aid, Ok(full_text))) = joined
                && !full_text.trim().is_empty()
                && let Some(item) = prep_by_key.get_mut(&key)
            {
                item.cand.raw.content = full_text.clone();
                item.cand.raw.needs_full_text = false;
                if is_bare_url_title(&item.cand.raw.title)
                    && let Some(resolved_title) = derive_non_url_title_from_markdown(&full_text)
                {
                    item.cand.raw.title = resolved_title.clone();
                    let _ =
                        self.db
                            .update_feed_item_title_and_full_text(&aid, &resolved_title, &full_text);
                } else {
                    let _ = self.db.update_feed_item_full_text(&aid, &full_text);
                }
                let cache_item =
                    EmbedCacheItem::article(&aid, &item.cand.raw.title, &item.cand.raw.content);
                if let Ok(mut vecs) = self
                    .local_model
                    .embed_title_body_cached(&self.db, &[cache_item])
                    && let Some(vec) = vecs.pop()
                {
                    item.embedding = vec;
                }
                stats.hydrated_count += 1;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn deep_analyze_selected_items(
        &self,
        selected_indices: &[usize],
        coarse_kept: &[UnderstoodItem],
        prep_by_key: &HashMap<String, PreparedCandidate>,
        catalog_snap: &ContentProfileCatalogSnapshot,
        feed_date: &str,
        stats: &mut PipelineStats,
        filter_log: &mut FilterLogSession,
    ) -> Result<()> {
        if selected_indices.is_empty() || !self.llm.is_usable() {
            return Ok(());
        }
        let profile_by_id: HashMap<&str, &LoadedContentProfile> = catalog_snap
            .profiles
            .iter()
            .map(|p| (p.definition.id.as_str(), p))
            .collect();
        let default_cp = profile_by_id
            .get(catalog_snap.config.default_profile.as_str())
            .copied();
        let methodology_md = load_methodology(&self.paths).unwrap_or_default();

        // (1) P24 tool planning (web_search + history_search only — zero community/comment tools).
        let mut plan_jobs = Vec::new();
        for &idx in selected_indices {
            let u = &coarse_kept[idx];
            let Some(cp) = profile_by_id
                .get(u.p25.profile_id.as_str())
                .copied()
                .or(default_cp)
            else {
                continue;
            };
            let policy = catalog_snap.config.policy_for(&cp.definition.id);
            let cap = usize::from(policy.tools.max_requests).min(MAX_TOOL_REQUESTS_CAP);
            if cap == 0 {
                continue;
            }
            let block_tools = effective_tools_for_profile(cp, &policy.tools);
            if !block_tools.iter().any(|(_, _, tools)| !tools.is_empty()) {
                continue;
            }
            let blocks_ref: Vec<(&str, bool, Vec<&str>)> = block_tools
                .iter()
                .map(|(id, opt, tools)| {
                    (
                        id.as_str(),
                        *opt,
                        tools.iter().map(String::as_str).collect::<Vec<_>>(),
                    )
                })
                .collect();
            let item = &prep_by_key[&u.key];
            let item_ctx = json!({
                "title": item.cand.raw.title,
                "url": item.canonical_url,
                "platform": item.cand.raw.platform,
                "published_at": item.cand.raw.published_at,
                "author": item.cand.raw.author,
                "topics": u.p25.topics,
                "content": select_content(
                    &item.cand.raw.content,
                    cp.definition.content.enrichment_max_chars,
                    cp.definition.content.sampling,
                ),
            })
            .to_string();
            let prompt = p24_content_enrichment_tool_plan(&blocks_ref, cap, &item_ctx);
            plan_jobs.push((idx, block_tools, cap, prompt));
        }

        let mut planned_by_idx: HashMap<usize, Vec<PlannedToolCall>> = HashMap::new();
        if !plan_jobs.is_empty() {
            let mut plan_results = Vec::new();
            let llm_ref = &self.llm;
            run_llm_queue(
                llm_ref,
                plan_jobs.len(),
                |ji| {
                    let llm = llm_ref.clone();
                    let prompt = plan_jobs[ji].3.clone();
                    async move {
                        llm.chat_json_with_trace::<P24ToolPlanOutput>(
                            &prompt.system,
                            &prompt.user,
                        )
                        .await
                    }
                },
                |ji, res| plan_results.push((ji, res)),
            )
            .await;

            for (ji, res) in plan_results {
                let (idx, ref block_tools, cap, _) = plan_jobs[ji];
                match res {
                    Ok((out, _)) => {
                        let filtered = filter_p24_tool_requests(out.tool_requests, block_tools, cap);
                        if !filtered.is_empty() {
                            planned_by_idx.insert(idx, filtered);
                        }
                    }
                    Err(err) => {
                        warn!(item_id = %coarse_kept[idx].article_id, error = %err, "P24 tool plan failed");
                    }
                }
            }
        }

        // (2) Execute planned tools.
        let mut sources_by_idx: HashMap<usize, Vec<ExecutedToolSource>> = HashMap::new();
        if !planned_by_idx.is_empty() {
            let has_web = planned_by_idx
                .values()
                .any(|calls| calls.iter().any(|c| c.tool == "web_search"));
            let http_client = has_web.then(|| {
                reqwest::Client::builder()
                    .timeout(Duration::from_secs(ENRICHMENT_WEB_TIMEOUT_SECS))
                    .build()
                    .ok()
            }).flatten();
            for (idx, calls) in planned_by_idx {
                let item_url = prep_by_key[&coarse_kept[idx].key].canonical_url.clone();
                let mut executed = Vec::new();
                for call in calls {
                    let hits: Vec<ToolHit> = match call.tool.as_str() {
                        "web_search" => match &http_client {
                            Some(client) => web_search(client, &call.query).await,
                            None => Vec::new(),
                        },
                        "history_search" => {
                            let db_c = Arc::clone(&self.db);
                            let wiki_c = self.wiki_store.clone();
                            let q = call.query.clone();
                            let days = call.days;
                            let date_c = feed_date.to_owned();
                            let url_c = item_url.clone();
                            tokio::task::spawn_blocking(move || {
                                history_search(&db_c, wiki_c.as_deref(), &q, days, &date_c, &url_c)
                            })
                            .await
                            .unwrap_or_default()
                        }
                        _ => Vec::new(),
                    };
                    for (m_idx, hit) in hits.into_iter().enumerate() {
                        executed.push(ExecutedToolSource {
                            id: format!("{}-{}", call.request_id, m_idx + 1),
                            tool: call.tool.clone(),
                            block_id: call.block_id.clone(),
                            title: hit.title,
                            url: hit.url,
                            text: hit.text,
                        });
                    }
                }
                if !executed.is_empty() {
                    sources_by_idx.insert(idx, executed);
                }
            }
        }

        // (3) Slimmed P06 generation: ZERO ProfileConfig criteria, preserves P26 recommend_reason.
        let p06_prompts: Vec<_> = selected_indices
            .iter()
            .map(|&idx| {
                let u = &coarse_kept[idx];
                let item = &prep_by_key[&u.key];
                let cp = profile_by_id
                    .get(u.p25.profile_id.as_str())
                    .copied()
                    .or(default_cp);
                let (enrichment_md, block_contract, max_chars, sampling) = match cp {
                    Some(p) => {
                        let contract = p
                            .definition
                            .enrichment
                            .blocks
                            .iter()
                            .map(|b| {
                                let req_label = if b.optional { "optional" } else { "required" };
                                format!("- `{}` {req_label}", b.id)
                            })
                            .collect::<Vec<_>>()
                            .join("\n");
                        (
                            p.enrichment_md.as_str(),
                            contract,
                            p.definition.content.enrichment_max_chars,
                            p.definition.content.sampling,
                        )
                    }
                    None => ("", "- `summary` required".to_owned(), 8000, ContentSampling::Prefix),
                };
                let ctx_json = json!({
                    "profile": u.p25.profile_id,
                    "quality_10": u.quality_10,
                    "topics": u.p25.topics,
                    "keywords": u.p25.keywords,
                    "claims": u.p25.claims,
                    "innovation": u.p25.innovation,
                    "novel_topic_signal": u.info_gain,
                })
                .to_string();
                let tool_results_text = sources_by_idx
                    .get(&idx)
                    .map(|s| format_tool_results_for_p06(s))
                    .unwrap_or_else(|| "No tool results are available.".to_owned());
                let item_payload = json!({
                    "item_id": u.article_id,
                    "platform": item.cand.raw.platform,
                    "title": item.cand.raw.title,
                    "author": item.cand.raw.author,
                    "url": item.canonical_url,
                    "published_at": item.cand.raw.published_at,
                    "content": select_content(&item.cand.raw.content, max_chars, sampling),
                    "is_bookmark": false,
                });
                p06_daily_item_summarize_analyze(
                    enrichment_md,
                    &block_contract,
                    "{}",
                    &ctx_json,
                    "[]",
                    &methodology_md,
                    &tool_results_text,
                    &item_payload.to_string(),
                )
            })
            .collect();

        let mut p06_results = Vec::new();
        let llm_ref = &self.llm;
        run_llm_queue(
            llm_ref,
            p06_prompts.len(),
            |ei| {
                let llm = llm_ref.clone();
                let prompt = p06_prompts[ei].clone();
                async move {
                    llm.chat_json_with_trace::<P06Output>(&prompt.system, &prompt.user)
                        .await
                }
            },
            |ei, res| p06_results.push((ei, res)),
        )
        .await;

        let mut existing_names: HashSet<String> = load_interests(&self.paths)
            .map(|cfg| {
                cfg.all_nodes()
                    .into_iter()
                    .map(|n| n.name.trim().to_lowercase())
                    .chain(
                        cfg.pending_candidates
                            .iter()
                            .map(|c| c.name.trim().to_lowercase()),
                    )
                    .collect()
            })
            .unwrap_or_default();
        let mut new_candidates = Vec::new();

        for (ei, res) in p06_results {
            let idx = selected_indices[ei];
            let u = &coarse_kept[idx];
            let item = &prep_by_key[&u.key];
            let executed_sources = sources_by_idx
                .get(&idx)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            match res {
                Ok((out, trace)) => {
                    let Some(cp) = profile_by_id
                        .get(u.p25.profile_id.as_str())
                        .copied()
                        .or(default_cp)
                    else {
                        continue;
                    };
                    let (blocks, cited_sources, summary_md, summary_one_liner) =
                        validate_p06_blocks(cp, out.blocks, executed_sources, &out.summary_one_liner);
                    let enrichment_blocks_json = json!({
                        "profile_id": cp.definition.id,
                        "blocks": blocks,
                        "sources": cited_sources,
                    })
                    .to_string();
                    let notes_json = serde_json::to_string(&out.methodology_notes)
                        .unwrap_or_else(|_| "[]".to_owned());
                    self.db.update_article_deep_analysis(
                        &u.article_id,
                        &ArticleDeepAnalysisUpdate {
                            summary_md: Some(summary_md),
                            summary_one_liner: (!summary_one_liner.is_empty())
                                .then_some(summary_one_liner),
                            enrichment_blocks_json: Some(enrichment_blocks_json),
                            methodology_notes_json: Some(notes_json),
                            profile_score: Some(u.quality_10),
                            profile_reason: u.recommend_reason.clone(),
                        },
                    )?;
                    stats.deep_analyzed_count += 1;

                    if u.info_gain >= NOVEL_INFO_GAIN_THRESHOLD
                        && let Some(cand) = out.novel_interest_candidate
                        && !cand.name.trim().is_empty()
                        && existing_names.insert(cand.name.trim().to_lowercase())
                    {
                        new_candidates.push(PendingInterestCandidate {
                            id: format!("cand_{}", Uuid::new_v4().simple()),
                            suggested_direction_id: cand.suggested_direction_id,
                            name: cand.name,
                            description: cand.description,
                            reason: cand.reason,
                            source_item_id: Some(u.article_id.clone()),
                            created_at: Utc::now().to_rfc3339(),
                        });
                    }
                    filter_log.record_stage_step(
                        &item.canonical_url,
                        FilterStage::DeepAnalysis,
                        "passed",
                        "P24 + slimmed P06",
                        Some(trace.model),
                        vec![
                            FilterScoreEntry::new("tool_hits", "背景资料数", executed_sources.len().to_string()),
                            FilterScoreEntry::new("blocks", "分析块数", blocks.len().to_string()),
                        ],
                        format!("完成 {} 个分析块（引用 {} 条背景资料）", blocks.len(), cited_sources.len()),
                        None,
                        None,
                    );
                }
                Err(err) => {
                    let msg = format!("P06 deep analysis item {}: {err}", u.article_id);
                    warn!("{msg}");
                    stats.errors.push(msg);
                    filter_log.record_stage_step(
                        &item.canonical_url,
                        FilterStage::DeepAnalysis,
                        "degraded",
                        "P24 + slimmed P06",
                        None,
                        Vec::new(),
                        format!("深度分析失败：{err}"),
                        None,
                        None,
                    );
                }
            }
        }

        if !new_candidates.is_empty() {
            let added = update_interests(&self.paths, |latest| {
                let mut seen: HashSet<String> = latest
                    .all_nodes()
                    .into_iter()
                    .map(|n| n.name.trim().to_lowercase())
                    .chain(
                        latest
                            .pending_candidates
                            .iter()
                            .map(|c| c.name.trim().to_lowercase()),
                    )
                    .collect();
                let mut count = 0usize;
                for cand in new_candidates {
                    if seen.insert(cand.name.trim().to_lowercase()) {
                        latest.pending_candidates.push(cand);
                        count += 1;
                    }
                }
                (count > 0, count)
            })?;
            stats.novel_candidates_added += added;
        }
        Ok(())
    }

    fn build_p25_profile_specs(
        &self,
        snap: &ContentProfileCatalogSnapshot,
    ) -> Result<Vec<P25ProfileSpec>> {
        let mut specs = Vec::new();
        for profile in &snap.profiles {
            if !snap.config.policy_for(&profile.definition.id).enabled {
                continue;
            }
            let custom_rules = self
                .db
                .get_active_profile_scoring_rule(&profile.definition.id)?
                .map(|r| r.rules_md);
            specs.push(P25ProfileSpec {
                id: profile.definition.id.clone(),
                name: profile.definition.display_name().to_owned(),
                match_md: profile.match_md.clone(),
                analysis_md: profile.analysis_md.clone(),
                custom_rules,
            });
        }
        Ok(specs)
    }

    fn load_blocked_topics(&self) -> Result<HashSet<String>> {
        let rows = self.db.list_block_rules(Some("topic"))?;
        Ok(rows
            .into_iter()
            .map(|r| r.value.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect())
    }

    #[allow(clippy::type_complexity)]
    fn load_history_refs(
        &self,
        now: DateTime<Utc>,
        exclude_ids: &HashSet<String>,
    ) -> Result<(
        Vec<(String, Option<String>, Vec<f32>)>,
        Vec<Vec<f32>>,
        Vec<(String, Option<String>)>,
    )> {
        let cutoff = now - chrono::Duration::days(HISTORY_SIMILARITY_DAYS);
        let cutoff_iso = cutoff.to_rfc3339();
        let mut history_articles: Vec<(String, Option<String>, Vec<f32>)> = Vec::new();
        let mut wiki_vecs: Vec<Vec<f32>> = Vec::new();
        let mut exposed_articles: Vec<(String, Option<String>)> = Vec::new();

        // 1. Recent pool articles (last 7 days).
        let mut candidate_articles: HashMap<String, ArticleRow> = HashMap::new();
        if let Ok(rows) = self.db.list_recent_feed_items_since(&cutoff_iso, 300) {
            for row in rows {
                if !exclude_ids.contains(&row.id)
                    && let Some(art) = self.db.get_article(&row.id)?
                {
                    candidate_articles.insert(art.id.clone(), art);
                }
            }
        }
        // 2. Non-bookmark articles with user feedback interactions in the last 7 days.
        if let Ok(states) = self.db.list_training_feedback_states() {
            for st in states {
                if exclude_ids.contains(&st.item_id) || candidate_articles.contains_key(&st.item_id)
                {
                    continue;
                }
                let recent = DateTime::parse_from_rfc3339(&st.updated_at)
                    .map(|dt| dt.with_timezone(&Utc) >= cutoff)
                    .unwrap_or(false);
                if recent && let Some(art) = self.db.get_article(&st.item_id)? {
                    candidate_articles.insert(art.id.clone(), art);
                }
            }
        }

        let article_cache_keys: Vec<String> = candidate_articles
            .keys()
            .map(|id| format!("feed:{id}"))
            .collect();
        let cached_art = self
            .db
            .get_embeddings_batch(self.local_model.model_id(), &article_cache_keys)
            .unwrap_or_default();
        for (id, art) in &candidate_articles {
            if art.in_pool && art.exposed_at.is_some() {
                exposed_articles.push((id.clone(), art.cluster_id.clone()));
            }
            if let Some((_, vec)) = cached_art.get(&format!("feed:{id}")) {
                history_articles.push((id.clone(), art.cluster_id.clone(), vec.clone()));
            }
        }

        // 3. Personal Wiki pages (cached in text_embeddings under `wiki:<slug>`).
        if let Some(wiki) = &self.wiki_store
            && let Ok(pages) = wiki.list(None, 1, HISTORY_WIKI_MAX_PAGES)
        {
            let mut wiki_items = Vec::new();
            for summary in pages {
                if let Ok(page) = wiki.read(&summary.slug) {
                    wiki_items.push(EmbedCacheItem {
                        key: format!("wiki:{}", page.slug),
                        tag: "wiki".to_owned(),
                        title: page.title,
                        body: page.body_md.chars().take(1200).collect(),
                    });
                }
            }
            if !wiki_items.is_empty()
                && let Ok(vecs) = self.local_model.embed_title_body_cached(&self.db, &wiki_items)
            {
                wiki_vecs = vecs;
            }
        }

        Ok((history_articles, wiki_vecs, exposed_articles))
    }

    fn load_topic_penalty_events(&self, now: DateTime<Utc>) -> Result<Vec<TopicPenaltyEvent>> {
        let Some(state) = self.db.load_local_model_state()? else {
            return Ok(Vec::new());
        };
        let raw = state.topic_penalties_json.trim();
        if raw.is_empty() || raw == "{}" {
            return Ok(Vec::new());
        }
        let map: TopicPenaltyMap = serde_json::from_str(raw).unwrap_or_default();
        let mut events = Vec::new();
        for (topic, entries) in map {
            for entry in entries {
                let age_days = DateTime::parse_from_rfc3339(&entry.ts)
                    .map(|dt| (now - dt.with_timezone(&Utc)).num_seconds().max(0) as f64 / 86_400.0)
                    .unwrap_or(0.0);
                events.push(TopicPenaltyEvent {
                    topic: topic.clone(),
                    age_days,
                });
            }
        }
        Ok(events)
    }

    fn load_blocked_sources(&self) -> Result<HashSet<String>> {
        let rows = self.db.list_block_rules(Some("source"))?;
        Ok(rows
            .into_iter()
            .map(|r| r.value.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect())
    }

    fn load_cross_day_refs(
        &self,
        now: DateTime<Utc>,
        just_persisted_rss_urls: &HashSet<String>,
        batch_cands: &[ThreeLayerCandidate],
    ) -> Result<Vec<ExistingArticleRef>> {
        let cutoff = now - chrono::Duration::hours(CROSS_DAY_DEDUPE_HOURS);
        let mut refs_by_id: HashMap<String, ArticleRow> = HashMap::new();

        // Always resolve L1 URL/platform-UID matches regardless of age.
        for cand in batch_cands {
            if just_persisted_rss_urls.contains(&cand.canonical_url) {
                continue;
            }
            if let Some((found_id, is_bookmark)) = self.db.find_existing_feed_item_by_url_or_uid(
                &cand.platform,
                &cand.external_id,
                &cand.canonical_url,
            )? && !is_bookmark
                && let Some(row) = self.db.get_article(&found_id)?
            {
                refs_by_id.insert(row.id.clone(), row);
            }
        }

        // Load recent non-bookmark articles (pool and non-pool) within the 72h L2/L3 window.
        let recent_rows = self.db.query_feed(&FeedFilter {
            is_bookmark: Some(false),
            limit: Some(CROSS_DAY_CANDIDATE_SCAN_LIMIT),
            ..Default::default()
        })?;
        for row in recent_rows {
            if refs_by_id.contains_key(&row.id) {
                continue;
            }
            if just_persisted_rss_urls.contains(&row.canonical_url) {
                continue;
            }
            let ts = row
                .published_at
                .as_deref()
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok().map(|dt| dt.with_timezone(&Utc)))
                .or_else(|| DateTime::parse_from_rfc3339(&row.fetched_at).ok().map(|dt| dt.with_timezone(&Utc)));
            if ts.is_none_or(|t| t >= cutoff)
                && let Some(article) = self.db.get_article(&row.id)?
            {
                refs_by_id.insert(article.id.clone(), article);
            }
        }

        let keys: Vec<String> = refs_by_id.keys().map(|id| format!("feed:{id}")).collect();
        let cached = self
            .db
            .get_embeddings_batch(self.local_model.model_id(), &keys)
            .unwrap_or_default();

        Ok(refs_by_id
            .into_values()
            .map(|row| {
                let embedding = cached.get(&format!("feed:{}", row.id)).map(|(_, v)| v.clone());
                ExistingArticleRef {
                    article_id: row.id,
                    canonical_url: row.canonical_url,
                    platform: row.platform,
                    external_id: row.external_id,
                    simhash: row.simhash,
                    cluster_id: row.cluster_id,
                    cluster_primary_id: row.cluster_primary_id,
                    published_at: row.published_at,
                    fetched_at: Some(row.fetched_at),
                    embedding,
                }
            })
            .collect())
    }

    fn upsert_non_pool_article(
        &self,
        item: &PreparedCandidate,
        simhash: Option<u64>,
        cluster_id: Option<&str>,
        cluster_primary_id: Option<&str>,
        feed_date: &str,
        now: DateTime<Utc>,
    ) -> Result<UpsertOutcome> {
        self.db.upsert_article(&NewArticle {
            source_id: item.cand.source_id.clone(),
            external_id: item.cand.raw.external_id.clone(),
            canonical_url: item.canonical_url.clone(),
            cluster_id: cluster_id.map(str::to_owned),
            cluster_primary_id: cluster_primary_id.map(str::to_owned),
            simhash,
            title: item.cand.raw.title.clone(),
            author: item.cand.raw.author.clone(),
            platform: item.cand.raw.platform.clone(),
            published_at: item.cand.raw.published_at.clone(),
            fetched_at: Some(now.to_rfc3339()),
            raw_text: item.cand.raw.content.clone(),
            full_text_fetched: !item.cand.raw.needs_full_text,
            feed_date: Some(feed_date.to_owned()),
            is_bookmark: false,
            in_pool: false,
            ..Default::default()
        })
    }
}

fn upsert_id(outcome: &UpsertOutcome) -> String {
    match outcome {
        UpsertOutcome::Inserted(id)
        | UpsertOutcome::BookmarkMerged(id)
        | UpsertOutcome::DuplicateSkipped(id) => id.clone(),
    }
}

fn feed_cache_entry(article_id: &str, item: &PreparedCandidate) -> (String, String, Vec<f32>) {
    let cache_item =
        EmbedCacheItem::article(article_id, &item.cand.raw.title, &item.cand.raw.content);
    let hash = crate::local_ranker::canonical_embedding_hash(
        &cache_item.tag,
        &cache_item.title,
        &cache_item.body,
    );
    (cache_item.key, hash, item.embedding.clone())
}

fn is_source_blocked(source_id: Option<&str>, blocked: &HashSet<String>) -> bool {
    let Some(sid) = source_id.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    blocked.contains(&sid.to_ascii_lowercase())
}

pub(crate) fn compute_age_hours(published_at: Option<&str>, now: DateTime<Utc>) -> f64 {
    let Some(raw) = published_at.map(str::trim).filter(|s| !s.is_empty()) else {
        return 0.0;
    };
    let Some(ts) = parse_published_timestamp(raw, now) else {
        return 0.0;
    };
    ((now - ts).num_seconds().max(0) as f64) / 3600.0
}

fn effective_tools_for_profile(
    profile: &LoadedContentProfile,
    tools: &ProfileToolRules,
) -> Vec<(String, bool, Vec<String>)> {
    profile
        .definition
        .enrichment
        .blocks
        .iter()
        .map(|b| {
            let mut allowed = Vec::new();
            for tool in &b.tools {
                match tool.as_str() {
                    "web_search" if tools.web_search && !allowed.iter().any(|t| t == "web_search") => {
                        allowed.push("web_search".to_owned());
                    }
                    "history_search"
                        if tools.history_search && !allowed.iter().any(|t| t == "history_search") =>
                    {
                        allowed.push("history_search".to_owned());
                    }
                    _ => {}
                }
            }
            (b.id.clone(), b.optional, allowed)
        })
        .collect()
}

fn filter_p24_tool_requests(
    raw_requests: Vec<P24ToolRequest>,
    block_tools: &[(String, bool, Vec<String>)],
    cap: usize,
) -> Vec<PlannedToolCall> {
    if cap == 0 {
        return Vec::new();
    }
    let mut history_used = false;
    let mut calls = Vec::new();
    for req in raw_requests {
        if calls.len() >= cap {
            break;
        }
        let block_id = req.block_id.trim();
        let tool = req.tool.trim();
        let Some((_, _, allowed)) = block_tools.iter().find(|(id, _, _)| id == block_id) else {
            continue;
        };
        if !allowed.iter().any(|t| t == tool) {
            continue;
        }
        if tool == "history_search" {
            if history_used {
                continue;
            }
            history_used = true;
        } else if tool != "web_search" {
            continue;
        }
        let query = req
            .arguments
            .get("query")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("")
            .to_owned();
        if query.is_empty() {
            continue;
        }
        let days = if tool == "history_search" {
            req.arguments
                .get("days")
                .and_then(Value::as_u64)
                .map(|d| d.clamp(1, 365) as u32)
                .unwrap_or(90)
        } else {
            90
        };
        calls.push(PlannedToolCall {
            request_id: format!("tool-{}", calls.len() + 1),
            block_id: block_id.to_owned(),
            tool: tool.to_owned(),
            query,
            days,
        });
    }
    calls
}

fn format_tool_results_for_p06(sources: &[ExecutedToolSource]) -> String {
    if sources.is_empty() {
        return "No tool results are available.".to_owned();
    }
    let mut order: Vec<(String, String)> = Vec::new();
    let mut grouped: HashMap<(String, String), Vec<&ExecutedToolSource>> = HashMap::new();
    for src in sources {
        let key = (src.tool.clone(), src.block_id.clone());
        if !grouped.contains_key(&key) {
            order.push(key.clone());
        }
        grouped.entry(key).or_default().push(src);
    }
    order
        .into_iter()
        .map(|key| {
            let lines = grouped[&key]
                .iter()
                .map(|s| format!("- `{}` [{}]({}): {}", s.id, s.title, s.url, s.text))
                .collect::<Vec<_>>()
                .join("\n");
            format!("## {} for block `{}` only\n{lines}", key.0, key.1)
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn validate_p06_blocks(
    profile: &LoadedContentProfile,
    raw_blocks: Vec<P06Block>,
    executed_sources: &[ExecutedToolSource],
    raw_one_liner: &str,
) -> (Vec<P06Block>, Vec<ExecutedToolSource>, String, String) {
    let declared = &profile.definition.enrichment.blocks;
    let mut allowed_refs_by_block: HashMap<&str, HashSet<&str>> = HashMap::new();
    for src in executed_sources {
        allowed_refs_by_block
            .entry(src.block_id.as_str())
            .or_default()
            .insert(src.id.as_str());
    }
    let mut first_by_id: HashMap<String, P06Block> = HashMap::new();
    for block in raw_blocks {
        let id = block.id.trim().to_owned();
        if id.is_empty() || block.content.trim().is_empty() || !declared.iter().any(|b| b.id == id) {
            continue;
        }
        first_by_id.entry(id).or_insert(block);
    }
    let mut blocks = Vec::new();
    let mut referenced_ids: HashSet<String> = HashSet::new();
    for decl in declared {
        let Some(mut block) = first_by_id.remove(&decl.id) else {
            continue;
        };
        block.id = decl.id.clone();
        let trimmed_title = block.title.trim();
        block.title = if trimmed_title.is_empty() {
            default_block_title(&decl.id).to_owned()
        } else {
            trimmed_title.to_owned()
        };
        block.content = block.content.trim().to_owned();
        let allowed = allowed_refs_by_block.get(decl.id.as_str());
        let mut seen_refs = HashSet::new();
        block.source_refs = block
            .source_refs
            .into_iter()
            .filter_map(|r| {
                let id = r.trim().to_owned();
                if let Some(set) = allowed
                    && set.contains(id.as_str())
                    && seen_refs.insert(id.clone())
                {
                    referenced_ids.insert(id.clone());
                    Some(id)
                } else {
                    None
                }
            })
            .collect();
        blocks.push(block);
    }
    let cited_sources: Vec<ExecutedToolSource> = executed_sources
        .iter()
        .filter(|src| referenced_ids.contains(&src.id))
        .cloned()
        .collect();
    let trimmed_one_liner = raw_one_liner.trim();
    let summary_one_liner = if !trimmed_one_liner.is_empty() {
        trimmed_one_liner.to_owned()
    } else {
        let primary_id = declared.iter().find(|b| b.primary).map(|b| b.id.as_str());
        primary_id
            .and_then(|pid| blocks.iter().find(|b| b.id == pid))
            .or_else(|| blocks.first())
            .map(|b| b.content.trim().chars().take(80).collect())
            .unwrap_or_default()
    };
    let summary_md = if blocks.is_empty() {
        summary_one_liner.clone()
    } else {
        blocks
            .iter()
            .map(|b| format!("### {}\n\n{}", b.title, b.content))
            .collect::<Vec<_>>()
            .join("\n\n")
    };
    (blocks, cited_sources, summary_md, summary_one_liner)
}

fn first_blocked_topic(topics: &[String], blocked: &HashSet<String>) -> Option<String> {
    if blocked.is_empty() {
        return None;
    }
    topics.iter().find_map(|t| {
        let norm = t.trim().to_ascii_lowercase();
        (!norm.is_empty() && blocked.contains(&norm)).then_some(norm)
    })
}

fn quota_source_key(source_id: Option<&str>, platform: &str) -> String {
    if let Some(sid) = source_id.map(str::trim).filter(|s| !s.is_empty()) {
        return sid.to_owned();
    }
    let plat = platform.trim().to_ascii_lowercase();
    if plat.is_empty() {
        "unknown".to_owned()
    } else {
        plat
    }
}

fn quota_rows_to_existing_members(rows: &[QuotaRow]) -> Vec<ExistingPoolMember> {
    rows.iter()
        .map(|row| {
            let topics = row
                .tags_json
                .as_deref()
                .and_then(|s| serde_json::from_str::<Vec<String>>(s).ok())
                .unwrap_or_default();
            ExistingPoolMember {
                profile_id: row.profile_id.clone().unwrap_or_default(),
                source_key: quota_source_key(row.source_id.as_deref(), &row.platform),
                topics,
            }
        })
        .collect()
}

pub(crate) async fn run_llm_queue<T, Mk, Fut, OnDone>(
    llm: &LlmClient,
    n: usize,
    mut make: Mk,
    mut on_done: OnDone,
) where
    Mk: FnMut(usize) -> Fut,
    Fut: Future<Output = Result<T>> + Send + 'static,
    T: Send + 'static,
    OnDone: FnMut(usize, Result<T>),
{
    if n == 0 {
        return;
    }
    let mut pending: VecDeque<usize> = (0..n).collect();
    let mut set: tokio::task::JoinSet<(usize, LlmConcurrencyPermit, Result<T>)> =
        tokio::task::JoinSet::new();

    while !pending.is_empty() || !set.is_empty() {
        tokio::select! {
            biased;

            Some(joined) = set.join_next(), if !set.is_empty() => {
                let Ok((idx, permit, res)) = joined else {
                    continue;
                };
                match res {
                    Ok(val) => {
                        drop(permit);
                        on_done(idx, Ok(val));
                    }
                    Err(err) => {
                        let backoff = llm.backoff_concurrency_from(permit.acquired_limit());
                        drop(permit);
                        match backoff {
                            ConcurrencyBackoff::SteppedDown { prev, next } => {
                                warn!(
                                    idx,
                                    prev_concurrency = prev,
                                    next_concurrency = next,
                                    error = %err,
                                    "LLM queue task failed; stepping down global concurrency and retrying"
                                );
                                pending.push_front(idx);
                            }
                            ConcurrencyBackoff::AlreadyLowered { prev, current } => {
                                warn!(
                                    idx,
                                    observed_concurrency = prev,
                                    current_concurrency = current,
                                    error = %err,
                                    "LLM queue task failed after global concurrency was lowered; retrying"
                                );
                                pending.push_front(idx);
                            }
                            ConcurrencyBackoff::AtMinimum => {
                                on_done(idx, Err(err));
                            }
                        }
                    }
                }
            }

            permit = llm.acquire_concurrency_permit(), if !pending.is_empty() => {
                let Some(idx) = pending.pop_front() else {
                    drop(permit);
                    continue;
                };
                let fut = make(idx);
                let prio = crate::llm::current_llm_priority();
                set.spawn(crate::llm::with_llm_priority(prio, async move {
                    let (permit, res) = LlmClient::run_with_permit(permit, fut).await;
                    (idx, permit, res)
                }));
            }
        }
    }
}
