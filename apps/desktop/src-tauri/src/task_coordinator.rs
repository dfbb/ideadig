//! Windowless multi-track background task coordinator (`TaskCoordinator`, C7a).
//!
//! Owns the resident shared core modules (`LocalInterestModel`, `ContentProfileCatalog`,
//! `InterestDomain`, `FeedPoolAndFeedback`, `RecommenderPipeline`), per-track concurrency locks,
//! cancellation tokens, Chrome bridge alert state, and the periodic orchestrator loop without
//! depending on Tauri windows or `crate::commands`. All outward notifications flow strictly
//! through the [`HostEvent`] port seam.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Barrier, Mutex, RwLock};
use std::time::{Duration, Instant};

use chrono::{DateTime, Duration as ChronoDuration, Local, Utc};
use free_translate::{CancellationToken, FreeTranslator, TranslateError};
use ideadig_connectors::{RssConnector, SocialConnector};
use ideadig_core::{
    AppPaths, BookmarkSyncSummary, ColdStartOptions, ColdStartResult, ColdStartService,
    ContentProfileCatalog, ContentTranslator, DailySyncService, DEGRADED_LLM_NOTICE_KEY, Database,
    FeedPoolAndFeedback, FilterTrack, InterestDomain, JobRunRow, LlmClient, LlmPriority,
    LocalInterestModel, MAX_BOOKMARKS_HARD_CAP, NO_INTERESTS_ERROR, ORCHESTRATOR_TICK_INTERVAL,
    OrchestratorSnapshot, PersonaEvolutionReport, QUEUE_CONSECUTIVE_FAILURE_LIMIT, QueueEntry,
    QueueItemOutcome, RecommenderPipeline, SLEEP_WAKE_JUMP_THRESHOLD, STARTUP_WAKE_QUIET_DELAY,
    Settings, SyncProgress, SyncTrigger, TranslationQueue, TranslationSource, TranslationTier,
    UnitItemOutcome, WikiStore, WikiUpdater, clear_track_filter_logs, evaluate_orchestrator_tick,
    item_translation_need, load_interests, load_settings, probe_free_translator,
    take_degraded_llm_notice, take_total_llm_failure, with_llm_priority,
};
use tokio::sync::{Notify, mpsc, oneshot, watch};
use tracing::{info, warn};
use uuid::Uuid;

use crate::commands::{
    ContentTranslationEvent, ContentTranslationPhase, ContentTranslationStatus,
    TranslationTierCounts, TranslationTierDto,
};
use crate::host_event::{
    HostEvent, HostEventMessage, HostJobKind, InterestGenEventKind, InterestGenerationPayload,
    SyncTrack,
};

/// Shared core dependencies owned in-process by [`TaskCoordinator`].
pub struct CoordinatorServices {
    pub paths: AppPaths,
    pub resource_dir: Option<PathBuf>,
    pub db: Arc<Database>,
    pub wiki_store: Arc<WikiStore>,
    pub social: Arc<SocialConnector>,
    pub rss: RssConnector,
    pub llm: LlmClient,
    pub free_translator: Arc<FreeTranslator>,
    pub wiki_updater: WikiUpdater,
    pub interest_model: Arc<LocalInterestModel>,
    pub profile_catalog: Arc<ContentProfileCatalog>,
    pub interest_domain: Arc<InterestDomain>,
    pub feed_pool: Arc<FeedPoolAndFeedback>,
    pub recommender_pipeline: Arc<RecommenderPipeline>,
    pub daily_sync: DailySyncService,
    pub cold_start: ColdStartService,
}

/// Collection / background task kind supported by [`TaskCoordinator::cancel_task`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoordinatorTaskKind {
    ColdStart,
    RssSync,
    ActiveSearch,
    BookmarkSync,
}

#[derive(Debug, Clone, Default)]
pub struct ChromeAlertState {
    pub unauthenticated_platforms: Vec<String>,
    pub pending_disconnect_dialog: bool,
}

/// Live per-track runtime snapshot exposed to status views.
#[derive(Debug, Clone, Default)]
pub struct SyncRuntimeState {
    pub syncing: bool,
    pub sync_stage: Option<String>,
    pub sync_progress_pct: Option<u32>,
    pub last_sync_at: Option<String>,
}

/// Request describing an interest-generation or follow-up update trigger.
#[derive(Debug, Clone, Default)]
pub struct InterestGenTrigger {
    pub reason: String,
    pub corpus_dirs: Vec<PathBuf>,
    pub include_bookmarks: bool,
    pub bookmark_platforms: Vec<String>,
    pub max_bookmarks_per_platform: usize,
    pub resume_incomplete: bool,
    pub auto_chain_collection: bool,
    pub skip_wiki_seed: bool,
}

impl InterestGenTrigger {
    fn merge_from(&mut self, next: InterestGenTrigger) {
        if !next.reason.trim().is_empty() && !self.reason.contains(next.reason.trim()) {
            if self.reason.is_empty() {
                self.reason = next.reason;
            } else {
                self.reason = format!("{}；{}", self.reason, next.reason);
            }
        }
        for dir in next.corpus_dirs {
            if !self.corpus_dirs.contains(&dir) {
                self.corpus_dirs.push(dir);
            }
        }
        self.include_bookmarks |= next.include_bookmarks;
        for plat in next.bookmark_platforms {
            if !self.bookmark_platforms.contains(&plat) {
                self.bookmark_platforms.push(plat);
            }
        }
        if next.max_bookmarks_per_platform > self.max_bookmarks_per_platform {
            self.max_bookmarks_per_platform = next.max_bookmarks_per_platform;
        }
        self.resume_incomplete &= next.resume_incomplete;
        self.auto_chain_collection |= next.auto_chain_collection;
        self.skip_wiki_seed &= next.skip_wiki_seed;
    }
}

/// Public snapshot of the exclusive singleton interest-generation coordinator.
#[derive(Debug, Clone, Default)]
pub struct InterestGenRuntimeState {
    pub running: bool,
    pub queued_count: u32,
    pub stage: Option<String>,
    pub last_completed_at: Option<String>,
    pub last_error: Option<String>,
}

#[derive(Default)]
struct InterestGenQueueInner {
    running: bool,
    pending: Option<InterestGenTrigger>,
    queued_count: u32,
    stage: Option<String>,
    last_completed_at: Option<String>,
    last_error: Option<String>,
    waiters: Vec<oneshot::Sender<Result<ColdStartResult, String>>>,
}

/// RAII guard resetting an `AtomicBool` flag to `false` on drop.
pub struct AtomicFlagGuard {
    flag: Arc<AtomicBool>,
}

impl Drop for AtomicFlagGuard {
    fn drop(&mut self) {
        self.flag.store(false, Ordering::SeqCst);
    }
}

/// RAII guard clearing `SyncRuntimeState::syncing` on early return or panic.
pub struct SyncStatusResetGuard {
    status: Arc<Mutex<SyncRuntimeState>>,
}

impl SyncStatusResetGuard {
    pub(crate) fn new(status: Arc<Mutex<SyncRuntimeState>>) -> Self {
        Self { status }
    }
}

impl Drop for SyncStatusResetGuard {
    fn drop(&mut self) {
        let mut st = self.status.lock().unwrap_or_else(|p| p.into_inner());
        st.syncing = false;
        st.sync_stage = None;
        st.sync_progress_pct = None;
    }
}

struct CancelSlotGuard {
    slot: Arc<Mutex<Option<watch::Sender<bool>>>>,
}

impl Drop for CancelSlotGuard {
    fn drop(&mut self) {
        let mut guard = self.slot.lock().unwrap_or_else(|p| p.into_inner());
        *guard = None;
    }
}

/// Cooldown duration (seconds) after free translation service unavailability.
pub const QUEUE_UNAVAILABLE_BACKOFF_SECS: i64 = 300;
const TRANSLATION_UI_REFRESH_EVERY: usize = 5;
const TRANSLATION_UI_REFRESH_MIN_INTERVAL: Duration = Duration::from_secs(3);

/// Trigger reason supplied to [`TaskCoordinator::submit_translation`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranslationTrigger {
    Startup,
    SchedulerTick,
    FreeServiceRecovered,
    Manual,
    Collected(TranslationSource),
}

/// Outcome returned by [`TaskCoordinator::submit_translation`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TranslationSubmitResult {
    pub pending: u32,
    pub started: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
enum TranslationPhase {
    #[default]
    Idle,
    Running,
    Backoff {
        until: DateTime<Utc>,
    },
    Paused,
    Done,
}

#[derive(Default)]
struct TranslationTrack {
    queue: TranslationQueue,
    phase: TranslationPhase,
    worker_alive: bool,
    worker_gen: u64,
    status_seq: u32,
    evict_gen: [u64; 3],
    unflushed_translated: usize,
    run_id: Option<String>,
    failed_ids: HashSet<String>,
    run_cancel: Option<CancellationToken>,
    unit_cancel: Option<(TranslationSource, CancellationToken)>,
}

type TranslationScanGate = (Arc<Notify>, Arc<Barrier>);

fn source_index(source: TranslationSource) -> usize {
    match source {
        TranslationSource::ActiveSearch => 0,
        TranslationSource::Rss => 1,
        TranslationSource::Bookmarks => 2,
    }
}

fn feed_item_source(row: &ideadig_core::FeedItemRow) -> TranslationSource {
    if row.is_bookmark {
        TranslationSource::Bookmarks
    } else if row.platform == "rss" {
        TranslationSource::Rss
    } else {
        TranslationSource::ActiveSearch
    }
}

fn tier_to_dto(tier: TranslationTier) -> TranslationTierDto {
    match tier {
        TranslationTier::ActiveSearch => TranslationTierDto::ActiveSearch,
        TranslationTier::RssPool => TranslationTierDto::RssPool,
        TranslationTier::Bookmarks => TranslationTierDto::Bookmarks,
        TranslationTier::RssRest => TranslationTierDto::RssRest,
    }
}

fn source_label(source: TranslationSource) -> &'static str {
    match source {
        TranslationSource::ActiveSearch => "主动搜索",
        TranslationSource::Rss => "RSS",
        TranslationSource::Bookmarks => "外部收藏",
    }
}

fn format_current_title(first_title: &str, len: usize) -> String {
    if len > 1 {
        format!("《{first_title}》等 {len} 条标题")
    } else {
        first_title.to_owned()
    }
}

fn sum_remaining(rem: &ideadig_core::TierCounts) -> u32 {
    rem.active_search
        .saturating_add(rem.rss_pool)
        .saturating_add(rem.bookmarks)
        .saturating_add(rem.rss_rest)
}

impl TranslationTrack {
    fn snapshot(&self) -> ContentTranslationStatus {
        let (phase, backoff_until) = match self.phase {
            TranslationPhase::Idle => (ContentTranslationPhase::Idle, None),
            TranslationPhase::Running => (ContentTranslationPhase::Running, None),
            TranslationPhase::Backoff { until } => {
                (ContentTranslationPhase::Backoff, Some(until.to_rfc3339()))
            }
            TranslationPhase::Paused => (ContentTranslationPhase::Paused, None),
            TranslationPhase::Done => (ContentTranslationPhase::Done, None),
        };
        let stats = self.queue.stats();
        let rem = self.queue.remaining();
        let (active_tier, current_title) = if matches!(self.phase, TranslationPhase::Running) {
            self.queue
                .in_flight()
                .map(|(tier, title, len)| {
                    (
                        Some(tier_to_dto(tier)),
                        Some(format_current_title(title, len)),
                    )
                })
                .unwrap_or((None, None))
        } else {
            (None, None)
        };
        ContentTranslationStatus {
            seq: self.status_seq,
            phase,
            run_id: self.run_id.clone(),
            completed: stats.completed,
            total: stats.total,
            succeeded: stats.succeeded,
            failed: stats.failed,
            active_tier,
            current_title,
            remaining: TranslationTierCounts {
                active_search: rem.active_search,
                rss_pool: rem.rss_pool,
                bookmarks: rem.bookmarks,
                rss_rest: rem.rss_rest,
            },
            backoff_until,
        }
    }

    fn take_event_snapshot(&mut self) -> ContentTranslationStatus {
        self.status_seq = self.status_seq.wrapping_add(1);
        self.snapshot()
    }

    fn take_cancels(&mut self) -> Vec<CancellationToken> {
        let mut out = Vec::new();
        if let Some(tok) = self.run_cancel.take() {
            out.push(tok);
        }
        if let Some((_, tok)) = self.unit_cancel.take() {
            out.push(tok);
        }
        out
    }
}

/// Callback returning `true` when the Chrome disconnect dialog should be armed for `today`.
pub type ChromeDisconnectGate = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// Callback returning live main LLM usability when host secrets/health change dynamically.
pub type LlmUsableCheck = Arc<dyn Fn() -> bool + Send + Sync>;

/// Deep coordinator managing multi-track concurrent execution without any Tauri window dependency.
pub struct TaskCoordinator {
    paths: RwLock<AppPaths>,
    resource_dir: Option<PathBuf>,
    db: RwLock<Arc<Database>>,
    wiki_store: RwLock<Arc<WikiStore>>,
    social: RwLock<Arc<SocialConnector>>,
    rss: RssConnector,
    llm: RwLock<LlmClient>,
    free_translator: RwLock<Arc<FreeTranslator>>,
    wiki_updater: RwLock<WikiUpdater>,
    interest_model: RwLock<Arc<LocalInterestModel>>,
    profile_catalog: RwLock<Arc<ContentProfileCatalog>>,
    interest_domain: RwLock<Arc<InterestDomain>>,
    feed_pool: RwLock<Arc<FeedPoolAndFeedback>>,
    recommender_pipeline: RwLock<Arc<RecommenderPipeline>>,
    daily_sync: RwLock<DailySyncService>,
    cold_start: RwLock<ColdStartService>,
    host_event: Arc<dyn HostEvent>,
    chrome_disconnect_gate: Option<ChromeDisconnectGate>,
    llm_usable_check: Option<LlmUsableCheck>,

    // Canonical lock order: rss_status -> active_search_status -> bookmark_sync_status -> interest_queue -> translation.
    // `translation` is a strict leaf lock: never acquire another lock while holding it, never hold across `.await`,
    // and release before emitting any `HostEventMessage`.
    rss_status: Arc<Mutex<SyncRuntimeState>>,
    active_search_status: Arc<Mutex<SyncRuntimeState>>,
    bookmark_sync_status: Arc<Mutex<SyncRuntimeState>>,
    interest_queue: Arc<Mutex<InterestGenQueueInner>>,
    persona_evolve_running: Arc<AtomicBool>,

