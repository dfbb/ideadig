//! Daily collection, deduplication/clustering, JEV filtering, rate-limited Stage 2 hydration,
//! LLM summarization (`P06`), ranking, and bookmark-only Wiki dispatch.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{DateTime, Timelike, Utc};
use ideadig_connectors::{
    ACTIVE_SEARCH_MAX_AGE_DAYS, ACTIVE_SEARCH_SUBSEQUENT_MAX_AGE_DAYS, ActiveSearchFilter,
    RawFeedItem, RssConnector, SocialConnector, active_search_item_keys,
    derive_non_url_title_from_markdown, is_bare_url_title, is_url_titled_twitter_item,
    parse_published_timestamp,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{Semaphore, mpsc};
use tracing::{info, warn};
use uuid::Uuid;

use crate::config::{
    MAX_BOOKMARKS_HARD_CAP, NO_INTERESTS_ERROR, PendingInterestCandidate, load_interests,
    load_methodology, load_profile, load_settings,
};
use crate::db::{Database, FeedEnrichmentUpdate, JobRunRow, NewFeedItem, UpsertOutcome};
use crate::dedupe::{canonicalize_url, dedupe_and_cluster};
use crate::error::{CoreError, Result};
use crate::feedback::{FeedbackAction, FeedbackService};
use crate::jev::{JevClient, JevInput, JevMode, JevNodeSpec, passes_jev_gate};
use crate::llm::{ConcurrencyBackoff, LlmClient, LlmConcurrencyPermit};
use crate::local_ranker::{
    ActiveSearchDedupItem, BUNDLED_MODEL_NAME, DEFAULT_DAILY_TOP_N, LocalRankCandidate,
    LocalSemanticRanker, dedupe_active_search_bm25,
};
use crate::paths::AppPaths;
use crate::prompts::{p03_active_search_query_planner, p06_daily_item_summarize_analyze};
use crate::ranking::{
    DEFAULT_MMR_LAMBDA, RankInput, RankedFeedItem, compute_history_score, compute_rank_score,
    mmr_rerank, mmr_rerank_top_k,
};
use crate::translation::{
    ContentTranslator, is_translatable_source, needs_title_zh_translation, needs_zh_translation,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SyncScope {
    Full,
    RssOnly,
    ActiveSearchOnly,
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
    pub chrome_bridge_checked_connected: bool,
    pub chrome_bridge_offline_skipped: bool,
    pub active_search_all_skipped: bool,
    pub unauthenticated_platforms: Vec<String>,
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
    node_id: String,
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
    translate_llm: LlmClient,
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
        let translate_llm = llm.clone();
        Self {
            paths,
            db,
            llm,
            translate_llm,
            jev,
            rss,
            social,
            wiki_store,
            feedback,
            resource_dir: None,
        }
    }

    /// Sets the dedicated translation LLM client used for EN->ZH content translation (`P19`).
    pub fn with_translate_llm(mut self, translate_llm: LlmClient) -> Self {
        self.translate_llm = translate_llm;
        self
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
        self.run_scoped_sync(trigger, options, SyncScope::Full, progress_tx)
            .await
    }

    /// Runs ONLY the RSS collection + Stage 2 dedupe/rank/hydrate/summarize pipeline so RSS
    /// items reach the feed immediately without waiting on throttled active search or bookmarks.
    pub async fn run_rss_sync(
        &self,
        trigger: SyncTrigger,
        force: bool,
        progress_tx: Option<mpsc::Sender<SyncProgress>>,
    ) -> Result<DailySyncStats> {
        self.run_scoped_sync(
            trigger,
            SyncOptions {
                force,
                platforms: None,
            },
            SyncScope::RssOnly,
            progress_tx,
        )
        .await
    }

    /// Evaluates persisted feed items (e.g. newly synced external bookmarks) against the user's
    /// current interest tree using the active production JEV mode (`LocalCpu` `LocalSemanticRanker`,
    /// primary/fallback HTTP `JevClient`, and `P05` LLM fallback) and persists `jev_*` enrichment
    /// fields so downstream `FeedbackAction::ExternalBookmark` boosts the matched interest node.
    pub async fn evaluate_existing_feed_items_for_interests(
        &self,
        item_ids: &[String],
    ) -> Result<usize> {
        if item_ids.is_empty() {
            return Ok(0);
        }
        let interests = load_interests(&self.paths)?;
        if !interests.has_interest_nodes() {
            return Ok(0);
        }
        let profile = load_profile(&self.paths).unwrap_or_default();
        let mut rows = Vec::with_capacity(item_ids.len());
        for item_id in item_ids {
            if let Some(row) = self.db.get_feed_item(item_id)? {
                rows.push(row);
            }
        }
        if rows.is_empty() {
            return Ok(0);
        }

        let user_criteria: Vec<String> = profile
            .criteria
            .iter()
            .map(|c| format!("{}: {}", c.name, c.description))
            .collect();
        let mut use_local_cpu = matches!(self.jev.mode(), Some(JevMode::LocalCpu { .. }));
        let mut eval_pairs: Vec<(String, crate::jev::JevEvaluation)> = Vec::new();

        for attempt in 0..2 {
            if use_local_cpu {
                let candidates: Vec<LocalRankCandidate> = rows
                    .iter()
                    .map(|row| LocalRankCandidate {
                        item_id: row.id.clone(),
                        platform: row.platform.clone(),
                        author: row.author.clone(),
                        title: row.title.clone(),
                        content: row.raw_text.clone(),
                        cluster_size: 1,
                        is_bookmark: row.is_bookmark,
                    })
                    .collect();
                let res_dir = self.resource_dir.clone();
                let data_dir = self.paths.root.clone();
                let interests_cloned = interests.clone();
                let profile_cloned = profile.clone();
                let db_cloned = Arc::clone(&self.db);
                let wiki_cloned = self.wiki_store.clone();
                let local_res = tokio::task::spawn_blocking(move || {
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
                .map_err(|e| CoreError::Config(format!("local CPU ranker task panicked: {e}")))?;

                match local_res {
                    Ok(local_results) => {
                        for r in local_results {
                            eval_pairs.push((r.item_id, r.eval));
                        }
                        break;
                    }
                    Err(err)
                        if attempt == 0
                            && matches!(
                                self.jev.external_mode(),
                                Some(
                                    JevMode::OpenRouterDecisions { .. }
                                        | JevMode::TypeSafeDirect { .. }
                                )
                            ) =>
                    {
                        warn!(error = %err, "local CPU ranker failed on bookmarks; falling back to external JEV");
                        self.jev.mark_local_unavailable(err.to_string());
                        use_local_cpu = false;
                        continue;
                    }
                    Err(err) => return Err(err),
                }
            } else {
                let jev_nodes: Vec<JevNodeSpec> = interests
                    .all_nodes()
                    .into_iter()
                    .map(|n| JevNodeSpec {
                        id: n.id.clone(),
                        name: n.name.clone(),
                        description: n.description.clone(),
                    })
                    .collect();
                let jev_inputs: Vec<JevInput> = rows
                    .iter()
                    .map(|row| JevInput {
                        item_id: row.id.clone(),
                        platform: row.platform.clone(),
                        author: row.author.clone(),
                        title: row.title.clone(),
                        content: row.raw_text.clone(),
                        user_criteria: user_criteria.clone(),
                        nodes: jev_nodes.clone(),
                    })
                    .collect();
                let external_is_local_cpu =
                    matches!(self.jev.external_mode(), Some(JevMode::LocalCpu { .. }));
                let fallback_llm = if attempt == 0 && external_is_local_cpu {
                    None
                } else if self.llm.is_usable() {
                    Some(&self.llm)
                } else {
                    None
                };
                match self.jev.evaluate_batch(&jev_inputs, fallback_llm).await {
                    Ok(pairs) => {
                        eval_pairs = pairs;
                        break;
                    }
                    Err(err)
                        if attempt == 0
                            && external_is_local_cpu
                            && matches!(self.jev.mode(), Some(JevMode::LocalCpu { .. })) =>
                    {
                        warn!(error = %err, "local HTTP JEV failed on bookmarks; falling back to local CPU ranker");
                        use_local_cpu = true;
                        continue;
                    }
                    Err(err) => return Err(err),
                }
            }
        }

        let updated = eval_pairs.len();
        for (item_id, eval) in eval_pairs {
            let _ = self.db.update_feed_item_enrichment(
                &item_id,
                &FeedEnrichmentUpdate {
                    jev_relevant: Some(eval.is_relevant),
                    jev_info_gain: Some(eval.info_gain),
                    jev_matched_node: Some(eval.matched_node),
                    jev_novel_signal: Some(eval.novel_topic_signal),
                    jev_degraded: Some(eval.degraded),
                    ..Default::default()
                },
            );
        }
        Ok(updated)
    }

    /// Backfills unhydrated URL-titled Twitter/X rows already persisted in SQLite (including RSS
    /// feeds wrapping X statuses or `t.co` links) by fetching their X Article or linked external
    /// webpage title and Markdown content.
    pub async fn repair_existing_url_titled_twitter_items(&self, limit: usize) -> Result<usize> {
        let Some(social) = &self.social else {
            return Ok(0);
        };
        let rows = self.db.list_unhydrated_url_titled_twitter_items(limit)?;
        if rows.is_empty() {
            return Ok(0);
        }
        let browser_ready = social
            .wait_for_bridge_connected(Duration::from_secs(3))
            .await
            .connected;
        let mut raw_items: Vec<RawFeedItem> = rows
            .iter()
            .map(|r| RawFeedItem {
                external_id: r.external_id.clone(),
                url: r.canonical_url.clone(),
                title: r.title.clone(),
                author: r.author.clone(),
                platform: r.platform.clone(),
                published_at: r.published_at.clone(),
                content: r.raw_text.clone(),
                is_bookmark: r.is_bookmark,
                needs_full_text: true,
            })
            .collect();
        social
            .enrich_url_titled_twitter_items(&mut raw_items, browser_ready)
            .await;

        let mut repaired = 0usize;
        for (row, item) in rows.iter().zip(raw_items.into_iter()) {
            let title_resolved = !is_bare_url_title(&item.title) && item.title != row.title;
            let content_resolved = !item.needs_full_text && item.content != row.raw_text;
            if title_resolved || content_resolved {
                self.db.update_feed_item_title_and_full_text(
                    &row.id,
                    &item.title,
                    &item.content,
                )?;
                repaired += 1;
            }
        }
        Ok(repaired)
    }

    /// Runs ONLY the 6-platform P03 active search + Stage 2 dedupe/rank/hydrate/summarize pipeline
    /// independently of RSS and bookmarks.
    pub async fn run_active_search_sync(
        &self,
        trigger: SyncTrigger,
        platforms: Option<Vec<String>>,
        progress_tx: Option<mpsc::Sender<SyncProgress>>,
    ) -> Result<DailySyncStats> {
        self.run_scoped_sync(
            trigger,
            SyncOptions {
                force: false,
                platforms,
            },
            SyncScope::ActiveSearchOnly,
            progress_tx,
        )
        .await
    }

    async fn run_scoped_sync(
        &self,
        trigger: SyncTrigger,
        options: SyncOptions,
        scope: SyncScope,
        progress_tx: Option<mpsc::Sender<SyncProgress>>,
    ) -> Result<DailySyncStats> {
        let interests = load_interests(&self.paths)?;
        if !interests.has_interest_nodes() {
            return Err(CoreError::InvalidInput(NO_INTERESTS_ERROR.to_owned()));
        }

        let (job_kind, job_prefix) = match scope {
            SyncScope::Full | SyncScope::RssOnly => ("daily_sync", "daily_sync"),
            SyncScope::ActiveSearchOnly => ("active_search", "active_search"),
        };
        let job_id = format!("{job_prefix}_{}", Uuid::new_v4().simple());
        let started_at = Utc::now().to_rfc3339();
        let mut checkpoint = DailySyncCheckpoint::default();
        let mut stats = DailySyncStats {
            job_id: job_id.clone(),
            trigger: trigger.as_str().to_owned(),
            ..Default::default()
        };

        self.save_job_state(&job_id, job_kind, &started_at, "running", &checkpoint, None, None)?;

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

        let run_rss = matches!(scope, SyncScope::Full | SyncScope::RssOnly);
        let run_search = matches!(scope, SyncScope::Full | SyncScope::ActiveSearchOnly);
        let run_bookmarks = matches!(scope, SyncScope::Full);

        // ---- Stage 1a: RSS feeds ----
        let today_local = chrono::Local::now().format("%Y-%m-%d").to_string();
        let mut collected: Vec<(Option<String>, RawFeedItem)> = Vec::new();
        let mut rss_fetched_archive: Vec<(String, String, RawFeedItem)> = Vec::new();
        let mut just_persisted_rss_urls: HashSet<String> = HashSet::new();
        if run_rss && platform_allowed("rss") {
            let rss_sources = self.db.list_sources(Some("rss"))?;
            let skip_until_map = self.db.list_source_skip_until("rss")?;
            let now_rss = Utc::now();
            let enabled_rss: Vec<_> = rss_sources.into_iter().filter(|s| s.enabled).collect();
            let rss_sem = Arc::new(Semaphore::new(RSS_CONCURRENCY));
            let mut rss_set = tokio::task::JoinSet::new();
            let force_rss = options.force;
            let mut rss_skipped_unreachable = 0usize;

            for src in enabled_rss {
                if let Some(skip_raw) = skip_until_map.get(&src.id)
                    && let Ok(until_dt) = DateTime::parse_from_rfc3339(skip_raw)
                    && until_dt.with_timezone(&Utc) > now_rss
                {
                    rss_skipped_unreachable += 1;
                    continue;
                }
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
                let prio = crate::llm::current_llm_priority();
                rss_set.spawn(crate::llm::with_llm_priority(prio, async move {
                    let _permit = sem.acquire_owned().await.ok();
                    let res = rss
                        .fetch_feed(&url, etag.as_deref(), last_modified.as_deref())
                        .await;
                    (src.id, label, res)
                }));
            }

            let rss_total = rss_set.len();
            if rss_skipped_unreachable > 0 {
                emit_progress(
                    &progress_tx,
                    "rss",
                    0,
                    rss_total.max(1),
                    &format!(
                        "已跳过 {rss_skipped_unreachable} 个 24 小时内无法连接主机的 RSS 订阅源"
                    ),
                )
                .await;
            }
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
                            let _ = self.db.set_source_skip_until(&source_id, None);
                            let added = if fetched.not_modified {
                                0
                            } else {
                                let n = fetched.items.len();
                                stats.rss_fetched += n;
                                for item in fetched.items {
                                    rss_fetched_archive.push((
                                        source_id.clone(),
                                        label.clone(),
                                        item.clone(),
                                    ));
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
                            let host_unreachable = err.is_host_connect_error();
                            if host_unreachable {
                                let skip_until =
                                    (Utc::now() + chrono::Duration::hours(24)).to_rfc3339();
                                let _ = self
                                    .db
                                    .set_source_skip_until(&source_id, Some(&skip_until));
                            }
                            let msg = if host_unreachable {
                                format!(
                                    "rss source {source_id}: {err}（无法连接主机，1 天内不再抓取）"
                                )
                            } else {
                                format!("rss source {source_id}: {err}")
                            };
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
                                &format!(
                                    "RSS 失败 ({rss_done}/{rss_total}) [{label}]: {err}{}",
                                    if host_unreachable {
                                        "（无法连接主机，1 天内不再抓取）"
                                    } else {
                                        ""
                                    }
                                ),
                            )
                            .await;
                        }
                    }
                }
            }
            // Immediately archive & persist genuinely new RSS items to `<data_root>/rss/<YYYY-MM-DD>/`
            // and SQLite so the desktop widget and `全部 RSS` view refresh right away.
            let mut new_rss_archive_items: Vec<(String, String, String, RawFeedItem)> =
                if rss_fetched_archive.is_empty() {
                    Vec::new()
                } else {
                    let mut seen_batch = HashSet::new();
                    let mut deduped = Vec::with_capacity(rss_fetched_archive.len());
                    for (sid, slabel, item) in std::mem::take(&mut rss_fetched_archive) {
                        let canon = canonicalize_url(&item.url);
                        if !canon.is_empty() && seen_batch.insert(canon.clone()) {
                            deduped.push((sid, slabel, canon, item));
                        }
                    }
                    let all_urls: Vec<String> =
                        deduped.iter().map(|(_, _, c, _)| c.clone()).collect();
                    let preexisting = self.db.find_existing_canonical_urls(&all_urls)?;
                    deduped
                        .into_iter()
                        .filter(|(_, _, c, _)| !preexisting.contains(c))
                        .collect()
                };

            if let Some(social) = &self.social {
                let url_indices: Vec<usize> = new_rss_archive_items
                    .iter()
                    .enumerate()
                    .filter_map(|(idx, (_, _, _, item))| {
                        is_url_titled_twitter_item(&item.platform, &item.url, &item.title)
                            .then_some(idx)
                    })
                    .collect();
                if !url_indices.is_empty() {
                    let rss_browser_ready = social
                        .wait_for_bridge_connected(Duration::from_secs(3))
                        .await
                        .connected;
                    let mut subset: Vec<RawFeedItem> = url_indices
                        .iter()
                        .map(|&idx| new_rss_archive_items[idx].3.clone())
                        .collect();
                    let enriched_n = social
                        .enrich_url_titled_twitter_items(&mut subset, rss_browser_ready)
                        .await;
                    if enriched_n > 0 {
                        let mut by_canon: HashMap<String, RawFeedItem> =
                            HashMap::with_capacity(subset.len());
                        for (idx, enriched) in url_indices.into_iter().zip(subset.into_iter()) {
                            let canon = new_rss_archive_items[idx].2.clone();
                            new_rss_archive_items[idx].3 = enriched.clone();
                            by_canon.insert(canon, enriched);
                        }
                        for (_, collected_item) in &mut collected {
                            let c_canon = canonicalize_url(&collected_item.url);
                            if let Some(updated) = by_canon.get(&c_canon) {
                                collected_item.title = updated.title.clone();
                                collected_item.content = updated.content.clone();
                                collected_item.needs_full_text = updated.needs_full_text;
                            }
                        }
                    }
                }
            }

            if !new_rss_archive_items.is_empty() {
                just_persisted_rss_urls.extend(
                    new_rss_archive_items.iter().map(|(_, _, c, _)| c.clone()),
                );
                let rss_root = self.paths.rss_dir().join(&today_local);
                let archive_for_disk = new_rss_archive_items.clone();
                let date_for_disk = today_local.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    write_rss_date_archive_files(&rss_root, &date_for_disk, &archive_for_disk);
                })
                .await;

                let raw_rows: Vec<NewFeedItem> = new_rss_archive_items
                    .into_iter()
                    .map(|(sid, _slabel, canon, item)| NewFeedItem {
                        source_id: Some(sid),
                        external_id: item.external_id,
                        canonical_url: canon,
                        title: item.title,
                        author: item.author,
                        platform: item.platform,
                        published_at: item.published_at,
                        raw_text: item.content,
                        full_text_fetched: !item.needs_full_text,
                        is_bookmark: false,
                        is_recommended: Some(false),
                        feed_date: Some(today_local.clone()),
                        ..Default::default()
                    })
                    .collect();
                let _ = self.db.upsert_raw_rss_batch(&raw_rows)?;
            }

            let _ = self.repair_existing_url_titled_twitter_items(25).await;

            if rss_total > 0 {
                emit_progress(
                    &progress_tx,
                    "rss_fetched",
                    rss_total.max(1),
                    rss_total.max(1),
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
        if run_search {
            let pruned = self
                .db
                .prune_expired_unread_active_search_items(Utc::now())?;
            if pruned > 0 {
                emit_progress(
                    &progress_tx,
                    "active_search",
                    0,
                    1,
                    &format!("已清理 {pruned} 条超过 7 天未读的主动搜索条目"),
                )
                .await;
            }
        }
        let raw_search_platforms: Vec<String> = if run_search {
            settings
                .enabled_search_platforms
                .iter()
                .filter(|p| platform_allowed(p))
                .cloned()
                .collect()
        } else {
            Vec::new()
        };
        let bookmark_platforms: Vec<String> = if run_bookmarks {
            settings
                .enabled_bookmark_platforms
                .iter()
                .filter(|p| platform_allowed(p))
                .cloned()
                .collect()
        } else {
            Vec::new()
        };

        // Check Chrome bridge readiness once (<= 3s grace) before browser-backed search/bookmarks,
        // so an unconnected extension fast-fails instead of stalling 45s per query/platform.
        let search_requires_browser = raw_search_platforms
            .iter()
            .any(|p| SocialConnector::platform_requires_browser(p));
        let needs_browser = search_requires_browser || !bookmark_platforms.is_empty();
        let mut browser_ready = if needs_browser {
            if let Some(social) = &self.social {
                let st = social
                    .wait_for_bridge_connected(std::time::Duration::from_secs(3))
                    .await;
                if st.connected {
                    stats.chrome_bridge_checked_connected = true;
                } else {
                    if run_search && search_requires_browser {
                        stats.chrome_bridge_offline_skipped = true;
                    }
                    let msg = if run_bookmarks {
                        format!(
                            "Chrome OpenCLI Browser Bridge (127.0.0.1:{}) 未连接，已跳过需浏览器登录态的平台检索与收藏同步",
                            st.port
                        )
                    } else {
                        format!(
                            "Chrome OpenCLI Browser Bridge (127.0.0.1:{}) 未连接，已跳过需浏览器登录态的平台主动搜索",
                            st.port
                        )
                    };
                    warn!("{msg}");
                    emit_progress(&progress_tx, "active_search", 0, 1, &msg).await;
                    stats.errors.push(msg);
                }
                st.connected
            } else {
                if run_search && search_requires_browser {
                    stats.chrome_bridge_offline_skipped = true;
                }
                false
            }
        } else {
            false
        };

        let mut search_platforms: Vec<String> = raw_search_platforms
            .into_iter()
            .filter(|p| browser_ready || !SocialConnector::platform_requires_browser(p))
            .collect();

        if let Some(social) = &self.social
            && run_search
            && browser_ready
            && !search_platforms.is_empty()
        {
            let mut auth_sites_owned: Vec<String> = Vec::new();
            for plat in &search_platforms {
                let norm = normalize_search_platform(plat);
                if matches!(norm.as_str(), "twitter" | "zhihu" | "reddit")
                    && !auth_sites_owned.contains(&norm)
                {
                    auth_sites_owned.push(norm);
                }
            }
            if !auth_sites_owned.is_empty() {
                let auth_sites: Vec<&str> = auth_sites_owned.iter().map(String::as_str).collect();
                match social.auth_status(&auth_sites).await {
                    Ok(rows) => {
                        let mut unauth_set = HashSet::new();
                        for row in rows {
                            if row.logged_in == Some(false) {
                                let norm = normalize_search_platform(&row.site);
                                if unauth_set.insert(norm.clone()) {
                                    stats.unauthenticated_platforms.push(norm.clone());
                                    let msg = format!("{norm} 未登录，已跳过主动搜索");
                                    warn!("{msg}");
                                    stats.errors.push(msg);
                                }
                            }
                        }
                        if !unauth_set.is_empty() {
                            search_platforms.retain(|p| {
                                !unauth_set.contains(&normalize_search_platform(p))
                            });
                        }
                    }
                    Err(err) => {
                        warn!("active search auth_status check failed, continuing anyway: {err}");
                    }
                }
            }
        }

        if matches!(scope, SyncScope::ActiveSearchOnly)
            && search_platforms.is_empty()
            && (stats.chrome_bridge_offline_skipped || !stats.unauthenticated_platforms.is_empty())
        {
            stats.active_search_all_skipped = true;
            if !self.db.has_completed_initial_active_search()?
                && stats.chrome_bridge_offline_skipped
            {
                self.db.defer_initial_active_search_completed()?;
            }
            let skip_reason = if stats.errors.is_empty() {
                "所有已启用主动搜索平台均因 Chrome 未连接或未登录被跳过".to_owned()
            } else {
                stats.errors.join("; ")
            };
            self.save_job_state(
                &job_id,
                job_kind,
                &started_at,
                "failed",
                &checkpoint,
                Some(serde_json::to_string(&stats)?),
                Some(skip_reason.clone()),
            )?;
            emit_progress(&progress_tx, "failed", 0, 1, &skip_reason).await;
            return Ok(stats);
        }

        let allowed_run_platforms: HashSet<String> = search_platforms
            .iter()
            .map(|p| normalize_search_platform(p))
            .collect();
        let mut planned_node_by_url: HashMap<String, String> = HashMap::new();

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

            let top_nodes: Vec<Value> = select_p03_nodes(&interests, 18)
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
            let search_max_age_days = if self.db.has_completed_initial_active_search()? {
                ACTIVE_SEARCH_SUBSEQUENT_MAX_AGE_DAYS
            } else {
                ACTIVE_SEARCH_MAX_AGE_DAYS
            };
            let date_str = Utc::now().format("%Y-%m-%d").to_string();
            let p03 = p03_active_search_query_planner(
                &date_str,
                (search_max_age_days as u32) * 24,
                &search_platforms,
                3,
                &serde_json::to_string_pretty(&top_nodes)?,
                &[],
            );

            match self.llm.chat_json::<P03QueryPlan>(&p03.system, &p03.user).await {
                Ok(plan) => {
                    let runnable = interleave_queries_by_platform(
                        plan.queries
                            .into_iter()
                            .filter(|q| {
                                !q.query.trim().is_empty()
                                    && platform_allowed(&q.platform)
                                    && allowed_run_platforms
                                        .contains(&normalize_search_platform(&q.platform))
                            })
                            .collect(),
                    );
                    let runnable_len = runnable.len();
                    let q_total = runnable_len.max(1);
                    let max_per_hour = settings.active_search_max_per_hour.clamp(1, 500);
                    let interval_mins = settings.active_search_interval_mins.min(60);
                    emit_progress(
                        &progress_tx,
                        "active_search",
                        0,
                        q_total,
                        &format!(
                            "P03 规划了 {runnable_len} 条主动搜索词（仅检索最近 {search_max_age_days} 天且未抓取帖子；每平台上限 {max_per_hour} 次/小时，间隔 {interval_mins} 分钟）"
                        ),
                    )
                    .await;

                    let mut seen_ext_by_plat: HashMap<String, HashSet<String>> = HashMap::new();
                    for plat in &search_platforms {
                        let norm = normalize_search_platform(plat);
                        if !seen_ext_by_plat.contains_key(&norm) {
                            seen_ext_by_plat
                                .insert(norm.clone(), self.db.get_seen_external_ids(&norm, false)?);
                        }
                    }
                    let seen_ext_shared = Arc::new(std::sync::Mutex::new(seen_ext_by_plat));
                    let seen_keys_shared = Arc::new(std::sync::Mutex::new(
                        self.db.get_active_search_seen_lookup_keys()?,
                    ));

                    let batch = run_throttled_active_searches(
                        &self.db,
                        runnable,
                        max_per_hour,
                        interval_mins,
                        &mut browser_ready,
                        &progress_tx,
                        Utc::now,
                        tokio::time::sleep,
                        |planned| {
                            let seen_ext_shared = Arc::clone(&seen_ext_shared);
                            let seen_keys_shared = Arc::clone(&seen_keys_shared);
                            async move {
                                let norm = normalize_search_platform(&planned.platform);
                                let plat_seen = seen_ext_shared
                                    .lock()
                                    .unwrap_or_else(|p| p.into_inner())
                                    .get(&norm)
                                    .cloned()
                                    .unwrap_or_default();
                                let global_keys = seen_keys_shared
                                    .lock()
                                    .unwrap_or_else(|p| p.into_inner())
                                    .clone();
                                let filter = ActiveSearchFilter::new(
                                    Utc::now(),
                                    search_max_age_days,
                                    &plat_seen,
                                    &global_keys,
                                );
                                let items = social
                                    .search_platform_with_filter(
                                        &planned.platform,
                                        &planned.query,
                                        15,
                                        &filter,
                                    )
                                    .await?;
                                if !items.is_empty() {
                                    {
                                        let mut ext_guard = seen_ext_shared
                                            .lock()
                                            .unwrap_or_else(|p| p.into_inner());
                                        let slot = ext_guard.entry(norm.clone()).or_default();
                                        for item in &items {
                                            if !item.external_id.trim().is_empty() {
                                                slot.insert(item.external_id.trim().to_owned());
                                            }
                                        }
                                    }
                                    {
                                        let mut keys_guard = seen_keys_shared
                                            .lock()
                                            .unwrap_or_else(|p| p.into_inner());
                                        for item in &items {
                                            keys_guard.extend(active_search_item_keys(
                                                &norm,
                                                &item.external_id,
                                                &item.url,
                                            ));
                                        }
                                    }
                                }
                                Ok(items)
                            }
                        },
                    )
                    .await?;
                    if search_requires_browser && !browser_ready {
                        stats.chrome_bridge_offline_skipped = true;
                        stats.chrome_bridge_checked_connected = false;
                    }
                    if runnable_len == 0 || batch.executed_queries > 0 {
                        if !self.db.has_completed_initial_active_search()?
                            && stats.chrome_bridge_offline_skipped
                        {
                            self.db.defer_initial_active_search_completed()?;
                        } else {
                            self.db.mark_initial_active_search_completed()?;
                        }
                    }
                    stats.search_fetched += batch.fetched;
                    for (canon_url, node_id) in batch.planned_nodes {
                        if interests.find_node(&node_id).is_some() {
                            planned_node_by_url.entry(canon_url).or_insert(node_id);
                        }
                    }
                    collected.extend(batch.collected);
                    stats.errors.extend(batch.errors);
                }
                Err(err) => {
                    let msg = format!("P03 query planner failed: {err}");
                    warn!("{msg}");
                    emit_progress(&progress_tx, "active_search", 1, 1, &format!("主动搜索规划失败：{err}")).await;
                    stats.errors.push(msg);
                }
            }
        } else if run_search
            && !self.db.has_completed_initial_active_search()?
            && stats.chrome_bridge_offline_skipped
        {
            self.db.defer_initial_active_search_completed()?;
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
                let seen_urls = self.db.get_seen_bookmark_urls(platform)?;
                match social.sync_bookmarks(platform, cap, &seen_ids).await {
                    Ok(report) => {
                        if let Some(remote_total) = report.remote_total {
                            let _ = self
                                .db
                                .set_bookmark_remote_total(&report.platform, Some(remote_total));
                        }
                        if !report.seen_only_ids.is_empty() {
                            let _ = self
                                .db
                                .record_seen_bookmark_ids(&report.platform, &report.seen_only_ids);
                        }
                        let mut added_count = 0usize;
                        for mut item in report.items {
                            let canon = canonicalize_url(&item.url);
                            if !canon.is_empty() && seen_urls.contains(&canon) {
                                let _ = self.db.record_seen_bookmark_ids(
                                    &report.platform,
                                    std::slice::from_ref(&item.external_id),
                                );
                                continue;
                            }
                            item.is_bookmark = true;
                            collected.push((None, item));
                            added_count += 1;
                        }
                        stats.bookmarks_fetched += added_count;
                        emit_progress(
                            &progress_tx,
                            "bookmarks",
                            idx + 1,
                            bm_total,
                            &format!("同步 {platform} 收藏完成：新增 {added_count} 条"),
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
        self.save_job_state(&job_id, job_kind, &started_at, "running", &checkpoint, None, None)?;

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
        let raw_items_len = raw_items.len();
        let clusters = tokio::task::spawn_blocking(move || dedupe_and_cluster(&raw_items))
            .await
            .map_err(|e| CoreError::Config(format!("dedupe_and_cluster task panicked: {e}")))?;
        stats.clusters_total = clusters.len();

        let mut clusters_to_eval = Vec::with_capacity(clusters.len());
        for mut cluster in clusters {
            let is_bm = cluster.primary.is_bookmark || cluster.members.iter().any(|m| m.is_bookmark);
            cluster.primary.is_bookmark = is_bm;

            let existing_match = self
                .db
                .find_existing_feed_item_by_url_or_uid(
                    &cluster.primary_canonical_url,
                    &cluster.primary.platform,
                    &cluster.primary.external_id,
                )?
                .or_else(|| {
                    cluster.members.iter().find_map(|m| {
                        let m_canon = canonicalize_url(&m.url);
                        self.db
                            .find_existing_feed_item_by_url_or_uid(
                                &m_canon,
                                &m.platform,
                                &m.external_id,
                            )
                            .ok()
                            .flatten()
                    })
                });
            if let Some((existing_id, already_bookmark)) = existing_match
                && (!is_bm || already_bookmark)
                && !(just_persisted_rss_urls.contains(&cluster.primary_canonical_url)
                    && !already_bookmark)
            {
                if !cluster.primary.needs_full_text && !cluster.primary.content.trim().is_empty() {
                    let _ = self
                        .db
                        .upgrade_feed_item_full_text_if_longer(&existing_id, &cluster.primary.content);
                }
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

        // Built-in BM25 high-similarity dedup for active-search clusters regardless of global JEV mode.
        let active_cluster_indices: Vec<usize> = clusters_to_eval
            .iter()
            .enumerate()
            .filter_map(|(idx, c)| {
                (!c.primary.is_bookmark && !c.primary.platform.eq_ignore_ascii_case("rss"))
                    .then_some(idx)
            })
            .collect();
        let mut active_bm25_dropped = 0usize;
        if !active_cluster_indices.is_empty() {
            let existing_rows = self.db.list_active_search_dedup_snapshots(500)?;
            let existing_items: Vec<ActiveSearchDedupItem> = existing_rows
                .into_iter()
                .map(|(id, platform, author, title, content)| {
                    let quality_len = title.chars().count() + content.chars().count();
                    ActiveSearchDedupItem {
                        id,
                        platform,
                        author,
                        title,
                        content,
                        quality_len,
                    }
                })
                .collect();
            let candidate_items: Vec<ActiveSearchDedupItem> = active_cluster_indices
                .iter()
                .map(|&idx| {
                    let c = &clusters_to_eval[idx];
                    let quality_len =
                        c.primary.title.chars().count() + c.primary.content.chars().count();
                    ActiveSearchDedupItem {
                        id: c.cluster_id.clone(),
                        platform: c.primary.platform.clone(),
                        author: c.primary.author.clone(),
                        title: c.primary.title.clone(),
                        content: c.primary.content.clone(),
                        quality_len,
                    }
                })
                .collect();
            let db_for_dedup = Arc::clone(&self.db);
            let res_dir = self.resource_dir.clone();
            let data_dir = self.paths.root.clone();
            let dedup_report = tokio::task::spawn_blocking(move || {
                dedupe_active_search_bm25(
                    &candidate_items,
                    &existing_items,
                    &db_for_dedup,
                    res_dir.as_deref(),
                    Some(data_dir.as_path()),
                )
            })
            .await
            .map_err(|e| CoreError::Config(format!("active search BM25 dedup panicked: {e}")))?;

            if !dedup_report.dropped_against_existing.is_empty()
                || !dedup_report.dropped_against_new.is_empty()
            {
                let mut slots: Vec<Option<crate::dedupe::ClusteredBatch>> =
                    clusters_to_eval.into_iter().map(Some).collect();
                for (cand_pos, existing_id) in dedup_report.dropped_against_existing {
                    let slot_idx = active_cluster_indices[cand_pos];
                    if let Some(dropped) = slots[slot_idx].take() {
                        for member in &dropped.members {
                            let _ = self.db.record_feed_item_source(
                                &member.platform,
                                &member.external_id,
                                &existing_id,
                                false,
                            );
                        }
                        active_bm25_dropped += 1;
                    }
                }
                for (dropped_pos, kept_pos) in dedup_report.dropped_against_new {
                    let dropped_idx = active_cluster_indices[dropped_pos];
                    let kept_idx = active_cluster_indices[kept_pos];
                    if let Some(dropped) = slots[dropped_idx].take()
                        && let Some(kept) = slots[kept_idx].as_mut()
                    {
                        for member in dropped.members {
                            let dup_member = kept.members.iter().any(|m| {
                                m.platform == member.platform && m.external_id == member.external_id
                            });
                            if !dup_member {
                                kept.members.push(member);
                            }
                        }
                        for canon_url in dropped.member_canonical_urls {
                            if !kept.member_canonical_urls.contains(&canon_url) {
                                kept.member_canonical_urls.push(canon_url);
                            }
                        }
                        active_bm25_dropped += 1;
                    }
                }
                clusters_to_eval = slots.into_iter().flatten().collect();
            }
        }

        let dedupe_msg = if active_bm25_dropped > 0 {
            format!(
                "去重与聚类完成：原始 {} 条 → {} 个主题簇，主动搜索 BM25 高相似去重移除 {} 条，待筛选 {} 条",
                raw_items_len,
                stats.clusters_total,
                active_bm25_dropped,
                clusters_to_eval.len()
            )
        } else {
            format!(
                "去重与聚类完成：原始 {} 条 → {} 个主题簇，待筛选 {} 条",
                raw_items_len,
                stats.clusters_total,
                clusters_to_eval.len()
            )
        };
        emit_progress(&progress_tx, "dedupe", 1, 1, &dedupe_msg).await;

        let user_criteria: Vec<String> = profile
            .criteria
            .iter()
            .map(|c| format!("{}: {}", c.name, c.description))
            .collect();

        // ---- Stage 2b: Local CPU Hybrid Semantic/BM25F OR Cloud JEV Gate + SQLite Upsert ----
        let mut use_local_cpu = matches!(self.jev.mode(), Some(JevMode::LocalCpu { .. }));
        let mut eval_map: HashMap<String, crate::jev::JevEvaluation> = HashMap::new();
        let mut embedding_map: HashMap<String, Vec<f32>> = HashMap::new();
        let mut wiki_sim_map: HashMap<String, f64> = HashMap::new();
        let mut local_elapsed_ms: Option<u128> = None;
        let local_stage_started = Instant::now();
        let eval_total = clusters_to_eval.len();

        for _jev_attempt in 0..2 {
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
                    let local_res = tokio::task::spawn_blocking(move || {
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
                    .map_err(|e| CoreError::Config(format!("local CPU ranker task panicked: {e}")))?;
                    match local_res {
                        Ok(local_results) => {
                            local_elapsed_ms = Some(started.elapsed().as_millis());
                            for r in local_results {
                                eval_map.insert(r.item_id.clone(), r.eval);
                                embedding_map.insert(r.item_id.clone(), r.embedding);
                                wiki_sim_map.insert(r.item_id, r.wiki_max_similarity);
                            }
                            break;
                        }
                        Err(err)
                            if _jev_attempt == 0
                                && matches!(
                                    self.jev.external_mode(),
                                    Some(
                                        JevMode::OpenRouterDecisions { .. }
                                            | JevMode::TypeSafeDirect { .. }
                                    )
                                ) =>
                        {
                            warn!(error = %err, "local CPU ranker failed; falling back to external JEV");
                            self.jev.mark_local_unavailable(err.to_string());
                            use_local_cpu = false;
                            continue;
                        }
                        Err(err) => return Err(err),
                    }
                }
                break;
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

                let external_is_local_cpu =
                    matches!(self.jev.external_mode(), Some(JevMode::LocalCpu { .. }));
                let eval_res = if jev_inputs.is_empty() {
                    Ok(Vec::new())
                } else {
                    let jev_progress_tx = progress_tx.clone();
                    let fallback_llm = if _jev_attempt == 0 && external_is_local_cpu {
                        None
                    } else {
                        Some(&self.llm)
                    };
                    self.jev
                        .evaluate_batch_with_progress(
                            &jev_inputs,
                            fallback_llm,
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
                        .await
                };
                match eval_res {
                    Ok(eval_pairs) => {
                        for (cid, ev) in eval_pairs {
                            if ev.degraded {
                                stats.jev_degraded = true;
                            }
                            eval_map.insert(cid, ev);
                        }
                        break;
                    }
                    Err(err)
                        if _jev_attempt == 0
                            && external_is_local_cpu
                            && matches!(self.jev.mode(), Some(JevMode::LocalCpu { .. })) =>
                    {
                        warn!(
                            error = %err,
                            "local HTTP JEV failed; falling back to external local CPU BM25 ranker"
                        );
                        use_local_cpu = true;
                        continue;
                    }
                    Err(err) => return Err(err),
                }
            }
        }

        // Gate items & enforce Top-N MMR selection in local CPU mode before hydration / P06 LLM,
        // while keeping 100% of external bookmarks intact and archiving all remaining active search
        // hits (with valid direction node mapping) so `今日阅读流 -> 按方向` covers every search hit.
        let default_fallback_node = interests.top_nodes(1).first().map(|n| n.id.clone());
        let mut gated_clusters: Vec<(crate::dedupe::ClusteredBatch, crate::jev::JevEvaluation)> =
            Vec::new();
        let mut extra_active_search_clusters: Vec<(
            crate::dedupe::ClusteredBatch,
            crate::jev::JevEvaluation,
        )> = Vec::new();
        for cluster in clusters_to_eval {
            let Some(mut eval) = eval_map.remove(&cluster.cluster_id) else {
                continue;
            };
            let is_active_search =
                !cluster.primary.is_bookmark && !cluster.primary.platform.eq_ignore_ascii_case("rss");
            if is_active_search
                && interests.find_node(&eval.matched_node).is_none()
                && let Some(planned_nid) = planned_node_by_url
                    .get(&cluster.primary_canonical_url)
                    .cloned()
                    .or_else(|| {
                        cluster
                            .members
                            .iter()
                            .find_map(|m| planned_node_by_url.get(&canonicalize_url(&m.url)).cloned())
                    })
                    .or_else(|| default_fallback_node.clone())
            {
                eval.matched_node = planned_nid;
            }
            if passes_jev_gate(&eval, cluster.primary.is_bookmark) {
                gated_clusters.push((cluster, eval));
            } else if is_active_search {
                extra_active_search_clusters.push((cluster, eval));
            }
        }

        if use_local_cpu {
            let regular_count = gated_clusters
                .iter()
                .filter(|(c, _)| !c.primary.is_bookmark)
                .count();
            if regular_count > DEFAULT_DAILY_TOP_N {
                emit_progress(
                    &progress_tx,
                    "jev",
                    eval_total.max(1) / 2,
                    eval_total.max(1),
                    &format!(
                        "本地语义与 BM25F 打分完成（{}ms，过筛 {regular_count} 条），正在优选 Top-{DEFAULT_DAILY_TOP_N} 多样性条目…",
                        local_elapsed_ms.unwrap_or(0)
                    ),
                )
                .await;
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
                let top_selected = tokio::task::spawn_blocking(move || {
                    mmr_rerank_top_k(regular_candidates, DEFAULT_MMR_LAMBDA, DEFAULT_DAILY_TOP_N)
                })
                .await
                .map_err(|e| CoreError::Config(format!("mmr_rerank_top_k task panicked: {e}")))?;
                let keep_ids: HashSet<String> = top_selected.into_iter().map(|r| r.id).collect();
                let mut kept_gated = Vec::with_capacity(gated_clusters.len());
                for (c, ev) in gated_clusters {
                    if c.primary.is_bookmark || keep_ids.contains(&c.cluster_id) {
                        kept_gated.push((c, ev));
                    } else if !c.primary.platform.eq_ignore_ascii_case("rss") {
                        extra_active_search_clusters.push((c, ev));
                    }
                }
                gated_clusters = kept_gated;
            }
            if local_elapsed_ms.is_some() {
                local_elapsed_ms = Some(local_stage_started.elapsed().as_millis());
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
                is_recommended: Some(true),
                feed_date: Some(today_local.clone()),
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

        if !extra_active_search_clusters.is_empty() {
            let now_extra = Utc::now();
            for (cluster, eval) in extra_active_search_clusters {
                let node_weight = interests
                    .find_node(&eval.matched_node)
                    .map(|n| n.weight)
                    .unwrap_or(0.5);
                let age_hours =
                    compute_age_hours(cluster.primary.published_at.as_deref(), now_extra);
                let is_long_form =
                    cluster.primary.content.chars().count() >= LONG_FORM_CHAR_THRESHOLD;
                let wiki_sim = wiki_sim_map
                    .get(&cluster.cluster_id)
                    .copied()
                    .unwrap_or(0.0);
                let score = compute_rank_score(&RankInput {
                    jev_relevant: eval.is_relevant,
                    node_weight,
                    age_hours,
                    platform: cluster.primary.platform.clone(),
                    is_long_form,
                    jev_info_gain: eval.info_gain,
                    wiki_max_similarity: wiki_sim,
                    history_score: 0.0,
                });
                let outcome = self.db.upsert_feed_item(&NewFeedItem {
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
                    jev_matched_node: Some(eval.matched_node),
                    jev_novel_signal: Some(eval.novel_topic_signal),
                    jev_degraded: eval.degraded,
                    rank_score: score,
                    is_bookmark: false,
                    is_recommended: Some(false),
                    feed_date: Some(today_local.clone()),
                    ..Default::default()
                })?;
                let item_id = outcome.item_id().to_owned();
                for member in &cluster.members {
                    let _ = self.db.record_feed_item_source(
                        &member.platform,
                        &member.external_id,
                        &item_id,
                        false,
                    );
                }
            }
        }

        if !embeddings_to_cache.is_empty() {
            let _ = self
                .db
                .upsert_embeddings_batch(BUNDLED_MODEL_NAME, &embeddings_to_cache);
        }

        stats.jev_passed = passed.len();
        checkpoint.jev_done = true;
        self.save_job_state(&job_id, job_kind, &started_at, "running", &checkpoint, None, None)?;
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

        // ---- Stage 2b-zh-titles: Merged batch EN->ZH title translation for active-search items ----
        if run_search && self.translate_llm.is_usable() {
            let title_candidates = self.db.list_untranslated_active_search_title_items()?;
            let en_count = title_candidates
                .iter()
                .filter(|c| needs_title_zh_translation(&c.title))
                .count();
            if en_count > 0 {
                emit_progress(
                    &progress_tx,
                    "translate",
                    0,
                    en_count,
                    &format!("开始合并批量翻译 {en_count} 条主动搜索英文社媒标题…"),
                )
                .await;
                let translator = ContentTranslator::new(self.translate_llm.clone());
                let progress_ref = &progress_tx;
                let updated_titles = translator
                    .translate_active_search_titles_batch(
                        &self.db,
                        &title_candidates,
                        |done, total| {
                            if let Some(tx) = progress_ref {
                                let _ = tx.try_send(SyncProgress {
                                    stage: "translate".to_owned(),
                                    current: done,
                                    total: total.max(1),
                                    message: format!(
                                        "正在合并批量翻译主动搜索英文标题 ({done}/{total})"
                                    ),
                                });
                            }
                        },
                    )
                    .await;
                emit_progress(
                    &progress_tx,
                    "translate",
                    en_count,
                    en_count,
                    &format!("已完成 {updated_titles} 条主动搜索英文社媒标题批量翻译"),
                )
                .await;
                info!(
                    updated_titles,
                    candidates = en_count,
                    "Stage 2b-zh-titles active search batch title translation completed"
                );
            }
        }

        // ---- Stage 2c: Rate-limited full-text hydration ----
        if let Some(social) = &self.social {
            let sem = Arc::new(Semaphore::new(HYDRATE_CONCURRENCY));
            let mut hydrate_set = tokio::task::JoinSet::new();
            for (idx, item) in passed.iter().enumerate() {
                if !item.primary.needs_full_text {
                    continue;
                }
                let sem = Arc::clone(&sem);
                let social = social.clone();
                let url = item.canonical_url.clone();
                let platform = item.primary.platform.clone();
                let prio = crate::llm::current_llm_priority();
                hydrate_set.spawn(crate::llm::with_llm_priority(prio, async move {
                    let _permit = sem.acquire_owned().await.ok();
                    let res = social.hydrate_full_text(&url, &platform).await;
                    (idx, res)
                }));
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
                            if is_bare_url_title(&item.primary.title)
                                && let Some(resolved_title) =
                                    derive_non_url_title_from_markdown(&full_text)
                            {
                                item.primary.title = resolved_title.clone();
                                let _ = self.db.update_feed_item_title_and_full_text(
                                    &item.id,
                                    &resolved_title,
                                    &full_text,
                                );
                            } else {
                                let _ = self.db.update_feed_item_full_text(&item.id, &full_text);
                            }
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
                        Ok(_) => {
                            emit_progress(
                                &progress_tx,
                                "hydrate",
                                hydrate_done,
                                hydrate_total,
                                &format!("全文抓取为空，保留摘要 ({hydrate_done}/{hydrate_total})：{}", passed[idx].primary.title),
                            )
                            .await;
                        }
                        Err(err) => {
                            warn!(url = %passed[idx].canonical_url, "Stage 2 hydrate skipped: {err}");
                            emit_progress(
                                &progress_tx,
                                "hydrate",
                                hydrate_done,
                                hydrate_total,
                                &format!("全文抓取跳过 ({hydrate_done}/{hydrate_total})：{}", passed[idx].primary.title),
                            )
                            .await;
                        }
                    }
                }
            }
        }

        // ---- Stage 2c-zh: EN->ZH translation for recommended Twitter / YouTube / arXiv items ----
        {
            let mut to_translate = Vec::new();
            for item in &passed {
                if let Ok(Some(row)) = self.db.get_feed_item(&item.id)
                    && row.translated_text.is_none()
                    && is_translatable_source(&row.platform, &row.canonical_url).is_some()
                    && needs_zh_translation(&row.title, &row.raw_text)
                {
                    to_translate.push(row);
                }
            }
            if !to_translate.is_empty() {
                let total = to_translate.len();
                emit_progress(
                    &progress_tx,
                    "translate",
                    0,
                    total,
                    &format!("开始翻译 {total} 条入流英文内容…"),
                )
                .await;
                let translator = ContentTranslator::new(self.translate_llm.clone());
                let progress_ref = &progress_tx;
                let translated_count = translator
                    .translate_feed_rows(&self.db, &to_translate, |done, total, row| {
                        if let Some(tx) = progress_ref {
                            let _ = tx.try_send(SyncProgress {
                                stage: "translate".to_owned(),
                                current: done,
                                total,
                                message: format!(
                                    "正在翻译英文推荐内容 ({done}/{total})：{}",
                                    row.title
                                ),
                            });
                        }
                    })
                    .await;
                info!(
                    translated = translated_count,
                    total, "Stage 2c-zh translation completed"
                );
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
                    let prio = crate::llm::current_llm_priority();
                    sum_set.spawn(crate::llm::with_llm_priority(prio, async move {
                        let (permit, res) = LlmClient::run_with_permit(permit, async move {
                            llm.chat_json::<P06SummaryOutput>(&p06.system, &p06.user)
                                .await
                        })
                        .await;
                        (idx, permit, res)
                    }));
                }
            }
        }

        if !new_candidates.is_empty() {
            let added = crate::config::update_interests(&self.paths, |latest_interests| {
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
                (added > 0, added)
            })?;
            stats.novel_candidates_added += added;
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

        let reranked =
            tokio::task::spawn_blocking(move || mmr_rerank(ranked_items, DEFAULT_MMR_LAMBDA))
                .await
                .map_err(|e| CoreError::Config(format!("mmr_rerank task panicked: {e}")))?;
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
            job_kind,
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
        let done_detail = match scope {
            SyncScope::RssOnly => format!(
                "RSS 采集完成：拉取 {} 条，入流 {}，摘要 {}",
                stats.rss_fetched, stats.jev_passed, stats.summarized
            ),
            SyncScope::ActiveSearchOnly => format!(
                "6 平台主动搜索完成：获取 {} 条，入流 {}，摘要 {}",
                stats.search_fetched, stats.jev_passed, stats.summarized
            ),
            SyncScope::Full => format!(
                "采集完成：RSS {} / 搜索 {} / 收藏 {}，入流 {}，摘要 {}",
                stats.rss_fetched,
                stats.search_fetched,
                stats.bookmarks_fetched,
                stats.jev_passed,
                stats.summarized
            ),
        };
        emit_progress(&progress_tx, "completed", 1, 1, &done_detail).await;
        info!(job_id = %job_id, job_kind = job_kind, passed = stats.jev_passed, "sync completed");
        Ok(stats)
    }

    #[allow(clippy::too_many_arguments)]
    fn save_job_state(
        &self,
        job_id: &str,
        job_kind: &str,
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
            job_kind: job_kind.to_owned(),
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
    if let Some(dt) = parse_published_timestamp(raw, now) {
        let secs = (now - dt).num_seconds().max(0);
        return secs as f64 / 3600.0;
    }
    0.0
}

pub(crate) fn normalize_search_platform(platform: &str) -> String {
    match platform.trim().to_ascii_lowercase().as_str() {
        "x" => "twitter".to_owned(),
        "hn" | "hacker_news" => "hackernews".to_owned(),
        other => other.to_owned(),
    }
}

pub(crate) fn utc_hour_bucket(now: DateTime<Utc>) -> String {
    now.format("%Y-%m-%dT%H").to_string()
}

pub(crate) fn next_utc_hour(now: DateTime<Utc>) -> DateTime<Utc> {
    let truncated = now
        .with_minute(0)
        .and_then(|d| d.with_second(0))
        .and_then(|d| d.with_nanosecond(0))
        .unwrap_or(now);
    truncated + chrono::Duration::hours(1)
}

pub(crate) fn compute_interval_wait_secs(
    last_search_at: Option<&str>,
    interval_mins: u32,
    now: DateTime<Utc>,
) -> u64 {
    if interval_mins == 0 {
        return 0;
    }
    let Some(raw) = last_search_at.map(str::trim).filter(|s| !s.is_empty()) else {
        return 0;
    };
    let Ok(last_dt) = DateTime::parse_from_rfc3339(raw) else {
        return 0;
    };
    let elapsed = (now - last_dt.with_timezone(&Utc)).num_seconds().max(0) as u64;
    let interval_secs = u64::from(interval_mins) * 60;
    interval_secs.saturating_sub(elapsed)
}

fn interleave_queries_by_platform(queries: Vec<P03PlannedQuery>) -> Vec<P03PlannedQuery> {
    let mut order: Vec<String> = Vec::new();
    let mut buckets: HashMap<String, VecDeque<P03PlannedQuery>> = HashMap::new();
    for q in queries {
        let key = normalize_search_platform(&q.platform);
        if !buckets.contains_key(&key) {
            order.push(key.clone());
        }
        buckets.entry(key).or_default().push_back(q);
    }
    let mut out = Vec::new();
    loop {
        let mut progressed = false;
        for key in &order {
            if let Some(q) = buckets.get_mut(key).and_then(VecDeque::pop_front) {
                out.push(q);
                progressed = true;
            }
        }
        if !progressed {
            break;
        }
    }
    out
}

struct ActiveSearchBatchOutcome {
    collected: Vec<(Option<String>, RawFeedItem)>,
    planned_nodes: Vec<(String, String)>,
    fetched: usize,
    executed_queries: usize,
    errors: Vec<String>,
}

#[allow(clippy::too_many_arguments)]
async fn run_throttled_active_searches<NF, SF, SFut, EF, EFut>(
    db: &Database,
    runnable: Vec<P03PlannedQuery>,
    max_per_hour: u32,
    interval_mins: u32,
    browser_ready: &mut bool,
    progress_tx: &Option<mpsc::Sender<SyncProgress>>,
    mut now_fn: NF,
    mut sleep_fn: SF,
    mut exec_fn: EF,
) -> Result<ActiveSearchBatchOutcome>
where
    NF: FnMut() -> DateTime<Utc>,
    SF: FnMut(Duration) -> SFut,
    SFut: std::future::Future<Output = ()>,
    EF: FnMut(P03PlannedQuery) -> EFut,
    EFut: std::future::Future<
        Output = std::result::Result<Vec<RawFeedItem>, ideadig_connectors::ConnectorError>,
    >,
{
    let q_total = runnable.len().max(1);
    let mut pending: VecDeque<P03PlannedQuery> = runnable.into();
    let mut completed = 0usize;
    let mut capped_notified: HashMap<String, String> = HashMap::new();
    let mut outcome = ActiveSearchBatchOutcome {
        collected: Vec::new(),
        planned_nodes: Vec::new(),
        fetched: 0,
        executed_queries: 0,
        errors: Vec::new(),
    };

    while !pending.is_empty() {
        let mut deferred: VecDeque<P03PlannedQuery> = VecDeque::new();

        while let Some(planned) = pending.pop_front() {
            if SocialConnector::platform_requires_browser(&planned.platform) && !*browser_ready {
                completed += 1;
                continue;
            }
            let norm_platform = normalize_search_platform(&planned.platform);

            let mut now_q = now_fn();
            let mut bucket = utc_hour_bucket(now_q);
            let (used_in_hour, last_search_at) =
                db.get_platform_search_usage(&norm_platform, &bucket)?;
            if used_in_hour >= max_per_hour {
                if capped_notified.get(&norm_platform) != Some(&bucket) {
                    capped_notified.insert(norm_platform.clone(), bucket.clone());
                    let next_hr = next_utc_hour(now_q);
                    emit_progress(
                        progress_tx,
                        "active_search",
                        completed,
                        q_total,
                        &format!(
                            "平台 {norm_platform} 本小时主动搜索已达上限（{used_in_hour}/{max_per_hour}），将等待下个小时（{} UTC）再继续搜索",
                            next_hr.format("%H:%M")
                        ),
                    )
                    .await;
                }
                deferred.push_back(planned);
                continue;
            }

            let wait_secs =
                compute_interval_wait_secs(last_search_at.as_deref(), interval_mins, now_q);
            if wait_secs > 0 {
                emit_progress(
                    progress_tx,
                    "active_search",
                    completed,
                    q_total,
                    &format!(
                        "平台 {norm_platform} 主动搜索间隔节流：等待 {wait_secs}s 后执行 `{}`",
                        planned.query
                    ),
                )
                .await;
                sleep_fn(Duration::from_secs(wait_secs)).await;
                now_q = now_fn();
                bucket = utc_hour_bucket(now_q);
                let (recheck_used, _) = db.get_platform_search_usage(&norm_platform, &bucket)?;
                if recheck_used >= max_per_hour {
                    if capped_notified.get(&norm_platform) != Some(&bucket) {
                        capped_notified.insert(norm_platform.clone(), bucket.clone());
                        let next_hr = next_utc_hour(now_q);
                        emit_progress(
                            progress_tx,
                            "active_search",
                            completed,
                            q_total,
                            &format!(
                                "平台 {norm_platform} 本小时主动搜索已达上限（{recheck_used}/{max_per_hour}），将等待下个小时（{} UTC）再继续搜索",
                                next_hr.format("%H:%M")
                            ),
                        )
                        .await;
                    }
                    deferred.push_back(planned);
                    continue;
                }
            }

            let _ = db.record_platform_search(&norm_platform, &bucket, &now_q.to_rfc3339());

            let platform_label = planned.platform.clone();
            let query_label = planned.query.clone();
            let planned_node_id = planned.node_id.trim().to_owned();
            match exec_fn(planned).await {
                Ok(items) => {
                    outcome.executed_queries += 1;
                    let n = items.len();
                    outcome.fetched += n;
                    for item in items {
                        if !planned_node_id.is_empty() {
                            let canon = canonicalize_url(&item.url);
                            if !canon.is_empty() {
                                outcome.planned_nodes.push((canon, planned_node_id.clone()));
                            }
                        }
                        outcome.collected.push((None, item));
                    }
                    completed += 1;
                    emit_progress(
                        progress_tx,
                        "active_search",
                        completed,
                        q_total,
                        &format!("主动搜索 {platform_label} (`{query_label}`)：获取 {n} 条"),
                    )
                    .await;
                }
                Err(err) => {
                    if SocialConnector::is_bridge_unavailable_error(&err) {
                        *browser_ready = false;
                    }
                    let msg = format!("search {platform_label} (`{query_label}`): {err}");
                    warn!("{msg}");
                    completed += 1;
                    emit_progress(
                        progress_tx,
                        "active_search",
                        completed,
                        q_total,
                        &format!("主动搜索失败：{msg}"),
                    )
                    .await;
                    outcome.errors.push(msg);
                }
            }
        }

        if !*browser_ready {
            let before = deferred.len();
            deferred.retain(|q| !SocialConnector::platform_requires_browser(&q.platform));
            completed += before.saturating_sub(deferred.len());
        }

        if deferred.is_empty() {
            break;
        }

        let now_after = now_fn();
        let bucket_after = utc_hour_bucket(now_after);
        let mut any_ready = false;
        let mut checked_platforms: HashSet<String> = HashSet::new();
        for q in &deferred {
            let norm = normalize_search_platform(&q.platform);
            if checked_platforms.insert(norm.clone()) {
                let (used, _) = db.get_platform_search_usage(&norm, &bucket_after)?;
                if used < max_per_hour {
                    any_ready = true;
                    break;
                }
            }
        }

        if !any_ready {
            let next_hr = next_utc_hour(now_after);
            let wait_ms = (next_hr - now_after).num_milliseconds().max(0) as u64 + 50;
            let wait_secs = wait_ms.div_ceil(1000);
            emit_progress(
                progress_tx,
                "active_search",
                completed,
                q_total,
                &format!(
                    "剩余 {} 条主动搜索所属平台本小时均已达上限（{max_per_hour} 次/小时），等待至下个小时（{} UTC，约 {wait_secs}s）后继续搜索",
                    deferred.len(),
                    next_hr.format("%H:%M")
                ),
            )
            .await;
            sleep_fn(Duration::from_millis(wait_ms)).await;
        }

        pending = deferred;
    }

    Ok(outcome)
}

fn sanitize_fs_segment(raw: &str, fallback: &str, max_chars: usize) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .map(|ch| match ch {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let trimmed = cleaned.trim_matches(['.', ' ', '_']);
    if trimmed.is_empty() {
        return fallback.to_owned();
    }
    trimmed.chars().take(max_chars).collect()
}

fn write_rss_date_archive_files(
    date_root: &std::path::Path,
    feed_date: &str,
    items: &[(String, String, String, RawFeedItem)],
) {
    use sha2::Digest;

    for (_source_id, source_label, canonical_url, item) in items {
        let source_folder = sanitize_fs_segment(source_label, "RSS 订阅", 60);
        let dir = date_root.join(&source_folder);
        if std::fs::create_dir_all(&dir).is_err() {
            continue;
        }
        let mut hasher = sha2::Sha256::new();
        hasher.update(canonical_url.as_bytes());
        let short_hash = hex::encode(&hasher.finalize()[..4]);
        let title_stem = sanitize_fs_segment(&item.title, "article", 56);
        let file_path = dir.join(format!("{title_stem}_{short_hash}.md"));
        if file_path.exists() {
            continue;
        }

        let author_line = item.author.as_deref().unwrap_or(source_label.as_str());
        let pub_line = item.published_at.as_deref().unwrap_or(feed_date);
        let doc = format!(
            "# {}\n\n- 订阅源: {}\n- 作者: {}\n- 抓取日期: {}\n- 发布时间: {}\n- 原文链接: {}\n\n---\n\n{}\n",
            item.title.trim(),
            source_label.trim(),
            author_line.trim(),
            feed_date,
            pub_line,
            canonical_url,
            item.content.trim()
        );
        let _ = crate::config::write_file_atomic(&file_path, &doc);
    }
}

fn select_p03_nodes(
    interests: &crate::config::InterestsConfig,
    limit: usize,
) -> Vec<&crate::config::InterestNode> {
    let mut picked = Vec::new();
    let mut seen = HashSet::new();

    let mut custom_nodes: Vec<_> = interests.custom_keywords.iter().collect();
    custom_nodes.sort_by(|a, b| b.weight.total_cmp(&a.weight).then_with(|| a.id.cmp(&b.id)));
    for n in custom_nodes.into_iter().take(2) {
        if picked.len() < limit && seen.insert(n.id.as_str()) {
            picked.push(n);
        }
    }

    for dir in &interests.directions {
        let mut dir_nodes: Vec<_> = dir.nodes.iter().collect();
        dir_nodes.sort_by(|a, b| b.weight.total_cmp(&a.weight).then_with(|| a.id.cmp(&b.id)));
        for n in dir_nodes.into_iter().take(2) {
            if picked.len() < limit && seen.insert(n.id.as_str()) {
                picked.push(n);
            }
        }
    }
    for n in interests.top_nodes(limit.saturating_add(picked.len())) {
        if picked.len() >= limit {
            break;
        }
        if seen.insert(n.id.as_str()) {
            picked.push(n);
        }
    }
    picked
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn sample_query(platform: &str, query: &str) -> P03PlannedQuery {
        P03PlannedQuery {
            platform: platform.to_owned(),
            node_id: String::new(),
            query: query.to_owned(),
        }
    }

    fn sample_item(platform: &str, query: &str) -> RawFeedItem {
        RawFeedItem {
            external_id: format!("{platform}-{query}"),
            url: format!("https://example.com/{platform}/{query}"),
            title: format!("{platform} {query}"),
            author: Some("tester".to_owned()),
            platform: platform.to_owned(),
            published_at: Some("2026-12-20T10:00:00Z".to_owned()),
            content: "sample content".to_owned(),
            is_bookmark: false,
            needs_full_text: false,
        }
    }

    #[tokio::test]
    async fn throttled_active_searches_wait_until_next_hour_and_honor_interval() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db = Database::open(&tmp.path().join("test.db")).expect("open db");

        let start = DateTime::parse_from_rfc3339("2026-12-20T10:59:30Z")
            .expect("parse start")
            .with_timezone(&Utc);
        let clock = Arc::new(Mutex::new(start));
        let sleeps = Arc::new(Mutex::new(Vec::<Duration>::new()));
        let executed = Arc::new(Mutex::new(Vec::<String>::new()));

        let runnable = interleave_queries_by_platform(vec![
            sample_query("twitter", "t1"),
            sample_query("twitter", "t2"),
            sample_query("reddit", "r1"),
        ]);

        let mut browser_ready = true;
        let clock_now = Arc::clone(&clock);
        let clock_sleep = Arc::clone(&clock);
        let sleeps_rec = Arc::clone(&sleeps);
        let exec_rec = Arc::clone(&executed);

        let outcome = run_throttled_active_searches(
            &db,
            runnable,
            1,
            2,
            &mut browser_ready,
            &None,
            move || *clock_now.lock().expect("lock clock"),
            move |dur| {
                let clock_sleep = Arc::clone(&clock_sleep);
                let sleeps_rec = Arc::clone(&sleeps_rec);
                async move {
                    sleeps_rec.lock().expect("lock sleeps").push(dur);
                    let mut guard = clock_sleep.lock().expect("lock clock");
                    *guard += chrono::Duration::from_std(dur).expect("duration to chrono");
                }
            },
            move |q| {
                let exec_rec = Arc::clone(&exec_rec);
                async move {
                    exec_rec
                        .lock()
                        .expect("lock executed")
                        .push(format!("{}:{}", q.platform, q.query));
                    Ok(vec![sample_item(&q.platform, &q.query)])
                }
            },
        )
        .await
        .expect("run throttled searches");

        assert_eq!(outcome.fetched, 3);
        assert!(outcome.errors.is_empty());
        assert_eq!(
            *executed.lock().expect("lock executed"),
            vec![
                "twitter:t1".to_owned(),
                "reddit:r1".to_owned(),
                "twitter:t2".to_owned(),
            ],
            "uncapped platform must run before waiting for capped platform's next hour"
        );

        let recorded_sleeps = sleeps.lock().expect("lock sleeps").clone();
        assert_eq!(recorded_sleeps.len(), 2);
        assert_eq!(recorded_sleeps[0], Duration::from_millis(30_050));
        assert_eq!(recorded_sleeps[1], Duration::from_secs(90));

        assert_eq!(
            db.get_platform_search_usage("twitter", "2026-12-20T10")
                .expect("twitter h10")
                .0,
            1
        );
        assert_eq!(
            db.get_platform_search_usage("reddit", "2026-12-20T10")
                .expect("reddit h10")
                .0,
            1
        );
        assert_eq!(
            db.get_platform_search_usage("twitter", "2026-12-20T11")
                .expect("twitter h11")
                .0,
            1
        );
    }

    #[tokio::test]
    async fn throttled_active_searches_continue_immediately_when_other_waits_cross_hour() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let db = Database::open(&tmp.path().join("test.db")).expect("open db");

        // Pre-fill twitter in 10:xx to hit max_per_hour=2 (2/2 capped), and seed reddit once
        // 30s ago (1/2 uncapped) so reddit's 2-min interval wait pushes clock past 11:00 UTC.
        db.record_platform_search("twitter", "2026-12-20T10", "2026-12-20T10:05:00Z")
            .expect("seed twitter 1");
        db.record_platform_search("twitter", "2026-12-20T10", "2026-12-20T10:10:00Z")
            .expect("seed twitter 2");
        db.record_platform_search("reddit", "2026-12-20T10", "2026-12-20T10:59:00Z")
            .expect("seed reddit");

        let start = DateTime::parse_from_rfc3339("2026-12-20T10:59:30Z")
            .expect("parse start")
            .with_timezone(&Utc);
        let clock = Arc::new(Mutex::new(start));
        let sleeps = Arc::new(Mutex::new(Vec::<Duration>::new()));
        let executed = Arc::new(Mutex::new(Vec::<String>::new()));

        let runnable = vec![sample_query("twitter", "t1"), sample_query("reddit", "r1")];
        let mut browser_ready = true;
        let clock_now = Arc::clone(&clock);
        let clock_sleep = Arc::clone(&clock);
        let sleeps_rec = Arc::clone(&sleeps);
        let exec_rec = Arc::clone(&executed);

        let outcome = run_throttled_active_searches(
            &db,
            runnable,
            2,
            2,
            &mut browser_ready,
            &None,
            move || *clock_now.lock().expect("lock clock"),
            move |dur| {
                let clock_sleep = Arc::clone(&clock_sleep);
                let sleeps_rec = Arc::clone(&sleeps_rec);
                async move {
                    sleeps_rec.lock().expect("lock sleeps").push(dur);
                    let mut guard = clock_sleep.lock().expect("lock clock");
                    *guard += chrono::Duration::from_std(dur).expect("duration to chrono");
                }
            },
            move |q| {
                let exec_rec = Arc::clone(&exec_rec);
                async move {
                    exec_rec
                        .lock()
                        .expect("lock executed")
                        .push(format!("{}:{}", q.platform, q.query));
                    Ok(vec![sample_item(&q.platform, &q.query)])
                }
            },
        )
        .await
        .expect("run throttled searches");

        assert_eq!(outcome.fetched, 2);
        assert_eq!(
            *executed.lock().expect("lock executed"),
            vec!["reddit:r1".to_owned(), "twitter:t1".to_owned()]
        );
        // Only one 90s interval sleep for reddit; no extra hour-boundary sleep needed for twitter.
        assert_eq!(
            *sleeps.lock().expect("lock sleeps"),
            vec![Duration::from_secs(90)]
        );
    }

    #[test]
    fn rss_date_archive_writes_date_and_source_directory_markdown_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        let date_dir = dir.path().join("rss").join("2026-12-20");
        let item = RawFeedItem {
            external_id: "rss-1".to_owned(),
            url: "https://blog.example.com/posts/hello".to_owned(),
            title: "Hello / World: RSS Archive".to_owned(),
            author: Some("Alice".to_owned()),
            platform: "rss".to_owned(),
            published_at: Some("2026-12-20T09:00:00Z".to_owned()),
            content: "Paragraph one.\n\nParagraph two.".to_owned(),
            is_bookmark: false,
            needs_full_text: false,
        };

        write_rss_date_archive_files(
            &date_dir,
            "2026-12-20",
            &[(
                "rss_src_1".to_owned(),
                "42章经 / 播客".to_owned(),
                "https://blog.example.com/posts/hello".to_owned(),
                item,
            )],
        );

        let source_dir = date_dir.join("42章经 _ 播客");
        assert!(source_dir.is_dir(), "expected source subdir under date dir");
        let files: Vec<_> = std::fs::read_dir(&source_dir)
            .expect("read source dir")
            .filter_map(std::result::Result::ok)
            .collect();
        assert_eq!(files.len(), 1);
        let content = std::fs::read_to_string(files[0].path()).expect("read archived md");
        assert!(content.contains("# Hello / World: RSS Archive"));
        assert!(content.contains("原文链接: https://blog.example.com/posts/hello"));
        assert!(content.contains("Paragraph one.\n\nParagraph two."));
    }
}
