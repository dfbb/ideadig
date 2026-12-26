//! Checkpointed cold-start pipeline (Step A Map-Reduce -> Step B initial Wiki -> Step C defaults),
//! uploaded document ingestion, watched-directory reconciliation, and `InterestDomain`.

mod interest_domain;
pub use interest_domain::*;

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::Utc;
use ideadig_connectors::{
    RawFeedItem, SocialConnector, derive_non_url_title_from_markdown, is_bare_url_title,
};
use ideadig_ingest::{
    DocFormat, ParsedDocument, detect_missing_sources, parse_file, scan_directory,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::mpsc;
use tracing::{info, warn};
use uuid::Uuid;

use crate::config::{
    Direction, InterestsConfig, MAX_BOOKMARKS_HARD_CAP, ProfileConfig, ensure_default_configs,
    load_interests, load_profile, load_settings, save_profile,
};
use crate::content_profile::{ContentProfileCatalog, parse_profile_route};
use crate::daily_sync::{SyncProgress, pipeline::run_llm_queue};
use crate::db::{
    CorpusDocRow, Database, FeedFilter, JobRunRow, NewCorpusDoc, NewFeedItem, UpsertOutcome,
};
use crate::dedupe::{canonicalize_url, dedupe_and_cluster};
use crate::error::{CoreError, Result};
use crate::filter_log::{FilterLogSession, FilterScoreEntry, FilterStepRecord, FilterTrack};
use crate::llm::{ConcurrencyBackoff, LlmClient, LlmConcurrencyPermit};
use crate::local_ranker::LocalInterestModel;
use crate::paths::AppPaths;
use crate::prompts::{
    P28_BATCH_SIZE, P28ProfileOption, P28RssSourceCandidate, p01_cold_start_doc_map,
    p02_cold_start_doc_map_merge, p02_cold_start_profile_reduce, p28_rss_source_profile_classify,
    parse_p28_response,
};
use crate::wiki::{WikiEvolveJob, WikiSourcePayload, WikiTriggerKind, WikiUpdater};

const DEFAULT_MAP_BATCH_SIZE: usize = 4;
const DOC_MAP_MAX_CHARS: usize = 4000;
const P02_REDUCE_CHAR_BUDGET: usize = 24_000;
const MAX_P02_REDUCE_ROUNDS: usize = 3;
const MAX_BOOKMARKS_PER_PLATFORM_FOR_WIKI: usize = 50;
const BOOKMARK_WIKI_BATCH_SIZE: usize = 5;

/// Options controlling a cold-start initialization run.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ColdStartOptions {
    #[serde(default)]
    pub corpus_dirs: Vec<PathBuf>,
    #[serde(default)]
    pub bookmark_platforms: Vec<String>,
    #[serde(default = "default_bookmark_cap")]
    pub max_bookmarks_per_platform: usize,
    #[serde(default = "default_batch_size")]
    pub batch_size: usize,
    #[serde(default)]
    pub resume_job_id: Option<String>,
    /// Maximum number of personal docs + bookmark clusters to seed into `wiki/` during Step B.
    #[serde(default = "default_initial_wiki_seed_limit")]
    pub initial_wiki_seed_limit: usize,
    /// When `true` (steady-state 7-day rebuild), skips Step B full Wiki re-seeding.
    #[serde(default)]
    pub skip_wiki_seed: bool,
}

fn default_bookmark_cap() -> usize {
    MAX_BOOKMARKS_HARD_CAP
}

fn default_batch_size() -> usize {
    DEFAULT_MAP_BATCH_SIZE
}

fn default_initial_wiki_seed_limit() -> usize {
    6
}

impl Default for ColdStartOptions {
    fn default() -> Self {
        Self {
            corpus_dirs: Vec::new(),
            bookmark_platforms: Vec::new(),
            max_bookmarks_per_platform: MAX_BOOKMARKS_HARD_CAP,
            batch_size: DEFAULT_MAP_BATCH_SIZE,
            resume_job_id: None,
            initial_wiki_seed_limit: default_initial_wiki_seed_limit(),
            skip_wiki_seed: false,
        }
    }
}

/// Resumable checkpoint serialized into `job_runs.checkpoint_json`.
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

/// Summary returned after cold start completes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ColdStartResult {
    pub job_id: String,
    pub docs_ingested: usize,
    pub bookmarks_ingested: usize,
    pub directions_count: usize,
    pub interest_nodes_count: usize,
    pub wiki_commits: usize,
}

/// Summary returned by [`ColdStartService::classify_rss_sources`].
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RssClassifySummary {
    pub total_rss: usize,
    pub already_classified: usize,
    pub classified: usize,
    pub failed: usize,
}

/// Summary returned by [`ColdStartService::sync_bookmarks_for_interests`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BookmarkSyncSummary {
    pub fetched_count: usize,
    pub total_bookmarks: usize,
    pub per_platform_totals: std::collections::BTreeMap<String, usize>,
    pub bridge_connected: bool,
    pub synced_item_ids: Vec<String>,
    pub unauthenticated_platforms: Vec<String>,
    pub errors: Vec<String>,
}

/// Summary returned by [`ColdStartService::reconcile_watched_dirs`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ReconcileCorpusReport {
    pub marked_missing: usize,
    pub newly_ingested: usize,
    pub missing_paths: Vec<PathBuf>,
    pub newly_ingested_docs: Vec<CorpusDocRow>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct P01DocMapOutput {
    topics: Vec<Value>,
    #[serde(default)]
    stances: Vec<Value>,
    #[serde(default)]
    worldview_signals: Vec<Value>,
    #[serde(default)]
    decision_criteria: Vec<Value>,
    #[serde(default)]
    style_observations: Value,
}

#[derive(Debug, Deserialize)]
struct P02ReduceOutput {
    interests: InterestsConfig,
    profile: ProfileConfig,
}

/// Orchestrates initial corpus & bookmark ingestion, checkpointed Map-Reduce profiling,
/// initial Wiki seeding, uploaded doc ingestion, and watched-directory reconciliation.
#[derive(Clone)]
pub struct ColdStartService {
    paths: AppPaths,
    db: Arc<Database>,
    llm: LlmClient,
    wiki_updater: Option<WikiUpdater>,
    social: Option<SocialConnector>,
    interest_model: Option<Arc<LocalInterestModel>>,
    profile_catalog: Option<Arc<ContentProfileCatalog>>,
}

impl ColdStartService {
    pub fn new(
        paths: AppPaths,
        db: Arc<Database>,
        llm: LlmClient,
        wiki_updater: Option<WikiUpdater>,
        social: Option<SocialConnector>,
    ) -> Self {
        Self {
            paths,
            db,
            llm,
            wiki_updater,
            social,
            interest_model: None,
            profile_catalog: None,
        }
    }

    /// Attaches the local interest model so cold-start completion initializes the Rocchio
    /// prototype and v1 **兴趣画像** / **个性化评分规则** via `InterestDomain`.
    pub fn with_interest_model(mut self, interest_model: Arc<LocalInterestModel>) -> Self {
        self.interest_model = Some(interest_model);
        self
    }

    /// Attaches the shared `ContentProfileCatalog` used when bootstrapping v1 scoring rules.
    pub fn with_content_profile_catalog(
        mut self,
        profile_catalog: Arc<ContentProfileCatalog>,
    ) -> Self {
        self.profile_catalog = Some(profile_catalog);
        self
    }

    /// Incrementally syncs social bookmarks from the Chrome OpenCLI bridge into SQLite
    /// (`is_bookmark = 1`) without running daily RSS/active-search pipelines.
    pub async fn sync_bookmarks_for_interests(
        &self,
        bookmark_platforms: &[String],
        max_bookmarks_per_platform: usize,
    ) -> Result<BookmarkSyncSummary> {
        self.sync_bookmarks_for_interests_with_progress(
            bookmark_platforms,
            max_bookmarks_per_platform,
            None,
        )
        .await
    }