    cold_start_cancel: Arc<Mutex<Option<watch::Sender<bool>>>>,
    rss_sync_cancel: Arc<Mutex<Option<watch::Sender<bool>>>>,
    active_search_cancel: Arc<Mutex<Option<watch::Sender<bool>>>>,
    bookmark_sync_cancel: Arc<Mutex<Option<watch::Sender<bool>>>>,
    translation: Arc<Mutex<TranslationTrack>>,
    translation_scan_gate: Mutex<Option<TranslationScanGate>>,
    orchestrator_cancel: Mutex<Option<(watch::Sender<bool>, Arc<AtomicBool>)>>,
    quiet_until_utc: Mutex<DateTime<Utc>>,
    storage_migration_running: Arc<AtomicBool>,
    chrome_alert_state: Mutex<ChromeAlertState>,
}

impl TaskCoordinator {
    pub fn new(services: CoordinatorServices, host_event: Arc<dyn HostEvent>) -> Self {
        let last_sync_at = services
            .db
            .get_latest_job_run("daily_sync")
            .ok()
            .flatten()
            .and_then(|r| r.finished_at.or(Some(r.started_at)));

        let persona_evolve_running = services.daily_sync.persona_evolve_flag();
        Self {
            paths: RwLock::new(services.paths),
            resource_dir: services.resource_dir,
            db: RwLock::new(services.db),
            wiki_store: RwLock::new(services.wiki_store),
            social: RwLock::new(services.social),
            rss: services.rss,
            llm: RwLock::new(services.llm),
            free_translator: RwLock::new(services.free_translator),
            wiki_updater: RwLock::new(services.wiki_updater),
            interest_model: RwLock::new(services.interest_model),
            profile_catalog: RwLock::new(services.profile_catalog),
            interest_domain: RwLock::new(services.interest_domain),
            feed_pool: RwLock::new(services.feed_pool),
            recommender_pipeline: RwLock::new(services.recommender_pipeline),
            daily_sync: RwLock::new(services.daily_sync),
            cold_start: RwLock::new(services.cold_start),
            host_event,
            chrome_disconnect_gate: None,
            llm_usable_check: None,
            rss_status: Arc::new(Mutex::new(SyncRuntimeState {
                last_sync_at,
                ..Default::default()
            })),
            active_search_status: Arc::new(Mutex::new(SyncRuntimeState::default())),
            bookmark_sync_status: Arc::new(Mutex::new(SyncRuntimeState::default())),
            interest_queue: Arc::new(Mutex::new(InterestGenQueueInner::default())),
            persona_evolve_running,
            cold_start_cancel: Arc::new(Mutex::new(None)),
            rss_sync_cancel: Arc::new(Mutex::new(None)),
            active_search_cancel: Arc::new(Mutex::new(None)),
            bookmark_sync_cancel: Arc::new(Mutex::new(None)),
            translation: Arc::new(Mutex::new(TranslationTrack::default())),
            translation_scan_gate: Mutex::new(None),
            orchestrator_cancel: Mutex::new(None),
            quiet_until_utc: Mutex::new(
                Utc::now() + ChronoDuration::seconds(STARTUP_WAKE_QUIET_DELAY.as_secs() as i64),
            ),
            storage_migration_running: Arc::new(AtomicBool::new(false)),
            chrome_alert_state: Mutex::new(ChromeAlertState::default()),
        }
    }

    pub fn with_chrome_disconnect_gate(mut self, gate: ChromeDisconnectGate) -> Self {
        self.chrome_disconnect_gate = Some(gate);
        self
    }

    pub fn with_llm_usable_check(mut self, check: LlmUsableCheck) -> Self {
        self.llm_usable_check = Some(check);
        self
    }

    #[doc(hidden)]
    pub fn set_translation_scan_gate(&self, entered: Arc<Notify>, release: Arc<Barrier>) {
        *self
            .translation_scan_gate
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some((entered, release));
    }

    pub fn replace_services(&self, services: CoordinatorServices) {
        *self.paths.write().unwrap_or_else(|p| p.into_inner()) = services.paths;
        *self.db.write().unwrap_or_else(|p| p.into_inner()) = services.db;
        *self.wiki_store.write().unwrap_or_else(|p| p.into_inner()) = services.wiki_store;
        *self.social.write().unwrap_or_else(|p| p.into_inner()) = services.social;
        *self.llm.write().unwrap_or_else(|p| p.into_inner()) = services.llm;
        *self
            .free_translator
            .write()
            .unwrap_or_else(|p| p.into_inner()) = services.free_translator;
        *self
            .wiki_updater
            .write()
            .unwrap_or_else(|p| p.into_inner()) = services.wiki_updater;
        *self
            .interest_model
            .write()
            .unwrap_or_else(|p| p.into_inner()) = services.interest_model;
        *self
            .profile_catalog
            .write()
            .unwrap_or_else(|p| p.into_inner()) = services.profile_catalog;
        *self
            .interest_domain
            .write()
            .unwrap_or_else(|p| p.into_inner()) = services.interest_domain;
        *self.feed_pool.write().unwrap_or_else(|p| p.into_inner()) = services.feed_pool;
        *self
            .recommender_pipeline
            .write()
            .unwrap_or_else(|p| p.into_inner()) = services.recommender_pipeline;
        *self.daily_sync.write().unwrap_or_else(|p| p.into_inner()) = services
            .daily_sync
            .with_persona_evolve_flag(Arc::clone(&self.persona_evolve_running));
        *self.cold_start.write().unwrap_or_else(|p| p.into_inner()) = services.cold_start;
    }

    pub fn reset_status_after_storage_reload(&self, last_sync_at: Option<String>) {
        {
            let mut st = self.rss_status.lock().unwrap_or_else(|p| p.into_inner());
            *st = SyncRuntimeState {
                last_sync_at,
                ..Default::default()
            };
        }
        *self
            .active_search_status
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = SyncRuntimeState::default();
        *self
            .bookmark_sync_status
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = SyncRuntimeState::default();
        let mut q = self
            .interest_queue
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if !q.running {
            q.last_completed_at = None;
            q.last_error = None;
            q.stage = None;
        }
    }

    pub fn quiet_until_utc(&self) -> DateTime<Utc> {
        *self
            .quiet_until_utc
            .lock()
            .unwrap_or_else(|p| p.into_inner())
    }

    fn set_quiet_until_utc(&self, until: DateTime<Utc>) {
        *self
            .quiet_until_utc
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = until;
    }

    pub fn interest_gen_runtime(&self) -> InterestGenRuntimeState {
        let q = self
            .interest_queue
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        InterestGenRuntimeState {
            running: q.running,
            queued_count: q.queued_count,
            stage: q.stage.clone(),
            last_completed_at: q.last_completed_at.clone(),
            last_error: q.last_error.clone(),
        }
    }

    pub fn is_interest_gen_running(&self) -> bool {
        self.interest_gen_runtime().running
    }

    pub fn is_persona_evolve_running(&self) -> bool {
        self.persona_evolve_running.load(Ordering::SeqCst)
    }

    pub fn resource_dir(&self) -> Option<&PathBuf> {
        self.resource_dir.as_ref()
    }

    pub fn paths(&self) -> AppPaths {
        self.paths.read().unwrap_or_else(|p| p.into_inner()).clone()
    }

    pub fn db(&self) -> Arc<Database> {
        Arc::clone(&self.db.read().unwrap_or_else(|p| p.into_inner()))
    }

    pub fn wiki_store(&self) -> Arc<WikiStore> {
        Arc::clone(&self.wiki_store.read().unwrap_or_else(|p| p.into_inner()))
    }

    pub fn social(&self) -> Arc<SocialConnector> {
        Arc::clone(&self.social.read().unwrap_or_else(|p| p.into_inner()))
    }

    pub fn rss(&self) -> &RssConnector {
        &self.rss
    }

    pub fn llm(&self) -> LlmClient {
        self.llm.read().unwrap_or_else(|p| p.into_inner()).clone()
    }

    pub fn wiki_updater(&self) -> WikiUpdater {
        self.wiki_updater
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    pub fn interest_model(&self) -> Arc<LocalInterestModel> {
        Arc::clone(
            &self
                .interest_model
                .read()
                .unwrap_or_else(|p| p.into_inner()),
        )
    }

    pub fn profile_catalog(&self) -> Arc<ContentProfileCatalog> {
        Arc::clone(
            &self
                .profile_catalog
                .read()
                .unwrap_or_else(|p| p.into_inner()),
        )
    }

    pub fn interest_domain(&self) -> Arc<InterestDomain> {
        Arc::clone(
            &self
                .interest_domain
                .read()
                .unwrap_or_else(|p| p.into_inner()),
        )
    }

    pub fn feed_pool(&self) -> Arc<FeedPoolAndFeedback> {
        Arc::clone(&self.feed_pool.read().unwrap_or_else(|p| p.into_inner()))
    }

    pub fn recommender_pipeline(&self) -> Arc<RecommenderPipeline> {
        Arc::clone(
            &self
                .recommender_pipeline
                .read()
                .unwrap_or_else(|p| p.into_inner()),
        )
    }

    pub fn daily_sync_service(&self) -> DailySyncService {
        self.daily_sync
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    pub fn cold_start_service(&self) -> ColdStartService {
        self.cold_start
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    pub fn host_event(&self) -> Arc<dyn HostEvent> {
        Arc::clone(&self.host_event)
    }

    pub fn rss_status_handle(&self) -> Arc<Mutex<SyncRuntimeState>> {
        Arc::clone(&self.rss_status)
    }

    pub fn active_search_status_handle(&self) -> Arc<Mutex<SyncRuntimeState>> {
        Arc::clone(&self.active_search_status)
    }

    pub fn bookmark_sync_status_handle(&self) -> Arc<Mutex<SyncRuntimeState>> {
        Arc::clone(&self.bookmark_sync_status)
    }

    pub fn is_rss_sync_running(&self) -> bool {
        self.rss_status
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .syncing
    }

    pub fn is_active_search_running(&self) -> bool {
        self.active_search_status
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .syncing
    }

    pub fn is_bookmark_sync_running(&self) -> bool {
        self.bookmark_sync_status
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .syncing
    }

    pub fn is_storage_migration_running(&self) -> bool {
        self.storage_migration_running.load(Ordering::SeqCst)
    }

    pub fn has_interests_ready(&self) -> bool {
        load_interests(&self.paths())
            .map(|i| i.has_interest_nodes())
            .unwrap_or(false)
    }

    pub fn main_llm_usable(&self) -> bool {
        if let Some(check) = &self.llm_usable_check {
            return check();
        }
        self.llm().is_usable()
    }

    pub fn chrome_alert_snapshot(&self) -> ChromeAlertState {
        self.chrome_alert_state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    pub fn mark_chrome_bridge_connected(&self) {
        self.chrome_alert_state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .pending_disconnect_dialog = false;
    }

    pub fn clear_pending_disconnect_dialog(&self) {
        self.chrome_alert_state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .pending_disconnect_dialog = false;
    }

    pub fn set_chrome_unauthenticated_platforms_for_scope(
        &self,
        scope: &[String],
        unauth: &[String],
        notify_skip: bool,
    ) {
        let scope_norm: HashSet<String> = scope
            .iter()
            .map(|p| normalize_social_alert_platform(p))
            .collect();
        let unauth_norm: Vec<String> = unauth
            .iter()
            .map(|p| normalize_social_alert_platform(p))
            .collect();
        let mut st = self
            .chrome_alert_state
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        st.unauthenticated_platforms
            .retain(|p| !scope_norm.contains(&normalize_social_alert_platform(p)));
        for p in &unauth_norm {
            if !st.unauthenticated_platforms.contains(p) {
                st.unauthenticated_platforms.push(p.clone());
            }
        }
        drop(st);
        if notify_skip && !unauth_norm.is_empty() {
            let locale = crate::i18n::active_locale();
            let platforms = unauth_norm.join(" / ");
            self.host_event.emit(HostEventMessage::AnomalyNotification {
                dedup_key: "chrome_or_auth_skip".to_owned(),
                title: crate::i18n::tr(locale, "shell.anomaly.socialAuthExpired.title"),
                body: crate::i18n::tr_args(
                    locale,
                    "shell.anomaly.socialAuthExpired.body",
                    &[("platforms", &platforms)],
                ),
            });
        }
    }

    pub fn record_chrome_bridge_offline_skip(&self, source_label: &str) {
        let locale = crate::i18n::active_locale();
        self.host_event.emit(HostEventMessage::AnomalyNotification {
            dedup_key: "chrome_or_auth_skip".to_owned(),
            title: crate::i18n::tr(locale, "shell.anomaly.chromeOffline.title"),
            body: crate::i18n::tr_args(
                locale,
                "shell.anomaly.chromeOffline.body",
                &[("source", source_label)],
            ),
        });
        let today = Local::now().format("%Y-%m-%d").to_string();
        let should_prompt = self
            .chrome_disconnect_gate
            .as_ref()
            .map(|gate| gate(&today))
            .unwrap_or(true);
        if !should_prompt {
            return;
        }
        self.chrome_alert_state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .pending_disconnect_dialog = true;
        self.host_event.emit(HostEventMessage::ChromeDisconnectPrompt);
    }

    /// Triggers cancellation on a currently running background task.
    pub fn cancel_task(&self, task: CoordinatorTaskKind) -> (bool, String) {
        let locale = crate::i18n::active_locale();
        let (slot, task_key) = match task {
            CoordinatorTaskKind::ColdStart => {
                (&self.cold_start_cancel, "shell.cancel.task.coldStart")
            }
            CoordinatorTaskKind::RssSync => (&self.rss_sync_cancel, "shell.cancel.task.rssSync"),
            CoordinatorTaskKind::ActiveSearch => {
                (&self.active_search_cancel, "shell.cancel.task.activeSearch")
            }
            CoordinatorTaskKind::BookmarkSync => {
                (&self.bookmark_sync_cancel, "shell.cancel.task.bookmarkSync")
            }
        };
        let label = crate::i18n::tr(locale, task_key);
        let maybe_tx = slot.lock().unwrap_or_else(|p| p.into_inner()).take();
        if let Some(tx) = maybe_tx {
            let _ = tx.send(true);
            (
                true,
                crate::i18n::tr_args(locale, "shell.cancel.sent", &[("task", &label)]),
            )
        } else {
            (
                false,
                crate::i18n::tr_args(locale, "shell.cancel.notRunning", &[("task", &label)]),
            )
        }
    }

    /// Acquires exclusive guard for bookmark sync.
    pub fn try_acquire_bookmark_sync(&self) -> Result<SyncStatusResetGuard, String> {
        let locale = crate::i18n::active_locale();
        if self.is_storage_migration_running() {
            return Err(crate::i18n::tr(locale, "shell.bookmarks.errMigrating"));
        }
        let guard = {
            let mut st = self
                .bookmark_sync_status
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if self.is_storage_migration_running() {
                return Err(crate::i18n::tr(locale, "shell.bookmarks.errMigrating"));
            }
            if st.syncing {
                return Err(crate::i18n::tr(locale, "shell.bookmarks.errRunning"));
            }
            st.syncing = true;
            st.sync_stage = Some("bookmarks".to_owned());
            st.sync_progress_pct = Some(0);
            SyncStatusResetGuard {
                status: Arc::clone(&self.bookmark_sync_status),
            }
        };
        if self.is_storage_migration_running() {
            drop(guard);
            return Err(crate::i18n::tr(locale, "shell.bookmarks.errMigrating"));
        }
        Ok(guard)
    }

    fn acquire_exclusive_guard(&self) -> Result<AtomicFlagGuard, String> {
        if self
            .storage_migration_running
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Err("存储目录切换正在进行中，请勿重复操作".to_owned());
        }
        let guard = AtomicFlagGuard {
            flag: Arc::clone(&self.storage_migration_running),
        };
        if self.is_rss_sync_running() {
            return Err("RSS 每日采集正在进行中，请等待完成后再切换存储目录".to_owned());
        }
        if self.is_active_search_running() {
            return Err("6 平台主动搜索正在进行中，请等待完成后再切换存储目录".to_owned());
        }
        if self.is_bookmark_sync_running() {
            return Err("社媒收藏抓取正在进行中，请等待完成后再切换存储目录".to_owned());
        }
        if self.is_interest_gen_running() {
            return Err("关注点生成/冷启动正在进行中，请等待完成后再切换存储目录".to_owned());
        }
        if self.is_persona_evolve_running() {
            return Err("兴趣画像演化正在进行中，请等待完成后再切换存储目录".to_owned());
        }
        Ok(guard)
    }

    /// Acquires exclusive guard for storage switching / migration and immediately cancels the
    /// background translation queue.
    pub fn try_acquire_storage_migration(&self) -> Result<AtomicFlagGuard, String> {
        let guard = self.acquire_exclusive_guard()?;
        self.cancel_translation_queue_for_migration();
        Ok(guard)
    }

    /// Acquires the shared exclusive maintenance guard (used by profile/wiki reset and pre-commit
    /// storage validation) without cancelling or altering the background translation queue.
    pub fn try_acquire_maintenance_guard(&self) -> Result<AtomicFlagGuard, String> {
        self.acquire_exclusive_guard()
    }

    /// Evaluates whether at least 10 new effective interactions accumulated since the active
    /// persona baseline; if so, runs `P27` evolution under the exclusive persona lock and emits
    /// [`HostEventMessage::PersonaEvolved`].
    pub async fn maybe_evolve_persona_now(&self) -> Result<Option<PersonaEvolutionReport>, String> {
        if self.is_storage_migration_running() {
            return Ok(None);
        }
        if self
            .persona_evolve_running
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Ok(None);
        }
        let _guard = AtomicFlagGuard {
            flag: Arc::clone(&self.persona_evolve_running),
        };
        let report = self
            .interest_domain()
            .maybe_evolve_persona()
            .await
            .map_err(|e| e.to_string())?;
        if let Some(ref evo) = report {
            self.host_event.emit(HostEventMessage::PersonaEvolved {
                version: evo.persona.version,
                trigger_reason: evo.persona.trigger_reason.clone(),
                effective_n_baseline: evo.persona.effective_n_baseline,
            });
        }
        Ok(report)
    }

    /// Runs a manual **兴趣画像** / **个性化评分规则** evolution synchronously under the shared
    /// single-flight persona lock and storage-migration guard, emitting [`HostEventMessage::PersonaEvolved`].
    pub async fn evolve_persona_now(
        &self,
        trigger_reason: &str,
    ) -> Result<PersonaEvolutionReport, String> {
        if self.is_storage_migration_running() {
            return Err("存储目录正在切换中，请稍后再演化兴趣画像".to_owned());
        }
        if !self.has_interests_ready() {
            return Err(NO_INTERESTS_ERROR.to_owned());
        }
        if self
            .persona_evolve_running
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Err("兴趣画像演化正在进行中，请等待完成后重试".to_owned());
        }
        let _guard = AtomicFlagGuard {
            flag: Arc::clone(&self.persona_evolve_running),
        };
        let report = with_llm_priority(
            LlmPriority::Foreground,
            self.interest_domain().evolve_persona_now(trigger_reason),
        )
        .await
        .map_err(|e| e.to_string())?;
        self.host_event.emit(HostEventMessage::PersonaEvolved {
            version: report.persona.version,
            trigger_reason: report.persona.trigger_reason.clone(),
            effective_n_baseline: report.persona.effective_n_baseline,
        });
        Ok(report)
    }

    /// Starts a manual **兴趣画像** / **个性化评分规则** evolution on a background task.
    pub fn start_persona_evolution_background(
        self: &Arc<Self>,
        trigger_reason: String,
    ) -> Result<(), String> {
        if self.is_storage_migration_running() {
            return Err("存储目录正在切换中，请稍后再演化兴趣画像".to_owned());
        }
        if !self.has_interests_ready() {
            return Err(NO_INTERESTS_ERROR.to_owned());
        }
        if self
            .persona_evolve_running
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Err("兴趣画像演化正在进行中，请等待完成后重试".to_owned());
        }
        let guard = AtomicFlagGuard {
            flag: Arc::clone(&self.persona_evolve_running),
        };
        let coord = Arc::clone(self);
        tokio::spawn(async move {
            let _guard = guard;
            let res = with_llm_priority(
                LlmPriority::Foreground,
                coord.interest_domain().evolve_persona_now(&trigger_reason),
            )
            .await;
            match res {
                Ok(evo) => {
                    coord.host_event.emit(HostEventMessage::PersonaEvolved {
                        version: evo.persona.version,
                        trigger_reason: evo.persona.trigger_reason,
                        effective_n_baseline: evo.persona.effective_n_baseline,
                    });
                }
                Err(err) => {
                    let msg = err.to_string();
                    coord.host_event.emit(HostEventMessage::AnomalyNotification {
                        dedup_key: "track_failed:persona_evolve".to_owned(),
                        title: crate::i18n::tr(
                            crate::i18n::active_locale(),
                            "shell.anomaly.personaEvolveFailed.title",
                        ),
                        body: msg.clone(),
                    });
                    coord.host_event.emit(HostEventMessage::JobError {
                        job_id: format!("persona_{}", Uuid::new_v4().simple()),
                        job_kind: HostJobKind::PersonaEvolve,
                        message: msg,
                        recoverable: true,
                    });
                }
            }
            coord.emit_total_llm_failure_if_any();
        });
        Ok(())
    }

