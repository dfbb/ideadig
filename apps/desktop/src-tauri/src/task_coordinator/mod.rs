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
use std::sync::{Arc, Barrier, Mutex};

use chrono::{DateTime, Duration as ChronoDuration, Utc};
use free_llm::FreeLlmClient;
use ideadig_connectors::{RssConnector, SocialConnector};
use ideadig_core::{
    AppPaths, ColdStartResult, ColdStartService, ContentProfileCatalog, DEGRADED_LLM_NOTICE_KEY,
    DailySyncService, Database, FeedPoolAndFeedback, InterestDomain, LlmClient, LocalInterestModel,
    RecommenderPipeline, STARTUP_WAKE_QUIET_DELAY, WikiStore, WikiUpdater, load_interests,
    take_degraded_llm_notice, take_total_llm_failure,
};
use tokio::sync::{Notify, oneshot, watch};

use crate::host_event::{HostEvent, HostEventMessage, InterestGenerationPayload};
use crate::state::RuntimeEnvHandle;
use translation_queue::{TranslationScanGate, TranslationTrack};

pub use translation_queue::{
    QUEUE_UNAVAILABLE_BACKOFF_SECS, TranslationSubmitResult, TranslationTrigger,
};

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
/// Deep coordinator managing multi-track concurrent execution without any Tauri window dependency.
pub struct TaskCoordinator {
    env: RuntimeEnvHandle,
    resource_dir: Option<PathBuf>,
    rss: RssConnector,
    free_llm: Option<Arc<FreeLlmClient>>,
    host_event: Arc<dyn HostEvent>,
    chrome_disconnect_gate: Option<ChromeDisconnectGate>,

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
    pub fn new(
        env: RuntimeEnvHandle,
        resource_dir: Option<PathBuf>,
        rss: RssConnector,
        host_event: Arc<dyn HostEvent>,
    ) -> Self {
        let initial = env.snapshot();
        let last_sync_at = initial
            .db
            .get_latest_job_run("daily_sync")
            .ok()
            .flatten()
            .and_then(|r| r.finished_at.or(Some(r.started_at)));

        let persona_evolve_running = initial.daily_sync.persona_evolve_flag();
        Self {
            env,
            resource_dir,
            rss,
            free_llm: None,
            host_event,
            chrome_disconnect_gate: None,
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

    pub fn with_free_llm(mut self, free_llm: Arc<FreeLlmClient>) -> Self {
        self.free_llm = Some(free_llm);
        self
    }

    pub fn persona_evolve_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.persona_evolve_running)
    }

    #[doc(hidden)]
    pub fn set_translation_scan_gate(&self, entered: Arc<Notify>, release: Arc<Barrier>) {
        *self
            .translation_scan_gate
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some((entered, release));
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
        self.env.snapshot().paths.clone()
    }

    pub fn db(&self) -> Arc<Database> {
        Arc::clone(&self.env.snapshot().db)
    }

    pub fn wiki_store(&self) -> Arc<WikiStore> {
        Arc::clone(&self.env.snapshot().wiki_store)
    }

    pub fn social(&self) -> Arc<SocialConnector> {
        Arc::clone(&self.env.snapshot().social)
    }

    pub fn rss(&self) -> &RssConnector {
        &self.rss
    }

    pub fn llm(&self) -> LlmClient {
        self.env.snapshot().llm.clone()
    }

    pub fn wiki_updater(&self) -> WikiUpdater {
        self.env.snapshot().wiki_updater.clone()
    }

    pub fn interest_model(&self) -> Arc<LocalInterestModel> {
        Arc::clone(&self.env.snapshot().interest_model)
    }

    pub fn profile_catalog(&self) -> Arc<ContentProfileCatalog> {
        Arc::clone(&self.env.snapshot().profile_catalog)
    }

    pub fn interest_domain(&self) -> Arc<InterestDomain> {
        Arc::clone(&self.env.snapshot().interest_domain)
    }

    pub fn feed_pool(&self) -> Arc<FeedPoolAndFeedback> {
        Arc::clone(&self.env.snapshot().feed_pool)
    }

    pub fn recommender_pipeline(&self) -> Arc<RecommenderPipeline> {
        Arc::clone(&self.env.snapshot().recommender_pipeline)
    }

    pub fn daily_sync_service(&self) -> DailySyncService {
        self.env.snapshot().daily_sync.clone()
    }

    pub fn cold_start_service(&self) -> ColdStartService {
        self.env.snapshot().cold_start.clone()
    }

    pub fn host_event(&self) -> Arc<dyn HostEvent> {
        Arc::clone(&self.host_event)
    }

    pub fn rss_status_snapshot(&self) -> SyncRuntimeState {
        self.rss_status
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    pub fn active_search_status_snapshot(&self) -> SyncRuntimeState {
        self.active_search_status
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    pub fn bookmark_sync_status_snapshot(&self) -> SyncRuntimeState {
        self.bookmark_sync_status
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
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
        let free_enabled = self.free_llm.as_ref().is_some_and(|f| f.is_enabled());
        self.env.snapshot().routing.is_usable(free_enabled)
    }

    /// Unified idle check covering all 6 active workloads (including the translation queue)
    /// without self-rejecting when called under `storage_migration_running`.
    pub fn assert_idle_for_storage_reload(&self) -> Result<(), String> {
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
        if self.is_translation_running() {
            return Err("内容翻译队列正在进行中，请等待完成或暂停后再切换存储目录".to_owned());
        }
        Ok(())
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
