//! Daily collection, deduplication/clustering, JEV filtering, rate-limited Stage 2 hydration,
//! LLM summarization (`P06`), ranking, and bookmark-only Wiki dispatch.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use chrono::{DateTime, Utc};
use ideadig_connectors::{RawFeedItem, RssConnector, SocialConnector};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{Semaphore, mpsc};
use tracing::{info, warn};
use uuid::Uuid;

use crate::config::{
    MAX_BOOKMARKS_HARD_CAP, NO_INTERESTS_ERROR, PendingInterestCandidate, load_interests,
    load_methodology, load_profile, load_settings, save_interests,
};
use crate::db::{Database, FeedEnrichmentUpdate, JobRunRow, NewFeedItem, UpsertOutcome};
use crate::dedupe::{canonicalize_url, dedupe_and_cluster};
use crate::error::{CoreError, Result};
use crate::feedback::{FeedbackAction, FeedbackService};
use crate::jev::{JevClient, JevInput, JevMode, JevNodeSpec, passes_jev_gate};
use crate::llm::{ConcurrencyBackoff, LlmClient, LlmConcurrencyPermit};
use crate::local_ranker::{
    BUNDLED_MODEL_NAME, DEFAULT_DAILY_TOP_N, LocalRankCandidate, LocalSemanticRanker,
};
use crate::paths::AppPaths;
use crate::prompts::{p03_active_search_query_planner, p06_daily_item_summarize_analyze};
use crate::ranking::{
    DEFAULT_MMR_LAMBDA, RankInput, RankedFeedItem, compute_history_score, compute_rank_score,
    mmr_rerank,
};
use crate::wiki::WikiStore;

const RSS_CONCURRENCY: usize = 6;
const HYDRATE_CONCURRENCY: usize = 2;
const P06_CONTENT_MAX_CHARS: usize = 6000;
const LONG_FORM_CHAR_THRESHOLD: usize = 4000;

/// Trigger origin for a daily sync execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncTrigger {
    Manual,
    Scheduled,
    CatchUp,
}

/// Optional execution controls for [`DailySyncService::run_daily_sync_with_options`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SyncOptions {
    pub force: bool,
    pub platforms: Option<Vec<String>>,
}

impl SyncTrigger {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Scheduled => "scheduled",
            Self::CatchUp => "catch_up",
        }
    }
}

/// Incremental progress update emitted over the sync progress channel.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncProgress {
    pub stage: String,
    pub current: usize,
    pub total: usize,
    pub message: String,
}

/// Final summary statistics of a daily sync run.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DailySyncStats {
    pub job_id: String,
    pub trigger: String,
    pub rss_fetched: usize,
    pub search_fetched: usize,
    pub bookmarks_fetched: usize,
    pub clusters_total: usize,
    pub jev_passed: usize,
    pub jev_degraded: bool,
    pub hydrated: usize,
    pub summarized: usize,
    pub novel_candidates_added: usize,
    pub bookmark_wiki_commits: usize,
    pub errors: Vec<String>,
}

/// Checkpoint state persisted to `job_runs.checkpoint_json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DailySyncCheckpoint {
    pub collected: bool,
    pub jev_done: bool,
    pub enriched_ids: Vec<String>,
    pub ranked: bool,
}

#[derive(Debug, Deserialize)]
struct P03QueryPlan {
    queries: Vec<P03PlannedQuery>,
}

#[derive(Debug, Deserialize)]
struct P03PlannedQuery {
    platform: String,
    #[serde(default)]
    query: String,
}

#[derive(Debug, Deserialize)]
struct P06SummaryOutput {
    #[serde(default)]
    summary_one_liner: String,
    summary_md: String,
    #[serde(default)]
    recommend_reason: String,
    #[serde(default)]
    methodology_notes: Vec<Value>,
    #[serde(default)]
    novel_interest_candidate: Option<P06NovelCandidate>,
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

/// End-to-end daily information ingestion, JEV filtering, summarization, and ranking service.
#[derive(Clone)]
pub struct DailySyncService {
    paths: AppPaths,
    db: Arc<Database>,
    llm: LlmClient,
    jev: JevClient,
    rss: RssConnector,
    social: Option<SocialConnector>,
    wiki_store: Option<Arc<WikiStore>>,
    feedback: Option<FeedbackService>,
    resource_dir: Option<PathBuf>,
}

impl DailySyncService {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        paths: AppPaths,
        db: Arc<Database>,
        llm: LlmClient,
        jev: JevClient,
        rss: RssConnector,
        social: Option<SocialConnector>,
        wiki_store: Option<Arc<WikiStore>>,
        feedback: Option<FeedbackService>,
    ) -> Self {
        Self {
            paths,
            db,
            llm,
            jev,
            rss,
            social,
            wiki_store,
            feedback,
            resource_dir: None,
        }
    }

    /// Sets the packaged app resource directory used to locate bundled local embedding models.
    pub fn with_resource_dir(mut self, resource_dir: Option<PathBuf>) -> Self {
        self.resource_dir = resource_dir;
        self
    }

    /// Executes one full daily sync pass:
    /// 1. RSS + 6-platform active search (`P03`) + 4-platform bookmarks (`<= 500`/platform)
    /// 2. Dedupe & story clustering (`last30days-core`)
    /// 3. JEV (`cloudflare/clef-flash`) evaluation with automatic `P05` LLM fallback
    /// 4. Stage 2 rate-limited full-text hydration
    /// 5. `P06` summarize + methodology notes + novel interest candidates (`interests.yaml`)
    /// 6. Multi-factor ranking + MMR diversity rerank
    /// 7. Auto-dispatch **ONLY new/merged bookmarks** into `WikiUpdater` via `FeedbackService`
    pub async fn run_daily_sync(
        &self,
        trigger: SyncTrigger,
        progress_tx: Option<mpsc::Sender<SyncProgress>>,
    ) -> Result<DailySyncStats> {
        self.run_daily_sync_with_options(trigger, SyncOptions::default(), progress_tx)
            .await
    }