    pub async fn build_orchestrator_snapshot(
        &self,
        now: DateTime<Utc>,
        bridge_connected_override: Option<bool>,
        probe_bridge_if_offline_candidate: bool,
    ) -> Result<(OrchestratorSnapshot, Settings), String> {
        let paths = self.paths();
        let db = self.db();
        let settings = load_settings(&paths).map_err(|e| e.to_string())?;
        let interests_ready = self.has_interests_ready();
        let main_llm_usable = self.main_llm_usable();
        let interest_inputs_dirty = db.is_interest_inputs_dirty().unwrap_or(true);
        let has_resumable = self
            .cold_start_service()
            .find_best_resumable_job_id()
            .ok()
            .flatten()
            .is_some();
        let has_local_input = has_resumable
            || has_supported_corpus_doc(&settings.corpus_dirs)
            || db
                .list_corpus_docs(Some("active"))
                .map(|docs| !docs.is_empty())
                .unwrap_or(false)
            || db
                .count_bookmarks_by_platform()
                .map(|m| m.values().sum::<usize>() > 0)
                .unwrap_or(false);
        let has_bookmark_platforms = !settings.enabled_bookmark_platforms.is_empty();
        let has_active_search_platforms = !settings.enabled_search_platforms.is_empty();

        let can_icebreak = if has_local_input {
            true
        } else if !has_bookmark_platforms {
            false
        } else if let Some(connected) = bridge_connected_override {
            connected
        } else if probe_bridge_if_offline_candidate && !interests_ready && interest_inputs_dirty {
            let bridge = self.social().bridge_status().await;
            let connected = bridge.connected || bridge.diting_running || bridge.extension_connected;
            if connected {
                self.mark_chrome_bridge_connected();
            } else {
                let src = crate::i18n::tr(
                    crate::i18n::active_locale(),
                    "shell.anomaly.chromeOffline.source.initialIcebreakLocal",
                );
                self.record_chrome_bridge_offline_skip(&src);
            }
            connected
        } else {
            false
        };

        let snapshot = OrchestratorSnapshot {
            now,
            in_quiet_window: now < self.quiet_until_utc(),
            storage_migrating: self.is_storage_migration_running(),
            main_llm_usable,
            interests_ready,
            can_icebreak,
            has_bookmark_platforms,
            has_active_search_platforms,
            interest_gen_running: self.is_interest_gen_running(),
            rss_running: self.is_rss_sync_running(),
            active_search_running: self.is_active_search_running(),
            bookmark_running: self.is_bookmark_sync_running(),
            interest_inputs_dirty,
            rss_interval_mins: settings.rss_interval_mins,
            bookmark_interval_mins: settings.bookmark_interval_mins,
            active_search_schedule_mins: settings.active_search_schedule_mins,
            last_rss_at: db.latest_track_run_timestamp("daily_sync").ok().flatten(),
            last_bookmark_at: db
                .latest_track_run_timestamp("bookmark_sync")
                .ok()
                .flatten(),
            last_active_search_at: db
                .latest_track_run_timestamp("active_search")
                .ok()
                .flatten(),
            last_cold_start_at: db.latest_track_run_timestamp("cold_start").ok().flatten(),
        };
        Ok((snapshot, settings))
    }

    pub async fn try_trigger_immediate_icebreaker_if_needed(self: &Arc<Self>, reason: &str) {
        if self.is_storage_migration_running()
            || self.has_interests_ready()
            || self.is_interest_gen_running()
            || !self.main_llm_usable()
        {
            return;
        }
        let Ok((snapshot, settings)) = self
            .build_orchestrator_snapshot(Utc::now(), None, true)
            .await
        else {
            return;
        };
        if !snapshot.can_icebreak {
            return;
        }
        let has_bookmarks = !settings.enabled_bookmark_platforms.is_empty();
        self.enqueue_interest_generation_if_idle(InterestGenTrigger {
            reason: reason.to_owned(),
            corpus_dirs: settings.corpus_dirs,
            include_bookmarks: has_bookmarks,
            bookmark_platforms: if has_bookmarks {
                settings.enabled_bookmark_platforms
            } else {
                Vec::new()
            },
            max_bookmarks_per_platform: settings.max_bookmarks_per_platform,
            resume_incomplete: true,
            auto_chain_collection: true,
            skip_wiki_seed: false,
        });
    }

    pub fn restart_scheduler(self: &Arc<Self>) {
        let (cancel_tx, mut cancel_rx) = watch::channel(false);
        let cancel_flag = Arc::new(AtomicBool::new(false));
        {
            let mut guard = self
                .orchestrator_cancel
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if let Some((old_tx, old_flag)) = guard.replace((cancel_tx, Arc::clone(&cancel_flag))) {
                old_flag.store(true, Ordering::SeqCst);
                let _ = old_tx.send(true);
            }
        }

        let coord = Arc::clone(self);
        tokio::spawn(async move {
            let mut prev_tick = Utc::now();
            let mut interval = tokio::time::interval(ORCHESTRATOR_TICK_INTERVAL);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

            loop {
                tokio::select! {
                    biased;
                    changed = cancel_rx.changed() => {
                        if changed.is_err() || *cancel_rx.borrow() {
                            break;
                        }
                    }
                    _ = interval.tick() => {
                        let now = Utc::now();
                        if now.signed_duration_since(prev_tick) > SLEEP_WAKE_JUMP_THRESHOLD {
                            let new_quiet = now
                                + ChronoDuration::seconds(
                                    STARTUP_WAKE_QUIET_DELAY.as_secs() as i64,
                                );
                            coord.set_quiet_until_utc(new_quiet);
                            info!(
                                quiet_until = %new_quiet,
                                "sleep/wake wall-clock jump detected; delaying orchestrator for 5 minutes"
                            );
                        }
                        prev_tick = now;

                        if now < coord.quiet_until_utc() || coord.is_storage_migration_running() {
                            continue;
                        }

                        let Ok((snapshot, settings)) = coord
                            .build_orchestrator_snapshot(now, None, true)
                            .await
                        else {
                            continue;
                        };
                        if *cancel_rx.borrow() {
                            break;
                        }
                        let actions = evaluate_orchestrator_tick(&snapshot);

                        if actions.start_icebreaker {
                            let has_bookmarks = !settings.enabled_bookmark_platforms.is_empty();
                            coord.enqueue_interest_generation_if_idle(InterestGenTrigger {
                                reason: "首次配置自动破冰".to_owned(),
                                corpus_dirs: settings.corpus_dirs.clone(),
                                include_bookmarks: has_bookmarks,
                                bookmark_platforms: if has_bookmarks {
                                    settings.enabled_bookmark_platforms.clone()
                                } else {
                                    Vec::new()
                                },
                                max_bookmarks_per_platform: settings.max_bookmarks_per_platform,
                                resume_incomplete: true,
                                auto_chain_collection: true,
                                skip_wiki_seed: false,
                            });
                        }
                        if actions.start_bookmark_sync
                            && let Err(err) = coord.start_bookmark_sync_background(SyncTrigger::Scheduled, false)
                        {
                            warn!("orchestrator skipped bookmark sync: {err}");
                        }
                        if actions.start_interest_rebuild_7d {
                            coord.enqueue_interest_generation_if_idle(InterestGenTrigger {
                                reason: "7 天增量关注点重算".to_owned(),
                                corpus_dirs: settings.corpus_dirs.clone(),
                                include_bookmarks: false,
                                bookmark_platforms: Vec::new(),
                                max_bookmarks_per_platform: settings.max_bookmarks_per_platform,
                                resume_incomplete: false,
                                auto_chain_collection: false,
                                skip_wiki_seed: true,
                            });
                        }
                        if actions.start_rss_sync
                            && let Err(err) = coord.start_rss_sync_background(SyncTrigger::Scheduled, false)
                        {
                            warn!("orchestrator skipped RSS sync: {err}");
                        }
                        if actions.start_active_search
                            && let Err(err) = coord.start_active_search_background(SyncTrigger::Scheduled, None)
                        {
                            warn!("orchestrator skipped active search: {err}");
                        }
                        let coord_tq = Arc::clone(&coord);
                        let tick_cancel = Arc::clone(&cancel_flag);
                        tokio::spawn(async move {
                            let _ = coord_tq
                                .submit_translation_inner(
                                    TranslationTrigger::SchedulerTick,
                                    Some(tick_cancel),
                                )
                                .await;
                        });
                    }
                }
            }
        });
    }

    pub fn stop_scheduler_loop_only(&self) {
        if let Some((tx, flag)) = self
            .orchestrator_cancel
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
        {
            flag.store(true, Ordering::SeqCst);
            let _ = tx.send(true);
        }
    }

    pub fn stop_scheduler(&self) {
        self.stop_scheduler_loop_only();
        self.cancel_translation_queue();
    }