    /// Same as [`Self::sync_bookmarks_for_interests`], streaming per-platform progress updates.
    pub async fn sync_bookmarks_for_interests_with_progress(
        &self,
        bookmark_platforms: &[String],
        max_bookmarks_per_platform: usize,
        progress: Option<mpsc::Sender<SyncProgress>>,
    ) -> Result<BookmarkSyncSummary> {
        self.paths.ensure_dirs()?;
        let mut summary = BookmarkSyncSummary::default();
        let debug_filter_log = load_settings(&self.paths)
            .map(|s| s.debug_recommendation_log)
            .unwrap_or(false);
        let bm_feed_date = chrono::Local::now().format("%Y-%m-%d").to_string();
        let bm_run_id = format!("{}_bookmarks_ingest", Utc::now().format("%Y%m%dT%H%M%SZ"));
        let mut filter_log = FilterLogSession::new(
            &self.paths,
            debug_filter_log,
            &bm_run_id,
            &bm_feed_date,
        );

        if bookmark_platforms.is_empty() {
            summary.per_platform_totals = self.db.count_bookmarks_by_platform()?;
            summary.total_bookmarks = summary.per_platform_totals.values().sum();
            return Ok(summary);
        }

        let Some(social) = &self.social else {
            summary.errors.push("未配置社媒连接器".to_owned());
            emit_progress(&progress, "bookmark_cluster", 0, 1, "未配置社媒连接器，跳过收藏抓取");
            return Ok(summary);
        };

        let total_platforms = bookmark_platforms.len().max(1);
        emit_progress(
            &progress,
            "bookmark_cluster",
            0,
            total_platforms,
            format!(
                "正在检测 Chrome OpenCLI 扩展桥，准备抓取 {} 个平台收藏（{}）…",
                bookmark_platforms.len(),
                bookmark_platforms.join(" / ")
            ),
        );

        let bridge = social
            .wait_for_bridge_connected(std::time::Duration::from_secs(3))
            .await;
        summary.bridge_connected = bridge.connected;
        let mut synced_bookmark_ids: Vec<String> = Vec::new();
        if !bridge.connected {
            let msg = format!(
                "Chrome OpenCLI 扩展桥未连接（127.0.0.1:{}），跳过社媒收藏抓取",
                bridge.port
            );
            warn!("{msg}");
            summary.errors.push(msg.clone());
            emit_progress(&progress, "bookmark_cluster", total_platforms, total_platforms, msg);
        } else {
            let normalize_bm_platform = |p: &str| -> String {
                match p.trim().to_ascii_lowercase().as_str() {
                    "x" => "twitter".to_owned(),
                    other => other.to_owned(),
                }
            };
            let mut auth_targets_owned: Vec<String> = Vec::new();
            for p in bookmark_platforms {
                let norm = normalize_bm_platform(p);
                if !norm.is_empty() && !auth_targets_owned.contains(&norm) {
                    auth_targets_owned.push(norm);
                }
            }
            let auth_targets: Vec<&str> = auth_targets_owned.iter().map(String::as_str).collect();
            let mut unauth_set = std::collections::HashSet::new();
            if !auth_targets.is_empty() {
                match social.auth_status(&auth_targets).await {
                    Ok(rows) => {
                        for row in rows {
                            if row.logged_in == Some(false) {
                                let norm = normalize_bm_platform(&row.site);
                                if unauth_set.insert(norm.clone()) {
                                    summary.unauthenticated_platforms.push(norm.clone());
                                    let msg = format!("{norm} 未登录，跳过收藏抓取");
                                    warn!("{msg}");
                                    summary.errors.push(msg);
                                }
                            }
                        }
                    }
                    Err(err) => {
                        warn!("bookmark auth_status check failed, continuing anyway: {err}");
                    }
                }
            }

            let cap = max_bookmarks_per_platform.clamp(1, MAX_BOOKMARKS_HARD_CAP);
            for (idx, platform) in bookmark_platforms.iter().enumerate() {
                let norm_plat = normalize_bm_platform(platform);
                if unauth_set.contains(&norm_plat) {
                    emit_progress(
                        &progress,
                        "bookmark_cluster",
                        idx + 1,
                        total_platforms,
                        format!("{platform} 未登录，跳过收藏抓取（{}/{total_platforms}）", idx + 1),
                    );
                    continue;
                }
                emit_progress(
                    &progress,
                    "bookmark_cluster",
                    idx,
                    total_platforms,
                    format!(
                        "正在抓取 {platform} 社媒收藏（{}/{}，上限 {cap} 条）…",
                        idx + 1,
                        total_platforms
                    ),
                );
                let seen = self.db.get_seen_external_ids(platform, true)?;
                let seen_urls = self.db.get_seen_bookmark_urls(platform)?;
                match social.sync_bookmarks(platform, cap, &seen).await {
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
                        let mut inserted_this = 0usize;
                        for item in report.items.into_iter().rev() {
                            let canonical = canonicalize_url(&item.url);
                            if !canonical.is_empty() && seen_urls.contains(&canonical) {
                                if filter_log.is_enabled() {
                                    filter_log.ensure_item(
                                        &canonical,
                                        FilterTrack::Bookmarks,
                                        &item.title,
                                        &item.platform,
                                        None,
                                    );
                                    let reason =
                                        "收藏 URL 已存在，跳过重复入库（外部收藏默认跳过推荐过滤）"
                                            .to_owned();
                                    filter_log.record_step(
                                        &canonical,
                                        FilterStepRecord {
                                            stage: "bookmark_ingest".to_owned(),
                                            stage_label: "外部收藏入库".to_owned(),
                                            outcome: "skipped".to_owned(),
                                            algorithm: "外部收藏直通入库".to_owned(),
                                            model: None,
                                            scores: vec![FilterScoreEntry::new(
                                                "platform",
                                                "平台",
                                                item.platform.clone(),
                                            )],
                                            reason: reason.clone(),
                                            prompt_system: None,
                                            prompt_user: None,
                                            raw_output: None,
                                            batch_ref: None,
                                            duration_ms: None,
                                            recorded_at: Utc::now().to_rfc3339_opts(
                                                chrono::SecondsFormat::Secs,
                                                true,
                                            ),
                                        },
                                    );
                                    filter_log.set_final(&canonical, "bookmarked", reason, None, None);
                                }
                                let _ = self.db.record_seen_bookmark_ids(
                                    &report.platform,
                                    std::slice::from_ref(&item.external_id),
                                );
                                continue;
                            }
                            let outcome = self.db.upsert_feed_item(&NewFeedItem {
                                external_id: item.external_id.clone(),
                                canonical_url: canonical.clone(),
                                title: item.title.clone(),
                                author: item.author.clone(),
                                platform: item.platform.clone(),
                                published_at: item.published_at.clone(),
                                raw_text: item.content.clone(),
                                full_text_fetched: !item.needs_full_text,
                                is_bookmark: true,
                                ..Default::default()
                            })?;
                            let item_id = outcome.item_id().to_owned();
                            let log_url = if filter_log.is_enabled()
                                && matches!(
                                    outcome,
                                    UpsertOutcome::BookmarkMerged(_)
                                        | UpsertOutcome::DuplicateSkipped(_)
                                ) {
                                self.db
                                    .get_feed_item(&item_id)
                                    .ok()
                                    .flatten()
                                    .map(|r| r.canonical_url)
                                    .filter(|u| !u.trim().is_empty())
                                    .unwrap_or_else(|| canonical.clone())
                            } else {
                                canonical.clone()
                            };
                            if matches!(outcome, UpsertOutcome::DuplicateSkipped(_)) {
                                if filter_log.is_enabled() {
                                    filter_log.ensure_item(
                                        &log_url,
                                        FilterTrack::Bookmarks,
                                        &item.title,
                                        &item.platform,
                                        None,
                                    );
                                    let reason =
                                        "命中已入库重复收藏，跳过重复入库（外部收藏默认跳过推荐过滤）"
                                            .to_owned();
                                    filter_log.set_item_id(&log_url, &item_id);
                                    filter_log.record_step(
                                        &log_url,
                                        FilterStepRecord {
                                            stage: "bookmark_ingest".to_owned(),
                                            stage_label: "外部收藏入库".to_owned(),
                                            outcome: "skipped".to_owned(),
                                            algorithm: "外部收藏直通入库".to_owned(),
                                            model: None,
                                            scores: vec![FilterScoreEntry::new(
                                                "platform",
                                                "平台",
                                                item.platform.clone(),
                                            )],
                                            reason: reason.clone(),
                                            prompt_system: None,
                                            prompt_user: None,
                                            raw_output: None,
                                            batch_ref: None,
                                            duration_ms: None,
                                            recorded_at: Utc::now().to_rfc3339_opts(
                                                chrono::SecondsFormat::Secs,
                                                true,
                                            ),
                                        },
                                    );
                                    filter_log.set_final(&log_url, "bookmarked", reason, None, None);
                                }
                                continue;
                            }
                            if filter_log.is_enabled() {
                                filter_log.ensure_item(
                                    &log_url,
                                    FilterTrack::Bookmarks,
                                    &item.title,
                                    &item.platform,
                                    None,
                                );
                                let reason =
                                    "新收藏已直接入库（外部收藏默认跳过推荐过滤）".to_owned();
                                filter_log.set_item_id(&log_url, &item_id);
                                filter_log.record_step(
                                    &log_url,
                                    FilterStepRecord {
                                        stage: "bookmark_ingest".to_owned(),
                                        stage_label: "外部收藏入库".to_owned(),
                                        outcome: "passed".to_owned(),
                                        algorithm: "外部收藏直通入库".to_owned(),
                                        model: None,
                                        scores: vec![FilterScoreEntry::new(
                                            "platform",
                                            "平台",
                                            item.platform.clone(),
                                        )],
                                        reason: reason.clone(),
                                        prompt_system: None,
                                        prompt_user: None,
                                        raw_output: None,
                                        batch_ref: None,
                                        duration_ms: None,
                                        recorded_at: Utc::now().to_rfc3339_opts(
                                            chrono::SecondsFormat::Secs,
                                            true,
                                        ),
                                    },
                                );
                                filter_log.set_final(&log_url, "bookmarked", reason, None, None);
                            }
                            synced_bookmark_ids.push(item_id);
                            inserted_this += 1;
                            summary.fetched_count += 1;
                        }
                        let platform_counts = self.db.count_bookmarks_by_platform()?;
                        let platform_total = platform_counts
                            .get(&report.platform)
                            .copied()
                            .unwrap_or(0);
                        emit_progress(
                            &progress,
                            "bookmark_cluster",
                            idx + 1,
                            total_platforms,
                            format!(
                                "{platform} 收藏抓取完成：新增 {inserted_this} 条，库中累计 {platform_total} 条（{}/{}）",
                                idx + 1,
                                total_platforms
                            ),
                        );
                    }
                    Err(err) => {
                        let msg = format!("{platform} 收藏同步跳过：{err}");
                        warn!("{msg}");
                        summary.errors.push(msg.clone());
                        emit_progress(
                            &progress,
                            "bookmark_cluster",
                            idx + 1,
                            total_platforms,
                            msg,
                        );
                        if SocialConnector::is_bridge_unavailable_error(&err) {
                            break;
                        }
                    }
                }
            }

            // Hydrate truncated new bookmarks before P19 translation and Wiki ingestion.
            for id in &synced_bookmark_ids {
                if let Ok(Some(row)) = self.db.get_feed_item(id)
                    && !row.full_text_fetched
                    && !row.canonical_url.trim().is_empty()
                {
                    match social
                        .hydrate_full_text(&row.canonical_url, &row.platform)
                        .await
                    {
                        Ok(full_text) if !full_text.trim().is_empty() => {
                            let persist_res = if is_bare_url_title(&row.title)
                                && let Some(resolved_title) =
                                    derive_non_url_title_from_markdown(&full_text)
                            {
                                self.db.update_feed_item_title_and_full_text(
                                    &row.id,
                                    &resolved_title,
                                    &full_text,
                                )
                            } else {
                                self.db.update_feed_item_full_text(&row.id, &full_text)
                            };
                            if let Err(err) = persist_res {
                                warn!(id = %row.id, "failed to persist hydrated bookmark text: {err}");
                            }
                        }
                        Ok(_) => {}
                        Err(err) => {
                            warn!(
                                id = %row.id,
                                platform = %row.platform,
                                "failed to hydrate truncated bookmark full text: {err}"
                            );
                        }
                    }
                }
            }
        }

