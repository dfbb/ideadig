//! Multi-source collection scheduling (RSS, 6-platform active search via `P03`, 4-platform
//! external bookmarks) handing non-bookmark candidates strictly to [`RecommenderPipeline`].

pub mod pipeline;
pub use pipeline::{PipelineCandidate, PipelineInput, PipelineStats, RecommenderPipeline};

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use chrono::{DateTime, Local, Timelike, Utc};
use ideadig_connectors::{
    ACTIVE_SEARCH_MAX_AGE_DAYS, ACTIVE_SEARCH_SUBSEQUENT_MAX_AGE_DAYS, ActiveSearchFilter,
    RawFeedItem, RssConnector, SocialConnector, active_search_item_keys, is_bare_url_title,
    is_url_titled_twitter_item,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{Semaphore, mpsc};
use tracing::{info, warn};
use uuid::Uuid;

use crate::cold_start::InterestDomain;
use crate::config::{
    MAX_BOOKMARKS_HARD_CAP, NO_INTERESTS_ERROR, load_interests, load_settings,
    normalize_search_platform,
};
use crate::content_profile::ContentProfileCatalog;
use crate::db::{
    Database, JobRunRow, NewArticle, NewFeedItem, UpsertOutcome, clear_legacy_filter_logs,
};
use crate::dedupe::canonicalize_url;
use crate::error::{CoreError, Result};
use crate::feedback::{FeedbackAction, FeedbackService};
use crate::filter_log::{FilterLogSession, FilterScoreEntry, FilterStage, FilterTrack};
use crate::llm::LlmClient;
use crate::local_ranker::{ArticleFeatureInput, LocalInterestModel};
use crate::paths::AppPaths;
use crate::prompts::p03_active_search_query_planner;
use crate::wiki::WikiStore;

const RSS_CONCURRENCY: usize = 12;
const RSS_PER_HOST_CONCURRENCY: usize = 3;
const P03_NODE_LIMIT: usize = 18;

fn rss_host_key(url: &str) -> Option<String> {
    url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()))
}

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
    pub recommended: usize,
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

/// Multi-source collection scheduler that routes non-bookmark items into [`RecommenderPipeline`]
/// and isolates external bookmarks as strong positive training samples + Wiki triggers.
#[derive(Clone)]
pub struct DailySyncService {
    paths: AppPaths,
    db: Arc<Database>,
    llm: LlmClient,
    rss: RssConnector,
    social: Option<SocialConnector>,
    wiki_store: Option<Arc<WikiStore>>,
    feedback: Option<FeedbackService>,
    resource_dir: Option<PathBuf>,
    interest_model: Arc<StdMutex<Option<Arc<LocalInterestModel>>>>,
    profile_catalog: Arc<StdMutex<Option<Arc<ContentProfileCatalog>>>>,
    persona_evolve_running: Arc<AtomicBool>,
}

struct PersonaEvolveFlagGuard {
    flag: Arc<AtomicBool>,
}

impl Drop for PersonaEvolveFlagGuard {
    fn drop(&mut self) {
        self.flag.store(false, Ordering::SeqCst);
    }
}