    pub async fn run_daily_sync_with_options(
        &self,
        trigger: SyncTrigger,
        options: SyncOptions,
        progress_tx: Option<mpsc::Sender<SyncProgress>>,
    ) -> Result<DailySyncStats> {
        let interests = load_interests(&self.paths)?;
        if !interests.has_interest_nodes() {
            return Err(CoreError::InvalidInput(NO_INTERESTS_ERROR.to_owned()));
        }

        let job_id = format!("daily_sync_{}", Uuid::new_v4().simple());
        let started_at = Utc::now().to_rfc3339();
        let mut checkpoint = DailySyncCheckpoint::default();
        let mut stats = DailySyncStats {
            job_id: job_id.clone(),
            trigger: trigger.as_str().to_owned(),
            ..Default::default()
        };

        self.save_job_state(&job_id, &started_at, "running", &checkpoint, None, None)?;

        let settings = load_settings(&self.paths)?;
        let profile = load_profile(&self.paths)?;
        let methodology_md = load_methodology(&self.paths)?;

        let platform_filter: Option<HashSet<String>> = options
            .platforms
            .as_ref()
            .filter(|list| !list.is_empty())
            .map(|list| list.iter().map(|p| p.trim().to_ascii_lowercase()).collect());
        let platform_allowed = |name: &str| -> bool {
            platform_filter
                .as_ref()
                .is_none_or(|allowed| allowed.contains(&name.to_ascii_lowercase()))
        };

        // ---- Stage 1a: RSS feeds ----
        let mut collected: Vec<(Option<String>, RawFeedItem)> = Vec::new();
        if platform_allowed("rss") {
            let rss_sources = self.db.list_sources(Some("rss"))?;
            let enabled_rss: Vec<_> = rss_sources.into_iter().filter(|s| s.enabled).collect();
            let rss_sem = Arc::new(Semaphore::new(RSS_CONCURRENCY));
            let mut rss_set = tokio::task::JoinSet::new();
            let force_rss = options.force;

            for src in enabled_rss {
                let cfg = serde_json::from_str::<Value>(&src.config_json).ok();
                let xml_url = cfg.as_ref().and_then(|v| {
                    v.get("xml_url")
                        .or_else(|| v.get("url"))
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                });
                let Some(url) = xml_url.filter(|u| !u.trim().is_empty()) else {
                    continue;
                };
                let label = cfg
                    .as_ref()
                    .and_then(|v| v.get("title").and_then(Value::as_str))
                    .filter(|t| !t.trim().is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| url.clone());
                let sem = Arc::clone(&rss_sem);
                let rss = self.rss.clone();
                let etag = (!force_rss).then_some(src.etag).flatten();
                let last_modified = (!force_rss).then_some(src.last_modified).flatten();
                rss_set.spawn(async move {
                    let _permit = sem.acquire_owned().await.ok();
                    let res = rss
                        .fetch_feed(&url, etag.as_deref(), last_modified.as_deref())
                        .await;
                    (src.id, label, res)
                });
            }

            let rss_total = rss_set.len();
            if rss_total > 0 {
                emit_progress(
                    &progress_tx,
                    "rss",
                    0,
                    rss_total,
                    &format!("开始拉取 {rss_total} 个 RSS 订阅源"),
                )
                .await;
            }

            let sync_now = Utc::now().to_rfc3339();
            let mut rss_done = 0usize;
            let mut rss_failed = 0usize;
            while let Some(joined) = rss_set.join_next().await {
                if let Ok((source_id, label, res)) = joined {
                    rss_done += 1;
                    match res {
                        Ok(fetched) => {
                            let _ = self.db.update_source_sync_state(
                                &source_id,
                                None,
                                fetched.etag.as_deref(),
                                fetched.last_modified.as_deref(),
                                &sync_now,
                                None,
                            );
                            let added = if fetched.not_modified {
                                0
                            } else {
                                let n = fetched.items.len();
                                stats.rss_fetched += n;
                                for item in fetched.items {
                                    collected.push((Some(source_id.clone()), item));
                                }
                                n
                            };
                            if added > 0 || rss_done == rss_total || rss_done.is_multiple_of(5) {
                                let detail = if fetched.not_modified {
                                    format!("RSS {rss_done}/{rss_total}：{label}（无更新）")
                                } else {
                                    format!(
                                        "RSS {rss_done}/{rss_total}：{label}（+{added} 条，累计 {} 条）",
                                        stats.rss_fetched
                                    )
                                };
                                emit_progress(&progress_tx, "rss", rss_done, rss_total, &detail)
                                    .await;
                            }
                        }
                        Err(err) => {
                            rss_failed += 1;
                            let msg = format!("rss source {source_id}: {err}");
                            warn!("{msg}");
                            let _ = self.db.update_source_sync_state(
                                &source_id,
                                None,
                                None,
                                None,
                                &sync_now,
                                Some(&msg),
                            );
                            stats.errors.push(msg);
                            emit_progress(
                                &progress_tx,
                                "rss",
                                rss_done,
                                rss_total,
                                &format!("RSS 失败 ({rss_done}/{rss_total}) [{label}]: {err}"),
                            )
                            .await;
                        }
                    }
                }
            }
            if rss_total > 0 {
                emit_progress(
                    &progress_tx,
                    "rss",
                    rss_total,
                    rss_total,
                    &format!(
                        "RSS 拉取完成：成功 {}/{}，失败 {}，共 {} 条",
                        rss_total.saturating_sub(rss_failed),
                        rss_total,
                        rss_failed,
                        stats.rss_fetched
                    ),
                )
                .await;
            }
        }

        // ---- Stage 1b: 6-platform active search via P03 ----
        let raw_search_platforms: Vec<String> = settings
            .enabled_search_platforms
            .iter()
            .filter(|p| platform_allowed(p))
            .cloned()
            .collect();
        let bookmark_platforms: Vec<String> = settings
            .enabled_bookmark_platforms
            .iter()
            .filter(|p| platform_allowed(p))
            .cloned()
            .collect();

        // Check Chrome bridge readiness once (<= 3s grace) before browser-backed search/bookmarks,
        // so an unconnected extension fast-fails instead of stalling 45s per query/platform.
        let needs_browser = raw_search_platforms
            .iter()
            .any(|p| SocialConnector::platform_requires_browser(p))
            || !bookmark_platforms.is_empty();
        let mut browser_ready = if needs_browser {
            if let Some(social) = &self.social {
                let st = social
                    .wait_for_bridge_connected(std::time::Duration::from_secs(3))
                    .await;
                if !st.connected {
                    let msg = format!(
                        "Chrome OpenCLI Browser Bridge (127.0.0.1:{}) 未连接，已跳过需浏览器登录态的平台检索与收藏同步",
                        st.port
                    );
                    warn!("{msg}");
                    emit_progress(&progress_tx, "active_search", 0, 1, &msg).await;
                    stats.errors.push(msg);
                }
                st.connected
            } else {
                false
            }
        } else {
            false
        };

        let search_platforms: Vec<String> = raw_search_platforms
            .into_iter()
            .filter(|p| browser_ready || !SocialConnector::platform_requires_browser(p))
            .collect();

        if let Some(social) = &self.social
            && !search_platforms.is_empty()
            && !interests.all_nodes().is_empty()
        {
            emit_progress(
                &progress_tx,
                "active_search",
                0,
                search_platforms.len(),
                "Planning active search queries",
            )
            .await;

            let top_nodes: Vec<Value> = interests
                .top_nodes(15)
                .into_iter()
                .map(|n| {
                    json!({
                        "id": n.id,
                        "name": n.name,
                        "description": n.description,
                        "weight": n.weight,
                    })
                })
                .collect();
            let date_str = Utc::now().format("%Y-%m-%d").to_string();
            let p03 = p03_active_search_query_planner(
                &date_str,
                48,
                &search_platforms,
                3,
                &serde_json::to_string_pretty(&top_nodes)?,
                &[],
            );

            match self.llm.chat_json::<P03QueryPlan>(&p03.system, &p03.user).await {
                Ok(plan) => {
                    let runnable: Vec<P03PlannedQuery> = plan
                        .queries
                        .into_iter()
                        .filter(|q| !q.query.trim().is_empty() && platform_allowed(&q.platform))
                        .collect();
                    let q_total = runnable.len().max(1);
                    emit_progress(
                        &progress_tx,
                        "active_search",
                        0,
                        q_total,
                        &format!("P03 规划了 {} 条主动搜索词", runnable.len()),
                    )
                    .await;
                    for (q_idx, planned) in runnable.into_iter().enumerate() {
                        if SocialConnector::platform_requires_browser(&planned.platform)
                            && !browser_ready
                        {
                            continue;
                        }
                        match social
                            .search_platform(&planned.platform, &planned.query, 15)
                            .await
                        {
                            Ok(items) => {
                                let n = items.len();
                                stats.search_fetched += n;
                                for item in items {
                                    collected.push((None, item));
                                }
                                emit_progress(
                                    &progress_tx,
                                    "active_search",
                                    q_idx + 1,
                                    q_total,
                                    &format!(
                                        "主动搜索 {} (`{}`)：获取 {n} 条",
                                        planned.platform, planned.query
                                    ),
                                )
                                .await;
                            }
                            Err(err) => {
                                if SocialConnector::is_bridge_unavailable_error(&err) {
                                    browser_ready = false;
                                }
                                let msg = format!(
                                    "search {} (`{}`): {err}",
                                    planned.platform, planned.query
                                );
                                warn!("{msg}");
                                emit_progress(
                                    &progress_tx,
                                    "active_search",
                                    q_idx + 1,
                                    q_total,
                                    &format!("主动搜索失败：{msg}"),
                                )
                                .await;
                                stats.errors.push(msg);
                            }
                        }
                    }
                }
                Err(err) => {
                    let msg = format!("P03 query planner failed: {err}");
                    warn!("{msg}");
                    emit_progress(&progress_tx, "active_search", 1, 1, &format!("主动搜索规划失败：{err}")).await;
                    stats.errors.push(msg);
                }
            }
        }

        // ---- Stage 1c: 4-platform bookmark sync (hard cap <= 500) ----
        if let Some(social) = &self.social
            && browser_ready
            && !bookmark_platforms.is_empty()
        {
            let cap = settings
                .max_bookmarks_per_platform
                .clamp(1, MAX_BOOKMARKS_HARD_CAP);
            let bm_total = bookmark_platforms.len();
            for (idx, platform) in bookmark_platforms.iter().enumerate() {
                emit_progress(
                    &progress_tx,
                    "bookmarks",
                    idx,
                    bm_total,
                    &format!("正在同步 {platform} 收藏（{}/{bm_total}）", idx + 1),
                )
                .await;
                let seen_ids = self.db.get_seen_external_ids(platform, true)?;
                match social.sync_bookmarks(platform, cap, &seen_ids).await {
                    Ok(report) => {
                        let count = report.items.len();
                        stats.bookmarks_fetched += count;
                        for mut item in report.items {
                            item.is_bookmark = true;
                            collected.push((None, item));
                        }
                        emit_progress(
                            &progress_tx,
                            "bookmarks",
                            idx + 1,
                            bm_total,
                            &format!("同步 {platform} 收藏完成：新增 {count} 条"),
                        )
                        .await;
                    }
                    Err(err) => {
                        let msg = format!("bookmark sync {platform}: {err}");
                        warn!("{msg}");
                        stats.errors.push(msg);
                        emit_progress(
                            &progress_tx,
                            "bookmarks",
                            idx + 1,
                            bm_total,
                            &format!("同步 {platform} 收藏失败：{err}"),
                        )
                        .await;
                        if SocialConnector::is_bridge_unavailable_error(&err) {
                            break;
                        }
                    }
                }
            }
        }

        checkpoint.collected = true;
        self.save_job_state(&job_id, &started_at, "running", &checkpoint, None, None)?;

        // Map canonical URL -> source_id before clustering so RSS source attribution survives.
        let mut source_by_url: HashMap<String, String> = HashMap::new();
        let mut raw_items: Vec<RawFeedItem> = Vec::with_capacity(collected.len());
        for (source_id, item) in collected {
            if let Some(sid) = source_id {
                source_by_url.insert(canonicalize_url(&item.url), sid);
            }
            raw_items.push(item);
        }

        // ---- Stage 2a: Dedupe & Cluster + DB Duplicate Short-Circuit ----
        let clusters = dedupe_and_cluster(&raw_items);
        stats.clusters_total = clusters.len();

        let mut clusters_to_eval = Vec::with_capacity(clusters.len());
        for mut cluster in clusters {
            let is_bm = cluster.primary.is_bookmark || cluster.members.iter().any(|m| m.is_bookmark);
            cluster.primary.is_bookmark = is_bm;

            if let Some((existing_id, already_bookmark)) = self
                .db
                .get_feed_item_bookmark_state(&cluster.primary_canonical_url)?
                && (!is_bm || already_bookmark)
            {
                for member in &cluster.members {
                    let _ = self.db.record_feed_item_source(
                        &member.platform,
                        &member.external_id,
                        &existing_id,
                        member.is_bookmark,
                    );
                }
                continue;
            }
            clusters_to_eval.push(cluster);
        }

        emit_progress(
            &progress_tx,
            "dedupe",
            1,
            1,
            &format!(
                "去重与聚类完成：原始 {} 条 → {} 个主题簇，待筛选 {} 条",
                raw_items.len(),
                stats.clusters_total,
                clusters_to_eval.len()
            ),
        )
        .await;

        let user_criteria: Vec<String> = profile
            .criteria
            .iter()
            .map(|c| format!("{}: {}", c.name, c.description))
            .collect();

        // ---- Stage 2b: Local CPU Hybrid Semantic/BM25F OR Cloud JEV Gate + SQLite Upsert ----
        let use_local_cpu = matches!(self.jev.mode(), Some(JevMode::LocalCpu { .. }));
        let mut eval_map: HashMap<String, crate::jev::JevEvaluation> = HashMap::new();
        let mut embedding_map: HashMap<String, Vec<f32>> = HashMap::new();
        let mut wiki_sim_map: HashMap<String, f64> = HashMap::new();
        let mut local_elapsed_ms: Option<u128> = None;
        let eval_total = clusters_to_eval.len();

        if use_local_cpu {
            emit_progress(
                &progress_tx,
                "jev",
                0,
                eval_total.max(1),
                &format!(
                    "开始本地 CPU 语义与 BM25F 排序（{BUNDLED_MODEL_NAME}，共 {eval_total} 条）"
                ),
            )
            .await;

            if !clusters_to_eval.is_empty() {
                let candidates: Vec<LocalRankCandidate> = clusters_to_eval
                    .iter()
                    .map(|cluster| LocalRankCandidate {
                        item_id: cluster.cluster_id.clone(),
                        platform: cluster.primary.platform.clone(),
                        author: cluster.primary.author.clone(),
                        title: cluster.primary.title.clone(),
                        content: cluster.primary.content.clone(),
                        cluster_size: cluster.members.len(),
                        is_bookmark: cluster.primary.is_bookmark,
                    })
                    .collect();
                let res_dir = self.resource_dir.clone();
                let data_dir = self.paths.root.clone();
                let interests_cloned = interests.clone();
                let profile_cloned = profile.clone();
                let db_cloned = Arc::clone(&self.db);
                let wiki_cloned = self.wiki_store.clone();

                let started = Instant::now();
                let local_results = tokio::task::spawn_blocking(move || {
                    let ranker = LocalSemanticRanker::load_bundled(
                        res_dir.as_deref(),
                        Some(data_dir.as_path()),
                    )?;
                    ranker.evaluate_batch(
                        &candidates,
                        &interests_cloned,
                        &profile_cloned,
                        &db_cloned,
                        wiki_cloned.as_deref(),
                    )
                })
                .await
                .map_err(|e| CoreError::Config(format!("local CPU ranker task panicked: {e}")))??;
                local_elapsed_ms = Some(started.elapsed().as_millis());

                for r in local_results {
                    eval_map.insert(r.item_id.clone(), r.eval);
                    embedding_map.insert(r.item_id.clone(), r.embedding);
                    wiki_sim_map.insert(r.item_id, r.wiki_max_similarity);
                }
            }
        } else {
            emit_progress(
                &progress_tx,
                "jev",
                0,
                eval_total.max(1),
                &format!("开始 JEV 相关性筛选（共 {eval_total} 条）"),
            )
            .await;

            let jev_nodes: Vec<JevNodeSpec> = interests
                .all_nodes()
                .into_iter()
                .map(|n| JevNodeSpec {
                    id: n.id.clone(),
                    name: n.name.clone(),
                    description: n.description.clone(),
                })
                .collect();

            // Build JEV inputs keyed by cluster_id (only for genuinely new or bookmark-merge items).
            let mut jev_inputs: Vec<JevInput> = Vec::with_capacity(clusters_to_eval.len());
            for cluster in &clusters_to_eval {
                jev_inputs.push(JevInput {
                    item_id: cluster.cluster_id.clone(),
                    platform: cluster.primary.platform.clone(),
                    author: cluster.primary.author.clone(),
                    title: cluster.primary.title.clone(),
                    content: cluster.primary.content.clone(),
                    user_criteria: user_criteria.clone(),
                    nodes: jev_nodes.clone(),
                });
            }

            let eval_pairs = if jev_inputs.is_empty() {
                Vec::new()
            } else {
                let jev_progress_tx = progress_tx.clone();
                self.jev
                    .evaluate_batch_with_progress(
                        &jev_inputs,
                        Some(&self.llm),
                        move |done, total, _degraded, detail| {
                            if let Some(ref sender) = jev_progress_tx {
                                let _ = sender.try_send(SyncProgress {
                                    stage: "jev".to_owned(),
                                    current: done,
                                    total: total.max(1),
                                    message: detail,
                                });
                            }
                        },
                    )
                    .await?
            };
            for (cid, ev) in eval_pairs {
                if ev.degraded {
                    stats.jev_degraded = true;
                }
                eval_map.insert(cid, ev);
            }
        }

        // Gate items & enforce Top-N MMR selection in local CPU mode before hydration / P06 LLM,
        // while keeping 100% of external bookmarks intact.
        let mut gated_clusters: Vec<(crate::dedupe::ClusteredBatch, crate::jev::JevEvaluation)> =
            Vec::new();
        for cluster in clusters_to_eval {
            let Some(eval) = eval_map.remove(&cluster.cluster_id) else {
                continue;
            };
            if passes_jev_gate(&eval, cluster.primary.is_bookmark) {
                gated_clusters.push((cluster, eval));
            }
        }

        if use_local_cpu {
            let regular_count = gated_clusters
                .iter()
                .filter(|(c, _)| !c.primary.is_bookmark)
                .count();
            if regular_count > DEFAULT_DAILY_TOP_N {
                let entity_weights = self.db.get_entity_weight_map()?;
                let now = Utc::now();
                let mut regular_candidates: Vec<RankedFeedItem> = Vec::with_capacity(regular_count);
                for (cluster, eval) in &gated_clusters {
                    if cluster.primary.is_bookmark {
                        continue;
                    }
                    let node_weight = interests
                        .find_node(&eval.matched_node)
                        .map(|n| n.weight)
                        .unwrap_or(0.5);
                    let age_hours = compute_age_hours(cluster.primary.published_at.as_deref(), now);
                    let is_long_form =
                        cluster.primary.content.chars().count() >= LONG_FORM_CHAR_THRESHOLD;
                    let wiki_sim = wiki_sim_map
                        .get(&cluster.cluster_id)
                        .copied()
                        .unwrap_or(0.0);
                    let source_id = source_by_url.get(&cluster.primary_canonical_url);
                    let mut relevant_weights = Vec::new();
                    if let Some(sid) = source_id
                        && let Some(row) = entity_weights.get(&format!("source:{sid}"))
                    {
                        relevant_weights.push(row);
                    }
                    if let Some(author) = &cluster.primary.author
                        && let Some(row) = entity_weights
                            .get(&format!("author:{}:{}", cluster.primary.platform, author))
                    {
                        relevant_weights.push(row);
                    }
                    if let Some(row) = entity_weights.get(&format!("node:{}", eval.matched_node)) {
                        relevant_weights.push(row);
                    }
                    let score = compute_rank_score(&RankInput {
                        jev_relevant: eval.is_relevant,
                        node_weight,
                        age_hours,
                        platform: cluster.primary.platform.clone(),
                        is_long_form,
                        jev_info_gain: eval.info_gain,
                        wiki_max_similarity: wiki_sim,
                        history_score: compute_history_score(&relevant_weights),
                    });
                    regular_candidates.push(RankedFeedItem {
                        id: cluster.cluster_id.clone(),
                        title: cluster.primary.title.clone(),
                        snippet: cluster.primary.content.chars().take(300).collect(),
                        cluster_id: Some(cluster.cluster_id.clone()),
                        matched_node: Some(eval.matched_node.clone()),
                        score,
                        embedding: embedding_map.get(&cluster.cluster_id).cloned(),
                    });
                }
                let keep_ids: HashSet<String> = mmr_rerank(regular_candidates, DEFAULT_MMR_LAMBDA)
                    .into_iter()
                    .take(DEFAULT_DAILY_TOP_N)
                    .map(|r| r.id)
                    .collect();
                gated_clusters
                    .retain(|(c, _)| c.primary.is_bookmark || keep_ids.contains(&c.cluster_id));
            }
        }

        struct PassedItem {
            id: String,
            cluster_id: String,
            primary: RawFeedItem,
            canonical_url: String,
            source_id: Option<String>,
            eval: crate::jev::JevEvaluation,
            embedding: Option<Vec<f32>>,
            wiki_sim_override: Option<f64>,
        }

        let mut passed: Vec<PassedItem> = Vec::new();
        let mut new_bookmark_ids: Vec<String> = Vec::new();
        let mut embeddings_to_cache: Vec<(String, String, Vec<f32>)> = Vec::new();

        for (cluster, eval) in gated_clusters {
            let is_bm = cluster.primary.is_bookmark;

            let source_id = source_by_url.get(&cluster.primary_canonical_url).cloned();
            let outcome = self.db.upsert_feed_item(&NewFeedItem {
                source_id: source_id.clone(),
                external_id: cluster.primary.external_id.clone(),
                canonical_url: cluster.primary_canonical_url.clone(),
                cluster_id: Some(cluster.cluster_id.clone()),
                title: cluster.primary.title.clone(),
                author: cluster.primary.author.clone(),
                platform: cluster.primary.platform.clone(),
                published_at: cluster.primary.published_at.clone(),
                raw_text: cluster.primary.content.clone(),
                full_text_fetched: !cluster.primary.needs_full_text,
                jev_relevant: Some(eval.is_relevant),
                jev_info_gain: Some(eval.info_gain),
                jev_matched_node: Some(eval.matched_node.clone()),
                jev_novel_signal: Some(eval.novel_topic_signal),
                jev_degraded: eval.degraded,
                is_bookmark: is_bm,
                ..Default::default()
            })?;

            let item_id = outcome.item_id().to_owned();
            for member in &cluster.members {
                self.db.record_feed_item_source(
                    &member.platform,
                    &member.external_id,
                    &item_id,
                    member.is_bookmark,
                )?;
            }

            if matches!(outcome, UpsertOutcome::DuplicateSkipped(_)) {
                continue;
            }

            if is_bm
                && matches!(
                    outcome,
                    UpsertOutcome::Inserted(_) | UpsertOutcome::BookmarkMerged(_)
                )
            {
                new_bookmark_ids.push(item_id.clone());
            }

            // Ensure JEV/local relevance fields are updated even on BookmarkMerged rows.
            self.db.update_feed_item_enrichment(
                &item_id,
                &FeedEnrichmentUpdate {
                    jev_relevant: Some(eval.is_relevant),
                    jev_info_gain: Some(eval.info_gain),
                    jev_matched_node: Some(eval.matched_node.clone()),
                    jev_novel_signal: Some(eval.novel_topic_signal),
                    jev_degraded: Some(eval.degraded),
                    ..Default::default()
                },
            )?;

            let item_embedding = embedding_map.remove(&cluster.cluster_id);
            if let Some(ref vec) = item_embedding {
                let lead: String = cluster.primary.content.chars().take(500).collect();
                let mut hasher = sha2::Sha256::new();
                use sha2::Digest;
                hasher.update(b"feed\0");
                hasher.update(cluster.primary.title.as_bytes());
                hasher.update(b"\0");
                hasher.update(lead.as_bytes());
                let hash = hex::encode(&hasher.finalize()[..12]);
                embeddings_to_cache.push((format!("feed:{item_id}"), hash, vec.clone()));
            }
            let wiki_sim_override = wiki_sim_map.remove(&cluster.cluster_id);

            passed.push(PassedItem {
                id: item_id,
                cluster_id: cluster.cluster_id,
                primary: cluster.primary,
                canonical_url: cluster.primary_canonical_url,
                source_id,
                eval,
                embedding: item_embedding,
                wiki_sim_override,
            });
        }

        if !embeddings_to_cache.is_empty() {
            let _ = self
                .db
                .upsert_embeddings_batch(BUNDLED_MODEL_NAME, &embeddings_to_cache);
        }

        stats.jev_passed = passed.len();
        checkpoint.jev_done = true;
        self.save_job_state(&job_id, &started_at, "running", &checkpoint, None, None)?;
        let stage2b_msg = if use_local_cpu {
            format!(
                "本地 CPU 排序完成（{}ms）：入流 {} / {} 条（BM25F + {BUNDLED_MODEL_NAME} + Rocchio）",
                local_elapsed_ms.unwrap_or(0),
                stats.jev_passed,
                eval_total,
            )
        } else {
            format!(
                "相关性筛选完成：入流 {} / {} 条{}",
                stats.jev_passed,
                eval_total,
                if stats.jev_degraded { "（含 P05 降级）" } else { "" }
            )
        };
        emit_progress(
            &progress_tx,
            "jev",
            eval_total.max(1),
            eval_total.max(1),
            &stage2b_msg,
        )
        .await;

        // ---- Stage 2c: Rate-limited full-text hydration ----
        if let Some(social) = &self.social {
            let sem = Arc::new(Semaphore::new(HYDRATE_CONCURRENCY));
            let mut hydrate_set = tokio::task::JoinSet::new();
            for (idx, item) in passed.iter().enumerate() {
                if !item.primary.needs_full_text
                    || item.primary.platform.eq_ignore_ascii_case("arxiv")
                {
                    continue;
                }
                let sem = Arc::clone(&sem);
                let social = social.clone();
                let url = item.canonical_url.clone();
                let platform = item.primary.platform.clone();
                hydrate_set.spawn(async move {
                    let _permit = sem.acquire_owned().await.ok();
                    let res = social.hydrate_full_text(&url, &platform).await;
                    (idx, res)
                });
            }

            let hydrate_total = hydrate_set.len();
            if hydrate_total > 0 {
                emit_progress(
                    &progress_tx,
                    "hydrate",
                    0,
                    hydrate_total,
                    &format!("开始抓取 {hydrate_total} 篇入流文章全文"),
                )
                .await;
            }
            let mut hydrate_done = 0usize;
            while let Some(joined) = hydrate_set.join_next().await {
                if let Ok((idx, res)) = joined {
                    hydrate_done += 1;
                    match res {
                        Ok(full_text) if !full_text.trim().is_empty() => {
                            let item = &mut passed[idx];
                            item.primary.content = full_text.clone();
                            item.primary.needs_full_text = false;
                            let _ = self.db.update_feed_item_full_text(&item.id, &full_text);
                            stats.hydrated += 1;
                            emit_progress(
                                &progress_tx,
                                "hydrate",
                                hydrate_done,
                                hydrate_total,
                                &format!("全文抓取 {hydrate_done}/{hydrate_total}：{}", item.primary.title),
                            )
                            .await;
                        }
                        Ok(_) => {}
                        Err(err) => {
                            warn!(url = %passed[idx].canonical_url, "Stage 2 hydrate skipped: {err}");
                        }
                    }
                }
            }
        }

        // ---- Stage 2d: P06 Summarize, methodology notes & novel interest candidates ----
        let mut new_candidates: Vec<PendingInterestCandidate> = Vec::new();
        let mut seen_candidate_names: HashSet<String> = interests
            .all_nodes()
            .into_iter()
            .map(|n| n.name.trim().to_lowercase())
            .chain(
                interests
                    .pending_candidates
                    .iter()
                    .map(|c| c.name.trim().to_lowercase()),
            )
            .collect();

        let mut pending_summarize: std::collections::VecDeque<usize> = (0..passed.len()).collect();
        let mut summarize_done = 0usize;
        let criteria_json = serde_json::to_string(&user_criteria)?;
        let mut sum_set: tokio::task::JoinSet<(
            usize,
            LlmConcurrencyPermit,
            Result<P06SummaryOutput>,
        )> = tokio::task::JoinSet::new();
        let mut last_logged_lowered: Option<(usize, usize)> = None;

        if !pending_summarize.is_empty() {
            let global_limit = self.llm.current_concurrency();
            let global_in_flight = self.llm.in_flight_concurrency();
            emit_progress(
                &progress_tx,
                "summarize",
                0,
                passed.len().max(1),
                &format!(
                    "P06 摘要分析（全局并发 {global_in_flight}/{global_limit}）：排队处理 {} 条…",
                    passed.len()
                ),
            )
            .await;
        }

        while !pending_summarize.is_empty() || !sum_set.is_empty() {
            tokio::select! {
                biased;

                Some(joined) = sum_set.join_next(), if !sum_set.is_empty() => {
                    let Ok((idx, permit, res)) = joined else {
                        continue;
                    };
                    let item = &passed[idx];
                    match res {
                        Ok(out) => {
                            drop(permit);
                            let summary_md = if out.summary_md.trim().is_empty() {
                                out.summary_one_liner
                            } else {
                                out.summary_md
                            };
                            let notes_json = serde_json::to_string(&out.methodology_notes)?;
                            self.db.update_feed_item_enrichment(
                                &item.id,
                                &FeedEnrichmentUpdate {
                                    summary_md: Some(summary_md),
                                    recommend_reason: Some(out.recommend_reason),
                                    methodology_notes_json: Some(notes_json),
                                    ..Default::default()
                                },
                            )?;
                            stats.summarized += 1;
                            summarize_done += 1;
                            checkpoint.enriched_ids.push(item.id.clone());

                            if item.eval.novel_topic_signal >= 0.75
                                && let Some(cand) = out.novel_interest_candidate
                                && !cand.name.trim().is_empty()
                                && seen_candidate_names.insert(cand.name.trim().to_lowercase())
                            {
                                new_candidates.push(PendingInterestCandidate {
                                    id: format!("cand_{}", Uuid::new_v4().simple()),
                                    suggested_direction_id: cand.suggested_direction_id,
                                    name: cand.name,
                                    description: cand.description,
                                    reason: cand.reason,
                                    source_item_id: Some(item.id.clone()),
                                    created_at: Utc::now().to_rfc3339(),
                                });
                            }

                            let global_limit = self.llm.current_concurrency();
                            let global_in_flight = self.llm.in_flight_concurrency();
                            emit_progress(
                                &progress_tx,
                                "summarize",
                                summarize_done,
                                passed.len().max(1),
                                &format!(
                                    "P06 摘要分析（全局并发 {global_in_flight}/{global_limit}）：已完成 {summarize_done}/{}",
                                    passed.len()
                                ),
                            )
                            .await;
                        }
                        Err(err) => {
                            let backoff =
                                self.llm.backoff_concurrency_from(permit.acquired_limit());
                            drop(permit);
                            match backoff {
                                ConcurrencyBackoff::SteppedDown { prev, next } => {
                                    last_logged_lowered = Some((prev, next));
                                    warn!(
                                        item_id = %item.id,
                                        prev_concurrency = prev,
                                        next_concurrency = next,
                                        error = %err,
                                        "P06 summarize failed; stepping down global LLM concurrency and retrying"
                                    );
                                    emit_progress(
                                        &progress_tx,
                                        "summarize",
                                        summarize_done,
                                        passed.len().max(1),
                                        &format!(
                                            "P06 摘要出错，全局 LLM 并发上限由 {prev} 降至 {next}，重新入队重试：{err}"
                                        ),
                                    )
                                    .await;
                                    pending_summarize.push_front(idx);
                                }
                                ConcurrencyBackoff::AlreadyLowered { prev, current } => {
                                    warn!(
                                        item_id = %item.id,
                                        observed_concurrency = prev,
                                        current_concurrency = current,
                                        error = %err,
                                        "P06 summarize failed after global concurrency was lowered; retrying"
                                    );
                                    if last_logged_lowered != Some((prev, current)) {
                                        last_logged_lowered = Some((prev, current));
                                        emit_progress(
                                            &progress_tx,
                                            "summarize",
                                            summarize_done,
                                            passed.len().max(1),
                                            &format!(
                                                "P06 摘要出错（全局并发已由 {prev} 降至 {current}），重新入队重试：{err}"
                                            ),
                                        )
                                        .await;
                                    }
                                    pending_summarize.push_front(idx);
                                }
                                ConcurrencyBackoff::AtMinimum => {
                                    let msg = format!("P06 summarize item {}: {err}", item.id);
                                    warn!("{msg}");
                                    summarize_done += 1;
                                    emit_progress(
                                        &progress_tx,
                                        "summarize",
                                        summarize_done,
                                        passed.len().max(1),
                                        &format!(
                                            "摘要失败 ({summarize_done}/{}): {err}",
                                            passed.len()
                                        ),
                                    )
                                    .await;
                                    stats.errors.push(msg);
                                }
                            }
                        }
                    }
                }

                permit = self.llm.acquire_concurrency_permit(), if !pending_summarize.is_empty() => {
                    let Some(idx) = pending_summarize.pop_front() else {
                        drop(permit);
                        continue;
                    };
                    let item = &passed[idx];
                    let matched_node_json = interests
                        .find_node(&item.eval.matched_node)
                        .map(|n| json!({ "id": n.id, "name": n.name }))
                        .unwrap_or_else(|| json!({ "id": "none", "name": "none" }));

                    let item_payload = json!({
                        "item_id": item.id,
                        "platform": item.primary.platform,
                        "title": item.primary.title,
                        "author": item.primary.author,
                        "url": item.canonical_url,
                        "published_at": item.primary.published_at,
                        "content": item.primary.content.chars().take(P06_CONTENT_MAX_CHARS).collect::<String>(),
                        "is_bookmark": item.primary.is_bookmark,
                    });

                    let p06 = p06_daily_item_summarize_analyze(
                        &matched_node_json.to_string(),
                        &serde_json::to_string(&item.eval)?,
                        &criteria_json,
                        &methodology_md,
                        &serde_json::to_string(&item_payload)?,
                    );
                    let llm = self.llm.clone();
                    sum_set.spawn(async move {
                        let (permit, res) = LlmClient::run_with_permit(permit, async move {
                            llm.chat_json::<P06SummaryOutput>(&p06.system, &p06.user)
                                .await
                        })
                        .await;
                        (idx, permit, res)
                    });
                }
            }
        }

        if !new_candidates.is_empty() {
            let mut latest_interests = load_interests(&self.paths)?;
            let mut existing_names: HashSet<String> = latest_interests
                .all_nodes()
                .into_iter()
                .map(|n| n.name.trim().to_lowercase())
                .chain(
                    latest_interests
                        .pending_candidates
                        .iter()
                        .map(|c| c.name.trim().to_lowercase()),
                )
                .collect();
            let mut added = 0usize;
            for cand in new_candidates {
                if existing_names.insert(cand.name.trim().to_lowercase()) {
                    latest_interests.pending_candidates.push(cand);
                    added += 1;
                }
            }
            if added > 0 {
                save_interests(&self.paths, &latest_interests)?;
                stats.novel_candidates_added += added;
            }
        }

        // ---- Stage 2e: Multi-factor rank & MMR diversity rerank ----
        let entity_weights = self.db.get_entity_weight_map()?;
        let now = Utc::now();
        let mut ranked_items: Vec<RankedFeedItem> = Vec::with_capacity(passed.len());

        for item in &passed {
            let node_weight = interests
                .find_node(&item.eval.matched_node)
                .map(|n| n.weight)
                .unwrap_or(0.5);
            let age_hours = compute_age_hours(item.primary.published_at.as_deref(), now);
            let is_long_form = item.primary.content.chars().count() >= LONG_FORM_CHAR_THRESHOLD;
            let wiki_sim = item.wiki_sim_override.unwrap_or_else(|| {
                self.wiki_store
                    .as_deref()
                    .map(|w| w.max_bm25_similarity(&item.primary.title))
                    .unwrap_or(0.0)
            });

            let mut relevant_weights = Vec::new();
            if let Some(sid) = &item.source_id
                && let Some(row) = entity_weights.get(&format!("source:{sid}"))
            {
                relevant_weights.push(row);
            }
            if let Some(author) = &item.primary.author
                && let Some(row) =
                    entity_weights.get(&format!("author:{}:{}", item.primary.platform, author))
            {
                relevant_weights.push(row);
            }
            if let Some(row) = entity_weights.get(&format!("node:{}", item.eval.matched_node)) {
                relevant_weights.push(row);
            }

            let score = compute_rank_score(&RankInput {
                jev_relevant: item.eval.is_relevant,
                node_weight,
                age_hours,
                platform: item.primary.platform.clone(),
                is_long_form,
                jev_info_gain: item.eval.info_gain,
                wiki_max_similarity: wiki_sim,
                history_score: compute_history_score(&relevant_weights),
            });

            ranked_items.push(RankedFeedItem {
                id: item.id.clone(),
                title: item.primary.title.clone(),
                snippet: item.primary.content.chars().take(300).collect(),
                cluster_id: Some(item.cluster_id.clone()),
                matched_node: Some(item.eval.matched_node.clone()),
                score,
                embedding: item.embedding.clone(),
            });
        }

        let reranked = mmr_rerank(ranked_items, DEFAULT_MMR_LAMBDA);
        let total_ranked = reranked.len().max(1);
        for (pos, item) in reranked.iter().enumerate() {
            // Apply a tiny monotonic tie-breaker preserving MMR order when queried by rank_score DESC.
            let tie_breaker = ((total_ranked - pos) as f64) * 1e-6;
            self.db
                .update_feed_item_rank(&item.id, (item.score + tie_breaker).clamp(0.0, 1.0))?;
        }
        checkpoint.ranked = true;
        emit_progress(
            &progress_tx,
            "rank",
            1,
            1,
            &format!("多因素加权与 MMR 重排完成（共 {} 条）", reranked.len()),
        )
        .await;

        // ---- Stage 2f: Auto-enqueue ONLY new/merged bookmarks into WikiUpdater ----
        if let Some(feedback) = &self.feedback && !new_bookmark_ids.is_empty() {
            let bm_wiki_total = new_bookmark_ids.len();
            for (bm_idx, bm_id) in new_bookmark_ids.iter().enumerate() {
                match feedback
                    .apply_feedback(bm_id, FeedbackAction::ExternalBookmark)
                    .await
                {
                    Ok(res) => {
                        if res.wiki_report.is_some() {
                            stats.bookmark_wiki_commits += 1;
                        }
                        emit_progress(
                            &progress_tx,
                            "wiki",
                            bm_idx + 1,
                            bm_wiki_total,
                            &format!("收藏同步写入知识库 {}/{bm_wiki_total}", bm_idx + 1),
                        )
                        .await;
                    }
                    Err(err) => {
                        let msg = format!("bookmark wiki dispatch {bm_id}: {err}");
                        warn!("{msg}");
                        stats.errors.push(msg);
                    }
                }
            }
        }

        self.save_job_state(
            &job_id,
            &started_at,
            "completed",
            &checkpoint,
            Some(serde_json::to_string(&stats)?),
            if stats.errors.is_empty() {
                None
            } else {
                Some(stats.errors.join("; "))
            },
        )?;
        emit_progress(
            &progress_tx,
            "completed",
            1,
            1,
            &format!(
                "采集完成：RSS {} / 搜索 {} / 收藏 {}，入流 {}，摘要 {}",
                stats.rss_fetched,
                stats.search_fetched,
                stats.bookmarks_fetched,
                stats.jev_passed,
                stats.summarized
            ),
        )
        .await;
        info!(job_id = %job_id, passed = stats.jev_passed, "daily sync completed");
        Ok(stats)
    }