    pub fn translation_snapshot(&self) -> ContentTranslationStatus {
        self.translation
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .snapshot()
    }

    pub fn pause_translation(&self) -> u32 {
        let (cleared, cancels, flush_feed, snap) = {
            let mut t = self.translation.lock().unwrap_or_else(|p| p.into_inner());
            t.worker_gen = t.worker_gen.wrapping_add(1);
            t.worker_alive = false;
            let queued = sum_remaining(&t.queue.remaining());
            let inflight = t.queue.in_flight().map_or(0, |(_, _, n)| n as u32);
            let cleared = queued.saturating_add(inflight);
            t.queue.clear();
            t.queue.end_run();
            t.phase = TranslationPhase::Paused;
            let flush_feed = t.unflushed_translated > 0 || inflight > 0;
            t.unflushed_translated = 0;
            let cancels = t.take_cancels();
            (cleared, cancels, flush_feed, t.take_event_snapshot())
        };
        for tok in cancels {
            tok.cancel();
        }
        if flush_feed {
            self.host_event.emit(HostEventMessage::FeedTitlesTranslated);
        }
        self.emit_translation_event(
            "tq_paused",
            format!("已中断内容翻译，清空 {cleared} 篇待译"),
            "info",
            snap,
        );
        cleared
    }

    pub fn evict_translation_source(&self, source: TranslationSource) -> u32 {
        let (removed, cancel_tok, snap) = {
            let mut t = self.translation.lock().unwrap_or_else(|p| p.into_inner());
            let idx = source_index(source);
            t.evict_gen[idx] = t.evict_gen[idx].wrapping_add(1);
            let removed = t.queue.evict_source(source);
            let cancel_tok = if t.unit_cancel.as_ref().is_some_and(|(s, _)| *s == source) {
                t.unit_cancel.take().map(|(_, tok)| tok)
            } else {
                None
            };
            let snap = (removed > 0 || cancel_tok.is_some()).then(|| t.take_event_snapshot());
            (removed, cancel_tok, snap)
        };
        let cancelled_inflight = cancel_tok.is_some();
        if let Some(tok) = cancel_tok {
            tok.cancel();
        }
        if let Some(snap) = snap {
            let label = source_label(source);
            let detail = if cancelled_inflight {
                format!("{label} 已清除，移出 {removed} 篇待译并取消当前在途单元")
            } else {
                format!("{label} 已清除，移出 {removed} 篇待译")
            };
            self.emit_translation_event("tq_evicted", detail, "info", snap);
        }
        removed
    }

    pub fn cancel_translation_queue(&self) {
        self.cancel_translation_queue_internal(false);
    }

    pub fn cancel_translation_queue_for_migration(&self) {
        self.cancel_translation_queue_internal(true);
    }

    fn cancel_translation_queue_internal(&self, preserve_paused: bool) {
        let (cancels, flush_feed, snap) = {
            let mut t = self.translation.lock().unwrap_or_else(|p| p.into_inner());
            t.worker_gen = t.worker_gen.wrapping_add(1);
            t.worker_alive = false;
            let had_inflight = t.queue.in_flight().is_some();
            t.queue.clear();
            t.queue.end_run();
            if !(preserve_paused && matches!(t.phase, TranslationPhase::Paused)) {
                t.phase = TranslationPhase::Idle;
            }
            let flush_feed = t.unflushed_translated > 0 || had_inflight;
            t.unflushed_translated = 0;
            let cancels = t.take_cancels();
            (cancels, flush_feed, t.take_event_snapshot())
        };
        for tok in cancels {
            tok.cancel();
        }
        if flush_feed {
            self.host_event.emit(HostEventMessage::FeedTitlesTranslated);
        }
        self.emit_translation_event("tq_cancelled", "已取消内容翻译并清空队列".to_owned(), "info", snap);
    }

    pub async fn submit_translation(
        self: &Arc<Self>,
        trigger: TranslationTrigger,
    ) -> Result<TranslationSubmitResult, String> {
        self.submit_translation_inner(trigger, None).await
    }

