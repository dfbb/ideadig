//! Windowless multi-track background task coordinator (`TaskCoordinator`, C7a).
//!
//! Owns the resident shared core modules (`LocalInterestModel`, `ContentProfileCatalog`,
//! `InterestDomain`, `FeedPoolAndFeedback`, `RecommenderPipeline`), per-track concurrency locks,
//! cancellation tokens, Chrome bridge alert state, and the periodic orchestrator loop without
//! depending on Tauri windows or `crate::commands`. All outward notifications flow strictly
//! through the [`HostEvent`] port seam.

mod collection_tracks;
mod interest_gen;
mod scheduler;
mod translation_queue;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Barrier, Mutex, RwLock};

use chrono::{DateTime, Duration as ChronoDuration, Utc};
use free_translate::FreeTranslator;
use ideadig_connectors::{RssConnector, SocialConnector};
use ideadig_core::{
    AppPaths, ColdStartResult, ColdStartService, ContentProfileCatalog, DEGRADED_LLM_NOTICE_KEY,
    DailySyncService, Database, FeedPoolAndFeedback, InterestDomain, LlmClient, LocalInterestModel,
    RecommenderPipeline, STARTUP_WAKE_QUIET_DELAY, WikiStore, WikiUpdater, load_interests,
    take_degraded_llm_notice, take_total_llm_failure,
};
use tokio::sync::{Notify, oneshot, watch};

use crate::host_event::{HostEvent, HostEventMessage, InterestGenerationPayload};
use translation_queue::{TranslationScanGate, TranslationTrack};

pub use translation_queue::{
    QUEUE_UNAVAILABLE_BACKOFF_SECS, TranslationSubmitResult, TranslationTrigger,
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

}