impl DailySyncService {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        paths: AppPaths,
        db: Arc<Database>,
        llm: LlmClient,
        rss: RssConnector,
        social: Option<SocialConnector>,
        wiki_store: Option<Arc<WikiStore>>,
        feedback: Option<FeedbackService>,
    ) -> Self {
        Self {
            paths,
            db,
            llm,
            rss,
            social,
            wiki_store,
            feedback,
            resource_dir: None,
            interest_model: Arc::new(StdMutex::new(None)),
            profile_catalog: Arc::new(StdMutex::new(None)),
            persona_evolve_running: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Sets the packaged app resource directory used to locate bundled models and built-in profiles.
    pub fn with_resource_dir(mut self, resource_dir: Option<PathBuf>) -> Self {
        self.resource_dir = resource_dir;
        self
    }

    /// Injects a shared [`LocalInterestModel`] (resident blink model in prod or 256-dim stub in tests).
    pub fn with_interest_model(self, model: Arc<LocalInterestModel>) -> Self {
        *self.interest_model.lock().unwrap_or_else(|p| p.into_inner()) = Some(model);
        self
    }

    /// Injects a shared [`ContentProfileCatalog`] (C5).
    pub fn with_content_profile_catalog(self, catalog: Arc<ContentProfileCatalog>) -> Self {
        *self.profile_catalog.lock().unwrap_or_else(|p| p.into_inner()) = Some(catalog);
        self
    }

    /// Shares the caller's single-flight flag guarding `P27` persona bootstrap/evolution.
    pub fn with_persona_evolve_flag(mut self, flag: Arc<AtomicBool>) -> Self {
        self.persona_evolve_running = flag;
        self
    }

    /// Returns the shared single-flight flag guarding `P27` persona bootstrap/evolution.
    pub fn persona_evolve_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.persona_evolve_running)
    }

    fn try_acquire_persona_evolve_guard(&self) -> Option<PersonaEvolveFlagGuard> {
        self.persona_evolve_running
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .ok()
            .map(|_| PersonaEvolveFlagGuard {
                flag: Arc::clone(&self.persona_evolve_running),
            })
    }

    fn resolve_interest_model(&self) -> Result<Arc<LocalInterestModel>> {
        let mut guard = self.interest_model.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(model) = guard.as_ref() {
            return Ok(Arc::clone(model));
        }
        let model = Arc::new(LocalInterestModel::load_bundled(
            &self.db,
            self.resource_dir.as_deref(),
            Some(&self.paths.root),
        )?);
        *guard = Some(Arc::clone(&model));
        Ok(model)
    }

    fn resolve_profile_catalog(&self) -> Result<Arc<ContentProfileCatalog>> {
        let mut guard = self
            .profile_catalog
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if let Some(catalog) = guard.as_ref() {
            let _ = catalog.reload();
            return Ok(Arc::clone(catalog));
        }
        let catalog = Arc::new(ContentProfileCatalog::load(
            self.paths.clone(),
            self.resource_dir.clone(),
        )?);
        *guard = Some(Arc::clone(&catalog));
        Ok(catalog)
    }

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

    /// Backfills unhydrated URL-titled Twitter/X rows already persisted in SQLite.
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
        for (row, item) in rows.iter().zip(raw_items) {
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

    async fn run_scoped_sync(
        &self,
        trigger: SyncTrigger,
        options: SyncOptions,
        scope: SyncScope,
        progress_tx: Option<mpsc::Sender<SyncProgress>>,
    ) -> Result<DailySyncStats> {
        // Gate before loading models, creating job_runs, or touching the network.
        let interests = load_interests(&self.paths)?;
        if !interests.has_interest_nodes() {
            return Err(CoreError::InvalidInput(NO_INTERESTS_ERROR.to_owned()));
        }

        if self.db.take_pending_filter_logs_cleanup()? {
            let _ = clear_legacy_filter_logs(&self.paths.root);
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
        let local_model = self.resolve_interest_model()?;
        let catalog = self.resolve_profile_catalog()?;
        let interest_domain = InterestDomain::new(
            self.paths.clone(),
            Arc::clone(&self.db),
            self.llm.clone(),
            Arc::clone(&local_model),
            Arc::clone(&catalog),
        );

        let now = Utc::now();
        let today_local = Local::now().format("%Y-%m-%d").to_string();

        // Upgrade auto-bootstrap (Rocchio prior + v1 persona/rules under single-flight guard)
        // and daily full retrain. Auto evolution (`maybe_evolve_persona`) runs AFTER collection.
        let mut boot_model_done = false;
        let mut boot_persona_done = false;
        let persona_missing = self.db.get_active_interest_persona()?.is_none();
        if persona_missing {
            if let Some(_persona_guard) = self.try_acquire_persona_evolve_guard() {
                match interest_domain.ensure_bootstrapped_for_sync().await {
                    Ok(report) => {
                        boot_model_done = report.model_bootstrapped;
                        boot_persona_done = report.persona_bootstrapped;
                    }
                    Err(CoreError::InvalidInput(msg)) => return Err(CoreError::InvalidInput(msg)),
                    Err(err) => {
                        warn!("sync bootstrap degraded (continuing collection): {err}");
                    }
                }
            } else if self.db.load_local_model_state()?.is_none() {
                if let Err(err) = local_model.full_retrain(
                    &self.db,
                    &interests,
                    &settings.recommendation.feedback_weights,
                    now,
                ) {
                    warn!("sync local model bootstrap failed: {err}");
                } else {
                    boot_model_done = true;
                }
            }
        } else if self.db.load_local_model_state()?.is_none() {
            if let Err(err) = local_model.full_retrain(
                &self.db,
                &interests,
                &settings.recommendation.feedback_weights,
                now,
            ) {
                warn!("sync local model bootstrap failed: {err}");
            } else {
                boot_model_done = true;
            }
        }

        let needs_daily_retrain = self
            .db
            .load_local_model_state()?
            .and_then(|s| s.last_full_retrain_at)
            .is_none_or(|ts| local_date_from_iso(&ts) != today_local);
        if !boot_model_done
            && needs_daily_retrain
            && let Err(err) = local_model.full_retrain(
                &self.db,
                &interests,
                &settings.recommendation.feedback_weights,
                now,
            )
        {
            warn!("daily local interest model full_retrain failed: {err}");
        }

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

        let scope_tag = match scope {
            SyncScope::RssOnly => "rss",
            SyncScope::ActiveSearchOnly => "active_search",
            SyncScope::Full => "full",
        };
        let run_id = format!("{}_{}", Utc::now().format("%Y%m%dT%H%M%SZ"), scope_tag);

        let mut source_title_by_id: HashMap<String, String> = HashMap::new();
        let mut route_by_source: HashMap<String, String> = HashMap::new();
        let mut just_persisted_rss_urls: HashSet<String> = HashSet::new();
        let mut collected: Vec<(Option<String>, RawFeedItem)> = Vec::new();
        let mut rss_fetched_archive: Vec<(String, String, RawFeedItem)> = Vec::new();

        // ---- Stage 1a: RSS collection ----
        if run_rss && platform_allowed("rss") {
            let enabled_rss = self.db.list_enabled_rss_sources()?;
            let skip_until_map = self.db.list_source_skip_until("rss")?;
            let now_rss = Utc::now();
            let rss_sem = Arc::new(Semaphore::new(RSS_CONCURRENCY));
            let mut host_sems: HashMap<String, Arc<Semaphore>> = HashMap::new();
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
                if let Some(route_id) =
                    catalog.resolve_route(cfg.as_ref().and_then(|v| v.get("profile_route")))
                {
                    route_by_source.insert(src.id.clone(), route_id);
                }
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
                let host_sem = rss_host_key(&url).map(|host| {
                    Arc::clone(
                        host_sems
                            .entry(host)
                            .or_insert_with(|| Arc::new(Semaphore::new(RSS_PER_HOST_CONCURRENCY))),
                    )
                });
                let rss = self.rss.clone();
                let etag = (!force_rss).then_some(src.etag).flatten();
                let last_modified = (!force_rss).then_some(src.last_modified).flatten();
                let prio = crate::llm::current_llm_priority();
                rss_set.spawn(crate::llm::with_llm_priority(prio, async move {
                    // Acquire per-host permit BEFORE global permit so one busy host
                    // can never hold more than RSS_PER_HOST_CONCURRENCY global slots.
                    let _host_permit = match host_sem {
                        Some(h) => h.acquire_owned().await.ok(),
                        None => None,
                    };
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
                                source_title_by_id.insert(source_id.clone(), label.clone());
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
                        }
                    }
                }
            }

            if !rss_fetched_archive.is_empty() || collected.iter().any(|(sid, _)| sid.is_some()) {
                let alive_rss_ids: HashSet<String> = self
                    .db
                    .list_sources(Some("rss"))?
                    .into_iter()
                    .map(|s| s.id)
                    .collect();
                rss_fetched_archive.retain(|(sid, _, _)| alive_rss_ids.contains(sid));
                collected.retain(|(sid, _)| {
                    sid.as_deref().is_none_or(|id| alive_rss_ids.contains(id))
                });
            }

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
                        let mut by_canon = HashMap::with_capacity(subset.len());
                        for (idx, enriched) in url_indices.into_iter().zip(subset) {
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

        // ---- Stage 1b: 6-platform active search via P03 (dynamic node ranking, zero weights) ----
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

        let search_requires_browser = raw_search_platforms
            .iter()
            .any(|p| SocialConnector::platform_requires_browser(p));
        let needs_browser = search_requires_browser || !bookmark_platforms.is_empty();
        let mut browser_ready = if needs_browser {
            if let Some(social) = &self.social {
                let st = social
                    .wait_for_bridge_connected(Duration::from_secs(3))
                    .await;
                if st.connected {
                    stats.chrome_bridge_checked_connected = true;
                } else {
                    if run_search && search_requires_browser {
                        stats.chrome_bridge_offline_skipped = true;
                    }
                    let msg = format!(
                        "Chrome OpenCLI Browser Bridge (127.0.0.1:{}) 未连接，已跳过需浏览器登录态的平台",
                        st.port
                    );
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
                if let Ok(rows) = social.auth_status(&auth_sites).await {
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
                        search_platforms
                            .retain(|p| !unauth_set.contains(&normalize_search_platform(p)));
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

        if let Some(social) = &self.social
            && !search_platforms.is_empty()
        {
            let ranked_nodes = interest_domain.rank_nodes_for_search(P03_NODE_LIMIT)?;
            let top_nodes: Vec<Value> = ranked_nodes
                .into_iter()
                .map(|n| {
                    json!({
                        "id": n.node_id,
                        "name": n.name,
                        "description": n.description,
                        "local_interest": n.score.local_interest,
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
                    let max_per_hour = settings.active_search_max_per_hour.clamp(1, 500);
                    let interval_mins = settings.active_search_interval_mins.min(60);

                    let mut seen_ext_by_plat: HashMap<String, HashSet<String>> = HashMap::new();
                    for plat in &search_platforms {
                        let norm = normalize_search_platform(plat);
                        seen_ext_by_plat
                            .entry(norm.clone())
                            .or_insert_with(|| {
                                self.db
                                    .get_seen_external_ids(&norm, false)
                                    .unwrap_or_default()
                            });
                    }
                    let seen_ext_shared = Arc::new(StdMutex::new(seen_ext_by_plat));
                    let seen_keys_shared = Arc::new(StdMutex::new(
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
                                    let mut ext_guard = seen_ext_shared
                                        .lock()
                                        .unwrap_or_else(|p| p.into_inner());
                                    let slot = ext_guard.entry(norm.clone()).or_default();
                                    for item in &items {
                                        if !item.external_id.trim().is_empty() {
                                            slot.insert(item.external_id.trim().to_owned());
                                        }
                                    }
                                    drop(ext_guard);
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
                    collected.extend(batch.collected);
                    stats.errors.extend(batch.errors);
                }
                Err(err) => {
                    let msg = format!("P03 query planner failed: {err}");
                    warn!("{msg}");
                    stats.errors.push(msg);
                }
            }
        } else if run_search
            && !self.db.has_completed_initial_active_search()?
            && stats.chrome_bridge_offline_skipped
        {
            self.db.defer_initial_active_search_completed()?;
        }

        // ---- Stage 1c: 4-platform external bookmarks (isolated from recommendation pipeline) ----
        let mut bookmark_items: Vec<RawFeedItem> = Vec::new();
        if let Some(social) = &self.social
            && browser_ready
            && !bookmark_platforms.is_empty()
        {
            let cap = settings
                .max_bookmarks_per_platform
                .clamp(1, MAX_BOOKMARKS_HARD_CAP);
            for platform in &bookmark_platforms {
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
                            bookmark_items.push(item);
                            stats.bookmarks_fetched += 1;
                        }
                    }
                    Err(err) => {
                        let msg = format!("bookmark sync {platform}: {err}");
                        warn!("{msg}");
                        stats.errors.push(msg);
                        if SocialConnector::is_bridge_unavailable_error(&err) {
                            break;
                        }
                    }
                }
            }
        }

        checkpoint.collected = true;
        self.save_job_state(&job_id, job_kind, &started_at, "running", &checkpoint, None, None)?;

        // Persist external bookmarks directly as strong positive samples (NEVER entering pipeline).
        if !bookmark_items.is_empty() {
            let bm_now = Utc::now();
            self.ingest_external_bookmarks(
                bookmark_items,
                &local_model,
                &settings.recommendation.feedback_weights,
                &today_local,
                &run_id,
                settings.debug_recommendation_log,
                bm_now,
                &mut stats,
            )
            .await?;
        }

        // ---- Stage 2: Unified RecommenderPipeline (non-bookmark candidates only) ----
        let pipeline_candidates: Vec<PipelineCandidate> = collected
            .into_iter()
            .filter(|(_, raw)| !raw.is_bookmark)
            .map(|(source_id, raw)| {
                let canon = canonicalize_url(&raw.url);
                let is_just_persisted_rss = just_persisted_rss_urls.contains(&canon);
                let source_title = source_id
                    .as_ref()
                    .and_then(|sid| source_title_by_id.get(sid))
                    .cloned();
                let static_route_profile_id = source_id
                    .as_ref()
                    .and_then(|sid| route_by_source.get(sid))
                    .cloned()
                    .or_else(|| settings.search_platform_profiles.get(&normalize_search_platform(&raw.platform)).cloned());
                PipelineCandidate {
                    source_id,
                    source_title,
                    raw,
                    static_route_profile_id,
                    is_just_persisted_rss,
                }
            })
            .collect();

        let pipeline = RecommenderPipeline::new(
            self.paths.clone(),
            Arc::clone(&self.db),
            self.llm.clone(),
            Arc::clone(&local_model),
            Arc::clone(&catalog),
            self.social.clone(),
            self.wiki_store.clone(),
        )
        .with_recommendation(settings.recommendation);

        let pipe_stats = pipeline
            .run(
                PipelineInput {
                    feed_date: today_local,
                    now: Utc::now(),
                    candidates: pipeline_candidates,
                    run_id,
                    debug_log: settings.debug_recommendation_log,
                },
                progress_tx.clone(),
            )
            .await?;

        stats.clusters_total = pipe_stats.clusters_total;
        stats.recommended = pipe_stats.selected_count;
        stats.hydrated = pipe_stats.hydrated_count;
        stats.summarized = pipe_stats.deep_analyzed_count;
        stats.novel_candidates_added = pipe_stats.novel_candidates_added;
        stats.errors.extend(pipe_stats.errors);
        checkpoint.enriched_ids = pipe_stats.selected_ids;
        checkpoint.ranked = true;

        if !boot_persona_done
            && let Some(_persona_guard) = self.try_acquire_persona_evolve_guard()
        {
            match interest_domain.maybe_evolve_persona().await {
                Ok(Some(evo)) => {
                    info!(version = evo.persona.version, "auto-evolved interest persona");
                }
                Ok(None) => {}
                Err(err) => {
                    warn!("automatic persona evolution skipped due to error: {err}");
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
        let done_detail = format!(
            "采集完成：RSS {} / 搜索 {} / 收藏 {}，入池 {}，深度分析 {}",
            stats.rss_fetched,
            stats.search_fetched,
            stats.bookmarks_fetched,
            stats.recommended,
            stats.summarized
        );
        emit_progress(&progress_tx, "completed", 1, 1, &done_detail).await;
        info!(job_id = %job_id, job_kind = job_kind, pooled = stats.recommended, "sync completed");
        Ok(stats)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn ingest_external_bookmarks(
        &self,
        items: Vec<RawFeedItem>,
        local_model: &LocalInterestModel,
        weights: &crate::config::FeedbackSignalWeights,
        feed_date: &str,
        run_id: &str,
        debug_log: bool,
        now: DateTime<Utc>,
        stats: &mut DailySyncStats,
    ) -> Result<()> {
        let mut filter_log = FilterLogSession::new(&self.paths, debug_log, run_id, feed_date);
        for raw in items {
            let canon = canonicalize_url(&raw.url);
            if canon.is_empty() {
                continue;
            }
            let outcome = self.db.upsert_article(&NewArticle {
                external_id: raw.external_id.clone(),
                canonical_url: canon.clone(),
                title: raw.title.clone(),
                author: raw.author.clone(),
                platform: raw.platform.clone(),
                published_at: raw.published_at.clone(),
                fetched_at: Some(now.to_rfc3339()),
                raw_text: raw.content.clone(),
                full_text_fetched: !raw.needs_full_text,
                feed_date: Some(feed_date.to_owned()),
                is_bookmark: true,
                in_pool: false,
                ..Default::default()
            })?;
            let (bm_id, is_new_or_merged) = match outcome {
                UpsertOutcome::Inserted(id) | UpsertOutcome::BookmarkMerged(id) => (id, true),
                UpsertOutcome::DuplicateSkipped(id) => (id, false),
            };
            filter_log.ensure_item(&canon, FilterTrack::Bookmarks, &raw.title, &raw.platform, None);
            filter_log.set_item_id(&canon, &bm_id);
            filter_log.record_stage_step(
                &canon,
                FilterStage::BookmarkIngest,
                if is_new_or_merged { "passed" } else { "skipped" },
                "bookmark_isolation",
                None,
                Vec::new(),
                "外部收藏仅入库（is_bookmark=1, in_pool=0），不进入推荐排序",
                None,
                None,
            );
            if !is_new_or_merged {
                continue;
            }

            // Trigger Wiki FIRST so FeedbackService doesn't skip due to existing external_bookmark event.
            if let Some(feedback) = &self.feedback {
                match feedback
                    .apply_feedback(&bm_id, FeedbackAction::ExternalBookmark)
                    .await
                {
                    Ok(res) => {
                        if res.wiki_report.as_ref().is_some_and(|r| !r.skipped) {
                            stats.bookmark_wiki_commits += 1;
                        }
                    }
                    Err(err) => {
                        let msg = format!("bookmark wiki dispatch {bm_id}: {err}");
                        warn!("{msg}");
                        stats.errors.push(msg);
                    }
                }
            }

            if let Some(art) = self.db.get_article(&bm_id)? {
                let score = local_model.apply_external_bookmark(
                    &self.db,
                    &ArticleFeatureInput::from_article_row(&art),
                    weights,
                    &art.fetched_at,
                    now,
                )?;
                filter_log.record_stage_step(
                    &canon,
                    FilterStage::BookmarkPositiveSample,
                    "passed",
                    "LocalInterestModel::apply_external_bookmark",
                    Some(local_model.model_id().to_owned()),
                    vec![FilterScoreEntry::new(
                        "local_interest",
                        "本地兴趣",
                        format!("{:.4}", score.local_interest),
                    )],
                    "作为强正反馈样本（y=1, w=1.0）单次更新本地模型，不计入 effective_n",
                    None,
                    None,
                );
                filter_log.set_final(&canon, "bookmarked", "外部收藏已入库并注入强正样本", None, None);
            }
        }
        filter_log.flush();
        Ok(())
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

fn local_date_from_iso(iso: &str) -> String {
    DateTime::parse_from_rfc3339(iso.trim())
        .map(|dt| dt.with_timezone(&Local).format("%Y-%m-%d").to_string())
        .unwrap_or_else(|_| iso.trim().chars().take(10).collect())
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
                sleep_fn(Duration::from_secs(wait_secs)).await;
                now_q = now_fn();
                bucket = utc_hour_bucket(now_q);
                let (recheck_used, _) = db.get_platform_search_usage(&norm_platform, &bucket)?;
                if recheck_used >= max_per_hour {
                    deferred.push_back(planned);
                    continue;
                }
            }

            let _ = db.record_platform_search(&norm_platform, &bucket, &now_q.to_rfc3339());
            let platform_label = planned.platform.clone();
            let query_label = planned.query.clone();
            match exec_fn(planned).await {
                Ok(items) => {
                    outcome.executed_queries += 1;
                    outcome.fetched += items.len();
                    for item in items {
                        outcome.collected.push((None, item));
                    }
                    completed += 1;
                }
                Err(err) => {
                    if SocialConnector::is_bridge_unavailable_error(&err) {
                        *browser_ready = false;
                    }
                    let msg = format!("search {platform_label} (`{query_label}`): {err}");
                    warn!("{msg}");
                    completed += 1;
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
        let mut checked_platforms = HashSet::new();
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
    date_root: &Path,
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn sample_query(platform: &str, query: &str) -> P03PlannedQuery {
        P03PlannedQuery {
            platform: platform.to_owned(),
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
            .unwrap()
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
            move || *clock_now.lock().unwrap(),
            move |dur| {
                let clock_sleep = Arc::clone(&clock_sleep);
                let sleeps_rec = Arc::clone(&sleeps_rec);
                async move {
                    sleeps_rec.lock().unwrap().push(dur);
                    *clock_sleep.lock().unwrap() += chrono::Duration::from_std(dur).unwrap();
                }
            },
            move |q| {
                let exec_rec = Arc::clone(&exec_rec);
                async move {
                    exec_rec
                        .lock()
                        .unwrap()
                        .push(format!("{}:{}", q.platform, q.query));
                    Ok(vec![sample_item(&q.platform, &q.query)])
                }
            },
        )
        .await
        .expect("run throttled searches");

        assert_eq!(outcome.fetched, 3);
        assert_eq!(
            *executed.lock().unwrap(),
            vec!["twitter:t1", "reddit:r1", "twitter:t2"]
        );
        assert_eq!(
            *sleeps.lock().unwrap(),
            vec![Duration::from_millis(30_050), Duration::from_secs(90)]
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
        assert!(source_dir.is_dir());
        let files: Vec<_> = std::fs::read_dir(&source_dir)
            .unwrap()
            .filter_map(std::result::Result::ok)
            .collect();
        assert_eq!(files.len(), 1);
    }

    #[test]
    fn rss_host_key_normalizes_case_ignores_port_and_rejects_invalid_urls() {
        assert_eq!(
            rss_host_key("https://WeChat2RSS.BestBlogs.Dev:443/feed/1"),
            Some("wechat2rss.bestblogs.dev".to_owned())
        );
        assert_eq!(
            rss_host_key("http://API.XGO.ING:8080/rss"),
            Some("api.xgo.ing".to_owned())
        );
        assert_eq!(
            rss_host_key("http://127.0.0.1:9000/feed"),
            Some("127.0.0.1".to_owned())
        );
        assert_eq!(rss_host_key("not a url"), None);
        assert_eq!(rss_host_key("mailto:user@example.com"), None);
    }
}