    async fn submit_translation_inner(
        self: &Arc<Self>,
        trigger: TranslationTrigger,
        scheduler_cancel: Option<Arc<AtomicBool>>,
    ) -> Result<TranslationSubmitResult, String> {
        if scheduler_cancel
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::SeqCst))
        {
            return Ok(TranslationSubmitResult {
                pending: 0,
                started: false,
            });
        }
        if self.is_storage_migration_running() {
            return Err("存储目录正在切换中，请稍后再翻译".to_owned());
        }

        let (gen_before, evict_gen_before, phase_before, stats_before, exclude_ids, tiers, old_cancels) = {
            let mut t = self.translation.lock().unwrap_or_else(|p| p.into_inner());
            if scheduler_cancel
                .as_ref()
                .is_some_and(|flag| flag.load(Ordering::SeqCst))
            {
                return Ok(TranslationSubmitResult {
                    pending: 0,
                    started: false,
                });
            }
            let phase_before = t.phase.clone();
            let stats_before = t.queue.stats().clone();
            let mut old_cancels = Vec::new();
            match trigger {
                TranslationTrigger::Startup => {
                    t.worker_gen = t.worker_gen.wrapping_add(1);
                    t.worker_alive = false;
                    old_cancels = t.take_cancels();
                    t.queue = TranslationQueue::default();
                    t.unflushed_translated = 0;
                    t.failed_ids.clear();
                    t.run_id = None;
                    t.phase = TranslationPhase::Idle;
                }
                TranslationTrigger::SchedulerTick => {
                    if matches!(t.phase, TranslationPhase::Paused) {
                        return Ok(TranslationSubmitResult {
                            pending: 0,
                            started: false,
                        });
                    }
                    if let TranslationPhase::Backoff { until } = t.phase {
                        if Utc::now() < until {
                            return Ok(TranslationSubmitResult {
                                pending: sum_remaining(&t.queue.remaining()),
                                started: false,
                            });
                        }
                        t.phase = TranslationPhase::Idle;
                    }
                    if t.worker_alive {
                        return Ok(TranslationSubmitResult {
                            pending: sum_remaining(&t.queue.remaining()),
                            started: false,
                        });
                    }
                }
                TranslationTrigger::FreeServiceRecovered | TranslationTrigger::Manual => {
                    if matches!(
                        t.phase,
                        TranslationPhase::Paused | TranslationPhase::Backoff { .. }
                    ) {
                        t.phase = TranslationPhase::Idle;
                    }
                    t.failed_ids.clear();
                }
                TranslationTrigger::Collected(_) => {
                    if matches!(t.phase, TranslationPhase::Paused) {
                        t.phase = TranslationPhase::Idle;
                    }
                }
            }
            let tiers = match trigger {
                TranslationTrigger::Collected(src) => src.tiers(),
                _ => &TranslationTier::ALL,
            };
            (
                t.worker_gen,
                t.evict_gen,
                phase_before,
                stats_before,
                t.failed_ids.clone(),
                tiers,
                old_cancels,
            )
        };
        for tok in old_cancels {
            tok.cancel();
        }

        let db = self.db();
        let tiers_vec = tiers.to_vec();
        let scan_gate = self
            .translation_scan_gate
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        let scanned = tokio::task::spawn_blocking(
            move || -> Result<Vec<(TranslationTier, Vec<QueueEntry>)>, String> {
                let mut out = Vec::with_capacity(tiers_vec.len());
                for tier in tiers_vec {
                    let entries = db
                        .list_untranslated_items(tier, &exclude_ids)
                        .map_err(|e| e.to_string())?;
                    out.push((tier, entries));
                }
                if let Some((entered, release)) = scan_gate {
                    entered.notify_waiters();
                    release.wait();
                }
                Ok(out)
            },
        )
        .await
        .map_err(|e| e.to_string())??;

        let (
            pending,
            spawn_ctx,
            queued_notices,
            emit_run_start,
            emit_idle,
            emit_phase_reset,
            snap,
        ) = {
            let mut t = self.translation.lock().unwrap_or_else(|p| p.into_inner());
            if t.worker_gen != gen_before
                || self.is_storage_migration_running()
                || scheduler_cancel
                    .as_ref()
                    .is_some_and(|flag| flag.load(Ordering::SeqCst))
            {
                return Ok(TranslationSubmitResult {
                    pending: 0,
                    started: false,
                });
            }
            let mut queued_notices = Vec::new();
            for (tier, mut entries) in scanned {
                let src_idx = source_index(tier.source());
                if t.evict_gen[src_idx] != evict_gen_before[src_idx] {
                    continue;
                }
                entries.retain(|e| !t.failed_ids.contains(&e.id));
                if entries.is_empty() {
                    continue;
                }
                let added = t.queue.submit(tier, entries);
                if added > 0 {
                    queued_notices.push((tier, added, sum_remaining(&t.queue.remaining())));
                }
            }
            let pending = sum_remaining(&t.queue.remaining());
            let can_start =
                !matches!(t.phase, TranslationPhase::Backoff { .. } | TranslationPhase::Paused);
            let mut spawn_ctx = None;
            let mut emit_idle = false;
            if pending > 0 && can_start && !t.worker_alive {
                t.queue.begin_run();
                t.run_id = Some(format!("tq_{}", Uuid::new_v4().simple()));
                let run_cancel = CancellationToken::new();
                t.run_cancel = Some(run_cancel.clone());
                t.phase = TranslationPhase::Running;
                t.worker_alive = true;
                spawn_ctx = Some((t.worker_gen, run_cancel));
            } else if pending == 0
                && !t.worker_alive
                && matches!(trigger, TranslationTrigger::Manual)
            {
                emit_idle = true;
            }
            let emit_run_start = spawn_ctx.is_some() && queued_notices.is_empty();
            let emit_phase_reset = (t.phase != phase_before || *t.queue.stats() != stats_before)
                && queued_notices.is_empty()
                && !emit_run_start
                && !emit_idle
                && spawn_ctx.is_none();
            let snap = (!queued_notices.is_empty()
                || emit_run_start
                || emit_idle
                || emit_phase_reset)
                .then(|| t.take_event_snapshot());
            (
                pending,
                spawn_ctx,
                queued_notices,
                emit_run_start,
                emit_idle,
                emit_phase_reset,
                snap,
            )
        };

        if let Some(status) = snap {
            for (tier, added, q_total) in queued_notices {
                self.emit_translation_event(
                    "tq_enqueue",
                    format!(
                        "{}提交 {} 篇待译（P{}），队列共 {} 篇",
                        tier.label(),
                        added,
                        tier as u8,
                        q_total
                    ),
                    "info",
                    status.clone(),
                );
            }
            if emit_run_start {
                self.emit_translation_event(
                    "tq_probe",
                    format!("恢复翻译队列（共 {pending} 篇待译），正在探测免费翻译服务连通性"),
                    "info",
                    status,
                );
            } else if emit_idle {
                self.emit_translation_event("tq_idle", "已全部翻译".to_owned(), "info", status);
            } else if emit_phase_reset {
                self.emit_translation_event(
                    "tq_idle",
                    "已恢复空闲，暂无待译内容".to_owned(),
                    "info",
                    status,
                );
            }
        }

        let started = spawn_ctx.is_some();
        if let Some((my_gen, run_cancel)) = spawn_ctx {
            tokio::spawn(run_translation_worker(Arc::clone(self), my_gen, run_cancel));
        }

        Ok(TranslationSubmitResult { pending, started })
    }

    fn emit_translation_event(
        &self,
        stage: &str,
        detail: String,
        level: &str,
        status: ContentTranslationStatus,
    ) {
        self.host_event
            .emit(HostEventMessage::ContentTranslation(ContentTranslationEvent {
                stage: stage.to_owned(),
                detail,
                level: level.to_owned(),
                status,
            }));
    }

    pub fn enqueue_interest_generation_if_idle(
        self: &Arc<Self>,
        req: InterestGenTrigger,
    ) -> bool {
        if self.is_storage_migration_running() {
            return false;
        }
        let cancel_rx = {
            let mut q = self
                .interest_queue
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if self.is_storage_migration_running() || q.running {
                return false;
            }
            q.running = true;
            q.queued_count = 0;
            q.last_error = None;
            q.stage = Some(format!("正在生成关注点（{}）", req.reason));
            let (cancel_tx, cancel_rx) = watch::channel(false);
            *self
                .cold_start_cancel
                .lock()
                .unwrap_or_else(|p| p.into_inner()) = Some(cancel_tx);
            cancel_rx
        };

        self.emit_interest_event(InterestGenerationPayload {
            kind: InterestGenEventKind::Started,
            stage: "corpus_scan".to_owned(),
            detail: format!("已自动启动关注点生成：{}", req.reason),
            completed: 0,
            total: 1,
            queued_count: 0,
            directions_count: 0,
            nodes_count: 0,
            interests_ready: self.has_interests_ready(),
            error: None,
        });
        let coord = Arc::clone(self);
        tokio::spawn(async move {
            run_interest_generation_loop(coord, req, Vec::new(), cancel_rx).await;
        });
        true
    }

    pub fn enqueue_interest_generation_background(
        self: &Arc<Self>,
        req: InterestGenTrigger,
    ) -> bool {
        if self.is_storage_migration_running() {
            warn!(
                reason = %req.reason,
                "skipping background interest generation while storage directory migration is running"
            );
            return false;
        }
        let (spawn_cancel_rx, queued_count) = {
            let mut q = self
                .interest_queue
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if self.is_storage_migration_running() {
                return false;
            }
            if q.running {
                q.queued_count = q.queued_count.saturating_add(1);
                match q.pending.as_mut() {
                    Some(existing) => existing.merge_from(req.clone()),
                    None => q.pending = Some(req.clone()),
                }
                (None, q.queued_count)
            } else {
                q.running = true;
                q.queued_count = 0;
                q.last_error = None;
                q.stage = Some(format!("正在生成关注点（{}）", req.reason));
                let (cancel_tx, cancel_rx) = watch::channel(false);
                *self
                    .cold_start_cancel
                    .lock()
                    .unwrap_or_else(|p| p.into_inner()) = Some(cancel_tx);
                (Some(cancel_rx), 0)
            }
        };

        if let Some(cancel_rx) = spawn_cancel_rx {
            self.emit_interest_event(InterestGenerationPayload {
                kind: InterestGenEventKind::Started,
                stage: "corpus_scan".to_owned(),
                detail: format!("已自动启动关注点生成：{}", req.reason),
                completed: 0,
                total: 1,
                queued_count: 0,
                directions_count: 0,
                nodes_count: 0,
                interests_ready: self.has_interests_ready(),
                error: None,
            });
            let coord = Arc::clone(self);
            tokio::spawn(async move {
                run_interest_generation_loop(coord, req, Vec::new(), cancel_rx).await;
            });
            false
        } else {
            self.emit_interest_event(InterestGenerationPayload {
                kind: InterestGenEventKind::Queued,
                stage: "interest_queue".to_owned(),
                detail: format!(
                    "关注点生成进行中，已加入后续更新队列（待执行 {queued_count} 项）：{}",
                    req.reason
                ),
                completed: 0,
                total: 1,
                queued_count,
                directions_count: 0,
                nodes_count: 0,
                interests_ready: self.has_interests_ready(),
                error: None,
            });
            true
        }
    }

    pub async fn enqueue_interest_generation_and_wait(
        self: &Arc<Self>,
        req: InterestGenTrigger,
    ) -> Result<ColdStartResult, String> {
        if self.is_storage_migration_running() {
            return Err("存储目录正在切换中，请稍后再执行冷启动/关注点生成".to_owned());
        }
        let (tx, rx) = oneshot::channel();
        let (spawn_tx, queued_count) = {
            let mut q = self
                .interest_queue
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if self.is_storage_migration_running() {
                return Err("存储目录正在切换中，请稍后再执行冷启动/关注点生成".to_owned());
            }
            if q.running {
                q.queued_count = q.queued_count.saturating_add(1);
                match q.pending.as_mut() {
                    Some(existing) => existing.merge_from(req.clone()),
                    None => q.pending = Some(req.clone()),
                }
                q.waiters.push(tx);
                (None, q.queued_count)
            } else {
                q.running = true;
                q.queued_count = 0;
                q.last_error = None;
                q.stage = Some(format!("正在生成关注点（{}）", req.reason));
                let (cancel_tx, cancel_rx) = watch::channel(false);
                *self
                    .cold_start_cancel
                    .lock()
                    .unwrap_or_else(|p| p.into_inner()) = Some(cancel_tx);
                (Some((tx, cancel_rx)), 0)
            }
        };

        if let Some((tx, cancel_rx)) = spawn_tx {
            self.emit_interest_event(InterestGenerationPayload {
                kind: InterestGenEventKind::Started,
                stage: "corpus_scan".to_owned(),
                detail: format!("开始生成关注点：{}", req.reason),
                completed: 0,
                total: 1,
                queued_count: 0,
                directions_count: 0,
                nodes_count: 0,
                interests_ready: self.has_interests_ready(),
                error: None,
            });
            let coord = Arc::clone(self);
            tokio::spawn(async move {
                run_interest_generation_loop(coord, req, vec![tx], cancel_rx).await;
            });
        } else {
            self.emit_interest_event(InterestGenerationPayload {
                kind: InterestGenEventKind::Queued,
                stage: "interest_queue".to_owned(),
                detail: format!(
                    "关注点生成进行中，已加入后续更新队列（待执行 {queued_count} 项）：{}",
                    req.reason
                ),
                completed: 0,
                total: 1,
                queued_count,
                directions_count: 0,
                nodes_count: 0,
                interests_ready: self.has_interests_ready(),
                error: None,
            });
        }

        rx.await.map_err(|_| "关注点生成任务已中断".to_owned())?
    }

    pub fn emit_interest_event(&self, payload: InterestGenerationPayload) {
        self.host_event
            .emit(HostEventMessage::InterestGeneration(payload));
    }

    fn emit_persona_if_changed(&self, before: Option<i64>) {
        if let Ok(Some(active)) = self.db().get_active_interest_persona()
            && Some(active.version) != before
        {
            self.host_event.emit(HostEventMessage::PersonaEvolved {
                version: active.version,
                trigger_reason: active.trigger_reason,
                effective_n_baseline: active.effective_n_baseline,
            });
        }
    }

    pub fn emit_degraded_llm_notice_if_any(&self) {
        if let Some(notice) = take_degraded_llm_notice() {
            self.host_event.emit(HostEventMessage::AnomalyNotification {
                dedup_key: DEGRADED_LLM_NOTICE_KEY.to_owned(),
                title: crate::i18n::tr(
                    crate::i18n::active_locale(),
                    "shell.anomaly.llmDegraded.title",
                ),
                body: notice,
            });
        }
    }

    fn emit_total_llm_failure_if_any(&self) {
        if let Some(err) = take_total_llm_failure() {
            self.host_event.emit(HostEventMessage::AnomalyNotification {
                dedup_key: "model_all_down".to_owned(),
                title: crate::i18n::tr(
                    crate::i18n::active_locale(),
                    "shell.anomaly.llmAllDown.title",
                ),
                body: err,
            });
        }
        self.emit_degraded_llm_notice_if_any();
    }

    /// Starts RSS collection and recommendation pipeline execution on an independent task.
    pub fn start_rss_sync_background(
        self: &Arc<Self>,
        trigger: SyncTrigger,
        force: bool,
    ) -> Result<String, String> {
        if self.is_storage_migration_running() {
            return Err("存储目录正在切换中，请等待切换完成后再开始 RSS 采集".to_owned());
        }
        if !self.has_interests_ready() {
            let msg = if self.is_interest_gen_running() {
                "正在生成关注点，请等待关注点生成就绪后再开始抓取。".to_owned()
            } else {
                NO_INTERESTS_ERROR.to_owned()
            };
            return Err(msg);
        }

        let guard = {
            let mut st = self.rss_status.lock().unwrap_or_else(|p| p.into_inner());
            if self.is_storage_migration_running() {
                return Err("存储目录正在切换中，请等待切换完成后再开始 RSS 采集".to_owned());
            }
            if st.syncing {
                return Err("RSS 每日采集正在进行中".to_owned());
            }
            st.syncing = true;
            st.sync_stage = Some("rss".to_owned());
            st.sync_progress_pct = Some(0);
            SyncStatusResetGuard {
                status: Arc::clone(&self.rss_status),
            }
        };
        if self.is_storage_migration_running() {
            drop(guard);
            return Err("存储目录正在切换中，请等待切换完成后再开始 RSS 采集".to_owned());
        }

        let (cancel_tx, mut cancel_rx) = watch::channel(false);
        *self
            .rss_sync_cancel
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(cancel_tx);

        let job_id = format!("rss_sync_{}", Uuid::new_v4().simple());
        self.host_event.emit(HostEventMessage::SyncProgress {
            track: SyncTrack::Rss,
            job_id: job_id.clone(),
            stage: "rss".to_owned(),
            detail: "已启动独立线程开始 RSS 采集与推荐…".to_owned(),
            completed: 0,
            total: 1,
        });

        let coord = Arc::clone(self);
        let task_job_id = job_id.clone();
        tokio::spawn(async move {
            let _guard = guard;
            let _cancel_guard = CancelSlotGuard {
                slot: Arc::clone(&coord.rss_sync_cancel),
            };
            let (tx, mut rx) = mpsc::channel::<SyncProgress>(256);
            let status_clone = Arc::clone(&coord.rss_status);
            let host_event = Arc::clone(&coord.host_event);
            let progress_job_id = task_job_id.clone();

            let forwarder = tokio::spawn(async move {
                while let Some(prog) = rx.recv().await {
                    let total = prog.total.max(1);
                    let pct = ((prog.current.min(total) * 100) / total) as u32;
                    {
                        let mut st = status_clone.lock().unwrap_or_else(|p| p.into_inner());
                        st.sync_stage = Some(prog.stage.clone());
                        st.sync_progress_pct = Some(pct);
                    }
                    host_event.emit(HostEventMessage::SyncProgress {
                        track: SyncTrack::Rss,
                        job_id: progress_job_id.clone(),
                        stage: prog.stage,
                        detail: prog.message,
                        completed: prog.current as u32,
                        total: prog.total as u32,
                    });
                }
            });

            let persona_before = coord
                .db()
                .get_active_interest_persona()
                .ok()
                .flatten()
                .map(|r| r.version);
            let svc = coord.daily_sync_service();
            let maybe_result = {
                let exec_fut =
                    with_llm_priority(LlmPriority::Rss, svc.run_rss_sync(trigger, force, Some(tx)));
                tokio::pin!(exec_fut);
                tokio::select! {
                    biased;
                    _ = wait_cancelled(&mut cancel_rx) => None,
                    res = &mut exec_fut => Some(res),
                }
            };
            if maybe_result.is_none() {
                forwarder.abort();
            }
            let _ = forwarder.await;

            match maybe_result {
                None => {
                    drop(_cancel_guard);
                    let _ = coord
                        .db()
                        .cancel_running_job_runs_by_kind("daily_sync", "用户手动中断");
                    drop(_guard);
                    coord.host_event.emit(HostEventMessage::SyncProgress {
                        track: SyncTrack::Rss,
                        job_id: task_job_id,
                        stage: "cancelled".to_owned(),
                        detail: "已手动中断 RSS 采集".to_owned(),
                        completed: 0,
                        total: 1,
                    });
                }
                Some(Ok(stats)) => {
                    coord.emit_persona_if_changed(persona_before);
                    let now = Utc::now().to_rfc3339();
                    {
                        let mut st = coord.rss_status.lock().unwrap_or_else(|p| p.into_inner());
                        st.last_sync_at = Some(now);
                    }
                    drop(_cancel_guard);
                    drop(_guard);
                    coord.host_event.emit(HostEventMessage::SyncProgress {
                        track: SyncTrack::Rss,
                        job_id: stats.job_id,
                        stage: "同步完成".to_owned(),
                        detail: format!(
                            "RSS 采集完成：拉取 {} 条，入池 {} 条，深度分析 {} 条",
                            stats.rss_fetched, stats.recommended, stats.summarized
                        ),
                        completed: 1,
                        total: 1,
                    });
                    coord
                        .submit_translation(TranslationTrigger::Collected(TranslationSource::Rss))
                        .await
                        .ok();
                }
                Some(Err(err)) => {
                    let msg = err.to_string();
                    let _ = coord
                        .db()
                        .fail_running_job_runs_by_kind("daily_sync", &msg);
                    coord.host_event.emit(HostEventMessage::AnomalyNotification {
                        dedup_key: "track_failed:daily_sync".to_owned(),
                        title: crate::i18n::tr(
                            crate::i18n::active_locale(),
                            "shell.anomaly.rssSyncFailed.title",
                        ),
                        body: msg.clone(),
                    });
                    drop(_cancel_guard);
                    drop(_guard);
                    coord.host_event.emit(HostEventMessage::SyncProgress {
                        track: SyncTrack::Rss,
                        job_id: task_job_id.clone(),
                        stage: "failed".to_owned(),
                        detail: format!("RSS 采集失败：{msg}"),
                        completed: 0,
                        total: 1,
                    });
                    coord.host_event.emit(HostEventMessage::JobError {
                        job_id: task_job_id,
                        job_kind: HostJobKind::DailySync,
                        message: msg,
                        recoverable: true,
                    });
                }
            }
            coord.emit_total_llm_failure_if_any();
        });

        Ok(job_id)
    }

    /// Starts 6-platform active search on an independent task.
    pub fn start_active_search_background(
        self: &Arc<Self>,
        trigger: SyncTrigger,
        platforms: Option<Vec<String>>,
    ) -> Result<String, String> {
        if self.is_storage_migration_running() {
            return Err("存储目录正在切换中，请等待切换完成后再开始主动搜索".to_owned());
        }
        if !self.has_interests_ready() {
            let msg = if self.is_interest_gen_running() {
                "正在生成关注点，请等待关注点生成就绪后再开始抓取。".to_owned()
            } else {
                NO_INTERESTS_ERROR.to_owned()
            };
            return Err(msg);
        }

        let settings = load_settings(&self.paths()).map_err(|e| e.to_string())?;
        let allowed_filter: Option<HashSet<String>> = platforms
            .as_ref()
            .filter(|list| !list.is_empty())
            .map(|list| list.iter().map(|p| p.trim().to_ascii_lowercase()).collect());
        let active_platforms: Vec<String> = settings
            .enabled_search_platforms
            .iter()
            .filter(|p| {
                allowed_filter
                    .as_ref()
                    .is_none_or(|allowed| allowed.contains(&p.to_ascii_lowercase()))
            })
            .cloned()
            .collect();
        if active_platforms.is_empty() {
            return Err("未启用任何主动搜索平台，请先在「6 平台主动搜索开关」勾选平台".to_owned());
        }

        let guard = {
            let mut st = self
                .active_search_status
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if self.is_storage_migration_running() {
                return Err("存储目录正在切换中，请等待切换完成后再开始主动搜索".to_owned());
            }
            if st.syncing {
                return Err("6 平台主动搜索正在进行中".to_owned());
            }
            st.syncing = true;
            st.sync_stage = Some("active_search".to_owned());
            st.sync_progress_pct = Some(0);
            SyncStatusResetGuard {
                status: Arc::clone(&self.active_search_status),
            }
        };
        if self.is_storage_migration_running() {
            drop(guard);
            return Err("存储目录正在切换中，请等待切换完成后再开始主动搜索".to_owned());
        }

        let (cancel_tx, mut cancel_rx) = watch::channel(false);
        *self
            .active_search_cancel
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(cancel_tx);

        let job_id = format!("active_search_{}", Uuid::new_v4().simple());
        self.host_event.emit(HostEventMessage::SyncProgress {
            track: SyncTrack::ActiveSearch,
            job_id: job_id.clone(),
            stage: "active_search".to_owned(),
            detail: format!(
                "已启动独立线程开始 6 平台主动搜索（{}）…",
                active_platforms.join(" / ")
            ),
            completed: 0,
            total: active_platforms.len().max(1) as u32,
        });

        let coord = Arc::clone(self);
        let task_job_id = job_id.clone();
        tokio::spawn(async move {
            let _guard = guard;
            let _cancel_guard = CancelSlotGuard {
                slot: Arc::clone(&coord.active_search_cancel),
            };
            let (tx, mut rx) = mpsc::channel::<SyncProgress>(256);
            let status_clone = Arc::clone(&coord.active_search_status);
            let host_event = Arc::clone(&coord.host_event);
            let progress_job_id = task_job_id.clone();

            let forwarder = tokio::spawn(async move {
                while let Some(prog) = rx.recv().await {
                    let total = prog.total.max(1);
                    let pct = ((prog.current.min(total) * 100) / total) as u32;
                    {
                        let mut st = status_clone.lock().unwrap_or_else(|p| p.into_inner());
                        st.sync_stage = Some(prog.stage.clone());
                        st.sync_progress_pct = Some(pct);
                    }
                    host_event.emit(HostEventMessage::SyncProgress {
                        track: SyncTrack::ActiveSearch,
                        job_id: progress_job_id.clone(),
                        stage: prog.stage,
                        detail: prog.message,
                        completed: prog.current as u32,
                        total: prog.total as u32,
                    });
                }
            });

            let persona_before = coord
                .db()
                .get_active_interest_persona()
                .ok()
                .flatten()
                .map(|r| r.version);
            let run_started_at = Utc::now();
            let svc = coord.daily_sync_service();
            let maybe_result = {
                let exec_fut = with_llm_priority(
                    LlmPriority::ActiveSearch,
                    svc.run_active_search_sync(trigger, platforms, Some(tx)),
                );
                tokio::pin!(exec_fut);
                tokio::select! {
                    biased;
                    _ = wait_cancelled(&mut cancel_rx) => None,
                    res = &mut exec_fut => Some(res),
                }
            };
            if maybe_result.is_none() {
                forwarder.abort();
            }
            let _ = forwarder.await;

            match maybe_result {
                None => {
                    drop(_cancel_guard);
                    let _ = coord
                        .db()
                        .cancel_running_job_runs_by_kind("active_search", "用户手动中断");
                    drop(_guard);
                    coord.host_event.emit(HostEventMessage::SyncProgress {
                        track: SyncTrack::ActiveSearch,
                        job_id: task_job_id,
                        stage: "cancelled".to_owned(),
                        detail: "已手动中断 6 平台主动搜索".to_owned(),
                        completed: 0,
                        total: 1,
                    });
                }
                Some(Ok(stats)) => {
                    coord.emit_persona_if_changed(persona_before);
                    let is_auto_trigger = !matches!(trigger, SyncTrigger::Manual);
                    if stats.chrome_bridge_offline_skipped {
                        let has_recent_run = coord
                            .db()
                            .latest_track_run_timestamp("active_search")
                            .ok()
                            .flatten()
                            .is_some_and(|t| t >= run_started_at);
                        if !has_recent_run {
                            let now_iso = Utc::now().to_rfc3339();
                            let _ = coord.db().upsert_job_run(&JobRunRow {
                                id: task_job_id.clone(),
                                job_kind: "active_search".to_owned(),
                                checkpoint_json: None,
                                started_at: run_started_at.to_rfc3339(),
                                finished_at: Some(now_iso),
                                status: "failed".to_owned(),
                                stats_json: None,
                                error_summary: Some(
                                    "Chrome 扩展桥未连接，无可执行的非浏览器搜索平台".to_owned(),
                                ),
                            });
                        }
                        if is_auto_trigger {
                            let src = crate::i18n::tr(
                                crate::i18n::active_locale(),
                                "shell.anomaly.chromeOffline.source.activeSearch",
                            );
                            coord.record_chrome_bridge_offline_skip(&src);
                        }
                    } else if stats.chrome_bridge_checked_connected {
                        coord.mark_chrome_bridge_connected();
                        coord.set_chrome_unauthenticated_platforms_for_scope(
                            &active_platforms,
                            &stats.unauthenticated_platforms,
                            is_auto_trigger,
                        );
                    }
                    if stats.active_search_all_skipped {
                        let skip_msg = stats.errors.first().cloned().unwrap_or_else(|| {
                            "所有已启用主动搜索平台均因 Chrome 未连接或未登录被跳过".to_owned()
                        });
                        drop(_cancel_guard);
                        drop(_guard);
                        coord.host_event.emit(HostEventMessage::SyncProgress {
                            track: SyncTrack::ActiveSearch,
                            job_id: stats.job_id,
                            stage: "failed".to_owned(),
                            detail: format!("6 平台主动搜索已跳过：{skip_msg}"),
                            completed: 0,
                            total: 1,
                        });
                    } else {
                        let now = Utc::now().to_rfc3339();
                        {
                            let mut st = coord
                                .active_search_status
                                .lock()
                                .unwrap_or_else(|p| p.into_inner());
                            st.last_sync_at = Some(now);
                        }
                        drop(_cancel_guard);
                        drop(_guard);
                        coord.host_event.emit(HostEventMessage::SyncProgress {
                            track: SyncTrack::ActiveSearch,
                            job_id: stats.job_id,
                            stage: "同步完成".to_owned(),
                            detail: format!(
                                "6 平台主动搜索完成：获取 {} 条，入池 {} 条，深度分析 {} 条",
                                stats.search_fetched, stats.recommended, stats.summarized
                            ),
                            completed: 1,
                            total: 1,
                        });
                        let _ = coord
                            .submit_translation(TranslationTrigger::Collected(
                                TranslationSource::ActiveSearch,
                            ))
                            .await;
                    }
                }
                Some(Err(err)) => {
                    let msg = err.to_string();
                    let _ = coord
                        .db()
                        .fail_running_job_runs_by_kind("active_search", &msg);
                    coord.host_event.emit(HostEventMessage::AnomalyNotification {
                        dedup_key: "track_failed:active_search".to_owned(),
                        title: crate::i18n::tr(
                            crate::i18n::active_locale(),
                            "shell.anomaly.activeSearchFailed.title",
                        ),
                        body: msg.clone(),
                    });
                    drop(_cancel_guard);
                    drop(_guard);
                    coord.host_event.emit(HostEventMessage::SyncProgress {
                        track: SyncTrack::ActiveSearch,
                        job_id: task_job_id.clone(),
                        stage: "failed".to_owned(),
                        detail: format!("6 平台主动搜索失败：{msg}"),
                        completed: 0,
                        total: 1,
                    });
                    coord.host_event.emit(HostEventMessage::JobError {
                        job_id: task_job_id,
                        job_kind: HostJobKind::ActiveSearch,
                        message: msg,
                        recoverable: true,
                    });
                }
            }
            coord.emit_total_llm_failure_if_any();
        });

        Ok(job_id)
    }

    /// Starts 4-platform external bookmark scraping on an independent task.
    /// Bookmarks are fed strictly as strong positive samples into `FeedPoolAndFeedback`
    /// (`LocalInterestModel` + Wiki) and never enter recommendation ranking.
    pub fn start_bookmark_sync_background(
        self: &Arc<Self>,
        trigger: SyncTrigger,
        reset_existing: bool,
    ) -> Result<(String, String), String> {
        let locale = crate::i18n::active_locale();
        if self.is_storage_migration_running() {
            return Err(crate::i18n::tr(locale, "shell.bookmarks.errMigrating"));
        }
        let settings = load_settings(&self.paths()).map_err(|e| e.to_string())?;
        let platforms = settings.enabled_bookmark_platforms.clone();
        if platforms.is_empty() {
            return Err(crate::i18n::tr(locale, "shell.bookmarks.errNoPlatforms"));
        }

        let (guard, cleared_count) = if reset_existing {
            // Canonical lock order: rss_status -> active_search_status -> bookmark_sync_status.
            let rss_st = self.rss_status.lock().unwrap_or_else(|p| p.into_inner());
            let search_st = self
                .active_search_status
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let mut bm_st = self
                .bookmark_sync_status
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if self.is_storage_migration_running() {
                return Err(crate::i18n::tr(locale, "shell.bookmarks.errMigrating"));
            }
            if bm_st.syncing {
                return Err(crate::i18n::tr(locale, "shell.bookmarks.errRunning"));
            }
            if rss_st.syncing || search_st.syncing || self.is_interest_gen_running() {
                return Err(crate::i18n::tr(locale, "shell.bookmarks.errBusyOther"));
            }
            self.evict_translation_source(TranslationSource::Bookmarks);
            let cleared = self
                .db()
                .clear_social_bookmarks()
                .map_err(|e| e.to_string())?;
            clear_track_filter_logs(&self.paths(), FilterTrack::Bookmarks);
            bm_st.syncing = true;
            bm_st.sync_stage = Some("bookmarks".to_owned());
            bm_st.sync_progress_pct = Some(0);
            (
                SyncStatusResetGuard {
                    status: Arc::clone(&self.bookmark_sync_status),
                },
                Some(cleared),
            )
        } else {
            (self.try_acquire_bookmark_sync()?, None)
        };
        if self.is_storage_migration_running() {
            drop(guard);
            return Err(crate::i18n::tr(locale, "shell.bookmarks.errMigrating"));
        }

        let (cancel_tx, mut cancel_rx) = watch::channel(false);
        *self
            .bookmark_sync_cancel
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(cancel_tx);

        let job_id = format!("bookmarks_{}", Uuid::new_v4().simple());
        let cap = settings
            .max_bookmarks_per_platform
            .clamp(1, MAX_BOOKMARKS_HARD_CAP);
        let corpus_dirs = settings.corpus_dirs;
        let platforms_joined = platforms.join(" / ");
        let start_detail = if let Some(cleared) = cleared_count {
            let cleared_str = cleared.to_string();
            crate::i18n::tr_args(
                locale,
                "shell.bookmarks.startedReset",
                &[("cleared", &cleared_str), ("platforms", &platforms_joined)],
            )
        } else {
            let cap_str = cap.to_string();
            crate::i18n::tr_args(
                locale,
                "shell.bookmarks.started",
                &[("platforms", &platforms_joined), ("cap", &cap_str)],
            )
        };

        self.host_event.emit(HostEventMessage::SyncProgress {
            track: SyncTrack::Bookmarks,
            job_id: job_id.clone(),
            stage: "bookmarks".to_owned(),
            detail: start_detail.clone(),
            completed: 0,
            total: platforms.len().max(1) as u32,
        });

        let coord = Arc::clone(self);
        let task_job_id = job_id.clone();
        tokio::spawn(async move {
            let _guard = guard;
            let _cancel_guard = CancelSlotGuard {
                slot: Arc::clone(&coord.bookmark_sync_cancel),
            };
            let started_at = Utc::now().to_rfc3339();
            let _ = coord.db().upsert_job_run(&JobRunRow {
                id: task_job_id.clone(),
                job_kind: "bookmark_sync".to_owned(),
                checkpoint_json: None,
                started_at: started_at.clone(),
                finished_at: None,
                status: "running".to_owned(),
                stats_json: None,
                error_summary: None,
            });

            let (tx, mut rx) = mpsc::channel::<SyncProgress>(64);
            let status_clone = Arc::clone(&coord.bookmark_sync_status);
            let host_event = Arc::clone(&coord.host_event);
            let progress_job_id = task_job_id.clone();

            let forwarder = tokio::spawn(async move {
                while let Some(prog) = rx.recv().await {
                    let total = prog.total.max(1);
                    let pct = ((prog.current.min(total) * 100) / total) as u32;
                    let stage = if prog.stage == "bookmark_cluster" {
                        "bookmarks".to_owned()
                    } else {
                        prog.stage
                    };
                    {
                        let mut st = status_clone.lock().unwrap_or_else(|p| p.into_inner());
                        st.sync_stage = Some(stage.clone());
                        st.sync_progress_pct = Some(pct);
                    }
                    host_event.emit(HostEventMessage::SyncProgress {
                        track: SyncTrack::Bookmarks,
                        job_id: progress_job_id.clone(),
                        stage,
                        detail: prog.message,
                        completed: prog.current as u32,
                        total: prog.total as u32,
                    });
                }
            });

            let svc = coord.cold_start_service();
            let maybe_summary = {
                let exec_fut = with_llm_priority(
                    LlmPriority::Bookmarks,
                    svc.sync_bookmarks_for_interests_with_progress(&platforms, cap, Some(tx)),
                );
                tokio::pin!(exec_fut);
                tokio::select! {
                    biased;
                    _ = wait_cancelled(&mut cancel_rx) => None,
                    res = &mut exec_fut => Some(res),
                }
            };
            if maybe_summary.is_none() {
                forwarder.abort();
            }
            let _ = forwarder.await;

            let is_auto_trigger = !matches!(trigger, SyncTrigger::Manual);
            match maybe_summary {
                None => {
                    drop(_cancel_guard);
                    let _ = coord
                        .db()
                        .cancel_running_job_runs_by_kind("bookmark_sync", "用户手动中断");
                    drop(_guard);
                    coord.host_event.emit(HostEventMessage::SyncProgress {
                        track: SyncTrack::Bookmarks,
                        job_id: task_job_id,
                        stage: "cancelled".to_owned(),
                        detail: crate::i18n::tr(
                            crate::i18n::active_locale(),
                            "shell.bookmarks.cancelled",
                        ),
                        completed: 0,
                        total: 1,
                    });
                }
                Some(Ok(summary)) if !summary.bridge_connected => {
                    let err_msg = summary
                        .errors
                        .first()
                        .cloned()
                        .unwrap_or_else(|| {
                            crate::i18n::tr(
                                crate::i18n::active_locale(),
                                "shell.bookmarks.chromeOffline",
                            )
                        });
                    let _ = coord.db().upsert_job_run(&JobRunRow {
                        id: task_job_id.clone(),
                        job_kind: "bookmark_sync".to_owned(),
                        checkpoint_json: None,
                        started_at,
                        finished_at: Some(Utc::now().to_rfc3339()),
                        status: "failed".to_owned(),
                        stats_json: None,
                        error_summary: Some(err_msg.clone()),
                    });
                    if is_auto_trigger {
                        let src = crate::i18n::tr(
                            crate::i18n::active_locale(),
                            "shell.anomaly.chromeOffline.source.bookmarkSync",
                        );
                        coord.record_chrome_bridge_offline_skip(&src);
                    }
                    drop(_cancel_guard);
                    drop(_guard);
                    coord.host_event.emit(HostEventMessage::SyncProgress {
                        track: SyncTrack::Bookmarks,
                        job_id: task_job_id.clone(),
                        stage: "failed".to_owned(),
                        detail: err_msg.clone(),
                        completed: 0,
                        total: 1,
                    });
                    coord.host_event.emit(HostEventMessage::JobError {
                        job_id: task_job_id,
                        job_kind: HostJobKind::BookmarkSync,
                        message: err_msg,
                        recoverable: true,
                    });
                }
                Some(Ok(summary)) => {
                    coord.mark_chrome_bridge_connected();
                    coord.set_chrome_unauthenticated_platforms_for_scope(
                        &platforms,
                        &summary.unauthenticated_platforms,
                        is_auto_trigger,
                    );

                    let has_synced = !summary.synced_item_ids.is_empty();
                    let interests_ready = coord.has_interests_ready();
                    let mut wiki_committed = 0usize;
                    let mut interest_gen_enqueued = false;

                    if has_synced {
                        let _ = coord.db().set_interest_inputs_dirty(true);
                        let _ = coord
                            .submit_translation(TranslationTrigger::Collected(
                                TranslationSource::Bookmarks,
                            ))
                            .await;
                    }

                    if has_synced && interests_ready {
                        let pool = coord.feed_pool();
                        with_llm_priority(LlmPriority::Bookmarks, async {
                            for item_id in &summary.synced_item_ids {
                                match pool.record_external_bookmark(item_id, Utc::now()) {
                                    Ok(outcome) => {
                                        if let Some(pending) = outcome.pending_wiki {
                                            match pool.run_pending_wiki(pending).await {
                                                Ok(report) => {
                                                    wiki_committed += 1;
                                                    coord.host_event.emit(
                                                        HostEventMessage::WikiEvolved {
                                                            commit_oid: report.commit_hash,
                                                            summary: report.commit_summary,
                                                            touched_pages: report.touched_slugs,
                                                            trigger_kind: "external_bookmark"
                                                                .to_owned(),
                                                        },
                                                    );
                                                }
                                                Err(err) => {
                                                    warn!(item_id = %item_id, "external bookmark wiki evolve failed: {err}");
                                                }
                                            }
                                        }
                                    }
                                    Err(err) => {
                                        warn!(item_id = %item_id, "external bookmark feedback failed: {err}");
                                    }
                                }
                            }
                        })
                        .await;
                    } else if !interests_ready
                        && summary.total_bookmarks > 0
                        && coord.main_llm_usable()
                    {
                        interest_gen_enqueued =
                            coord.enqueue_interest_generation_if_idle(InterestGenTrigger {
                                reason: format!(
                                    "使用已同步的 {} 条社媒收藏生成关注点",
                                    summary.total_bookmarks
                                ),
                                corpus_dirs,
                                include_bookmarks: false,
                                bookmark_platforms: Vec::new(),
                                max_bookmarks_per_platform: cap,
                                resume_incomplete: false,
                                auto_chain_collection: true,
                                skip_wiki_seed: false,
                            });
                    }

                    let platform_breakdown = platforms
                        .iter()
                        .map(|p| {
                            let key = if p.eq_ignore_ascii_case("x") {
                                "twitter"
                            } else {
                                p.as_str()
                            };
                            let count = summary.per_platform_totals.get(key).copied().unwrap_or(0);
                            format!("{key} {count}")
                        })
                        .collect::<Vec<_>>()
                        .join(" / ");
                    let done_detail = if interest_gen_enqueued {
                        format!(
                            "已抓取 {} 条新收藏（累计 {} 条：{}），已自动启动关注点生成",
                            summary.fetched_count, summary.total_bookmarks, platform_breakdown
                        )
                    } else if has_synced {
                        format!(
                            "已增量吸收 {} 条新收藏（Wiki 提交 {} 次，累计 {} 条：{}）",
                            summary.synced_item_ids.len(),
                            wiki_committed,
                            summary.total_bookmarks,
                            platform_breakdown
                        )
                    } else {
                        format!(
                            "社媒收藏抓取完成：无新增（累计 {} 条：{}）",
                            summary.total_bookmarks, platform_breakdown
                        )
                    };

                    let now = Utc::now().to_rfc3339();
                    {
                        let mut st = coord
                            .bookmark_sync_status
                            .lock()
                            .unwrap_or_else(|p| p.into_inner());
                        st.last_sync_at = Some(now.clone());
                    }
                    let _ = coord.db().upsert_job_run(&JobRunRow {
                        id: task_job_id.clone(),
                        job_kind: "bookmark_sync".to_owned(),
                        checkpoint_json: None,
                        started_at,
                        finished_at: Some(now),
                        status: "completed".to_owned(),
                        stats_json: Some(
                            serde_json::json!({
                                "fetched_count": summary.fetched_count,
                                "total_bookmarks": summary.total_bookmarks,
                            })
                            .to_string(),
                        ),
                        error_summary: if summary.errors.is_empty() {
                            None
                        } else {
                            Some(summary.errors.join("; "))
                        },
                    });
                    drop(_cancel_guard);
                    drop(_guard);
                    coord.host_event.emit(HostEventMessage::SyncProgress {
                        track: SyncTrack::Bookmarks,
                        job_id: task_job_id,
                        stage: "同步完成".to_owned(),
                        detail: done_detail,
                        completed: 1,
                        total: 1,
                    });
                }
                Some(Err(err)) => {
                    let msg = err.to_string();
                    let _ = coord.db().upsert_job_run(&JobRunRow {
                        id: task_job_id.clone(),
                        job_kind: "bookmark_sync".to_owned(),
                        checkpoint_json: None,
                        started_at,
                        finished_at: Some(Utc::now().to_rfc3339()),
                        status: "failed".to_owned(),
                        stats_json: None,
                        error_summary: Some(msg.clone()),
                    });
                    coord.host_event.emit(HostEventMessage::AnomalyNotification {
                        dedup_key: "track_failed:bookmark_sync".to_owned(),
                        title: crate::i18n::tr(
                            crate::i18n::active_locale(),
                            "shell.anomaly.bookmarkSyncFailed.title",
                        ),
                        body: msg.clone(),
                    });
                    drop(_cancel_guard);
                    drop(_guard);
                    coord.host_event.emit(HostEventMessage::SyncProgress {
                        track: SyncTrack::Bookmarks,
                        job_id: task_job_id.clone(),
                        stage: "failed".to_owned(),
                        detail: format!("社媒收藏抓取失败：{msg}"),
                        completed: 0,
                        total: 1,
                    });
                    coord.host_event.emit(HostEventMessage::JobError {
                        job_id: task_job_id,
                        job_kind: HostJobKind::BookmarkSync,
                        message: msg,
                        recoverable: true,
                    });
                }
            }
            coord.emit_total_llm_failure_if_any();
        });

        Ok((job_id, start_detail))
    }

    /// Starts RSS, active search, and bookmark sync concurrently on independent tasks.
    pub fn start_all_collection_tracks_background(
        self: &Arc<Self>,
        trigger: SyncTrigger,
        force: bool,
        platforms: Option<Vec<String>>,
    ) -> Result<Vec<String>, String> {
        if self.is_storage_migration_running() {
            return Err("存储目录正在切换中，请等待切换完成后再开始同步".to_owned());
        }
        if !self.has_interests_ready() {
            let msg = if self.is_interest_gen_running() {
                "正在生成关注点，请等待关注点生成就绪后再开始抓取。".to_owned()
            } else {
                NO_INTERESTS_ERROR.to_owned()
            };
            return Err(msg);
        }

        let filter_set: Option<HashSet<String>> = platforms
            .as_ref()
            .filter(|list| !list.is_empty())
            .map(|list| list.iter().map(|p| p.trim().to_ascii_lowercase()).collect());

        let mut started = Vec::new();
        let mut first_err: Option<String> = None;

        if filter_set.as_ref().is_none_or(|s| s.contains("rss")) {
            match self.start_rss_sync_background(trigger, force) {
                Ok(id) => started.push(id),
                Err(err) => {
                    first_err.get_or_insert(err);
                }
            }
        }

        match self.start_active_search_background(trigger, platforms.clone()) {
            Ok(id) => started.push(id),
            Err(err) => {
                first_err.get_or_insert(err);
            }
        }

        if filter_set.is_none() {
            match self.start_bookmark_sync_background(trigger, false) {
                Ok((id, _)) => started.push(id),
                Err(err) => {
                    first_err.get_or_insert(err);
                }
            }
        }

        if started.is_empty() {
            return Err(first_err.unwrap_or_else(|| "所有采集任务均已在运行或未启用平台".to_owned()));
        }
        Ok(started)
    }
}