        filter_log.flush();
        summary.synced_item_ids = synced_bookmark_ids;
        summary.per_platform_totals = self.db.count_bookmarks_by_platform()?;
        summary.total_bookmarks = summary.per_platform_totals.values().sum();
        Ok(summary)
    }

    /// Runs (or resumes) the 3-step checkpointed cold-start pipeline:
    /// - Step A: scan watched dirs + bookmark clusters -> P01 Map batches -> P02 Reduce -> `interests.yaml` & `profile.yaml`
    /// - Step B: initial `wiki/` population via `WikiUpdater`
    /// - Step C: ensure default `methodology.md` & config files exist without clobbering user edits
    pub async fn run_cold_start(&self, opts: ColdStartOptions) -> Result<ColdStartResult> {
        self.run_cold_start_with_progress(opts, None).await
    }

    /// Same as [`Self::run_cold_start`], emitting structured stage progress updates on `progress`.
    pub async fn run_cold_start_with_progress(
        &self,
        opts: ColdStartOptions,
        progress: Option<mpsc::Sender<SyncProgress>>,
    ) -> Result<ColdStartResult> {
        self.run_cold_start_with_progress_and_bookmark_report(opts, progress, None)
            .await
    }

    /// Runs cold start / interest generation while optionally capturing the internal bookmark
    /// sync summary (Chrome bridge connectivity & unauthenticated platforms) even if a later stage fails.
    pub async fn run_cold_start_with_progress_and_bookmark_report(
        &self,
        opts: ColdStartOptions,
        progress: Option<mpsc::Sender<SyncProgress>>,
        bookmark_report_out: Option<&std::sync::Mutex<Option<BookmarkSyncSummary>>>,
    ) -> Result<ColdStartResult> {
        self.paths.ensure_dirs()?;
        let started_at = Utc::now().to_rfc3339();

        let (job_id, mut checkpoint) = self.load_or_init_checkpoint(opts.resume_job_id.as_deref())?;
        self.save_job_state(&job_id, &started_at, "running", &checkpoint, None, None)?;

        let mut docs_ingested = 0usize;
        let mut bookmarks_ingested = 0usize;

        // ---- Step A: Ingest personal corpus + bookmarks & run Map-Reduce ----
        if !checkpoint.step_a_done {
            let mut existing_hashes = self.db.corpus_hash_map()?;
            let dir_total = opts.corpus_dirs.len();
            if dir_total > 0 {
                emit_progress(
                    &progress,
                    "corpus_scan",
                    0,
                    dir_total,
                    format!("正在扫描 {dir_total} 个本地个人文档目录…"),
                );
            }
            for (dir_idx, dir) in opts.corpus_dirs.iter().enumerate() {
                if !dir.exists() {
                    warn!(dir = %dir.display(), "cold-start corpus dir does not exist; skipping");
                    emit_progress(
                        &progress,
                        "corpus_scan",
                        dir_idx + 1,
                        dir_total.max(1),
                        format!("本地文档目录不存在，已跳过：{}", dir.display()),
                    );
                    continue;
                }
                let report = scan_directory(dir, &existing_hashes)
                    .map_err(|e| CoreError::Internal(format!("scan_directory failed: {e}")))?;
                let parsed_count = report.parsed.len();
                let error_count = report.errors.len();
                for parsed in report.parsed {
                    existing_hashes.insert(parsed.path.clone(), parsed.sha256.clone());
                    let doc_id = self.upsert_parsed_doc(&parsed, "watched_dir")?;
                    docs_ingested += 1;
                    if opts.skip_wiki_seed
                        && let Some(updater) = &self.wiki_updater
                        && let Ok(Some(row)) = self.db.get_corpus_doc(&doc_id)
                    {
                        let _ = updater
                            .enqueue(WikiEvolveJob {
                                trigger_kind: WikiTriggerKind::PersonalDoc,
                                source: WikiSourcePayload {
                                    source_id: row.id.clone(),
                                    kind: "personal_doc".to_owned(),
                                    title: row.title.clone(),
                                    locator: format!("corpus://{}", row.id),
                                    author: None,
                                    content: row
                                        .extracted_text
                                        .chars()
                                        .take(DOC_MAP_MAX_CHARS)
                                        .collect(),
                                    user_note: None,
                                },
                                hint_query: Some(row.title),
                            })
                            .await;
                    }
                }
                let err_suffix = if error_count > 0 {
                    format!("，解析失败 {error_count} 个")
                } else {
                    String::new()
                };
                emit_progress(
                    &progress,
                    "corpus_scan",
                    dir_idx + 1,
                    dir_total.max(1),
                    format!(
                        "扫描目录完成（{}/{}）：{}（新增解析 {} 篇{}）",
                        dir_idx + 1,
                        dir_total,
                        dir.display(),
                        parsed_count,
                        err_suffix
                    ),
                );
            }

            if checkpoint.bookmark_clusters.is_empty() {
                if !opts.bookmark_platforms.is_empty() {
                    let bm_summary = self
                        .sync_bookmarks_for_interests_with_progress(
                            &opts.bookmark_platforms,
                            opts.max_bookmarks_per_platform,
                            progress.clone(),
                        )
                        .await?;
                    bookmarks_ingested += bm_summary.fetched_count;
                    if let Some(slot) = bookmark_report_out {
                        *slot.lock().unwrap_or_else(|p| p.into_inner()) = Some(bm_summary);
                    }
                }

                // Cluster persisted bookmarks (including both newly-fetched and previously-synced items)
                // bounded per platform so follow-up interest generation always reflects all saved bookmarks.
                let stored_bookmarks = self.db.query_feed(&FeedFilter {
                    is_bookmark: Some(true),
                    limit: Some(2500),
                    ..Default::default()
                })?;
                let mut per_platform: HashMap<String, usize> = HashMap::new();
                let mut raw_bookmarks: Vec<RawFeedItem> = Vec::new();
                for row in stored_bookmarks {
                    let count = per_platform.entry(row.platform.clone()).or_insert(0);
                    if *count >= MAX_BOOKMARKS_PER_PLATFORM_FOR_WIKI {
                        continue;
                    }
                    *count += 1;
                    raw_bookmarks.push(RawFeedItem {
                        external_id: row.external_id,
                        url: row.canonical_url,
                        title: row.title,
                        author: row.author,
                        platform: row.platform,
                        published_at: row.published_at,
                        content: row.raw_text,
                        is_bookmark: true,
                        needs_full_text: !row.full_text_fetched,
                    });
                }

                let raw_bm_count = raw_bookmarks.len();
                let mut clusters = dedupe_and_cluster(&raw_bookmarks);
                clusters.sort_by_key(|a| std::cmp::Reverse(a.members.len()));
                checkpoint.bookmark_clusters = clusters
                    .into_iter()
                    .take(25)
                    .map(|c| {
                        let mut platform_counts: HashMap<String, usize> = HashMap::new();
                        for m in &c.members {
                            *platform_counts.entry(m.platform.clone()).or_insert(0) += 1;
                        }
                        let titles: Vec<String> =
                            c.members.iter().take(5).map(|m| m.title.clone()).collect();
                        json!({
                            "cluster_id": c.cluster_id,
                            "platform_counts": platform_counts,
                            "representative_titles": titles,
                            "top_entities": Vec::<String>::new(),
                            "item_count": c.members.len(),
                        })
                    })
                    .collect();
                emit_progress(
                    &progress,
                    "bookmark_cluster",
                    1,
                    1,
                    if raw_bm_count > 0 {
                        format!(
                            "社媒收藏聚类完成：已载入 {raw_bm_count} 条收藏，聚合为 {} 个主题聚类",
                            checkpoint.bookmark_clusters.len()
                        )
                    } else {
                        "未检测到社媒收藏，将仅依据本地个人文档生成关注点".to_owned()
                    },
                );
                self.save_job_state(&job_id, &started_at, "running", &checkpoint, None, None)?;
            } else {
                emit_progress(
                    &progress,
                    "bookmark_cluster",
                    1,
                    1,
                    format!(
                        "复用检查点中的 {} 个社媒收藏主题聚类",
                        checkpoint.bookmark_clusters.len()
                    ),
                );
            }

            let active_docs = self.db.list_corpus_docs(Some("active"))?;
            emit_progress(
                &progress,
                "corpus_scan",
                1,
                1,
                format!(
                    "个人语料准备就绪：本次新增 {docs_ingested} 篇，累计有效文档 {} 篇",
                    active_docs.len()
                ),
            );
            if active_docs.is_empty() && checkpoint.bookmark_clusters.is_empty() {
                let err = CoreError::InvalidInput(
                    "暂无本地个人文档或社媒收藏，无法生成关注点".to_owned(),
                );
                self.save_job_state(
                    &job_id,
                    &started_at,
                    "failed",
                    &checkpoint,
                    None,
                    Some(err.to_string()),
                )?;
                return Err(err);
            }
            let batch_size = opts.batch_size.max(1);
            let chunks: Vec<&[CorpusDocRow]> = active_docs.chunks(batch_size).collect();
            let total_batches = chunks.len();

            let current_fingerprint = ColdStartCheckpoint::fingerprint_docs(&active_docs);
            let has_invalid_maps = checkpoint
                .doc_maps
                .iter()
                .any(|m| serde_json::from_value::<P01DocMapOutput>(m.clone()).is_err());
            let batch_size_changed =
                checkpoint.completed_doc_batches > 0 && checkpoint.batch_size != batch_size;
            let corpus_changed = checkpoint.completed_doc_batches > 0
                && checkpoint.corpus_fingerprint != current_fingerprint;
            if has_invalid_maps
                || batch_size_changed
                || corpus_changed
                || checkpoint.doc_maps.len() != checkpoint.completed_doc_batches
            {
                warn!(
                    job_id = %job_id,
                    completed = checkpoint.completed_doc_batches,
                    maps = checkpoint.doc_maps.len(),
                    prev_batch_size = checkpoint.batch_size,
                    batch_size,
                    has_invalid_maps,
                    corpus_changed,
                    "resetting incompatible or corrupted P01 doc_map checkpoint"
                );
                checkpoint.completed_doc_batches = 0;
                checkpoint.doc_maps.clear();
                checkpoint.reduce_round = 0;
                checkpoint.reduce_inputs.clear();
                checkpoint.reduce_outputs.clear();
                checkpoint.reduce_completed_chunks = 0;
                emit_progress(
                    &progress,
                    "doc_map",
                    0,
                    total_batches,
                    "检测到旧检查点存在异常批次、语料变化或批大小变化，将重新执行 P01 文档提炼…",
                );
            }
            checkpoint.batch_size = batch_size;
            checkpoint.corpus_fingerprint = current_fingerprint;

            if total_batches == 0 {
                emit_progress(
                    &progress,
                    "doc_map",
                    1,
                    1,
                    format!(
                        "无本地文档，直接使用 {} 个社媒收藏聚类进入关注点归约",
                        checkpoint.bookmark_clusters.len()
                    ),
                );
            } else if checkpoint.completed_doc_batches > 0 {
                emit_progress(
                    &progress,
                    "doc_map",
                    checkpoint.completed_doc_batches.min(total_batches),
                    total_batches,
                    format!(
                        "断点续传：已复用 {}/{} 个 P01 文档提取批次",
                        checkpoint.completed_doc_batches.min(total_batches),
                        total_batches
                    ),
                );
            }

            let mut pending_batches: VecDeque<usize> =
                (checkpoint.completed_doc_batches..total_batches).collect();
            let mut buffered_maps: HashMap<usize, Value> = HashMap::new();
            let mut join_set: tokio::task::JoinSet<(
                usize,
                LlmConcurrencyPermit,
                Result<P01DocMapOutput>,
            )> = tokio::task::JoinSet::new();
            let mut last_logged_lowered: Option<(usize, usize)> = None;

            if !pending_batches.is_empty() {
                let done_before = checkpoint.completed_doc_batches + buffered_maps.len();
                let global_limit = self.llm.current_concurrency();
                let global_in_flight = self.llm.in_flight_concurrency();
                emit_progress(
                    &progress,
                    "doc_map",
                    done_before,
                    total_batches,
                    format!(
                        "P01 文档语义提取（全局并发 {global_in_flight}/{global_limit}）：排队处理剩余 {} 批（已完成 {done_before}/{total_batches}）…",
                        pending_batches.len()
                    ),
                );
            }

            while !pending_batches.is_empty() || !join_set.is_empty() {
                tokio::select! {
                    biased;

                    Some(joined) = join_set.join_next(), if !join_set.is_empty() => {
                        match joined {
                            Ok((idx, permit, Ok(map_out))) => {
                                drop(permit);
                                buffered_maps.insert(idx, serde_json::to_value(&map_out)?);

                                let mut checkpoint_advanced = false;
                                while let Some(val) =
                                    buffered_maps.remove(&checkpoint.completed_doc_batches)
                                {
                                    checkpoint.doc_maps.push(val);
                                    checkpoint.completed_doc_batches += 1;
                                    checkpoint_advanced = true;
                                }
                                if checkpoint_advanced {
                                    self.save_job_state(
                                        &job_id,
                                        &started_at,
                                        "running",
                                        &checkpoint,
                                        None,
                                        None,
                                    )?;
                                }

                                let done_now =
                                    checkpoint.completed_doc_batches + buffered_maps.len();
                                let global_limit = self.llm.current_concurrency();
                                let global_in_flight = self.llm.in_flight_concurrency();
                                emit_progress(
                                    &progress,
                                    "doc_map",
                                    done_now,
                                    total_batches,
                                    format!(
                                        "P01 文档语义提取（全局并发 {global_in_flight}/{global_limit}）：已完成 {done_now}/{total_batches} 批"
                                    ),
                                );
                            }
                            Ok((idx, permit, Err(err))) => {
                                let backoff =
                                    self.llm.backoff_concurrency_from(permit.acquired_limit());
                                drop(permit);
                                let done_now =
                                    checkpoint.completed_doc_batches + buffered_maps.len();
                                match backoff {
                                    ConcurrencyBackoff::SteppedDown { prev, next } => {
                                        last_logged_lowered = Some((prev, next));
                                        warn!(
                                            batch_idx = idx + 1,
                                            prev_concurrency = prev,
                                            next_concurrency = next,
                                            error = %err,
                                            "P01 LLM batch failed; stepping down global concurrency and retrying"
                                        );
                                        emit_progress(
                                            &progress,
                                            "doc_map",
                                            done_now,
                                            total_batches,
                                            format!(
                                                "P01 第 {} 批出错，全局 LLM 并发上限由 {prev} 降至 {next}，重新入队重试：{err}",
                                                idx + 1
                                            ),
                                        );
                                        pending_batches.push_front(idx);
                                    }
                                    ConcurrencyBackoff::AlreadyLowered { prev, current } => {
                                        warn!(
                                            batch_idx = idx + 1,
                                            observed_concurrency = prev,
                                            current_concurrency = current,
                                            error = %err,
                                            "P01 LLM batch failed after global concurrency was lowered; retrying"
                                        );
                                        if last_logged_lowered != Some((prev, current)) {
                                            last_logged_lowered = Some((prev, current));
                                            emit_progress(
                                                &progress,
                                                "doc_map",
                                                done_now,
                                                total_batches,
                                                format!(
                                                    "P01 第 {} 批出错（全局并发已由 {prev} 降至 {current}），重新入队重试：{err}",
                                                    idx + 1
                                                ),
                                            );
                                        }
                                        pending_batches.push_front(idx);
                                    }
                                    ConcurrencyBackoff::AtMinimum => {
                                        join_set.abort_all();
                                        self.save_job_state(
                                            &job_id,
                                            &started_at,
                                            "failed",
                                            &checkpoint,
                                            None,
                                            Some(err.to_string()),
                                        )?;
                                        return Err(err);
                                    }
                                }
                            }
                            Err(join_err) => {
                                join_set.abort_all();
                                let err = CoreError::Internal(format!(
                                    "P01 doc_map worker panicked: {join_err}"
                                ));
                                self.save_job_state(
                                    &job_id,
                                    &started_at,
                                    "failed",
                                    &checkpoint,
                                    None,
                                    Some(err.to_string()),
                                )?;
                                return Err(err);
                            }
                        }
                    }

                    permit = self.llm.acquire_concurrency_permit(), if !pending_batches.is_empty() => {
                        let Some(idx) = pending_batches.pop_front() else {
                            drop(permit);
                            continue;
                        };
                        let chunk = chunks[idx];
                        let docs_payload: Vec<Value> = chunk
                            .iter()
                            .map(|d| {
                                let content: String =
                                    d.extracted_text.chars().take(DOC_MAP_MAX_CHARS).collect();
                                json!({
                                    "doc_id": d.id,
                                    "path": d.path,
                                    "title": d.title,
                                    "word_count": d.word_count,
                                    "content": content,
                                })
                            })
                            .collect();
                        let prompt = p01_cold_start_doc_map(
                            idx + 1,
                            total_batches,
                            &serde_json::to_string(&docs_payload)?,
                        );
                        let llm = self.llm.clone();
                        let prio = crate::llm::current_llm_priority();
                        join_set.spawn(crate::llm::with_llm_priority(prio, async move {
                            let (permit, res) = LlmClient::run_with_permit(permit, async move {
                                llm.chat_json::<P01DocMapOutput>(&prompt.system, &prompt.user)
                                    .await
                            })
                            .await;
                            (idx, permit, res)
                        }));
                    }
                }
            }

            let mut final_doc_maps = checkpoint.doc_maps.clone();
            if compact_json_chars(&final_doc_maps) > P02_REDUCE_CHAR_BUDGET
                && final_doc_maps.len() > 1
            {
                if checkpoint.reduce_inputs.is_empty() {
                    checkpoint.reduce_round = 1;
                    checkpoint.reduce_inputs = final_doc_maps;
                    checkpoint.reduce_outputs.clear();
                    checkpoint.reduce_completed_chunks = 0;
                    self.save_job_state(&job_id, &started_at, "running", &checkpoint, None, None)?;
                }

                while compact_json_chars(&checkpoint.reduce_inputs) > P02_REDUCE_CHAR_BUDGET
                    && checkpoint.reduce_inputs.len() > 1
                    && checkpoint.reduce_round <= MAX_P02_REDUCE_ROUNDS
                {
                    let chunks = partition_doc_maps_for_budget(
                        &checkpoint.reduce_inputs,
                        P02_REDUCE_CHAR_BUDGET,
                    );
                    if chunks.len() >= checkpoint.reduce_inputs.len() {
                        break;
                    }
                    let total_chunks = chunks.len();
                    let round = checkpoint.reduce_round;
                    if checkpoint.reduce_completed_chunks > 0 {
                        emit_progress(
                            &progress,
                            "profile_reduce",
                            checkpoint.reduce_completed_chunks.min(total_chunks),
                            total_chunks,
                            format!(
                                "断点续传：P02 第 {round} 轮分层归并已复用 {}/{total_chunks} 组",
                                checkpoint.reduce_completed_chunks.min(total_chunks)
                            ),
                        );
                    }
                    let mut pending_chunks: VecDeque<usize> =
                        (checkpoint.reduce_completed_chunks..total_chunks).collect();
                    let mut buffered_merged: HashMap<usize, Value> = HashMap::new();
                    let mut join_set: tokio::task::JoinSet<(
                        usize,
                        LlmConcurrencyPermit,
                        Result<P01DocMapOutput>,
                    )> = tokio::task::JoinSet::new();
                    let mut last_logged_lowered: Option<(usize, usize)> = None;

                    if !pending_chunks.is_empty() {
                        let done_before =
                            checkpoint.reduce_completed_chunks + buffered_merged.len();
                        let global_limit = self.llm.current_concurrency();
                        let global_in_flight = self.llm.in_flight_concurrency();
                        emit_progress(
                            &progress,
                            "profile_reduce",
                            done_before,
                            total_chunks,
                            format!(
                                "P02 分层归并（第 {round} 轮，全局并发 {global_in_flight}/{global_limit}）：排队合并剩余 {} 组（已完成 {done_before}/{total_chunks}）…",
                                pending_chunks.len()
                            ),
                        );
                    }

                    while !pending_chunks.is_empty() || !join_set.is_empty() {
                        tokio::select! {
                            biased;

                            Some(joined) = join_set.join_next(), if !join_set.is_empty() => {
                                match joined {
                                    Ok((chunk_idx, permit, Ok(merged))) => {
                                        drop(permit);
                                        buffered_merged
                                            .insert(chunk_idx, serde_json::to_value(&merged)?);

                                        let mut advanced = false;
                                        while let Some(val) = buffered_merged
                                            .remove(&checkpoint.reduce_completed_chunks)
                                        {
                                            checkpoint.reduce_outputs.push(val);
                                            checkpoint.reduce_completed_chunks += 1;
                                            advanced = true;
                                        }
                                        if advanced {
                                            self.save_job_state(
                                                &job_id,
                                                &started_at,
                                                "running",
                                                &checkpoint,
                                                None,
                                                None,
                                            )?;
                                        }

                                        let done_now = checkpoint.reduce_completed_chunks
                                            + buffered_merged.len();
                                        let global_limit = self.llm.current_concurrency();
                                        let global_in_flight = self.llm.in_flight_concurrency();
                                        emit_progress(
                                            &progress,
                                            "profile_reduce",
                                            done_now,
                                            total_chunks,
                                            format!(
                                                "P02 分层归并（第 {round} 轮，全局并发 {global_in_flight}/{global_limit}）：已完成 {done_now}/{total_chunks} 组"
                                            ),
                                        );
                                    }
                                    Ok((chunk_idx, permit, Err(err))) => {
                                        let backoff = self
                                            .llm
                                            .backoff_concurrency_from(permit.acquired_limit());
                                        drop(permit);
                                        let done_now = checkpoint.reduce_completed_chunks
                                            + buffered_merged.len();
                                        match backoff {
                                            ConcurrencyBackoff::SteppedDown { prev, next } => {
                                                last_logged_lowered = Some((prev, next));
                                                warn!(
                                                    round,
                                                    chunk_idx = chunk_idx + 1,
                                                    prev_concurrency = prev,
                                                    next_concurrency = next,
                                                    error = %err,
                                                    "P02 merge chunk failed; stepping down global concurrency and retrying"
                                                );
                                                emit_progress(
                                                    &progress,
                                                    "profile_reduce",
                                                    done_now,
                                                    total_chunks,
                                                    format!(
                                                        "P02 第 {} 组归并出错，全局 LLM 并发上限由 {prev} 降至 {next}，重新入队重试：{err}",
                                                        chunk_idx + 1
                                                    ),
                                                );
                                                pending_chunks.push_front(chunk_idx);
                                            }
                                            ConcurrencyBackoff::AlreadyLowered {
                                                prev,
                                                current,
                                            } => {
                                                warn!(
                                                    round,
                                                    chunk_idx = chunk_idx + 1,
                                                    observed_concurrency = prev,
                                                    current_concurrency = current,
                                                    error = %err,
                                                    "P02 merge chunk failed after global concurrency was lowered; retrying"
                                                );
                                                if last_logged_lowered != Some((prev, current)) {
                                                    last_logged_lowered = Some((prev, current));
                                                    emit_progress(
                                                        &progress,
                                                        "profile_reduce",
                                                        done_now,
                                                        total_chunks,
                                                        format!(
                                                            "P02 第 {} 组归并出错（全局并发已由 {prev} 降至 {current}），重新入队重试：{err}",
                                                            chunk_idx + 1
                                                        ),
                                                    );
                                                }
                                                pending_chunks.push_front(chunk_idx);
                                            }
                                            ConcurrencyBackoff::AtMinimum => {
                                                join_set.abort_all();
                                                self.save_job_state(
                                                    &job_id,
                                                    &started_at,
                                                    "failed",
                                                    &checkpoint,
                                                    None,
                                                    Some(err.to_string()),
                                                )?;
                                                return Err(err);
                                            }
                                        }
                                    }
                                    Err(join_err) => {
                                        join_set.abort_all();
                                        let err = CoreError::Internal(format!(
                                            "P02 merge worker panicked: {join_err}"
                                        ));
                                        self.save_job_state(
                                            &job_id,
                                            &started_at,
                                            "failed",
                                            &checkpoint,
                                            None,
                                            Some(err.to_string()),
                                        )?;
                                        return Err(err);
                                    }
                                }
                            }

                            permit = self.llm.acquire_concurrency_permit(), if !pending_chunks.is_empty() => {
                                let Some(chunk_idx) = pending_chunks.pop_front() else {
                                    drop(permit);
                                    continue;
                                };
                                let merge_prompt = p02_cold_start_doc_map_merge(
                                    round,
                                    chunk_idx + 1,
                                    total_chunks,
                                    &serde_json::to_string(&chunks[chunk_idx])?,
                                );
                                let llm = self.llm.clone();
                                let prio = crate::llm::current_llm_priority();
                                join_set.spawn(crate::llm::with_llm_priority(prio, async move {
                                    let (permit, res) =
                                        LlmClient::run_with_permit(permit, async move {
                                            llm.chat_json::<P01DocMapOutput>(
                                                &merge_prompt.system,
                                                &merge_prompt.user,
                                            )
                                            .await
                                        })
                                        .await;
                                    (chunk_idx, permit, res)
                                }));
                            }
                        }
                    }
                    checkpoint.reduce_inputs = std::mem::take(&mut checkpoint.reduce_outputs);
                    checkpoint.reduce_completed_chunks = 0;
                    checkpoint.reduce_round += 1;
                    self.save_job_state(&job_id, &started_at, "running", &checkpoint, None, None)?;
                }

                final_doc_maps = checkpoint.reduce_inputs.clone();
            }

            let reduce_maps_json =
                serialize_doc_maps_within_budget(&final_doc_maps, P02_REDUCE_CHAR_BUDGET)?;
            let reduce_bookmarks_json = serde_json::to_string(&checkpoint.bookmark_clusters)?;
            emit_progress(
                &progress,
                "profile_reduce",
                0,
                1,
                format!(
                    "P02 认知归约：正在汇总 {} 组文档提炼结果（{} 字符）与 {} 个收藏聚类，生成分层关注点与认知画像…",
                    final_doc_maps.len(),
                    reduce_maps_json.chars().count(),
                    checkpoint.bookmark_clusters.len()
                ),
            );
            let reduce_prompt =
                p02_cold_start_profile_reduce(&reduce_maps_json, &reduce_bookmarks_json);
            let reduced: P02ReduceOutput = match self
                .llm
                .chat_json(&reduce_prompt.system, &reduce_prompt.user)
                .await
            {
                Ok(v) => v,
                Err(err) => {
                    self.save_job_state(
                        &job_id,
                        &started_at,
                        "failed",
                        &checkpoint,
                        None,
                        Some(err.to_string()),
                    )?;
                    return Err(err);
                }
            };

            let generated_interests = reduced.interests;
            let skip_wiki_seed = opts.skip_wiki_seed;
            let update_outcome =
                crate::config::update_interests(&self.paths, |existing_interests| {
                    let merged =
                        merge_preserved_interests(existing_interests, generated_interests);
                    if skip_wiki_seed
                        && existing_interests.has_interest_nodes()
                        && !merged.has_interest_nodes()
                    {
                        return (
                            false,
                            Err("P02 增量重算未返回任何有效关注点，已保留既有关注点配置"),
                        );
                    }
                    let counts = (merged.directions.len(), merged.all_nodes().len());
                    *existing_interests = merged;
                    (true, Ok(counts))
                })?;
            let (dirs_cnt, nodes_cnt) = match update_outcome {
                Ok(counts) => counts,
                Err(msg) => {
                    let err = CoreError::Llm(msg.to_owned());
                    self.save_job_state(
                        &job_id,
                        &started_at,
                        "failed",
                        &checkpoint,
                        None,
                        Some(err.to_string()),
                    )?;
                    return Err(err);
                }
            };

            let existing_profile = load_profile(&self.paths).unwrap_or_default();
            let existing_profile_empty = existing_profile.worldview.is_empty()
                && existing_profile.stances.is_empty()
                && existing_profile.criteria.is_empty()
                && existing_profile.writing_style.summary.trim().is_empty()
                && existing_profile.writing_style.tone.trim().is_empty()
                && existing_profile.writing_style.structure_rules.is_empty()
                && existing_profile.writing_style.ppt_rules.is_empty()
                && existing_profile.writing_style.samples.is_empty();
            let (worldview_cnt, stances_cnt, profile_preserved) = if existing_profile_empty {
                save_profile(&self.paths, &reduced.profile)?;
                (
                    reduced.profile.worldview.len(),
                    reduced.profile.stances.len(),
                    false,
                )
            } else {
                (
                    existing_profile.worldview.len(),
                    existing_profile.stances.len(),
                    true,
                )
            };
            checkpoint.step_a_done = true;
            self.save_job_state(&job_id, &started_at, "running", &checkpoint, None, None)?;
            emit_progress(
                &progress,
                "profile_reduce",
                1,
                1,
                if profile_preserved {
                    format!(
                        "P02 归约完成：生成 {dirs_cnt} 个关注方向 / {nodes_cnt} 个关注点，保留已有个人画像（{worldview_cnt} 条世界观 / {stances_cnt} 条个人观点）"
                    )
                } else {
                    format!(
                        "P02 归约完成：生成 {dirs_cnt} 个关注方向 / {nodes_cnt} 个关注点，{worldview_cnt} 条世界观 / {stances_cnt} 条个人观点"
                    )
                },
            );
        }

        // ---- Step B: Initial Wiki population ----
        if opts.skip_wiki_seed && !checkpoint.step_b_done {
            checkpoint.step_b_done = true;
            self.save_job_state(&job_id, &started_at, "running", &checkpoint, None, None)?;
        }
        if !checkpoint.step_b_done {
            if let Some(updater) = &self.wiki_updater {
                let seed_limit = opts.initial_wiki_seed_limit.max(1);
                let active_docs = self.db.list_corpus_docs(Some("active"))?;
                let doc_seed_total = active_docs.len().min(seed_limit);
                let bm_batches: Vec<&[Value]> = checkpoint
                    .bookmark_clusters
                    .chunks(BOOKMARK_WIKI_BATCH_SIZE)
                    .collect();
                let bm_batch_total = bm_batches.len();
                let total_wiki_steps = (doc_seed_total + bm_batch_total).max(1);
                let mut completed_wiki_steps = checkpoint
                    .processed_doc_ids
                    .len()
                    .min(doc_seed_total)
                    + checkpoint.step_b_bookmark_batches_done.min(bm_batch_total);

                if doc_seed_total + bm_batch_total > 0 {
                    emit_progress(
                        &progress,
                        "wiki_seed",
                        completed_wiki_steps,
                        total_wiki_steps,
                        format!(
                            "开始初始化 LLM Wiki：待演化 {} 篇个人文档 + {} 批收藏聚类",
                            doc_seed_total, bm_batch_total
                        ),
                    );
                }

                for doc in &active_docs {
                    if checkpoint.processed_doc_ids.len() >= seed_limit {
                        break;
                    }
                    if checkpoint.processed_doc_ids.iter().any(|id| id == &doc.id) {
                        continue;
                    }
                    emit_progress(
                        &progress,
                        "wiki_seed",
                        completed_wiki_steps,
                        total_wiki_steps,
                        format!(
                            "正在将个人文档写入 Wiki（{}/{}）：{}",
                            completed_wiki_steps + 1,
                            total_wiki_steps,
                            doc.title
                        ),
                    );
                    let job = WikiEvolveJob {
                        trigger_kind: WikiTriggerKind::PersonalDoc,
                        source: WikiSourcePayload {
                            source_id: doc.id.clone(),
                            kind: "personal_doc".to_owned(),
                            title: doc.title.clone(),
                            locator: format!("corpus://{}", doc.id),
                            author: None,
                            content: doc.extracted_text.chars().take(DOC_MAP_MAX_CHARS).collect(),
                            user_note: None,
                        },
                        hint_query: Some(doc.title.clone()),
                    };
                    if let Err(err) = updater.enqueue(job).await {
                        warn!(doc_id = %doc.id, "cold-start wiki seed failed: {err}");
                        self.save_job_state(
                            &job_id,
                            &started_at,
                            "failed",
                            &checkpoint,
                            None,
                            Some(err.to_string()),
                        )?;
                        return Err(err);
                    }
                    checkpoint.processed_doc_ids.push(doc.id.clone());
                    checkpoint.wiki_seeded_count += 1;
                    completed_wiki_steps += 1;
                    self.save_job_state(
                        &job_id,
                        &started_at,
                        "running",
                        &checkpoint,
                        None,
                        None,
                    )?;
                    emit_progress(
                        &progress,
                        "wiki_seed",
                        completed_wiki_steps,
                        total_wiki_steps,
                        format!(
                            "完成文档 Wiki 演化（{}/{}）：{}",
                            completed_wiki_steps, total_wiki_steps, doc.title
                        ),
                    );
                }

                // Seed high-signal bookmark clusters across platforms in bounded batches
                // strictly as ColdStartBookmark (NO `[MY_STANCE]`).
                for (batch_idx, batch) in bm_batches.iter().enumerate() {
                    if batch_idx < checkpoint.step_b_bookmark_batches_done {
                        continue;
                    }
                    emit_progress(
                        &progress,
                        "wiki_seed",
                        completed_wiki_steps,
                        total_wiki_steps,
                        format!(
                            "正在将社媒收藏聚类写入 Wiki（批次 {}/{}，总进度 {}/{}）…",
                            batch_idx + 1,
                            bm_batch_total,
                            completed_wiki_steps + 1,
                            total_wiki_steps
                        ),
                    );
                    let job = WikiEvolveJob {
                        trigger_kind: WikiTriggerKind::ColdStartBookmark,
                        source: WikiSourcePayload {
                            source_id: format!("cold_start_bookmarks_batch_{}", batch_idx + 1),
                            kind: "bookmark".to_owned(),
                            title: format!("历史社媒收藏主题聚类（批次 {}）", batch_idx + 1),
                            locator: format!("bookmarks://cold_start/batch_{}", batch_idx + 1),
                            author: None,
                            content: serde_json::to_string(batch)?,
                            user_note: None,
                        },
                        hint_query: None,
                    };
                    if let Err(err) = updater.enqueue(job).await {
                        warn!(
                            batch = batch_idx + 1,
                            "cold-start bookmark wiki seed failed: {err}"
                        );
                        self.save_job_state(
                            &job_id,
                            &started_at,
                            "failed",
                            &checkpoint,
                            None,
                            Some(err.to_string()),
                        )?;
                        return Err(err);
                    }
                    checkpoint.wiki_seeded_count += 1;
                    checkpoint.step_b_bookmark_batches_done = batch_idx + 1;
                    completed_wiki_steps += 1;
                    self.save_job_state(
                        &job_id,
                        &started_at,
                        "running",
                        &checkpoint,
                        None,
                        None,
                    )?;
                    emit_progress(
                        &progress,
                        "wiki_seed",
                        completed_wiki_steps,
                        total_wiki_steps,
                        format!(
                            "完成收藏聚类 Wiki 演化（批次 {}/{}，总进度 {}/{}）",
                            batch_idx + 1,
                            bm_batch_total,
                            completed_wiki_steps,
                            total_wiki_steps
                        ),
                    );
                }
            }
            checkpoint.step_b_done = true;
            self.save_job_state(&job_id, &started_at, "running", &checkpoint, None, None)?;
        }

        // ---- Step C: Ensure default methodology.md & config files ----
        if !checkpoint.step_c_done {
            ensure_default_configs(&self.paths)?;
            checkpoint.step_c_done = true;
        }

        // ---- Step D: Initialize Rocchio prior & v1 interest persona when wired ----
        if let Some(interest_model) = &self.interest_model {
            emit_progress(
                &progress,
                "interest_bootstrap",
                0,
                1,
                "正在初始化本地兴趣原型与首版自然语言兴趣画像…",
            );
            let catalog = match &self.profile_catalog {
                Some(cat) => Arc::clone(cat),
                None => Arc::new(ContentProfileCatalog::load(self.paths.clone(), None)?),
            };
            let domain = InterestDomain::new(
                self.paths.clone(),
                Arc::clone(&self.db),
                self.llm.clone(),
                Arc::clone(interest_model),
                catalog,
            );
            if let Err(err) = domain.bootstrap_after_cold_start().await {
                self.save_job_state(
                    &job_id,
                    &started_at,
                    "failed",
                    &checkpoint,
                    None,
                    Some(err.to_string()),
                )?;
                return Err(err);
            }
            emit_progress(
                &progress,
                "interest_bootstrap",
                1,
                1,
                "本地兴趣原型与首版兴趣画像初始化完成",
            );
        }

        // ---- Step E: Auto-classify imported RSS sources into enabled Content Profiles ----
        if let Err(err) = self.classify_rss_sources(progress.clone()).await {
            warn!("cold-start RSS source auto-classification skipped due to error: {err}");
            emit_progress(
                &progress,
                "rss_classify",
                1,
                1,
                format!("RSS 订阅源自动分类跳过：{err}"),
            );
        }

        let final_interests = load_interests(&self.paths)?;
        let result = ColdStartResult {
            job_id: job_id.clone(),
            docs_ingested,
            bookmarks_ingested,
            directions_count: final_interests.directions.len(),
            interest_nodes_count: final_interests.all_nodes().len(),
            wiki_commits: checkpoint.wiki_seeded_count,
        };

        self.save_job_state(
            &job_id,
            &started_at,
            "completed",
            &checkpoint,
            Some(serde_json::to_string(&result)?),
            None,
        )?;
        emit_progress(
            &progress,
            "finalize",
            1,
            1,
            format!(
                "关注点生成完成：{} 个方向 / {} 个关注点 / {} 次 Wiki 提交",
                result.directions_count, result.interest_nodes_count, result.wiki_commits
            ),
        );
        info!(job_id = %job_id, "cold-start completed");
        Ok(result)
    }

    /// Automatically classifies imported RSS sources that do not yet have a valid enabled
    /// `profile_route` into the currently enabled Content Profiles via batched `P28` LLM calls.
    pub async fn classify_rss_sources(
        &self,
        progress: Option<mpsc::Sender<SyncProgress>>,
    ) -> Result<RssClassifySummary> {
        let rss_sources = self.db.list_sources(Some("rss"))?;
        if rss_sources.is_empty() {
            return Ok(RssClassifySummary::default());
        }

        let catalog = match &self.profile_catalog {
            Some(cat) => Arc::clone(cat),
            None => match ContentProfileCatalog::load(self.paths.clone(), None) {
                Ok(cat) => Arc::new(cat),
                Err(err) => {
                    warn!("skip rss auto-classification: failed to load profile catalog: {err}");
                    return Ok(RssClassifySummary {
                        total_rss: rss_sources.len(),
                        ..Default::default()
                    });
                }
            },
        };

        let snap = catalog.snapshot();
        let profile_options: Vec<P28ProfileOption> = snap
            .profiles
            .iter()
            .filter(|p| snap.config.policy_for(&p.definition.id).enabled)
            .map(|p| P28ProfileOption {
                id: p.definition.id.clone(),
                name: p.definition.display_name().to_owned(),
                match_md: p.match_md.clone(),
            })
            .collect();
        if profile_options.is_empty() {
            return Ok(RssClassifySummary {
                total_rss: rss_sources.len(),
                ..Default::default()
            });
        }
        let valid_profile_ids: Vec<&str> = profile_options.iter().map(|p| p.id.as_str()).collect();

        struct PendingSource {
            id: String,
            cfg_obj: serde_json::Map<String, Value>,
            candidate: P28RssSourceCandidate,
        }

        let mut summary = RssClassifySummary {
            total_rss: rss_sources.len(),
            ..Default::default()
        };
        let mut pending: Vec<PendingSource> = Vec::new();
        for src in rss_sources {
            let mut cfg_obj = serde_json::from_str::<Value>(&src.config_json)
                .ok()
                .and_then(|v| v.as_object().cloned())
                .unwrap_or_default();
            if let Some(existing_route) = parse_profile_route(cfg_obj.get("profile_route"))
                && valid_profile_ids.contains(&existing_route.as_str())
            {
                summary.already_classified += 1;
                continue;
            }
            // Drop stale/disabled route before re-classification.
            cfg_obj.remove("profile_route");
            let xml_url = cfg_obj
                .get("xml_url")
                .or_else(|| cfg_obj.get("url"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let title = cfg_obj
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| xml_url.clone());
            let html_url = cfg_obj
                .get("html_url")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let category = cfg_obj
                .get("category")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            pending.push(PendingSource {
                id: src.id.clone(),
                cfg_obj,
                candidate: P28RssSourceCandidate {
                    source_id: src.id,
                    title,
                    xml_url,
                    html_url,
                    category,
                    sample_titles: Vec::new(),
                },
            });
        }

        if pending.is_empty() {
            emit_progress(
                &progress,
                "rss_classify",
                summary.total_rss,
                summary.total_rss,
                format!(
                    "所有 {} 个 RSS 订阅源均已有有效内容分类，无需重新鉴别",
                    summary.total_rss
                ),
            );
            return Ok(summary);
        }

        if !self.llm.is_usable() {
            emit_progress(
                &progress,
                "rss_classify",
                0,
                pending.len(),
                format!("未配置可用 LLM，跳过 {} 个 RSS 订阅源的自动分类鉴别", pending.len()),
            );
            return Ok(summary);
        }

        let pending_ids: Vec<String> = pending.iter().map(|p| p.id.clone()).collect();
        if let Ok(title_map) = self.db.list_recent_titles_for_sources(&pending_ids, 3) {
            for item in &mut pending {
                if let Some(titles) = title_map.get(&item.id) {
                    item.candidate.sample_titles = titles.clone();
                }
            }
        }

        let pending_total = pending.len();
        emit_progress(
            &progress,
            "rss_classify",
            0,
            pending_total,
            format!("正在自动鉴别 {pending_total} 个导入 RSS 订阅源的内容分类…"),
        );

        let batch_ranges: Vec<(usize, usize)> = (0..pending_total)
            .step_by(P28_BATCH_SIZE)
            .map(|start| (start, (start + P28_BATCH_SIZE).min(pending_total)))
            .collect();
        let total_batches = batch_ranges.len();
        let mut prompts = Vec::with_capacity(total_batches);
        for &(start, end) in &batch_ranges {
            let cands: Vec<P28RssSourceCandidate> =
                pending[start..end].iter().map(|p| p.candidate.clone()).collect();
            prompts.push(p28_rss_source_profile_classify(&profile_options, &cands)?);
        }

        let mut batch_results: Vec<(usize, Result<String>)> = Vec::new();
        let llm_ref = &self.llm;
        run_llm_queue(
            llm_ref,
            total_batches,
            |bi| {
                let llm = llm_ref.clone();
                let prompt = prompts[bi].clone();
                async move {
                    let (_val, trace) = llm
                        .chat_json_with_trace::<Value>(&prompt.system, &prompt.user)
                        .await?;
                    Ok(trace.raw_output)
                }
            },
            |bi, res| batch_results.push((bi, res)),
        )
        .await;

        batch_results.sort_by_key(|(bi, _)| *bi);
        let mut processed = 0usize;
        for (bi, res) in batch_results {
            let (start, end) = batch_ranges[bi];
            let slice = &mut pending[start..end];
            let cands: Vec<P28RssSourceCandidate> =
                slice.iter().map(|p| p.candidate.clone()).collect();
            match res {
                Ok(raw_output) => match parse_p28_response(&raw_output, &cands, &valid_profile_ids) {
                    Ok(classified_list) => {
                        let mut matched_indices = vec![false; slice.len()];
                        for entry in classified_list {
                            if let Some(target) = slice.get_mut(entry.index) {
                                matched_indices[entry.index] = true;
                                target
                                    .cfg_obj
                                    .insert("profile_route".to_owned(), json!(entry.profile_id));
                                let updated_json = Value::Object(target.cfg_obj.clone()).to_string();
                                self.db.update_source_config_json(&target.id, &updated_json)?;
                                summary.classified += 1;
                            }
                        }
                        let missed = matched_indices.iter().filter(|&&m| !m).count();
                        summary.failed += missed;
                    }
                    Err(err) => {
                        warn!(batch = bi + 1, "P28 RSS classification parse failed: {err}");
                        summary.failed += slice.len();
                    }
                },
                Err(err) => {
                    warn!(batch = bi + 1, "P28 RSS classification LLM call failed: {err}");
                    summary.failed += slice.len();
                }
            }
            processed += slice.len();
            emit_progress(
                &progress,
                "rss_classify",
                processed,
                pending_total,
                format!(
                    "RSS 订阅源分类进度（批次 {}/{total_batches}）：已归类 {}/{pending_total}",
                    bi + 1,
                    summary.classified
                ),
            );
        }

        emit_progress(
            &progress,
            "rss_classify",
            pending_total,
            pending_total,
            format!(
                "RSS 订阅源自动分类完成：已归类 {}/{pending_total} 个源（保留既有分类 {} 个）",
                summary.classified, summary.already_classified
            ),
        );
        info!(
            total = summary.total_rss,
            already_classified = summary.already_classified,
            classified = summary.classified,
            failed = summary.failed,
            "RSS source auto-classification completed"
        );
        Ok(summary)
    }

    /// Copies a user-uploaded document into `<data_dir>/uploads/`, indexes it into SQLite,
    /// and optionally enqueues a `UserUpload` evolution job into `WikiUpdater`.
    pub async fn ingest_uploaded_doc(&self, source_path: &Path) -> Result<CorpusDocRow> {
        self.paths.ensure_dirs()?;
        if !source_path.is_file() {
            return Err(CoreError::NotFound(format!(
                "upload file `{}` does not exist",
                source_path.display()
            )));
        }

        let target_path = if source_path.starts_with(self.paths.uploads_dir()) {
            source_path.to_path_buf()
        } else {
            let file_name = source_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("upload.md");
            let dest = self
                .paths
                .uploads_dir()
                .join(format!("{}-{file_name}", Uuid::new_v4().simple()));
            fs::copy(source_path, &dest)?;
            dest
        };

        let parsed = parse_file(&target_path)
            .map_err(|e| CoreError::InvalidInput(format!("failed to parse uploaded doc: {e}")))?;
        let doc_id = self.upsert_parsed_doc(&parsed, "uploaded")?;
        let row = self
            .db
            .get_corpus_doc(&doc_id)?
            .ok_or_else(|| CoreError::Internal("uploaded corpus doc missing after upsert".to_owned()))?;

        if let Some(updater) = &self.wiki_updater {
            let job = WikiEvolveJob {
                trigger_kind: WikiTriggerKind::UserUpload,
                source: WikiSourcePayload {
                    source_id: row.id.clone(),
                    kind: "personal_doc".to_owned(),
                    title: row.title.clone(),
                    locator: format!("corpus://{}", row.id),
                    author: None,
                    content: row.extracted_text.chars().take(DOC_MAP_MAX_CHARS).collect(),
                    user_note: None,
                },
                hint_query: Some(row.title.clone()),
            };
            updater.enqueue(job).await?;
        }

        Ok(row)
    }

    /// Reconciles watched directories against `corpus_docs`:
    /// - Marks deleted source files as `status = 'source_missing'` while preserving all Wiki pages/citations.
    /// - Incrementally ingests newly added or modified files.
    pub fn reconcile_watched_dirs(
        &self,
        watched_dirs: &[PathBuf],
    ) -> Result<ReconcileCorpusReport> {
        let active_docs = self.db.list_corpus_docs(Some("active"))?;
        let known_watched_paths: Vec<PathBuf> = active_docs
            .iter()
            .filter(|doc| doc.origin == "watched_dir")
            .map(|doc| PathBuf::from(&doc.path))
            .filter(|path| {
                watched_dirs.is_empty() || watched_dirs.iter().any(|dir| path.starts_with(dir))
            })
            .collect();

        let missing_paths = detect_missing_sources(&known_watched_paths);
        let marked_missing = self.db.mark_corpus_missing(&missing_paths)?;

        let mut existing_hashes = self.db.corpus_hash_map()?;
        let mut newly_ingested = 0usize;
        let mut newly_ingested_docs = Vec::new();
        for dir in watched_dirs {
            if !dir.exists() {
                continue;
            }
            let report = scan_directory(dir, &existing_hashes)
                .map_err(|e| CoreError::Internal(format!("reconcile scan failed: {e}")))?;
            for parsed in report.parsed {
                existing_hashes.insert(parsed.path.clone(), parsed.sha256.clone());
                let doc_id = self.upsert_parsed_doc(&parsed, "watched_dir")?;
                if let Ok(Some(row)) = self.db.get_corpus_doc(&doc_id) {
                    newly_ingested_docs.push(row);
                }
                newly_ingested += 1;
            }
        }

        Ok(ReconcileCorpusReport {
            marked_missing,
            newly_ingested,
            missing_paths,
            newly_ingested_docs,
        })
    }

    fn upsert_parsed_doc(&self, doc: &ParsedDocument, origin: &str) -> Result<String> {
        self.db.upsert_corpus_doc(&NewCorpusDoc {
            id: None,
            path: doc.path.to_string_lossy().into_owned(),
            sha256: doc.sha256.clone(),
            format: doc_format_str(doc.format).to_owned(),
            origin: origin.to_owned(),
            title: doc.title.clone(),
            extracted_text: doc.extracted_text.clone(),
            word_count: doc.word_count,
            ingested_at: None,
            status: Some("active".to_owned()),
        })
    }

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

    fn load_or_init_checkpoint(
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

    fn save_job_state(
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

pub fn merge_preserved_interests(
    existing: &InterestsConfig,
    mut generated: InterestsConfig,
) -> InterestsConfig {
    generated.custom_keywords = existing.custom_keywords.clone();

    let mut preserved_names: std::collections::HashSet<String> = generated
        .custom_keywords
        .iter()
        .map(|n| n.name.trim().to_lowercase())
        .filter(|s| !s.is_empty())
        .collect();

    let mut to_preserve: Vec<(String, crate::config::InterestNode)> = Vec::new();
    for dir in &existing.directions {
        for node in &dir.nodes {
            if matches!(
                node.source.as_str(),
                "user" | "discovered" | "accepted_candidate"
            ) {
                to_preserve.push((dir.name.clone(), node.clone()));
            }
        }
    }

    for (old_dir_name, preserved) in to_preserve {
        let norm_name = preserved.name.trim().to_lowercase();
        if norm_name.is_empty() || !preserved_names.insert(norm_name.clone()) {
            continue;
        }

        let old_dir_norm = old_dir_name.trim().to_lowercase();
        let target_idx = generated
            .directions
            .iter()
            .position(|d| d.name.trim().to_lowercase() == old_dir_norm);

        for (idx, d) in generated.directions.iter_mut().enumerate() {
            if Some(idx) != target_idx {
                d.nodes.retain(|n| {
                    !(n.source == "seed"
                        && (n.id == preserved.id || n.name.trim().to_lowercase() == norm_name))
                });
            }
        }

        let dup_elsewhere = generated.directions.iter().enumerate().any(|(idx, d)| {
            Some(idx) != target_idx
                && d.nodes
                    .iter()
                    .any(|n| n.id == preserved.id || n.name.trim().to_lowercase() == norm_name)
        });
        if dup_elsewhere {
            continue;
        }

        let dir_idx = match target_idx {
            Some(idx) => idx,
            None => {
                if let Some(other_idx) = generated
                    .directions
                    .iter()
                    .position(|d| d.name.trim() == "其他")
                {
                    other_idx
                } else {
                    generated.directions.push(Direction {
                        id: "dir_other".to_owned(),
                        name: "其他".to_owned(),
                        description: "原分类变更后保留的关键词".to_owned(),
                        weight: 0.75,
                        nodes: Vec::new(),
                    });
                    generated.directions.len() - 1
                }
            }
        };

        if let Some(existing_in_target) = generated.directions[dir_idx]
            .nodes
            .iter_mut()
            .find(|n| n.id == preserved.id || n.name.trim().to_lowercase() == norm_name)
        {
            existing_in_target.id = preserved.id;
            existing_in_target.name = preserved.name;
            existing_in_target.weight = preserved.weight;
            existing_in_target.source = preserved.source;
            if !preserved.description.trim().is_empty() {
                existing_in_target.description = preserved.description;
            }
            continue;
        }

        generated.directions[dir_idx].nodes.push(preserved);
    }

    generated.directions.retain(|d| !d.nodes.is_empty());

    let active_names: std::collections::HashSet<String> = generated
        .all_nodes()
        .into_iter()
        .map(|n| n.name.trim().to_lowercase())
        .collect();
    let mut seen_candidates: std::collections::HashSet<String> = generated
        .pending_candidates
        .iter()
        .map(|c| c.name.trim().to_lowercase())
        .collect();
    for cand in &existing.pending_candidates {
        let key = cand.name.trim().to_lowercase();
        if !active_names.contains(&key) && seen_candidates.insert(key) {
            generated.pending_candidates.push(cand.clone());
        }
    }

    generated
}

fn emit_progress(
    tx: &Option<mpsc::Sender<SyncProgress>>,
    stage: &str,
    current: usize,
    total: usize,
    message: impl Into<String>,
) {
    if let Some(sender) = tx {
        let _ = sender.try_send(SyncProgress {
            stage: stage.to_owned(),
            current,
            total,
            message: message.into(),
        });
    }
}

fn compact_json_chars(items: &[Value]) -> usize {
    serde_json::to_string(items)
        .map(|s| s.chars().count())
        .unwrap_or(usize::MAX)
}

fn trim_single_doc_map_to_budget(map: &Value, max_chars: usize) -> Value {
    let Ok(mut parsed) = serde_json::from_value::<P01DocMapOutput>(map.clone()) else {
        return map.clone();
    };
    let limits = [
        (12usize, 14usize, 10usize, 10usize),
        (8, 10, 6, 6),
        (6, 6, 4, 4),
        (4, 4, 3, 3),
    ];
    for (t_cap, s_cap, w_cap, d_cap) in limits {
        if serde_json::to_string(&parsed)
            .map(|s| s.chars().count())
            .unwrap_or(usize::MAX)
            <= max_chars
        {
            break;
        }
        parsed.topics.truncate(t_cap);
        parsed.stances.truncate(s_cap);
        parsed.worldview_signals.truncate(w_cap);
        parsed.decision_criteria.truncate(d_cap);
        if let Some(excerpts) = parsed
            .style_observations
            .get_mut("verbatim_excerpts")
            .and_then(Value::as_array_mut)
        {
            excerpts.truncate(1);
        }
    }
    serde_json::to_value(parsed).unwrap_or_else(|_| map.clone())
}

fn partition_doc_maps_for_budget(maps: &[Value], max_chars: usize) -> Vec<Vec<Value>> {
    let mut chunks: Vec<Vec<Value>> = Vec::new();
    let mut current: Vec<Value> = Vec::new();
    let mut current_chars = 2usize; // "[]"

    for item in maps {
        let mut candidate = item.clone();
        let mut item_chars = serde_json::to_string(&candidate)
            .map(|s| s.chars().count())
            .unwrap_or(max_chars);
        if item_chars + 2 > max_chars {
            candidate = trim_single_doc_map_to_budget(&candidate, max_chars.saturating_sub(2));
            item_chars = serde_json::to_string(&candidate)
                .map(|s| s.chars().count())
                .unwrap_or(max_chars);
        }
        let added = item_chars + usize::from(!current.is_empty());
        if !current.is_empty() && current_chars + added > max_chars {
            chunks.push(std::mem::take(&mut current));
            current_chars = 2;
        }
        current_chars += item_chars + usize::from(!current.is_empty());
        current.push(candidate);
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

fn serialize_doc_maps_within_budget(maps: &[Value], max_chars: usize) -> Result<String> {
    let raw = serde_json::to_string(maps)?;
    if raw.chars().count() <= max_chars || maps.is_empty() {
        return Ok(raw);
    }
    let per_item_budget = (max_chars / maps.len()).max(1500);
    let trimmed: Vec<Value> = maps
        .iter()
        .map(|m| trim_single_doc_map_to_budget(m, per_item_budget))
        .collect();
    Ok(serde_json::to_string(&trimmed)?)
}

fn doc_format_str(format: DocFormat) -> &'static str {
    match format {
        DocFormat::Markdown => "markdown",
        DocFormat::Text => "text",
        DocFormat::Docx => "docx",
        DocFormat::Pdf => "pdf",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::InterestNode;

    #[test]
    fn merge_preserved_interests_keeps_discovered_user_and_accepted_nodes() {
        let mk_node = |id: &str, name: &str, source: &str| InterestNode {
            id: id.to_owned(),
            name: name.to_owned(),
            description: String::new(),
            weight: 0.8,
            source: source.to_owned(),
        };
        let existing = InterestsConfig {
            custom_keywords: Vec::new(),
            directions: vec![Direction {
                id: "dir_ai".to_owned(),
                name: "AI".to_owned(),
                description: String::new(),
                weight: 0.9,
                nodes: vec![
                    mk_node("n_user", "User Node", "user"),
                    mk_node("n_disc", "Discovered Node", "discovered"),
                    mk_node("n_acc", "Accepted Node", "accepted_candidate"),
                    mk_node("n_seed", "Old Seed Node", "seed"),
                ],
            }],
            pending_candidates: Vec::new(),
        };
        let generated = InterestsConfig {
            custom_keywords: Vec::new(),
            directions: vec![Direction {
                id: "dir_ai".to_owned(),
                name: "AI".to_owned(),
                description: String::new(),
                weight: 0.9,
                nodes: vec![mk_node("n_new", "New Seed Node", "seed")],
            }],
            pending_candidates: Vec::new(),
        };

        let merged = merge_preserved_interests(&existing, generated);
        let ids: Vec<&str> = merged.all_nodes().into_iter().map(|n| n.id.as_str()).collect();
        assert!(ids.contains(&"n_new"));
        assert!(ids.contains(&"n_user"));
        assert!(ids.contains(&"n_disc"));
        assert!(ids.contains(&"n_acc"));
        assert!(!ids.contains(&"n_seed"));
    }

    #[test]
    fn test_merge_preserved_interests_custom_and_orphan_to_other() {
        let mk_node = |id: &str, name: &str, weight: f64, source: &str| InterestNode {
            id: id.to_owned(),
            name: name.to_owned(),
            description: String::new(),
            weight,
            source: source.to_owned(),
        };
        let existing = InterestsConfig {
            custom_keywords: vec![mk_node("kw_pinned", "端侧音频推理", 0.95, "user")],
            directions: vec![
                Direction {
                    id: "dir_old_ai".to_owned(),
                    name: "AI 基础设施".to_owned(),
                    description: String::new(),
                    weight: 0.9,
                    nodes: vec![
                        mk_node("n_user_kv", "KV Cache 压缩", 0.92, "user"),
                        mk_node("n_user_only", "纯 Rust ASR", 0.88, "user"),
                        mk_node("n_old_seed", "废弃种子词", 0.7, "seed"),
                    ],
                },
                Direction {
                    id: "dir_vanished".to_owned(),
                    name: "已消失的旧分类".to_owned(),
                    description: String::new(),
                    weight: 0.8,
                    nodes: vec![
                        mk_node("n_orphan_user", "用户保留的孤儿词", 0.91, "user"),
                        mk_node("n_orphan_seed", "孤儿种子词", 0.6, "seed"),
                    ],
                },
            ],
            pending_candidates: Vec::new(),
        };

        let generated = InterestsConfig {
            custom_keywords: Vec::new(),
            directions: vec![
                Direction {
                    id: "dir_new_ai_id".to_owned(),
                    name: " ai 基础设施 ".to_owned(),
                    description: "new desc".to_owned(),
                    weight: 0.9,
                    nodes: vec![
                        mk_node("n_gen_kv", "kv cache 压缩", 0.65, "seed"),
                        mk_node("n_gen_fresh", "新生成主题", 0.8, "seed"),
                    ],
                },
                Direction {
                    id: "dir_colliding_seed_only".to_owned(),
                    name: "临时生成分类".to_owned(),
                    description: String::new(),
                    weight: 0.7,
                    nodes: vec![mk_node("n_dup_seed", "用户保留的孤儿词", 0.55, "seed")],
                },
            ],
            pending_candidates: Vec::new(),
        };

        let merged = merge_preserved_interests(&existing, generated);

        // 1. custom_keywords stay 100% untouched.
        assert_eq!(merged.custom_keywords.len(), 1);
        assert_eq!(merged.custom_keywords[0].id, "kw_pinned");

        // 2. Existing category matched by normalized name upgrades matching seed node in-place
        //    and appends remaining user nodes while dropping old seed nodes.
        let ai_dir = merged
            .directions
            .iter()
            .find(|d| d.id == "dir_new_ai_id")
            .expect("ai dir");
        let kv_node = ai_dir
            .nodes
            .iter()
            .find(|n| n.id == "n_user_kv")
            .expect("upgraded kv node");
        assert_eq!(kv_node.source, "user");
        assert_eq!(kv_node.name, "KV Cache 压缩");
        assert!((kv_node.weight - 0.92).abs() < 1e-6);
        assert!(ai_dir.nodes.iter().any(|n| n.id == "n_user_only"));
        assert!(ai_dir.nodes.iter().any(|n| n.id == "n_gen_fresh"));
        assert!(!ai_dir.nodes.iter().any(|n| n.id == "n_old_seed"));

        // 3. Disappeared category's user nodes move into `其他` (`dir_other`).
        let other_dir = merged
            .directions
            .iter()
            .find(|d| d.name == "其他")
            .expect("dir_other created");
        assert_eq!(other_dir.id, "dir_other");
        assert_eq!(other_dir.nodes.len(), 1);
        assert_eq!(other_dir.nodes[0].id, "n_orphan_user");
        assert_eq!(other_dir.nodes[0].source, "user");
        assert!(
            !merged
                .directions
                .iter()
                .any(|d| d.id == "dir_colliding_seed_only")
        );
        assert!(!merged.all_nodes().iter().any(|n| n.id == "n_orphan_seed"));
    }

    #[test]
    fn corpus_fingerprint_changes_on_doc_addition_or_hash_change() {
        let mk_doc = |id: &str, sha256: &str| CorpusDocRow {
            id: id.to_owned(),
            path: format!("/tmp/{id}.md"),
            sha256: sha256.to_owned(),
            format: "markdown".to_owned(),
            origin: "watched_dir".to_owned(),
            title: id.to_owned(),
            extracted_text: String::new(),
            word_count: 1,
            ingested_at: "2026-12-20T00:00:00Z".to_owned(),
            status: "active".to_owned(),
        };

        let fp1 = ColdStartCheckpoint::fingerprint_docs(&[mk_doc("d1", "h1"), mk_doc("d2", "h2")]);
        let fp2 = ColdStartCheckpoint::fingerprint_docs(&[mk_doc("d1", "h1"), mk_doc("d2", "h2")]);
        let fp_mod =
            ColdStartCheckpoint::fingerprint_docs(&[mk_doc("d1", "h1"), mk_doc("d2", "h2_v2")]);
        let fp_add = ColdStartCheckpoint::fingerprint_docs(&[
            mk_doc("d3", "h3"),
            mk_doc("d1", "h1"),
            mk_doc("d2", "h2"),
        ]);

        assert_eq!(fp1, fp2);
        assert_ne!(fp1, fp_mod);
        assert_ne!(fp1, fp_add);
    }
}