    fn save_job_state(
        &self,
        job_id: &str,
        started_at: &str,
        status: &str,
        checkpoint: &DailySyncCheckpoint,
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
            job_kind: "daily_sync".to_owned(),
            checkpoint_json: Some(serde_json::to_string(checkpoint)?),
            started_at: started_at.to_owned(),
            finished_at,
            status: status.to_owned(),
            stats_json,
            error_summary,
        })
    }
}

async fn emit_progress(
    tx: &Option<mpsc::Sender<SyncProgress>>,
    stage: &str,
    current: usize,
    total: usize,
    message: &str,
) {
    if let Some(sender) = tx {
        let _ = sender
            .send(SyncProgress {
                stage: stage.to_owned(),
                current,
                total,
                message: message.to_owned(),
            })
            .await;
    }
}

fn compute_age_hours(published_at: Option<&str>, now: DateTime<Utc>) -> f64 {
    let Some(raw) = published_at.map(str::trim).filter(|s| !s.is_empty()) else {
        return 0.0;
    };
    if let Ok(dt) = DateTime::parse_from_rfc3339(raw) {
        let secs = (now - dt.with_timezone(&Utc)).num_seconds().max(0);
        return secs as f64 / 3600.0;
    }
    if let Ok(epoch) = raw.parse::<i64>()
        && let Some(dt) = DateTime::from_timestamp(epoch, 0)
    {
        let secs = (now - dt).num_seconds().max(0);
        return secs as f64 / 3600.0;
    }
    0.0
}