async fn run_interest_generation_loop(
    coord: Arc<TaskCoordinator>,
    mut current_req: InterestGenTrigger,
    mut current_waiters: Vec<oneshot::Sender<Result<ColdStartResult, String>>>,
    mut cancel_rx: watch::Receiver<bool>,
) {
    let mut cancel_guard = Some(CancelSlotGuard {
        slot: Arc::clone(&coord.cold_start_cancel),
    });
    let mut pending_auto_chain = false;
    loop {
        let was_ready = coord.has_interests_ready();
        let persona_before = coord
            .db()
            .get_active_interest_persona()
            .ok()
            .flatten()
            .map(|r| r.version);
        let _ = coord.db().set_interest_inputs_dirty(false);
        pending_auto_chain |= current_req.auto_chain_collection;

        let settings = load_settings(&coord.paths()).unwrap_or_default();
        let mut merged_dirs = settings.corpus_dirs.clone();
        for dir in &current_req.corpus_dirs {
            if !merged_dirs.contains(dir) {
                merged_dirs.push(dir.clone());
            }
        }

        let bookmark_platforms = if current_req.include_bookmarks {
            if current_req.bookmark_platforms.is_empty() {
                settings.enabled_bookmark_platforms.clone()
            } else {
                current_req.bookmark_platforms.clone()
            }
        } else {
            Vec::new()
        };

        let max_bm = if current_req.max_bookmarks_per_platform > 0 {
            current_req
                .max_bookmarks_per_platform
                .clamp(1, MAX_BOOKMARKS_HARD_CAP)
        } else {
            settings
                .max_bookmarks_per_platform
                .clamp(1, MAX_BOOKMARKS_HARD_CAP)
        };

        let svc = coord.cold_start_service();
        let resume_job_id = if current_req.resume_incomplete {
            svc.find_best_resumable_job_id().ok().flatten()
        } else {
            None
        };

        let run_priority = if current_req.skip_wiki_seed {
            LlmPriority::WikiUpdater
        } else {
            LlmPriority::Foreground
        };
        let bookmark_platforms_used = bookmark_platforms.clone();
        let bm_report_slot: Mutex<Option<BookmarkSyncSummary>> = Mutex::new(None);
        let opts = ColdStartOptions {
            corpus_dirs: merged_dirs,
            bookmark_platforms,
            max_bookmarks_per_platform: max_bm,
            resume_job_id,
            skip_wiki_seed: current_req.skip_wiki_seed,
            ..Default::default()
        };

        let (prog_tx, mut prog_rx) = mpsc::channel::<SyncProgress>(256);
        let coord_prog = Arc::clone(&coord);
        let prog_forwarder = tokio::spawn(async move {
            while let Some(prog) = prog_rx.recv().await {
                let queued_count = {
                    let mut q = coord_prog
                        .interest_queue
                        .lock()
                        .unwrap_or_else(|p| p.into_inner());
                    q.stage = Some(prog.message.clone());
                    q.queued_count
                };
                coord_prog.emit_interest_event(InterestGenerationPayload {
                    kind: InterestGenEventKind::Progress,
                    stage: prog.stage,
                    detail: prog.message,
                    completed: prog.current as u32,
                    total: prog.total as u32,
                    queued_count,
                    directions_count: 0,
                    nodes_count: 0,
                    interests_ready: coord_prog.has_interests_ready(),
                    error: None,
                });
            }
        });

        let maybe_run_result = {
            let exec_fut = with_llm_priority(
                run_priority,
                svc.run_cold_start_with_progress_and_bookmark_report(
                    opts,
                    Some(prog_tx),
                    Some(&bm_report_slot),
                ),
            );
            tokio::pin!(exec_fut);
            tokio::select! {
                biased;
                _ = wait_cancelled(&mut cancel_rx) => None,
                res = &mut exec_fut => Some(res.map_err(|e| e.to_string())),
            }
        };
        if maybe_run_result.is_none() {
            prog_forwarder.abort();
        }
        let _ = prog_forwarder.await;
        let bm_summary = bm_report_slot
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        if let Some(bm_summary) = bm_summary {
            if !bm_summary.synced_item_ids.is_empty() {
                let _ = coord
                    .submit_translation(TranslationTrigger::Collected(
                        TranslationSource::Bookmarks,
                    ))
                    .await;
            }
            let notify_auto = current_req.auto_chain_collection;
            if bm_summary.bridge_connected {
                coord.mark_chrome_bridge_connected();
                coord.set_chrome_unauthenticated_platforms_for_scope(
                    &bookmark_platforms_used,
                    &bm_summary.unauthenticated_platforms,
                    notify_auto,
                );
            } else if notify_auto {
                let src = crate::i18n::tr(
                    crate::i18n::active_locale(),
                    "shell.anomaly.chromeOffline.source.initialIcebreakBookmarks",
                );
                coord.record_chrome_bridge_offline_skip(&src);
            }
        }
        coord.emit_total_llm_failure_if_any();

        let Some(run_result) = maybe_run_result else {
            drop(cancel_guard.take());
            let _ = coord.db().set_interest_inputs_dirty(true);
            let _ = coord
                .db()
                .cancel_running_job_runs_by_kind("cold_start", "用户手动中断");
            let queued_waiters = {
                let mut q = coord
                    .interest_queue
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                q.running = false;
                q.pending = None;
                q.queued_count = 0;
                q.stage = None;
                q.last_error = None;
                std::mem::take(&mut q.waiters)
            };
            let cancel_msg = "已手动中断冷启动/关注点生成".to_owned();
            for tx in current_waiters.drain(..).chain(queued_waiters) {
                let _ = tx.send(Err(cancel_msg.clone()));
            }
            coord.emit_interest_event(InterestGenerationPayload {
                kind: InterestGenEventKind::Cancelled,
                stage: "cancelled".to_owned(),
                detail: cancel_msg,
                completed: 0,
                total: 1,
                queued_count: 0,
                directions_count: 0,
                nodes_count: 0,
                interests_ready: coord.has_interests_ready(),
                error: None,
            });
            break;
        };

        if let Ok(ref res) = run_result {
            if res.wiki_commits > 0 {
                let count_str = res.wiki_commits.to_string();
                coord.host_event.emit(HostEventMessage::WikiEvolved {
                    commit_oid: res.job_id.clone(),
                    summary: crate::i18n::tr_args(
                        crate::i18n::active_locale(),
                        "shell.wiki.coldStartEvolved",
                        &[("count", &count_str)],
                    ),
                    touched_pages: Vec::new(),
                    trigger_kind: "cold_start".to_owned(),
                });
            }
            coord.emit_persona_if_changed(persona_before);
        }

        let next_batch = {
            let mut q = coord
                .interest_queue
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if let Some(next_req) = q.pending.take() {
                let next_waiters = std::mem::take(&mut q.waiters);
                q.queued_count = 0;
                q.stage = Some(format!("执行队列中的关注点更新（{}）", next_req.reason));
                Some((next_req, next_waiters))
            } else {
                drop(cancel_guard.take());
                q.running = false;
                q.queued_count = 0;
                q.stage = None;
                match &run_result {
                    Ok(_) => {
                        q.last_completed_at = Some(Utc::now().to_rfc3339());
                        q.last_error = None;
                    }
                    Err(msg) => {
                        q.last_error = Some(msg.clone());
                    }
                }
                None
            }
        };

        for tx in current_waiters.drain(..) {
            let _ = tx.send(run_result.clone());
        }

        if let Some((next_req, next_waiters)) = next_batch {
            coord.emit_interest_event(InterestGenerationPayload {
                kind: InterestGenEventKind::Started,
                stage: "corpus_scan".to_owned(),
                detail: format!(
                    "上一轮完成，开始处理队列中的关注点更新：{}",
                    next_req.reason
                ),
                completed: 0,
                total: 1,
                queued_count: 0,
                directions_count: 0,
                nodes_count: 0,
                interests_ready: coord.has_interests_ready(),
                error: None,
            });
            current_req = next_req;
            current_waiters = next_waiters;
            continue;
        }

        match run_result {
            Ok(res) => {
                let ready = coord.has_interests_ready();
                let locale = crate::i18n::active_locale();
                let detail = if ready {
                    let directions = res.directions_count.to_string();
                    let nodes = res.interest_nodes_count.to_string();
                    if pending_auto_chain {
                        crate::i18n::tr_args(
                            locale,
                            "shell.interests.readyAutoChain",
                            &[("directions", &directions), ("nodes", &nodes)],
                        )
                    } else {
                        crate::i18n::tr_args(
                            locale,
                            "shell.interests.readyManual",
                            &[("directions", &directions), ("nodes", &nodes)],
                        )
                    }
                } else {
                    crate::i18n::tr(locale, "shell.interests.emptyResult")
                };
                coord.emit_interest_event(InterestGenerationPayload {
                    kind: InterestGenEventKind::Completed,
                    stage: "finalize".to_owned(),
                    detail,
                    completed: 1,
                    total: 1,
                    queued_count: 0,
                    directions_count: res.directions_count as u32,
                    nodes_count: res.interest_nodes_count as u32,
                    interests_ready: ready,
                    error: None,
                });
                if pending_auto_chain && ready {
                    let _ = coord.start_rss_sync_background(SyncTrigger::Scheduled, false);
                    let _ = coord.start_active_search_background(SyncTrigger::Scheduled, None);
                }
            }
            Err(msg) => {
                if was_ready {
                    let _ = coord.db().set_interest_inputs_dirty(true);
                }
                coord.host_event.emit(HostEventMessage::AnomalyNotification {
                    dedup_key: "track_failed:cold_start".to_owned(),
                    title: crate::i18n::tr(
                        crate::i18n::active_locale(),
                        "shell.anomaly.coldStartFailed.title",
                    ),
                    body: msg.clone(),
                });
                coord.emit_interest_event(InterestGenerationPayload {
                    kind: InterestGenEventKind::Failed,
                    stage: "interest_gen".to_owned(),
                    detail: msg.clone(),
                    completed: 0,
                    total: 1,
                    queued_count: 0,
                    directions_count: 0,
                    nodes_count: 0,
                    interests_ready: coord.has_interests_ready(),
                    error: Some(msg.clone()),
                });
                coord.host_event.emit(HostEventMessage::JobError {
                    job_id: format!("cold_{}", Uuid::new_v4().simple()),
                    job_kind: HostJobKind::ColdStart,
                    message: msg,
                    recoverable: true,
                });
            }
        }
        break;
    }
}

fn dir_contains_supported_doc(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if name.starts_with('.') || name == "node_modules" || name == "target" {
                continue;
            }
            if dir_contains_supported_doc(&path) {
                return true;
            }
            continue;
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        if matches!(
            ext.as_str(),
            "md" | "markdown" | "txt" | "pdf" | "docx" | "html" | "htm"
        ) {
            return true;
        }
    }
    false
}

fn has_supported_corpus_doc(dirs: &[PathBuf]) -> bool {
    dirs.iter().any(|d| dir_contains_supported_doc(d))
}

async fn wait_cancelled(rx: &mut watch::Receiver<bool>) {
    if *rx.borrow() {
        return;
    }
    while rx.changed().await.is_ok() {
        if *rx.borrow() {
            return;
        }
    }
    std::future::pending::<()>().await;
}

fn normalize_social_alert_platform(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    if lower == "x" {
        "twitter".to_owned()
    } else {
        lower
    }
}

fn enter_translation_backoff(coord: &TaskCoordinator, my_gen: u64, err_msg: &str) {
    let maybe_ev = {
        let mut t = coord.translation.lock().unwrap_or_else(|p| p.into_inner());
        if t.worker_gen != my_gen {
            return;
        }
        let until = Utc::now() + ChronoDuration::seconds(QUEUE_UNAVAILABLE_BACKOFF_SECS);
        t.queue.end_run();
        t.phase = TranslationPhase::Backoff { until };
        t.worker_alive = false;
        t.run_cancel = None;
        t.unit_cancel = None;
        let flush_feed = t.unflushed_translated > 0;
        t.unflushed_translated = 0;
        let detail = format!(
            "免费翻译服务不可用（{err_msg}），冷却至 {}（5 分钟后重试）",
            until.with_timezone(&Local).format("%H:%M")
        );
        Some((detail, flush_feed, t.take_event_snapshot()))
    };
    if let Some((detail, flush_feed, snap)) = maybe_ev {
        if flush_feed {
            coord.host_event.emit(HostEventMessage::FeedTitlesTranslated);
        }
        coord.emit_translation_event("tq_backoff", detail, "warn", snap);
    }
}

async fn run_translation_worker(
    coord: Arc<TaskCoordinator>,
    my_gen: u64,
    run_cancel: CancellationToken,
) {
    let initial_ft = Arc::clone(
        &coord
            .free_translator
            .read()
            .unwrap_or_else(|p| p.into_inner()),
    );
    match probe_free_translator(&initial_ft, Some(run_cancel.clone())).await {
        Ok(()) => {
            let snap = {
                let mut t = coord.translation.lock().unwrap_or_else(|p| p.into_inner());
                if t.worker_gen != my_gen {
                    return;
                }
                t.take_event_snapshot()
            };
            coord.emit_translation_event(
                "tq_probe",
                "免费翻译服务连通性正常".to_owned(),
                "info",
                snap,
            );
        }
        Err(TranslateError::Cancelled) => return,
        Err(err) => {
            let err_msg = err.to_string();
            let probe_snap = {
                let mut t = coord.translation.lock().unwrap_or_else(|p| p.into_inner());
                if t.worker_gen != my_gen {
                    return;
                }
                t.take_event_snapshot()
            };
            coord.emit_translation_event(
                "tq_probe",
                format!("免费翻译服务连通性探测失败：{err_msg}"),
                "warn",
                probe_snap,
            );
            enter_translation_backoff(&coord, my_gen, &err_msg);
            return;
        }
    }

    let mut consecutive_failed_units: usize = 0;
    let mut last_feed_emit = Instant::now();

    loop {
        let (unit, unit_cancel, start_ev) = {
            let mut t = coord.translation.lock().unwrap_or_else(|p| p.into_inner());
            if t.worker_gen != my_gen {
                return;
            }
            let Some(unit) = t.queue.next_unit() else {
                t.queue.end_run();
                t.phase = TranslationPhase::Done;
                t.worker_alive = false;
                t.run_cancel = None;
                t.unit_cancel = None;
                let flush_feed = t.unflushed_translated > 0;
                t.unflushed_translated = 0;
                let stats = t.queue.stats().clone();
                let snap = t.take_event_snapshot();
                drop(t);
                if flush_feed {
                    coord.host_event.emit(HostEventMessage::FeedTitlesTranslated);
                }
                coord.emit_translation_event(
                    "tq_completed",
                    format!("本轮完成：成功 {}，失败 {}", stats.succeeded, stats.failed),
                    "info",
                    snap,
                );
                return;
            };
            let unit_cancel = run_cancel.child_token();
            t.unit_cancel = Some((unit.tier.source(), unit_cancel.clone()));
            let start_ev = if let Some(prev) = unit.preempted_from {
                (
                    "tq_preempt",
                    format!("[{}] 插队，暂停 [{}]", unit.tier.label(), prev.label()),
                    t.take_event_snapshot(),
                )
            } else {
                let label = format_current_title(&unit.entries[0].title, unit.entries.len());
                (
                    "tq_start",
                    format!("[{}] 开始翻译：{label}", unit.tier.label()),
                    t.take_event_snapshot(),
                )
            };
            (unit, unit_cancel, start_ev)
        };
        coord.emit_translation_event(start_ev.0, start_ev.1, "info", start_ev.2);

        let db = coord.db();
        let reread_db = Arc::clone(&db);
        let ids: Vec<String> = unit.entries.iter().map(|e| e.id.clone()).collect();
        let reread_rows = match tokio::task::spawn_blocking(move || {
            ids.into_iter()
                .map(|id| {
                    let row = reread_db.get_feed_item(&id).ok().flatten();
                    (id, row)
                })
                .collect::<Vec<_>>()
        })
        .await
        {
            Ok(rows) => rows,
            Err(err) => {
                warn!("translation worker reread task panicked: {err}");
                Vec::new()
            }
        };

        let is_title_only_batch = unit.entries[0].title_only;
        let expected_source = unit.tier.source();
        let mut title_only_rows = Vec::new();
        let mut body_rows = Vec::new();
        let mut outcome_map: HashMap<String, QueueItemOutcome> = HashMap::new();
        for (id, maybe_row) in reread_rows {
            match maybe_row {
                Some(row) if feed_item_source(&row) == expected_source => {
                    let need = item_translation_need(&row);
                    if need.needs_body {
                        body_rows.push(row);
                    } else if need.needs_title {
                        title_only_rows.push(row);
                    } else {
                        outcome_map.insert(id, QueueItemOutcome::Skipped);
                    }
                }
                _ => {
                    outcome_map.insert(id, QueueItemOutcome::Skipped);
                }
            }
        }

        let mut cancelled_in_unit = unit_cancel.is_cancelled();
        if !cancelled_in_unit && (!title_only_rows.is_empty() || !body_rows.is_empty()) {
            let ft = Arc::clone(
                &coord
                    .free_translator
                    .read()
                    .unwrap_or_else(|p| p.into_inner()),
            );
            let translator = ContentTranslator::free_only(ft);
            if !title_only_rows.is_empty() {
                for (id, out) in translator
                    .translate_queue_titles(&db, &title_only_rows, unit_cancel.clone())
                    .await
                {
                    if matches!(out, QueueItemOutcome::Cancelled) {
                        cancelled_in_unit = true;
                        break;
                    }
                    outcome_map.insert(id, out);
                }
            }
            if !cancelled_in_unit {
                for row in &body_rows {
                    let out = translator
                        .translate_queue_body(&db, row, unit_cancel.clone())
                        .await;
                    if matches!(out, QueueItemOutcome::Cancelled) {
                        cancelled_in_unit = true;
                        break;
                    }
                    outcome_map.insert(row.id.clone(), out);
                }
            }
        }

        if cancelled_in_unit || unit_cancel.is_cancelled() {
            let should_exit = {
                let mut t = coord.translation.lock().unwrap_or_else(|p| p.into_inner());
                if t.worker_gen != my_gen {
                    true
                } else {
                    t.unit_cancel = None;
                    t.queue.abort_unit();
                    false
                }
            };
            if should_exit {
                return;
            }
            continue;
        }

        let mut unit_outcomes = Vec::with_capacity(unit.entries.len());
        let mut unit_translated = 0usize;
        let mut unit_failed = 0usize;
        let mut unit_skipped = 0usize;
        let mut first_err: Option<String> = None;
        let mut new_failed_ids = Vec::new();
        for entry in &unit.entries {
            match outcome_map
                .remove(&entry.id)
                .unwrap_or(QueueItemOutcome::Skipped)
            {
                QueueItemOutcome::Translated => {
                    unit_outcomes.push(UnitItemOutcome::Translated);
                    unit_translated += 1;
                }
                QueueItemOutcome::Failed(msg) => {
                    unit_outcomes.push(UnitItemOutcome::Failed);
                    unit_failed += 1;
                    new_failed_ids.push(entry.id.clone());
                    if first_err.is_none() {
                        first_err = Some(msg);
                    }
                }
                QueueItemOutcome::Skipped => {
                    unit_outcomes.push(UnitItemOutcome::Skipped);
                    unit_skipped += 1;
                }
                QueueItemOutcome::Cancelled => {
                    cancelled_in_unit = true;
                    break;
                }
            }
        }
        if cancelled_in_unit {
            let should_exit = {
                let mut t = coord.translation.lock().unwrap_or_else(|p| p.into_inner());
                if t.worker_gen != my_gen {
                    true
                } else {
                    t.unit_cancel = None;
                    t.queue.abort_unit();
                    false
                }
            };
            if should_exit {
                return;
            }
            continue;
        }

        let (emit_feed_refresh, snap) = {
            let mut t = coord.translation.lock().unwrap_or_else(|p| p.into_inner());
            if t.worker_gen != my_gen {
                return;
            }
            t.unit_cancel = None;
            t.queue.finish_unit(&unit_outcomes);
            for fid in new_failed_ids {
                t.failed_ids.insert(fid);
            }
            t.unflushed_translated += unit_translated;
            let emit_feed_refresh = t.unflushed_translated >= TRANSLATION_UI_REFRESH_EVERY
                || (t.unflushed_translated > 0
                    && last_feed_emit.elapsed() >= TRANSLATION_UI_REFRESH_MIN_INTERVAL);
            if emit_feed_refresh {
                t.unflushed_translated = 0;
            }
            let snap = if unit_translated > 0 || unit_failed > 0 {
                Some(t.take_event_snapshot())
            } else {
                None
            };
            (emit_feed_refresh, snap)
        };

        if let Some(snap) = snap {
            if unit_translated > 0 {
                if is_title_only_batch {
                    coord.emit_translation_event(
                        "tq_titles",
                        format!(
                            "[{}] 标题批完成：成功 {} / 失败 {} / 跳过 {}",
                            unit.tier.label(),
                            unit_translated,
                            unit_failed,
                            unit_skipped
                        ),
                        "info",
                        snap.clone(),
                    );
                } else {
                    coord.emit_translation_event(
                        "tq_item",
                        format!("[{}] 已完成《{}》", unit.tier.label(), unit.entries[0].title),
                        "info",
                        snap.clone(),
                    );
                }
            }
            if unit_failed > 0 {
                coord.emit_translation_event(
                    "tq_failed",
                    format!(
                        "[{}] 翻译失败 {} 条：{}",
                        unit.tier.label(),
                        unit_failed,
                        first_err.unwrap_or_default()
                    ),
                    "warn",
                    snap,
                );
            }
        }
        if emit_feed_refresh {
            coord.host_event.emit(HostEventMessage::FeedTitlesTranslated);
            last_feed_emit = Instant::now();
        }

        if unit_failed > 0 && unit_translated == 0 {
            consecutive_failed_units += 1;
            if consecutive_failed_units >= QUEUE_CONSECUTIVE_FAILURE_LIMIT {
                let ft = Arc::clone(
                    &coord
                        .free_translator
                        .read()
                        .unwrap_or_else(|p| p.into_inner()),
                );
                match probe_free_translator(&ft, Some(run_cancel.clone())).await {
                    Ok(()) => {
                        let probe_snap = {
                            let mut t = coord.translation.lock().unwrap_or_else(|p| p.into_inner());
                            if t.worker_gen != my_gen {
                                return;
                            }
                            t.take_event_snapshot()
                        };
                        coord.emit_translation_event(
                            "tq_probe",
                            "连续失败后复探免费翻译服务连通性正常".to_owned(),
                            "info",
                            probe_snap,
                        );
                        consecutive_failed_units = 0;
                    }
                    Err(TranslateError::Cancelled) => return,
                    Err(err) => {
                        let err_msg = err.to_string();
                        let probe_snap = {
                            let mut t = coord.translation.lock().unwrap_or_else(|p| p.into_inner());
                            if t.worker_gen != my_gen {
                                return;
                            }
                            t.take_event_snapshot()
                        };
                        coord.emit_translation_event(
                            "tq_probe",
                            format!("连续失败后复探免费翻译服务失败：{err_msg}"),
                            "warn",
                            probe_snap,
                        );
                        enter_translation_backoff(&coord, my_gen, &err_msg);
                        return;
                    }
                }
            }
        } else {
            consecutive_failed_units = 0;
        }
    }
}
