//! Central application state managing core stores, connectors, Pi Agent host,
//! approval channels, background scheduler, and filesystem watcher.

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use chrono::{DateTime, Duration as ChronoDuration, Local, Utc};
use ideadig_agent::{
    ApprovalCallback, ApprovalPrompt, PiAgentHost, PiProviderConfig, sync_pi_models_json,
};
use ideadig_connectors::{
    LocalAsrFallbackConfig, OpenRouterAsrConfig, RssConnector, SocialConnector,
};
use ideadig_core::config::{
    ensure_openrouter_floor_asr_model, ensure_openrouter_floor_model, is_openrouter_origin,
    resolve_asr_api_key, resolve_local_asr_api_key, resolve_local_translate_api_key,
    resolve_translate_api_key,
};
use ideadig_core::prompts::{is_dedicated_mt_model, p19_hy_mt_translate_en_zh_user};
use ideadig_core::{
    AppPaths, BookmarkSyncSummary, ChatMessage, ColdStartOptions, ColdStartResult,
    ColdStartService, CorpusDocRow, DEFAULT_JEV_MODEL, DailySyncService, Database,
    DocStudioService, FeedbackAction, FeedbackService, InterestsConfig, JevClient, JevInput,
    JevMode, JevNodeSpec, JobRunRow, LlmClient, LlmPriority, LocalEmbedder, LocalHealthSlot,
    LocalModelHealthRegistry, MAX_BOOKMARKS_HARD_CAP, NO_INTERESTS_ERROR,
    ORCHESTRATOR_TICK_INTERVAL, OrchestratorSnapshot, ProfileConfig, SLEEP_WAKE_JUMP_THRESHOLD,
    STARTUP_WAKE_QUIET_DELAY, SecretStore, Settings, SyncProgress, SyncTrigger, WikiEvolveJob,
    WikiSourcePayload, WikiStore, WikiTriggerKind, WikiUpdater, default_openrouter_base_url,
    ensure_default_configs, evaluate_orchestrator_tick, load_interests, load_settings,
    save_interests, save_profile, take_total_llm_failure, with_llm_priority, write_file_atomic,
};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager};
use thiserror::Error;
use tokio::sync::{Notify, mpsc, oneshot, watch};
use tracing::{info, warn};
use uuid::Uuid;

use crate::backend_impl::CoreToolBackend;
use crate::notify_os;
use crate::watcher::{CorpusWatcherHandle, start_corpus_watcher};

const APPROVAL_TIMEOUT: Duration = Duration::from_secs(300);
pub const LOCAL_MODEL_PROBE_INTERVAL: Duration = Duration::from_secs(300);

#[derive(Debug, Error)]
pub enum StateError {
    #[error("core error: {0}")]
    Core(#[from] ideadig_core::CoreError),
    #[error("connector error: {0}")]
    Connector(#[from] ideadig_connectors::ConnectorError),
    #[error("agent error: {0}")]
    Agent(#[from] ideadig_agent::AgentError),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("operation blocked: {0}")]
    Busy(String),
}

/// Persisted UI preferences stored at `<data_dir>/config/ui_prefs.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiPrefs {
    #[serde(default = "default_true")]
    pub tray_enabled: bool,
    #[serde(default = "default_true")]
    pub catch_up_on_start: bool,
    #[serde(default = "default_theme")]
    pub theme: String,
    #[serde(default = "default_schedule_label")]
    pub schedule_time_label: String,
    #[serde(default)]
    pub desktop_widget_enabled: bool,
    #[serde(default)]
    pub widget_x: Option<f64>,
    #[serde(default)]
    pub widget_y: Option<f64>,
    #[serde(default = "default_widget_width")]
    pub widget_width: f64,
    #[serde(default = "default_widget_height")]
    pub widget_height: f64,
    #[serde(default)]
    pub ui_font_family: String,
    #[serde(default = "default_ui_font_size")]
    pub ui_font_size: f64,
    #[serde(default)]
    pub widget_font_family: String,
    #[serde(default = "default_widget_font_size")]
    pub widget_font_size: f64,
    #[serde(default = "default_widget_feed_mode")]
    pub widget_feed_mode: String,
    #[serde(default = "default_widget_page_interval_secs")]
    pub widget_page_interval_secs: u32,
    #[serde(default)]
    pub last_chrome_disconnect_prompt_date: Option<String>,
}

fn default_true() -> bool {
    true
}

fn default_theme() -> String {
    "light".to_owned()
}

fn default_schedule_label() -> String {
    "每日 07:00".to_owned()
}

fn default_widget_width() -> f64 {
    crate::widget::DEFAULT_WIDGET_WIDTH
}

fn default_widget_height() -> f64 {
    crate::widget::DEFAULT_WIDGET_HEIGHT
}

fn default_ui_font_size() -> f64 {
    crate::widget::DEFAULT_UI_FONT_SIZE
}

fn default_widget_font_size() -> f64 {
    crate::widget::DEFAULT_WIDGET_FONT_SIZE
}

fn default_widget_feed_mode() -> String {
    "all".to_owned()
}

fn default_widget_page_interval_secs() -> u32 {
    crate::widget::DEFAULT_WIDGET_PAGE_INTERVAL_SECS
}

impl UiPrefs {
    /// Clamps typography and widget geometry values to valid ranges.
    pub fn normalize(&mut self) {
        self.theme = crate::commands::ThemeMode::from_preference(&self.theme).preference();
        self.ui_font_family = self.ui_font_family.trim().to_owned();
        self.widget_font_family = self.widget_font_family.trim().to_owned();
        self.ui_font_size = if self.ui_font_size.is_finite() {
            self.ui_font_size.clamp(11.0, 18.0)
        } else {
            default_ui_font_size()
        };
        self.widget_font_size = if self.widget_font_size.is_finite() {
            self.widget_font_size.clamp(11.0, 24.0)
        } else {
            default_widget_font_size()
        };
        let (min_w, min_h) = crate::widget::widget_min_size(self.widget_font_size);
        self.widget_width = if self.widget_width.is_finite() {
            self.widget_width.max(min_w)
        } else {
            default_widget_width().max(min_w)
        };
        self.widget_height = if self.widget_height.is_finite() {
            self.widget_height.max(min_h)
        } else {
            default_widget_height().max(min_h)
        };
        if self.widget_x.is_some_and(|v| !v.is_finite()) {
            self.widget_x = None;
        }
        if self.widget_y.is_some_and(|v| !v.is_finite()) {
            self.widget_y = None;
        }
        self.widget_feed_mode = if self
            .widget_feed_mode
            .trim()
            .eq_ignore_ascii_case("recommended")
        {
            "recommended".to_owned()
        } else {
            "all".to_owned()
        };
        self.widget_page_interval_secs = self.widget_page_interval_secs.clamp(2, 300);
    }
}

impl Default for UiPrefs {
    fn default() -> Self {
        Self {
            tray_enabled: true,
            catch_up_on_start: true,
            theme: default_theme(),
            schedule_time_label: default_schedule_label(),
            desktop_widget_enabled: false,
            widget_x: None,
            widget_y: None,
            widget_width: default_widget_width(),
            widget_height: default_widget_height(),
            ui_font_family: String::new(),
            ui_font_size: default_ui_font_size(),
            widget_font_family: String::new(),
            widget_font_size: default_widget_font_size(),
            widget_feed_mode: default_widget_feed_mode(),
            widget_page_interval_secs: default_widget_page_interval_secs(),
            last_chrome_disconnect_prompt_date: None,
        }
    }
}

/// Live Chrome `19825` bridge & social platform auth alert state exposed in `AppStatus`.
#[derive(Debug, Clone, Default)]
pub struct ChromeAlertState {
    pub unauthenticated_platforms: Vec<String>,
    pub pending_disconnect_dialog: bool,
}

/// Live sync progress snapshot exposed by `get_app_status`.
#[derive(Debug, Clone, Default)]
pub struct SyncRuntimeState {
    pub syncing: bool,
    pub sync_stage: Option<String>,
    pub sync_progress_pct: Option<u32>,
    pub jev_degraded: bool,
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

/// In-memory & persisted summary of a Pi Agent chat/studio session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PiSessionRecord {
    pub session_id: String,
    pub title: String,
    pub mode: String,
    pub updated_at: String,
    pub message_count: u32,
    pub active_skill: Option<String>,
}

/// Sidecar metadata for Studio PPTX projects stored under `<data_dir>/exports/studio-<id>/meta.json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StudioPptxMeta {
    pub pptx_phase: Option<String>,
    pub pptx_outline: Vec<crate::commands::SlideOutlineItemDto>,
    pub pptx_path: Option<String>,
    pub pptx_slide_summaries: Vec<String>,
}

/// RAII guard that resets an `AtomicBool` flag to `false` on drop.
pub struct AtomicFlagGuard {
    flag: Arc<AtomicBool>,
}

impl Drop for AtomicFlagGuard {
    fn drop(&mut self) {
        self.flag.store(false, Ordering::SeqCst);
    }
}

/// RAII guard that clears `SyncRuntimeState::syncing` even if a background task returns early or panics.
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

/// RAII guard that clears an active cancellation trigger slot on drop.
struct CancelSlotGuard {
    slot: Arc<Mutex<Option<watch::Sender<bool>>>>,
}

impl Drop for CancelSlotGuard {
    fn drop(&mut self) {
        let mut guard = self.slot.lock().unwrap_or_else(|p| p.into_inner());
        *guard = None;
    }
}

/// Shared Tauri managed state owning all IdeaDig services.
pub struct AppState {
    paths: Arc<RwLock<AppPaths>>,
    pub resource_dir: Option<PathBuf>,
    secrets: Arc<RwLock<SecretStore>>,
    db: RwLock<Arc<Database>>,
    wiki_store: RwLock<Arc<WikiStore>>,
    social: RwLock<Arc<SocialConnector>>,
    pub rss: RssConnector,
    translate_llm: RwLock<LlmClient>,
    wiki_updater: RwLock<WikiUpdater>,
    feedback: RwLock<FeedbackService>,
    cold_start: RwLock<ColdStartService>,
    daily_sync: RwLock<DailySyncService>,
    doc_studio: RwLock<DocStudioService>,
    pub local_model_health: LocalModelHealthRegistry,
    local_probe_stop: Arc<AtomicBool>,
    local_probe_stop_notify: Arc<Notify>,
    pub tool_backend: Arc<CoreToolBackend>,
    pub pi_host: Arc<PiAgentHost>,
    pub pending_approvals: Arc<Mutex<HashMap<String, oneshot::Sender<bool>>>>,
    pub sync_status: Arc<Mutex<SyncRuntimeState>>,
    pub active_search_status: Arc<Mutex<SyncRuntimeState>>,
    pub bookmark_sync_status: Arc<Mutex<SyncRuntimeState>>,
    interest_queue: Arc<Mutex<InterestGenQueueInner>>,
    cold_start_cancel: Arc<Mutex<Option<watch::Sender<bool>>>>,
    rss_sync_cancel: Arc<Mutex<Option<watch::Sender<bool>>>>,
    active_search_cancel: Arc<Mutex<Option<watch::Sender<bool>>>>,
    storage_migration_running: Arc<AtomicBool>,
    pub pi_sessions: Arc<Mutex<HashMap<String, PiSessionRecord>>>,
    pub studio_pptx_meta: Arc<Mutex<HashMap<String, StudioPptxMeta>>>,
    pub ui_prefs: Arc<Mutex<UiPrefs>>,
    pub app_handle: Arc<Mutex<Option<AppHandle>>>,
    quiet_until_utc: Mutex<DateTime<Utc>>,
    chrome_alert_state: Mutex<ChromeAlertState>,
    orchestrator_cancel: Mutex<Option<watch::Sender<bool>>>,
    watcher_handle: Mutex<Option<CorpusWatcherHandle>>,
}

impl AppState {
    /// Bootstraps all local IdeaDig stores, Tier-1 adapters, embedded Wiki, `models.json`,
    /// built-in Pi Skills, and `PiAgentHost` on `paths`.
    pub fn bootstrap(
        paths: AppPaths,
        secrets: SecretStore,
        tokio_handle: tokio::runtime::Handle,
    ) -> Result<Self, StateError> {
        Self::bootstrap_with_resources(paths, secrets, tokio_handle, None)
    }

    /// Bootstraps all local IdeaDig services with an optional Tauri packaged `resource_dir`
    /// used to locate bundled models such as `blink-multilingual-64M-int8`.
    pub fn bootstrap_with_resources(
        paths: AppPaths,
        secrets: SecretStore,
        tokio_handle: tokio::runtime::Handle,
        resource_dir: Option<PathBuf>,
    ) -> Result<Self, StateError> {
        ensure_default_configs(&paths)?;

        let db = Arc::new(Database::open(&paths.db_path())?);
        let wiki_store = Arc::new(WikiStore::open(&paths)?);
        let social = Arc::new(
            SocialConnector::new(paths.cache_dir().join("webcli"), paths.adapters_dir())?
                .with_vidcli_temp_dir(paths.cache_dir().join("vidcli_tmp")),
        );
        social.set_media_dir(paths.media_dir());
        let rss = RssConnector::new()?;

        let local_model_health = LocalModelHealthRegistry::new();
        let app_handle: Arc<Mutex<Option<AppHandle>>> = Arc::new(Mutex::new(None));
        {
            let app_handle_cb = Arc::clone(&app_handle);
            local_model_health.set_on_change(Some(Arc::new(move || {
                if let Some(app) = app_handle_cb
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .clone()
                {
                    let _ = app.emit("local_model_health_changed", ());
                }
            })));
        }

        let settings = load_settings(&paths)?;
        sync_active_pi_models_json(&paths, &settings, &local_model_health)?;

        let llm = build_llm_client(&settings, &secrets, &local_model_health)?;
        let translate_llm =
            build_translate_llm_client(&settings, &secrets, &local_model_health)?;
        social.set_asr_config(build_asr_config(&settings, &secrets)?);
        social.set_local_asr_config(build_local_asr_config(
            &settings,
            &secrets,
            &local_model_health.asr,
            &app_handle,
        )?);
        let jev = build_jev_client(&settings, &secrets, &local_model_health)?;

        let wiki_updater = {
            let _enter = tokio_handle.enter();
            WikiUpdater::spawn(
                Arc::clone(&wiki_store),
                Arc::clone(&db),
                paths.clone(),
                llm.clone(),
            )
        };
        let feedback = FeedbackService::new(paths.clone(), Arc::clone(&db), Some(wiki_updater.clone()));
        let cold_start = ColdStartService::new(
            paths.clone(),
            Arc::clone(&db),
            llm.clone(),
            Some(wiki_updater.clone()),
            Some((*social).clone()),
        )
        .with_translate_llm(translate_llm.clone());
        let daily_sync = DailySyncService::new(
            paths.clone(),
            Arc::clone(&db),
            llm.clone(),
            jev,
            rss.clone(),
            Some((*social).clone()),
            Some(Arc::clone(&wiki_store)),
            Some(feedback.clone()),
        )
        .with_resource_dir(resource_dir.clone())
        .with_translate_llm(translate_llm.clone());
        let doc_studio = DocStudioService::new(
            paths.clone(),
            Arc::clone(&db),
            llm,
            Some(Arc::clone(&wiki_store)),
        );

        let tool_backend = Arc::new(CoreToolBackend::new(
            paths.clone(),
            Arc::clone(&db),
            Arc::clone(&wiki_store),
            Arc::clone(&social),
            wiki_updater.clone(),
            doc_studio.clone(),
        ));

        let pending_approvals: Arc<Mutex<HashMap<String, oneshot::Sender<bool>>>> =
            Arc::new(Mutex::new(HashMap::new()));

        let approval_cb = build_approval_callback(
            Arc::clone(&pending_approvals),
            Arc::clone(&app_handle),
        );

        let pi_host = Arc::new(PiAgentHost::spawn(
            paths.root.clone(),
            settings.extra_skill_dirs.clone(),
            Arc::clone(&tool_backend) as Arc<dyn ideadig_agent::IdeaDigToolBackend>,
            tokio_handle,
            approval_cb,
        )?);
        {
            let llm_slot = local_model_health.llm.clone();
            pi_host.set_local_llm_failure_hook(Some(Arc::new(move |err| {
                llm_slot.mark_unavailable(err);
            })));
        }

        let ui_prefs = load_ui_prefs(&paths);
        let last_sync_at = db
            .get_latest_job_run("daily_sync")
            .ok()
            .flatten()
            .and_then(|r| r.finished_at.or(Some(r.started_at)));

        let pi_sessions = load_pi_sessions(&paths);
        let studio_pptx_meta = load_all_studio_pptx_meta(&paths);

        let paths_arc = Arc::new(RwLock::new(paths));
        let secrets_arc = Arc::new(RwLock::new(secrets));
        let local_probe_stop = Arc::new(AtomicBool::new(false));
        let local_probe_stop_notify = Arc::new(Notify::new());
        spawn_local_model_probe_thread(
            Arc::clone(&paths_arc),
            Arc::clone(&secrets_arc),
            resource_dir.clone(),
            local_model_health.clone(),
            Arc::clone(&local_probe_stop),
            Arc::clone(&local_probe_stop_notify),
        );

        Ok(Self {
            paths: paths_arc,
            resource_dir,
            secrets: secrets_arc,
            db: RwLock::new(db),
            wiki_store: RwLock::new(wiki_store),
            social: RwLock::new(social),
            rss,
            translate_llm: RwLock::new(translate_llm),
            wiki_updater: RwLock::new(wiki_updater),
            feedback: RwLock::new(feedback),
            cold_start: RwLock::new(cold_start),
            daily_sync: RwLock::new(daily_sync),
            doc_studio: RwLock::new(doc_studio),
            local_model_health,
            local_probe_stop,
            local_probe_stop_notify,
            tool_backend,
            pi_host,
            pending_approvals,
            sync_status: Arc::new(Mutex::new(SyncRuntimeState {
                last_sync_at,
                ..Default::default()
            })),
            active_search_status: Arc::new(Mutex::new(SyncRuntimeState::default())),
            bookmark_sync_status: Arc::new(Mutex::new(SyncRuntimeState::default())),
            interest_queue: Arc::new(Mutex::new(InterestGenQueueInner::default())),
            cold_start_cancel: Arc::new(Mutex::new(None)),
            rss_sync_cancel: Arc::new(Mutex::new(None)),
            active_search_cancel: Arc::new(Mutex::new(None)),
            storage_migration_running: Arc::new(AtomicBool::new(false)),
            pi_sessions: Arc::new(Mutex::new(pi_sessions)),
            studio_pptx_meta: Arc::new(Mutex::new(studio_pptx_meta)),
            ui_prefs: Arc::new(Mutex::new(ui_prefs)),
            app_handle,
            quiet_until_utc: Mutex::new(
                Utc::now() + ChronoDuration::seconds(STARTUP_WAKE_QUIET_DELAY.as_secs() as i64),
            ),
            chrome_alert_state: Mutex::new(ChromeAlertState::default()),
            orchestrator_cancel: Mutex::new(None),
            watcher_handle: Mutex::new(None),
        })
    }

    pub fn paths(&self) -> AppPaths {
        self.paths
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn secrets(&self) -> SecretStore {
        self.secrets
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn db(&self) -> Arc<Database> {
        Arc::clone(
            &self
                .db
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        )
    }

    pub fn wiki_store(&self) -> Arc<WikiStore> {
        Arc::clone(
            &self
                .wiki_store
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        )
    }

    pub fn social(&self) -> Arc<SocialConnector> {
        Arc::clone(
            &self
                .social
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        )
    }

    pub fn translate_llm(&self) -> LlmClient {
        self.translate_llm
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn is_syncing(&self) -> bool {
        self.sync_status
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .syncing
    }

    pub fn is_interest_gen_running(&self) -> bool {
        self.interest_gen_runtime().running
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

    /// Acquires exclusive guard for bookmark sync; fails if storage migration or
    /// another bookmark sync is active.
    pub fn try_acquire_bookmark_sync(&self) -> Result<SyncStatusResetGuard, String> {
        if self.is_storage_migration_running() {
            return Err("存储目录正在切换中，请稍后再抓取社媒收藏".to_owned());
        }
        let guard = {
            let mut st = self
                .bookmark_sync_status
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if self.is_storage_migration_running() {
                return Err("存储目录正在切换中，请稍后再抓取社媒收藏".to_owned());
            }
            if st.syncing {
                return Err("社媒收藏抓取正在进行中，请等待完成后重试".to_owned());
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
            return Err("存储目录正在切换中，请稍后再抓取社媒收藏".to_owned());
        }
        Ok(guard)
    }

    /// Acquires exclusive guard for storage directory switching/migration; fails if another
    /// migration, RSS sync, active search, bookmark sync, or interest generation is running.
    pub fn try_acquire_storage_migration(&self) -> Result<AtomicFlagGuard, String> {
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
        {
            let rss_st = self.sync_status.lock().unwrap_or_else(|p| p.into_inner());
            if rss_st.syncing {
                return Err("RSS 每日采集正在进行中，请等待完成后再切换存储目录".to_owned());
            }
        }
        if self.is_active_search_running() {
            return Err("6 平台主动搜索正在进行中，请等待完成后再切换存储目录".to_owned());
        }
        if self.is_bookmark_sync_running() {
            return Err("社媒收藏抓取正在进行中，请等待完成后再切换存储目录".to_owned());
        }
        if self.interest_gen_runtime().running {
            return Err("关注点生成/冷启动正在进行中，请等待完成后再切换存储目录".to_owned());
        }
        Ok(guard)
    }

    /// Hot-reloads all storage-backed handles, services, runtime metadata, watcher, and scheduler
    /// onto `new_paths`. Rejects if RSS sync, active search, bookmark sync, or interest generation is running.
    pub async fn reload_storage_paths(
        self: &Arc<Self>,
        new_paths: AppPaths,
    ) -> Result<(), StateError> {
        {
            let st = self
                .sync_status
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if st.syncing {
                return Err(StateError::Busy(
                    "RSS 每日采集正在进行中，请等待完成后再切换存储目录".to_owned(),
                ));
            }
        }
        if self.is_active_search_running() {
            return Err(StateError::Busy(
                "6 平台主动搜索正在进行中，请等待完成后再切换存储目录".to_owned(),
            ));
        }
        if self.is_bookmark_sync_running() {
            return Err(StateError::Busy(
                "社媒收藏抓取正在进行中，请等待完成后再切换存储目录".to_owned(),
            ));
        }
        if self.interest_gen_runtime().running {
            return Err(StateError::Busy(
                "关注点生成/冷启动正在进行中，请等待完成后再切换存储目录".to_owned(),
            ));
        }

        self.stop_scheduler_and_watcher();
        self.wiki_updater().abort_and_shutdown().await;
        if let Err(err) = self.db().checkpoint_wal() {
            warn!("failed to checkpoint SQLite WAL before storage reload: {err}");
        }

        ensure_default_configs(&new_paths)?;

        let new_secrets = SecretStore::encrypted_file(new_paths.secrets_path());
        let new_db = Arc::new(Database::open(&new_paths.db_path())?);
        let new_wiki_store = Arc::new(WikiStore::open(&new_paths)?);
        let new_social = Arc::new(
            SocialConnector::new(
                new_paths.cache_dir().join("webcli"),
                new_paths.adapters_dir(),
            )?
            .with_vidcli_temp_dir(new_paths.cache_dir().join("vidcli_tmp")),
        );
        new_social.set_media_dir(new_paths.media_dir());

        let settings = load_settings(&new_paths)?;
        sync_active_pi_models_json(&new_paths, &settings, &self.local_model_health)?;

        let llm = build_llm_client(&settings, &new_secrets, &self.local_model_health)?;
        let translate_llm =
            build_translate_llm_client(&settings, &new_secrets, &self.local_model_health)?;
        new_social.set_asr_config(build_asr_config(&settings, &new_secrets)?);
        new_social.set_local_asr_config(build_local_asr_config(
            &settings,
            &new_secrets,
            &self.local_model_health.asr,
            &self.app_handle,
        )?);
        let jev = build_jev_client(&settings, &new_secrets, &self.local_model_health)?;

        let new_updater = WikiUpdater::spawn(
            Arc::clone(&new_wiki_store),
            Arc::clone(&new_db),
            new_paths.clone(),
            llm.clone(),
        );
        let new_feedback = FeedbackService::new(
            new_paths.clone(),
            Arc::clone(&new_db),
            Some(new_updater.clone()),
        );
        let new_cold_start = ColdStartService::new(
            new_paths.clone(),
            Arc::clone(&new_db),
            llm.clone(),
            Some(new_updater.clone()),
            Some((*new_social).clone()),
        )
        .with_translate_llm(translate_llm.clone());
        let new_daily_sync = DailySyncService::new(
            new_paths.clone(),
            Arc::clone(&new_db),
            llm.clone(),
            jev,
            self.rss.clone(),
            Some((*new_social).clone()),
            Some(Arc::clone(&new_wiki_store)),
            Some(new_feedback.clone()),
        )
        .with_resource_dir(self.resource_dir.clone())
        .with_translate_llm(translate_llm.clone());
        let new_doc_studio = DocStudioService::new(
            new_paths.clone(),
            Arc::clone(&new_db),
            llm,
            Some(Arc::clone(&new_wiki_store)),
        );

        self.tool_backend.update_storage_and_services(
            new_paths.clone(),
            Arc::clone(&new_db),
            Arc::clone(&new_wiki_store),
            Arc::clone(&new_social),
            new_updater.clone(),
            new_doc_studio.clone(),
        );

        let new_ui_prefs = load_ui_prefs(&new_paths);
        {
            let mut ui_prefs_guard = self
                .ui_prefs
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            crate::widget::cancel_pending_move_persist();
            *self
                .paths
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = new_paths.clone();
            *ui_prefs_guard = new_ui_prefs;
        }
        *self
            .secrets
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = new_secrets;
        *self
            .db
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Arc::clone(&new_db);
        *self
            .wiki_store
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = new_wiki_store;
        *self
            .social
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = new_social;
        *self
            .translate_llm
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = translate_llm;
        *self
            .wiki_updater
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = new_updater;
        *self
            .feedback
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = new_feedback;
        *self
            .cold_start
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = new_cold_start;
        *self
            .daily_sync
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = new_daily_sync;
        *self
            .doc_studio
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = new_doc_studio;

        let new_pi_sessions = load_pi_sessions(&new_paths);
        *self
            .pi_sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = new_pi_sessions;

        let new_studio_meta = load_all_studio_pptx_meta(&new_paths);
        *self
            .studio_pptx_meta
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = new_studio_meta;

        let last_sync_at = new_db
            .get_latest_job_run("daily_sync")
            .ok()
            .flatten()
            .and_then(|r| r.finished_at.or(Some(r.started_at)));
        {
            let mut st = self
                .sync_status
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            st.syncing = false;
            st.sync_stage = None;
            st.sync_progress_pct = None;
            st.jev_degraded = false;
            st.last_sync_at = last_sync_at;
        }
        {
            let mut st = self
                .active_search_status
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            *st = SyncRuntimeState::default();
        }
        {
            let mut st = self
                .bookmark_sync_status
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            *st = SyncRuntimeState::default();
        }
        {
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

        if let Err(err) = self
            .pi_host
            .reload_skills(settings.extra_skill_dirs.clone())
            .await
        {
            warn!("failed to reload Pi skills after storage path switch: {err}");
        }

        self.restart_watcher(settings.corpus_dirs.clone());
        self.restart_scheduler();

        Ok(())
    }

    pub fn attach_app_handle(&self, handle: AppHandle) {
        let mut guard = self
            .app_handle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = Some(handle);
    }

    pub fn app_handle(&self) -> Option<AppHandle> {
        self.app_handle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Spawns a non-blocking background pass that (1) resolves any unhydrated URL-titled Twitter/X
    /// rows (e.g. `https://t.co/...` X Articles from RSS or Twitter) once the Chrome bridge connects,
    /// and (2) merges and batch-translates any retained active-search items whose English titles lack
    /// `translated_title`, emitting `"feed_titles_translated"` so the Main GUI and Desktop Widget
    /// refresh automatically.
    pub fn spawn_active_search_title_backfill(self: &Arc<Self>) {
        let state = Arc::clone(self);
        tauri::async_runtime::spawn(async move {
            let db = state.db();
            if db
                .list_unhydrated_url_titled_twitter_items(1)
                .map(|r| !r.is_empty())
                .unwrap_or(false)
            {
                let _ = state
                    .social()
                    .wait_for_bridge_connected(std::time::Duration::from_secs(10))
                    .await;
                if let Ok(repaired) = state
                    .daily_sync_service()
                    .repair_existing_url_titled_twitter_items(30)
                    .await
                    && repaired > 0
                    && let Some(app) = state.app_handle()
                {
                    let _ = app.emit("feed_titles_translated", repaired as u32);
                }
            }

            let translate_llm = state.translate_llm();
            if !translate_llm.is_usable() {
                return;
            }
            let candidates = match db.list_untranslated_active_search_title_items() {
                Ok(rows) => rows,
                Err(_) => return,
            };
            if !candidates
                .iter()
                .any(|c| ideadig_core::needs_title_zh_translation(&c.title))
            {
                return;
            }
            let app_for_progress = state.app_handle();
            let translator = ideadig_core::ContentTranslator::new(translate_llm);
            let updated = with_llm_priority(LlmPriority::ActiveSearch, async {
                translator
                    .translate_active_search_titles_batch(&db, &candidates, |done, total| {
                        if let Some(ref app) = app_for_progress
                            && (done >= total || done % 50 == 0)
                        {
                            let _ = app.emit("feed_titles_translated", done as u32);
                        }
                    })
                    .await
            })
            .await;
            if let Some(err) = take_total_llm_failure() {
                notify_os::notify_anomaly(
                    state.app_handle().as_ref(),
                    "model_all_down",
                    "模型服务不可用",
                    &err,
                );
            }
            if updated > 0
                && let Some(app) = state.app_handle()
            {
                let _ = app.emit("feed_titles_translated", updated as u32);
            }
        });
    }

    pub fn wiki_updater(&self) -> WikiUpdater {
        self.wiki_updater
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn feedback_service(&self) -> FeedbackService {
        self.feedback
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn cold_start_service(&self) -> ColdStartService {
        self.cold_start
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn daily_sync_service(&self) -> DailySyncService {
        self.daily_sync
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn doc_studio_service(&self) -> DocStudioService {
        self.doc_studio
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Rebuilds LLM/JEV-dependent core services, refreshes `CoreToolBackend` services,
    /// reloads `PiAgentHost` skills, and syncs `pi-agent/models.json` after settings or API keys change.
    pub async fn refresh_clients(&self) -> Result<(), StateError> {
        let paths = self.paths();
        let secrets = self.secrets();
        let db = self.db();
        let wiki_store = self.wiki_store();
        let social = self.social();

        let settings = load_settings(&paths)?;
        sync_active_pi_models_json(&paths, &settings, &self.local_model_health)?;

        let llm = build_llm_client(&settings, &secrets, &self.local_model_health)?;
        let translate_llm =
            build_translate_llm_client(&settings, &secrets, &self.local_model_health)?;
        social.set_asr_config(build_asr_config(&settings, &secrets)?);
        social.set_local_asr_config(build_local_asr_config(
            &settings,
            &secrets,
            &self.local_model_health.asr,
            &self.app_handle,
        )?);
        let jev = build_jev_client(&settings, &secrets, &self.local_model_health)?;

        let new_updater = WikiUpdater::spawn(
            Arc::clone(&wiki_store),
            Arc::clone(&db),
            paths.clone(),
            llm.clone(),
        );
        let new_feedback = FeedbackService::new(
            paths.clone(),
            Arc::clone(&db),
            Some(new_updater.clone()),
        );
        let new_cold_start = ColdStartService::new(
            paths.clone(),
            Arc::clone(&db),
            llm.clone(),
            Some(new_updater.clone()),
            Some((*social).clone()),
        )
        .with_translate_llm(translate_llm.clone());
        let new_daily_sync = DailySyncService::new(
            paths.clone(),
            Arc::clone(&db),
            llm.clone(),
            jev,
            self.rss.clone(),
            Some((*social).clone()),
            Some(Arc::clone(&wiki_store)),
            Some(new_feedback.clone()),
        )
        .with_resource_dir(self.resource_dir.clone())
        .with_translate_llm(translate_llm.clone());
        let new_doc_studio = DocStudioService::new(
            paths,
            db,
            llm,
            Some(wiki_store),
        );

        self.tool_backend
            .update_services(new_updater.clone(), new_doc_studio.clone());

        *self
            .translate_llm
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = translate_llm;

        *self
            .wiki_updater
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = new_updater;
        *self
            .feedback
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = new_feedback;
        *self
            .cold_start
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = new_cold_start;
        *self
            .daily_sync
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = new_daily_sync;
        *self
            .doc_studio
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = new_doc_studio;

        self.pi_host
            .reload_skills(settings.extra_skill_dirs.clone())
            .await?;

        Ok(())
    }

    /// Resolves current OpenRouter/LLM client for connectivity checks.
    pub fn build_current_llm_client(&self) -> Result<LlmClient, StateError> {
        self.build_llm_client_with_overrides(None, None, None)
    }

    /// Resolves an LLM client applying optional unsaved form overrides without persisting them.
    pub fn build_llm_client_with_overrides(
        &self,
        base_url: Option<&str>,
        model: Option<&str>,
        api_key_input: Option<&str>,
    ) -> Result<LlmClient, StateError> {
        let paths = self.paths();
        let secrets = self.secrets();
        let settings = load_settings(&paths)?;
        let saved_base_url = settings.llm_base_url;
        let base_url_override = base_url.map(str::trim).filter(|s| !s.is_empty());
        let resolved_base_url = base_url_override
            .map(str::to_owned)
            .unwrap_or_else(|| saved_base_url.clone());
        let resolved_model = model
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or(settings.llm_model);
        let allow_saved_secret =
            base_url_override.is_none() || same_origin(&resolved_base_url, &saved_base_url);
        let resolved_api_key = api_key_input
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                allow_saved_secret
                    .then(|| secrets.get_openrouter_token())
                    .flatten()
            })
            .unwrap_or_default();
        Ok(LlmClient::new(
            resolved_base_url,
            resolved_api_key,
            resolved_model,
        )?
        .without_total_failure_reporting())
    }

    /// Resolves a translation LLM client applying optional unsaved form overrides without persisting them.
    pub fn build_translate_llm_client_with_overrides(
        &self,
        req: Option<&crate::commands::TestApiConnectivityRequest>,
    ) -> Result<LlmClient, StateError> {
        let paths = self.paths();
        let secrets = self.secrets();
        let settings = load_settings(&paths)?;
        let saved_base_url = settings.translate_base_url;
        let base_url_override = req
            .and_then(|r| r.translate_base_url.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let resolved_base_url = base_url_override
            .map(str::to_owned)
            .unwrap_or_else(|| saved_base_url.clone());
        let resolved_model = req
            .and_then(|r| r.translate_model.as_deref())
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or(settings.translate_model);
        let allow_saved_translate_secret =
            base_url_override.is_none() || same_origin(&resolved_base_url, &saved_base_url);
        let effective_llm_base_url = req
            .and_then(|r| r.llm_base_url.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&settings.llm_base_url);
        let resolved_api_key = req
            .and_then(|r| r.translate_api_key_input.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                allow_saved_translate_secret
                    .then(|| secrets.get_translate_api_key())
                    .flatten()
            })
            .or_else(|| {
                if !same_origin(&resolved_base_url, effective_llm_base_url) {
                    return None;
                }
                req.and_then(|r| r.llm_api_key_input.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .or_else(|| {
                        same_origin(&resolved_base_url, &settings.llm_base_url)
                            .then(|| secrets.get_openrouter_token())
                            .flatten()
                    })
            })
            .unwrap_or_default();
        Ok(LlmClient::new(
            resolved_base_url,
            resolved_api_key,
            resolved_model,
        )?
        .without_total_failure_reporting())
    }

    /// Resolves an OpenRouter ASR config applying optional unsaved form overrides without persisting them.
    pub fn resolve_asr_config_with_overrides(
        &self,
        req: Option<&crate::commands::TestApiConnectivityRequest>,
    ) -> Result<OpenRouterAsrConfig, StateError> {
        let paths = self.paths();
        let secrets = self.secrets();
        let settings = load_settings(&paths)?;
        let saved_base_url = settings.asr_base_url;
        let base_url_override = req
            .and_then(|r| r.asr_base_url.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let resolved_base_url = base_url_override
            .map(str::to_owned)
            .unwrap_or_else(|| saved_base_url.clone());
        let resolved_model = req
            .and_then(|r| r.asr_model.as_deref())
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or(settings.asr_model);
        let allow_saved_asr_secret =
            base_url_override.is_none() || same_origin(&resolved_base_url, &saved_base_url);
        let effective_llm_base_url = req
            .and_then(|r| r.llm_base_url.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&settings.llm_base_url);
        let effective_translate_base_url = req
            .and_then(|r| r.translate_base_url.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&settings.translate_base_url);
        let resolved_api_key = req
            .and_then(|r| r.asr_api_key_input.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                allow_saved_asr_secret
                    .then(|| secrets.get_asr_api_key())
                    .flatten()
            })
            .or_else(|| {
                if !is_openrouter_origin(&resolved_base_url) {
                    return None;
                }
                if same_origin(&resolved_base_url, effective_llm_base_url) {
                    if let Some(k) = req
                        .and_then(|r| r.llm_api_key_input.as_deref())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        return Some(k.to_owned());
                    }
                    if same_origin(&resolved_base_url, &settings.llm_base_url)
                        && let Some(k) = secrets.get_openrouter_token()
                    {
                        return Some(k);
                    }
                }
                if same_origin(&resolved_base_url, effective_translate_base_url) {
                    if let Some(k) = req
                        .and_then(|r| r.translate_api_key_input.as_deref())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        return Some(k.to_owned());
                    }
                    if same_origin(&resolved_base_url, &settings.translate_base_url)
                        && let Some(k) = secrets.get_translate_api_key()
                    {
                        return Some(k);
                    }
                }
                None
            });
        Ok(OpenRouterAsrConfig {
            model: ensure_openrouter_floor_asr_model(&resolved_base_url, &resolved_model),
            base_url: resolved_base_url,
            api_key: resolved_api_key,
        })
    }

    /// Triggers cancellation on a currently running collection or interest-generation task.
    pub fn cancel_collection_task(
        &self,
        task: crate::commands::CollectionTaskKind,
    ) -> (bool, String) {
        let (slot, label) = match task {
            crate::commands::CollectionTaskKind::ColdStart => {
                (&self.cold_start_cancel, "冷启动/关注点生成")
            }
            crate::commands::CollectionTaskKind::RssSync => (&self.rss_sync_cancel, "RSS 采集"),
            crate::commands::CollectionTaskKind::ActiveSearch => {
                (&self.active_search_cancel, "6 平台主动搜索")
            }
        };
        let maybe_tx = slot.lock().unwrap_or_else(|p| p.into_inner()).take();
        if let Some(tx) = maybe_tx {
            let _ = tx.send(true);
            (true, format!("已发送中断信号，正在停止{label}"))
        } else {
            (false, format!("当前没有正在运行的{label}任务"))
        }
    }

    /// Shared helper: drains `WikiUpdater`, resets generated directions/candidates (keeping
    /// `custom_keywords`) and `profile.yaml`, deletes `<data_root>/wiki` and `<data_root>/cache/llm-wiki`,
    /// reopens a clean `WikiStore`, and hot-swaps all Wiki-dependent services.
    /// Atomically resets generated profile/Wiki AND clears social bookmarks + watched-dir corpus
    /// cache + cold-start checkpoints under a single storage-migration mutex guard for Ctrl+click
    /// cold-start reruns.
    pub async fn reset_for_cold_start_rerun(&self) -> Result<(usize, usize, usize), StateError> {
        let _mig_guard = self
            .try_acquire_storage_migration()
            .map_err(StateError::Busy)?;
        let preserved = self.reset_generated_profile_and_reinit_wiki_locked().await?;
        let (cleared_bm, cleared_docs) = self.db().clear_for_cold_start_reset()?;
        Ok((cleared_bm, cleared_docs, preserved))
    }

    async fn reset_generated_profile_and_reinit_wiki_locked(&self) -> Result<usize, StateError> {
        if self.is_interest_gen_running()
            || self.is_syncing()
            || self.is_active_search_running()
            || self.is_bookmark_sync_running()
        {
            return Err(StateError::Busy(
                "存在正在运行的采集或关注点生成任务，请先中断或等待完成后再清除".to_owned(),
            ));
        }

        let paths = self.paths();
        let existing_interests = load_interests(&paths)?;

        let old_updater = self.wiki_updater();
        old_updater.abort_and_shutdown().await;

        let preserved_custom_keywords = existing_interests.custom_keywords.len();
        let reset_interests = InterestsConfig {
            directions: Vec::new(),
            custom_keywords: existing_interests.custom_keywords,
            pending_candidates: Vec::new(),
        };
        save_interests(&paths, &reset_interests)?;
        save_profile(&paths, &ProfileConfig::default())?;

        let wiki_dir = paths.wiki_dir();
        if wiki_dir.exists() {
            fs::remove_dir_all(&wiki_dir)?;
        }
        let wiki_cache_dir = paths.cache_dir().join("llm-wiki");
        if wiki_cache_dir.exists() {
            fs::remove_dir_all(&wiki_cache_dir)?;
        }
        paths.ensure_dirs()?;

        let secrets = self.secrets();
        let db = self.db();
        let social = self.social();
        let settings = load_settings(&paths)?;
        let llm = build_llm_client(&settings, &secrets, &self.local_model_health)?;
        let translate_llm =
            build_translate_llm_client(&settings, &secrets, &self.local_model_health)?;
        let jev = build_jev_client(&settings, &secrets, &self.local_model_health)?;

        let new_wiki_store = Arc::new(WikiStore::open(&paths)?);
        let new_updater = WikiUpdater::spawn(
            Arc::clone(&new_wiki_store),
            Arc::clone(&db),
            paths.clone(),
            llm.clone(),
        );
        let new_feedback = FeedbackService::new(
            paths.clone(),
            Arc::clone(&db),
            Some(new_updater.clone()),
        );
        let new_cold_start = ColdStartService::new(
            paths.clone(),
            Arc::clone(&db),
            llm.clone(),
            Some(new_updater.clone()),
            Some((*social).clone()),
        )
        .with_translate_llm(translate_llm.clone());
        let new_daily_sync = DailySyncService::new(
            paths.clone(),
            Arc::clone(&db),
            llm.clone(),
            jev,
            self.rss.clone(),
            Some((*social).clone()),
            Some(Arc::clone(&new_wiki_store)),
            Some(new_feedback.clone()),
        )
        .with_resource_dir(self.resource_dir.clone())
        .with_translate_llm(translate_llm.clone());
        let new_doc_studio = DocStudioService::new(
            paths.clone(),
            Arc::clone(&db),
            llm,
            Some(Arc::clone(&new_wiki_store)),
        );

        self.tool_backend.update_storage_and_services(
            paths,
            db,
            Arc::clone(&new_wiki_store),
            social,
            new_updater.clone(),
            new_doc_studio.clone(),
        );

        *self
            .wiki_store
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = new_wiki_store;
        *self
            .wiki_updater
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = new_updater;
        *self
            .feedback
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = new_feedback;
        *self
            .cold_start
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = new_cold_start;
        *self
            .daily_sync
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = new_daily_sync;
        *self
            .doc_studio
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = new_doc_studio;
        *self
            .translate_llm
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = translate_llm;

        if let Some(app) = self.app_handle() {
            let _ = app.emit(
                "wiki_evolved",
                crate::commands::WikiEvolvedEvent {
                    commit_oid: String::new(),
                    summary: "已重置个人知识库与自动生成画像".to_owned(),
                    touched_pages: Vec::new(),
                    trigger_kind: "clear_wiki".to_owned(),
                },
            );
        }

        Ok(preserved_custom_keywords)
    }

    /// Clears generated directions/candidates (preserving `custom_keywords`), cognitive profile,
    /// watched-dir cold-start corpus cache (preserving uploaded docs and social bookmarks),
    /// and hot-rebuilds a blank LLM Wiki, then notifies UI views.
    pub async fn clear_generated_profile_and_wiki(&self) -> Result<(usize, usize), StateError> {
        let (cleared_watched_docs, preserved_custom_keywords) = {
            let _mig_guard = self
                .try_acquire_storage_migration()
                .map_err(StateError::Busy)?;
            let preserved = self.reset_generated_profile_and_reinit_wiki_locked().await?;
            let cleared = self.db().clear_generated_profile_db_state()?;
            let _ = self.db().set_interest_inputs_dirty(false);
            (cleared, preserved)
        };

        self.emit_interest_event(crate::commands::InterestGenerationEvent {
            kind: crate::commands::InterestGenerationEventKind::Completed,
            stage: "cleared".to_owned(),
            detail: format!(
                "已清除自动生成画像与知识库（清理 {cleared_watched_docs} 篇监控目录缓存，保留 {preserved_custom_keywords} 个自定义关键词）"
            ),
            completed: 1,
            total: 1,
            queued_count: 0,
            directions_count: 0,
            nodes_count: preserved_custom_keywords as u32,
            interests_ready: self.has_interests_ready(),
            error: None,
        });

        Ok((cleared_watched_docs, preserved_custom_keywords))
    }

    /// Resolves current JEV client for connectivity checks.
    pub fn build_current_jev_client(&self) -> Result<JevClient, StateError> {
        self.build_jev_client_with_overrides(None, None, None, None)
    }

    /// Resolves a JEV client applying optional unsaved form overrides without persisting them.
    pub fn build_jev_client_with_overrides(
        &self,
        is_typesafe: Option<bool>,
        base_url: Option<&str>,
        model: Option<&str>,
        api_key_input: Option<&str>,
    ) -> Result<JevClient, StateError> {
        let paths = self.paths();
        let secrets = self.secrets();
        let settings = load_settings(&paths)?;
        let (saved_is_typesafe, saved_base_url, saved_model) = match settings.jev_mode {
            JevMode::LocalCpu { .. } => (
                false,
                default_openrouter_base_url(),
                DEFAULT_JEV_MODEL.to_owned(),
            ),
            JevMode::OpenRouterDecisions { base_url, model } => (false, base_url, model),
            JevMode::TypeSafeDirect { base_url } => {
                (true, base_url, DEFAULT_JEV_MODEL.to_owned())
            }
        };
        let use_typesafe = is_typesafe.unwrap_or(saved_is_typesafe);
        let base_url_override = base_url.map(str::trim).filter(|s| !s.is_empty());
        let resolved_base_url = base_url_override
            .map(str::to_owned)
            .unwrap_or_else(|| saved_base_url.clone());
        let resolved_model = model
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or(saved_model);
        let allow_saved_secret = use_typesafe == saved_is_typesafe
            && (base_url_override.is_none() || same_origin(&resolved_base_url, &saved_base_url));
        let effective_mode = if use_typesafe {
            JevMode::TypeSafeDirect {
                base_url: resolved_base_url,
            }
        } else {
            JevMode::OpenRouterDecisions {
                base_url: resolved_base_url,
                model: resolved_model,
            }
        };
        let resolved_api_key = api_key_input
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                if !allow_saved_secret {
                    return None;
                }
                match &effective_mode {
                    JevMode::LocalCpu { .. } => None,
                    JevMode::OpenRouterDecisions { .. } => secrets.get_jev_api_key(),
                    JevMode::TypeSafeDirect { .. } => secrets.get_typesafe_api_key(),
                }
            });
        Ok(JevClient::new(effective_mode, resolved_api_key)?)
    }

    /// Builds in-memory `(primary_provider, fallback_provider)` configs for a Pi Agent turn.
    /// When a local LLM is configured and currently healthy, routes primary traffic to local and
    /// sets external LLM as `fallback_provider`. Never writes secrets to disk.
    pub fn build_pi_provider_configs(
        &self,
    ) -> Result<(PiProviderConfig, Option<PiProviderConfig>), StateError> {
        let paths = self.paths();
        let settings = load_settings(&paths)?;
        let secrets = self.secrets();
        let ext_api_key = secrets.get_openrouter_token().unwrap_or_default();
        let ext_model_id =
            ensure_openrouter_floor_model(&settings.llm_base_url, &settings.llm_model);
        let external_provider = PiProviderConfig {
            base_url: settings.llm_base_url.clone(),
            model_id: ext_model_id,
            api_key: ext_api_key,
        };

        if settings.has_local_llm() && self.local_model_health.llm.is_available() {
            let local_api_key = secrets.get_local_llm_api_key().unwrap_or_default();
            let local_model_id = ensure_openrouter_floor_model(
                &settings.local_llm_base_url,
                &settings.local_llm_model,
            );
            let _ = sync_pi_models_json(
                &paths.pi_agent_dir(),
                &settings.local_llm_base_url,
                &local_model_id,
            );
            let local_provider = PiProviderConfig {
                base_url: settings.local_llm_base_url,
                model_id: local_model_id,
                api_key: local_api_key,
            };
            Ok((local_provider, Some(external_provider)))
        } else {
            let _ = sync_pi_models_json(
                &paths.pi_agent_dir(),
                &external_provider.base_url,
                &external_provider.model_id,
            );
            Ok((external_provider, None))
        }
    }

    /// Builds an in-memory `PiProviderConfig` for a Pi Agent turn (never persisted to disk).
    pub fn build_pi_provider_config(&self) -> Result<PiProviderConfig, StateError> {
        Ok(self.build_pi_provider_configs()?.0)
    }

    /// Returns the UTC timestamp until which automatic background orchestration stays quiet
    /// after app bootstrap or system sleep/wake.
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

    /// Returns a snapshot of the current Chrome `19825` bridge & auth alert state.
    pub fn chrome_alert_snapshot(&self) -> ChromeAlertState {
        self.chrome_alert_state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// Clears the pending daily Chrome disconnect modal when the bridge reconnects.
    pub fn mark_chrome_bridge_connected(&self) {
        let mut st = self
            .chrome_alert_state
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        st.pending_disconnect_dialog = false;
    }

    /// Updates unauthenticated social platforms strictly for `scope` (replacing previous entries
    /// in that scope while preserving others) and, when `notify_skip` is `true` (automatic runs),
    /// sends an OS anomaly notification when non-empty.
    pub fn set_chrome_unauthenticated_platforms_for_scope(
        &self,
        scope: &[String],
        unauth: &[String],
        notify_skip: bool,
    ) {
        let scope_norm: std::collections::HashSet<String> = scope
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
            notify_os::notify_anomaly(
                self.app_handle().as_ref(),
                "chrome_or_auth_skip",
                "社媒登录态失效",
                &format!(
                    "以下平台登录态失效，自动采集已跳过：{}",
                    unauth_norm.join(" / ")
                ),
            );
        }
    }

    /// Records a Chrome `19825` bridge offline skip during an automatic task: sends an OS
    /// anomaly notification (30m cooldown) and arms the max-1/day disconnect modal without
    /// stealing focus when the main window is hidden in the tray or minimized.
    pub fn record_chrome_bridge_offline_skip(&self, source_label: &str) {
        notify_os::notify_anomaly(
            self.app_handle().as_ref(),
            "chrome_or_auth_skip",
            "Chrome 扩展桥未连接",
            &format!(
                "{source_label}已跳过需浏览器的社媒平台；请确认 Chrome 已打开并启用 OpenCLI Browser Bridge 扩展。"
            ),
        );
        let today = Local::now().format("%Y-%m-%d").to_string();
        {
            let prefs_guard = self.ui_prefs.lock().unwrap_or_else(|p| p.into_inner());
            if prefs_guard.last_chrome_disconnect_prompt_date.as_deref() == Some(today.as_str()) {
                return;
            }
            let mut st = self
                .chrome_alert_state
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            st.pending_disconnect_dialog = true;
        }
        if let Some(app) = self.app_handle()
            && let Some(win) = app.get_webview_window("main")
            && win.is_visible().unwrap_or(false)
            && !win.is_minimized().unwrap_or(false)
        {
            let _ = app.emit("chrome_disconnect_prompt", ());
        }
    }

    /// Dismisses today's Chrome disconnect dialog and persists the local calendar date so it
    /// will not re-open again today.
    pub fn dismiss_chrome_disconnect_dialog(&self) -> Result<(), StateError> {
        let today = Local::now().format("%Y-%m-%d").to_string();
        self.update_ui_prefs(|prefs| {
            prefs.last_chrome_disconnect_prompt_date = Some(today.clone());
            let mut st = self
                .chrome_alert_state
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            st.pending_disconnect_dialog = false;
        })?;
        Ok(())
    }

    /// Returns `true` when the configured primary/fallback LLM client is usable.
    pub fn main_llm_usable(&self) -> bool {
        let paths = self.paths();
        let secrets = self.secrets();
        let Ok(settings) = load_settings(&paths) else {
            return false;
        };
        build_llm_client(&settings, &secrets, &self.local_model_health)
            .map(|c| c.is_usable())
            .unwrap_or(false)
    }

    /// Builds an [`OrchestratorSnapshot`] shared by the 30s orchestrator loop and `AppStatus`.
    ///
    /// When `bridge_connected_override` is `None` and `probe_bridge_if_offline_candidate` is
    /// `true`, probes Chrome `19825` only if `!interests_ready && dirty` and no local corpus /
    /// DB bookmarks exist yet; if offline in that case, records the Chrome offline alert while
    /// keeping `interest_inputs_dirty = true`.
    pub async fn build_orchestrator_snapshot(
        &self,
        now: DateTime<Utc>,
        bridge_connected_override: Option<bool>,
        probe_bridge_if_offline_candidate: bool,
    ) -> Result<(OrchestratorSnapshot, Settings), StateError> {
        let paths = self.paths();
        let db = self.db();
        let settings = load_settings(&paths)?;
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
            let connected = self.social().bridge_status().await.connected;
            if connected {
                self.mark_chrome_bridge_connected();
            } else {
                self.record_chrome_bridge_offline_skip("首次关注点破冰（仅配置外部收藏）");
            }
            connected
        } else {
            false
        };

        let quiet_until = self.quiet_until_utc();
        let rss_running = self
            .sync_status
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .syncing;
        let active_search_running = self.is_active_search_running();
        let bookmark_running = self.is_bookmark_sync_running();
        let interest_gen_running = self.interest_gen_runtime().running;

        let snapshot = OrchestratorSnapshot {
            now,
            in_quiet_window: now < quiet_until,
            storage_migrating: self.is_storage_migration_running(),
            main_llm_usable,
            interests_ready,
            can_icebreak,
            has_bookmark_platforms,
            has_active_search_platforms,
            interest_gen_running,
            rss_running,
            active_search_running,
            bookmark_running,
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

    /// Immediately triggers Phase A icebreaker (bypassing the 5-minute startup/wake quiet window)
    /// when `!interests_ready`, main LLM is usable, and valid corpus/bookmark inputs exist.
    pub async fn try_trigger_immediate_icebreaker_if_needed(self: &Arc<Self>, reason: &str) {
        if self.is_storage_migration_running()
            || self.has_interests_ready()
            || self.interest_gen_runtime().running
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

    /// Handles newly ingested/updated personal corpus docs incrementally:
    /// marks `interest_inputs_dirty = true`, triggers icebreaker when `!interests_ready`,
    /// or enqueues each doc individually into `WikiUpdater` (`PersonalDoc`) without re-running
    /// full `ColdStart` when `interests_ready`.
    pub fn handle_newly_ingested_personal_docs(
        self: &Arc<Self>,
        docs: Vec<CorpusDocRow>,
        reason: &str,
    ) {
        if docs.is_empty() {
            return;
        }
        let _ = self.db().set_interest_inputs_dirty(true);
        if !self.has_interests_ready() {
            let state = Arc::clone(self);
            let reason = reason.to_owned();
            tokio::spawn(async move {
                state
                    .try_trigger_immediate_icebreaker_if_needed(&reason)
                    .await;
            });
            return;
        }

        let state = Arc::clone(self);
        tokio::spawn(async move {
            let updater = state.wiki_updater();
            with_llm_priority(LlmPriority::WikiUpdater, async move {
                for doc in docs {
                    let job = WikiEvolveJob {
                        trigger_kind: WikiTriggerKind::PersonalDoc,
                        source: WikiSourcePayload {
                            source_id: doc.id.clone(),
                            kind: "personal_doc".to_owned(),
                            title: doc.title.clone(),
                            locator: format!("corpus://{}", doc.id),
                            author: None,
                            content: doc.extracted_text.chars().take(12_000).collect(),
                            user_note: None,
                        },
                        hint_query: Some(doc.title.clone()),
                    };
                    match updater.enqueue(job).await {
                        Ok(report) => {
                            if let Some(app) = state.app_handle() {
                                let _ = app.emit(
                                    "wiki_evolved",
                                    crate::commands::WikiEvolvedEvent {
                                        commit_oid: report.commit_hash,
                                        summary: report.commit_summary,
                                        touched_pages: report.touched_slugs,
                                        trigger_kind: "personal_doc".to_owned(),
                                    },
                                );
                            }
                        }
                        Err(err) => {
                            warn!(doc_id = %doc.id, "incremental personal doc wiki evolve failed: {err}");
                        }
                    }
                }
            })
            .await;
        });
    }

    /// Starts (or restarts) the 30s `PipelineOrchestrator` background loop without resetting
    /// `quiet_until_utc`. Detects system sleep/wake jumps (`> 120s`) and enters a 5-minute
    /// quiet buffer before resuming scheduled tracks.
    pub fn restart_scheduler(self: &Arc<Self>) {
        let (cancel_tx, mut cancel_rx) = watch::channel(false);
        {
            let mut guard = self
                .orchestrator_cancel
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(old) = guard.replace(cancel_tx) {
                let _ = old.send(true);
            }
        }

        let state = Arc::clone(self);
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
                            state.set_quiet_until_utc(new_quiet);
                            info!(
                                quiet_until = %new_quiet,
                                "sleep/wake wall-clock jump detected; delaying orchestrator for 5 minutes"
                            );
                        }
                        prev_tick = now;

                        if now < state.quiet_until_utc() || state.is_storage_migration_running() {
                            continue;
                        }

                        let Ok((snapshot, settings)) = state
                            .build_orchestrator_snapshot(now, None, true)
                            .await
                        else {
                            continue;
                        };
                        let actions = evaluate_orchestrator_tick(&snapshot);

                        if actions.start_icebreaker {
                            let has_bookmarks = !settings.enabled_bookmark_platforms.is_empty();
                            state.enqueue_interest_generation_if_idle(InterestGenTrigger {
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
                        if actions.start_bookmark_sync {
                            if let Err(err) = state.start_bookmark_sync_background(SyncTrigger::Scheduled, false) {
                                warn!("orchestrator skipped bookmark sync: {err}");
                            }
                        }
                        if actions.start_interest_rebuild_7d {
                            state.enqueue_interest_generation_if_idle(InterestGenTrigger {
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
                        if actions.start_rss_sync {
                            if let Err(err) = state.start_rss_sync_background(SyncTrigger::Scheduled, false) {
                                warn!("orchestrator skipped RSS sync: {err}");
                            }
                        }
                        if actions.start_active_search {
                            if let Err(err) = state.start_active_search_background(SyncTrigger::Scheduled, None) {
                                warn!("orchestrator skipped active search: {err}");
                            }
                        }
                    }
                }
            }
        });
    }

    /// Returns `true` if `interests.yaml` contains at least one active interest node.
    pub fn has_interests_ready(&self) -> bool {
        load_interests(&self.paths())
            .map(|i| i.has_interest_nodes())
            .unwrap_or(false)
    }

    /// Returns a snapshot of the exclusive singleton interest-generation worker & queue.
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

    /// Atomically starts an automatic interest-generation job ONLY if the singleton worker is
    /// currently idle (`!q.running`), preventing concurrent automatic callers (e.g. `save_settings`
    /// racing `restart_scheduler`'s initial tick) from queuing duplicate back-to-back runs.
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

        self.emit_interest_event(crate::commands::InterestGenerationEvent {
            kind: crate::commands::InterestGenerationEventKind::Started,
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
        let state = Arc::clone(self);
        tokio::spawn(async move {
            run_interest_generation_loop(state, req, Vec::new(), cancel_rx).await;
        });
        true
    }

    /// Enqueues an interest-generation / update job in the background.
    ///
    /// - If idle, starts the exclusive singleton worker immediately and returns `false`.
    /// - If already running, coalesces the request into the follow-up queue (never running in
    ///   parallel) and returns `true`.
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
                warn!(
                    reason = %req.reason,
                    "skipping background interest generation while storage directory migration is running"
                );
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
            self.emit_interest_event(crate::commands::InterestGenerationEvent {
                kind: crate::commands::InterestGenerationEventKind::Started,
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
            let state = Arc::clone(self);
            tokio::spawn(async move {
                run_interest_generation_loop(state, req, Vec::new(), cancel_rx).await;
            });
            false
        } else {
            self.emit_interest_event(crate::commands::InterestGenerationEvent {
                kind: crate::commands::InterestGenerationEventKind::Queued,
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

    /// Enqueues an interest-generation request on the exclusive singleton worker and awaits its
    /// completion (sharing the queue cleanly with any in-flight automatic update).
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
            self.emit_interest_event(crate::commands::InterestGenerationEvent {
                kind: crate::commands::InterestGenerationEventKind::Started,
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
            let state = Arc::clone(self);
            tokio::spawn(async move {
                run_interest_generation_loop(state, req, vec![tx], cancel_rx).await;
            });
        } else {
            self.emit_interest_event(crate::commands::InterestGenerationEvent {
                kind: crate::commands::InterestGenerationEventKind::Queued,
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

        rx.await
            .map_err(|_| "关注点生成任务已中断".to_owned())?
    }

    pub(crate) fn emit_interest_event(&self, event: crate::commands::InterestGenerationEvent) {
        if let Some(app) = self.app_handle() {
            let _ = app.emit("interest_generation_event", event);
        }
    }

    /// Starts (or restarts) the 2s-debounced `notify` watcher on `corpus_dirs`.
    pub fn restart_watcher(self: &Arc<Self>, dirs: Vec<PathBuf>) {
        let state_cb = Arc::clone(self);
        let on_ingested: Arc<dyn Fn(Vec<CorpusDocRow>) + Send + Sync> = Arc::new(move |docs| {
            let count = docs.len();
            state_cb.handle_newly_ingested_personal_docs(
                docs,
                &format!("本地写作目录检测到 {count} 篇文档更新"),
            );
        });

        let new_handle = start_corpus_watcher(
            self.paths(),
            self.db(),
            dirs,
            Some(on_ingested),
        );
        let mut guard = self
            .watcher_handle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(old) = guard.replace(new_handle) {
            old.stop();
        }
    }

    /// Probes every configured local model slot currently marked unavailable once, marking
    /// recovered slots available again. Returns the number of slots that recovered.
    pub async fn probe_unhealthy_local_models_once(&self) -> usize {
        probe_unhealthy_local_models_once_with(
            &self.paths,
            &self.secrets,
            self.resource_dir.as_deref(),
            &self.local_model_health,
        )
        .await
    }

    /// Stops scheduler and corpus directory watcher (without terminating the process-lifetime
    /// local model health probe thread, which reads `Arc<RwLock<AppPaths/SecretStore>>` live).
    pub fn stop_scheduler_and_watcher(&self) {
        if let Some(tx) = self
            .orchestrator_cancel
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
        {
            let _ = tx.send(true);
        }
        if let Some(h) = self
            .watcher_handle
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
        {
            h.stop();
        }
    }

    /// Cancels background probe thread, scheduler & watcher cleanly during app exit.
    pub fn shutdown_background_tasks(&self) {
        self.local_probe_stop.store(true, Ordering::SeqCst);
        self.local_model_health.unhealthy_notify().notify_waiters();
        self.local_probe_stop_notify.notify_waiters();
        self.stop_scheduler_and_watcher();
    }

    /// Starts RSS collection + Stage 2 ranking/summarization on an independent background task
    /// (decoupled from 6-platform active search and social bookmark sync).
    pub fn start_rss_sync_background(
        self: &Arc<Self>,
        trigger: SyncTrigger,
        force: bool,
    ) -> Result<String, String> {
        if self.is_storage_migration_running() {
            return Err("存储目录正在切换中，请等待切换完成后再开始 RSS 采集".to_owned());
        }
        if !self.has_interests_ready() {
            let running = self.interest_gen_runtime().running;
            let msg = if running {
                "正在生成关注点，请等待关注点生成就绪后再开始抓取。".to_owned()
            } else {
                NO_INTERESTS_ERROR.to_owned()
            };
            return Err(msg);
        }

        let guard = {
            let mut st = self.sync_status.lock().unwrap_or_else(|p| p.into_inner());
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
                status: Arc::clone(&self.sync_status),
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
        if let Some(app) = self.app_handle() {
            let _ = app.emit(
                "sync_progress",
                crate::commands::SyncProgressEvent {
                    job_id: job_id.clone(),
                    stage: "rss".to_owned(),
                    detail: "已启动独立线程开始 RSS 采集与推荐…".to_owned(),
                    completed: 0,
                    total: 1,
                    jev_degraded: false,
                },
            );
        }

        let state = Arc::clone(self);
        let task_job_id = job_id.clone();
        tokio::spawn(async move {
            let _guard = guard;
            let _cancel_guard = CancelSlotGuard {
                slot: Arc::clone(&state.rss_sync_cancel),
            };
            let (tx, mut rx) = mpsc::channel::<SyncProgress>(256);
            let sync_status_clone = Arc::clone(&state.sync_status);
            let app_handle_clone = state.app_handle();
            let progress_job_id = task_job_id.clone();

            let forwarder = tokio::spawn(async move {
                while let Some(prog) = rx.recv().await {
                    let total = prog.total.max(1);
                    let pct = ((prog.current.min(total) * 100) / total) as u32;
                    let degraded_hint =
                        prog.message.contains("降级") || prog.message.contains("P05");
                    let degraded = {
                        let mut st = sync_status_clone
                            .lock()
                            .unwrap_or_else(|p| p.into_inner());
                        st.sync_stage = Some(prog.stage.clone());
                        st.sync_progress_pct = Some(pct);
                        if degraded_hint {
                            st.jev_degraded = true;
                        }
                        st.jev_degraded
                    };
                    if let Some(ref app) = app_handle_clone {
                        let _ = app.emit(
                            "sync_progress",
                            crate::commands::SyncProgressEvent {
                                job_id: progress_job_id.clone(),
                                stage: prog.stage,
                                detail: prog.message,
                                completed: prog.current as u32,
                                total: prog.total as u32,
                                jev_degraded: degraded,
                            },
                        );
                    }
                }
            });

            let svc = state.daily_sync_service();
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
                    let _ = state
                        .db()
                        .cancel_running_job_runs_by_kind("daily_sync", "用户手动中断");
                    drop(_guard);
                    if let Some(app) = state.app_handle() {
                        let _ = app.emit(
                            "sync_progress",
                            crate::commands::SyncProgressEvent {
                                job_id: task_job_id,
                                stage: "cancelled".to_owned(),
                                detail: "已手动中断 RSS 采集".to_owned(),
                                completed: 0,
                                total: 1,
                                jev_degraded: false,
                            },
                        );
                    }
                }
                Some(Ok(stats)) => {
                    let now = Utc::now().to_rfc3339();
                    {
                        let mut st = state
                            .sync_status
                            .lock()
                            .unwrap_or_else(|p| p.into_inner());
                        st.jev_degraded = stats.jev_degraded;
                        st.last_sync_at = Some(now);
                    }
                    drop(_cancel_guard);
                    drop(_guard);
                    if let Some(app) = state.app_handle() {
                        let _ = app.emit(
                            "sync_progress",
                            crate::commands::SyncProgressEvent {
                                job_id: stats.job_id.clone(),
                                stage: "同步完成".to_owned(),
                                detail: format!(
                                    "RSS 采集完成：拉取 {} 条，入流 {} 条，摘要 {} 条",
                                    stats.rss_fetched, stats.jev_passed, stats.summarized
                                ),
                                completed: 1,
                                total: 1,
                                jev_degraded: stats.jev_degraded,
                            },
                        );
                    }
                }
                Some(Err(err)) => {
                    let msg = err.to_string();
                    let _ = state
                        .db()
                        .fail_running_job_runs_by_kind("daily_sync", &msg);
                    notify_os::notify_anomaly(
                        state.app_handle().as_ref(),
                        "track_failed:daily_sync",
                        "RSS 采集失败",
                        &msg,
                    );
                    drop(_cancel_guard);
                    drop(_guard);
                    if let Some(app) = state.app_handle() {
                        let _ = app.emit(
                            "sync_progress",
                            crate::commands::SyncProgressEvent {
                                job_id: task_job_id.clone(),
                                stage: "failed".to_owned(),
                                detail: format!("RSS 采集失败：{msg}"),
                                completed: 0,
                                total: 1,
                                jev_degraded: false,
                            },
                        );
                        let _ = app.emit(
                            "job_error",
                            crate::commands::JobErrorEvent {
                                job_id: task_job_id,
                                job_kind: crate::commands::JobKind::DailySync,
                                message: msg,
                                recoverable: true,
                            },
                        );
                    }
                }
            }
            if let Some(err) = take_total_llm_failure() {
                notify_os::notify_anomaly(
                    state.app_handle().as_ref(),
                    "model_all_down",
                    "模型服务不可用",
                    &err,
                );
            }
        });

        Ok(job_id)
    }

    /// Starts 6-platform P03 active search + Stage 2 ranking/summarization on its own
    /// independent background task (never blocking RSS post-processing or bookmark sync).
    pub fn start_active_search_background(
        self: &Arc<Self>,
        trigger: SyncTrigger,
        platforms: Option<Vec<String>>,
    ) -> Result<String, String> {
        if self.is_storage_migration_running() {
            return Err("存储目录正在切换中，请等待切换完成后再开始主动搜索".to_owned());
        }
        if !self.has_interests_ready() {
            let running = self.interest_gen_runtime().running;
            let msg = if running {
                "正在生成关注点，请等待关注点生成就绪后再开始主动搜索。".to_owned()
            } else {
                NO_INTERESTS_ERROR.to_owned()
            };
            return Err(msg);
        }

        let settings = load_settings(&self.paths()).map_err(|e| e.to_string())?;
        let allowed_filter: Option<std::collections::HashSet<String>> = platforms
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
        if let Some(app) = self.app_handle() {
            let _ = app.emit(
                "active_search_progress",
                crate::commands::SyncProgressEvent {
                    job_id: job_id.clone(),
                    stage: "active_search".to_owned(),
                    detail: format!(
                        "已启动独立线程开始 6 平台主动搜索（{}）…",
                        active_platforms.join(" / ")
                    ),
                    completed: 0,
                    total: active_platforms.len().max(1) as u32,
                    jev_degraded: false,
                },
            );
        }

        let state = Arc::clone(self);
        let task_job_id = job_id.clone();
        tokio::spawn(async move {
            let _guard = guard;
            let _cancel_guard = CancelSlotGuard {
                slot: Arc::clone(&state.active_search_cancel),
            };
            let (tx, mut rx) = mpsc::channel::<SyncProgress>(256);
            let status_clone = Arc::clone(&state.active_search_status);
            let app_handle_clone = state.app_handle();
            let progress_job_id = task_job_id.clone();

            let forwarder = tokio::spawn(async move {
                while let Some(prog) = rx.recv().await {
                    let total = prog.total.max(1);
                    let pct = ((prog.current.min(total) * 100) / total) as u32;
                    let degraded_hint =
                        prog.message.contains("降级") || prog.message.contains("P05");
                    let degraded = {
                        let mut st = status_clone.lock().unwrap_or_else(|p| p.into_inner());
                        st.sync_stage = Some(prog.stage.clone());
                        st.sync_progress_pct = Some(pct);
                        if degraded_hint {
                            st.jev_degraded = true;
                        }
                        st.jev_degraded
                    };
                    if let Some(ref app) = app_handle_clone {
                        let _ = app.emit(
                            "active_search_progress",
                            crate::commands::SyncProgressEvent {
                                job_id: progress_job_id.clone(),
                                stage: prog.stage,
                                detail: prog.message,
                                completed: prog.current as u32,
                                total: prog.total as u32,
                                jev_degraded: degraded,
                            },
                        );
                    }
                }
            });

            let run_started_at = Utc::now();
            let svc = state.daily_sync_service();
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
                    let _ = state
                        .db()
                        .cancel_running_job_runs_by_kind("active_search", "用户手动中断");
                    drop(_guard);
                    if let Some(app) = state.app_handle() {
                        let _ = app.emit(
                            "active_search_progress",
                            crate::commands::SyncProgressEvent {
                                job_id: task_job_id,
                                stage: "cancelled".to_owned(),
                                detail: "已手动中断 6 平台主动搜索".to_owned(),
                                completed: 0,
                                total: 1,
                                jev_degraded: false,
                            },
                        );
                    }
                }
                Some(Ok(stats)) => {
                    let is_auto_trigger = !matches!(trigger, SyncTrigger::Manual);
                    if stats.chrome_bridge_offline_skipped {
                        let has_recent_run = state
                            .db()
                            .latest_track_run_timestamp("active_search")
                            .ok()
                            .flatten()
                            .is_some_and(|t| t >= run_started_at);
                        if !has_recent_run {
                            let now_iso = Utc::now().to_rfc3339();
                            let _ = state.db().upsert_job_run(&JobRunRow {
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
                            state.record_chrome_bridge_offline_skip("6 平台主动搜索");
                        }
                    } else if stats.chrome_bridge_checked_connected {
                        state.mark_chrome_bridge_connected();
                        state.set_chrome_unauthenticated_platforms_for_scope(
                            &active_platforms,
                            &stats.unauthenticated_platforms,
                            is_auto_trigger,
                        );
                    }
                    if stats.active_search_all_skipped {
                        let skip_msg = stats
                            .errors
                            .first()
                            .cloned()
                            .unwrap_or_else(|| {
                                "所有已启用主动搜索平台均因 Chrome 未连接或未登录被跳过"
                                    .to_owned()
                            });
                        drop(_cancel_guard);
                        drop(_guard);
                        if let Some(app) = state.app_handle() {
                            let _ = app.emit(
                                "active_search_progress",
                                crate::commands::SyncProgressEvent {
                                    job_id: stats.job_id.clone(),
                                    stage: "failed".to_owned(),
                                    detail: format!("6 平台主动搜索已跳过：{skip_msg}"),
                                    completed: 0,
                                    total: 1,
                                    jev_degraded: false,
                                },
                            );
                        }
                    } else {
                        let now = Utc::now().to_rfc3339();
                        {
                            let mut st = state
                                .active_search_status
                                .lock()
                                .unwrap_or_else(|p| p.into_inner());
                            st.jev_degraded = stats.jev_degraded;
                            st.last_sync_at = Some(now);
                        }
                        drop(_cancel_guard);
                        drop(_guard);
                        if let Some(app) = state.app_handle() {
                            let _ = app.emit(
                                "active_search_progress",
                                crate::commands::SyncProgressEvent {
                                    job_id: stats.job_id.clone(),
                                    stage: "同步完成".to_owned(),
                                    detail: format!(
                                        "6 平台主动搜索完成：获取 {} 条，入流 {} 条，摘要 {} 条",
                                        stats.search_fetched, stats.jev_passed, stats.summarized
                                    ),
                                    completed: 1,
                                    total: 1,
                                    jev_degraded: stats.jev_degraded,
                                },
                            );
                        }
                    }
                }
                Some(Err(err)) => {
                    let msg = err.to_string();
                    let _ = state
                        .db()
                        .fail_running_job_runs_by_kind("active_search", &msg);
                    notify_os::notify_anomaly(
                        state.app_handle().as_ref(),
                        "track_failed:active_search",
                        "主动搜索失败",
                        &msg,
                    );
                    drop(_cancel_guard);
                    drop(_guard);
                    if let Some(app) = state.app_handle() {
                        let _ = app.emit(
                            "active_search_progress",
                            crate::commands::SyncProgressEvent {
                                job_id: task_job_id.clone(),
                                stage: "failed".to_owned(),
                                detail: format!("6 平台主动搜索失败：{msg}"),
                                completed: 0,
                                total: 1,
                                jev_degraded: false,
                            },
                        );
                        let _ = app.emit(
                            "job_error",
                            crate::commands::JobErrorEvent {
                                job_id: task_job_id,
                                job_kind: crate::commands::JobKind::ActiveSearch,
                                message: msg,
                                recoverable: true,
                            },
                        );
                    }
                }
            }
            if let Some(err) = take_total_llm_failure() {
                notify_os::notify_anomaly(
                    state.app_handle().as_ref(),
                    "model_all_down",
                    "模型服务不可用",
                    &err,
                );
            }
        });

        Ok(job_id)
    }

    /// Starts 4-platform external bookmark scraping on its own independent background task,
    /// streaming progress on `bookmark_sync_progress` without blocking RSS, active search, or IPC.
    pub fn start_bookmark_sync_background(
        self: &Arc<Self>,
        trigger: SyncTrigger,
        reset_existing: bool,
    ) -> Result<(String, String), String> {
        if self.is_storage_migration_running() {
            return Err("存储目录正在切换中，请稍后再抓取社媒收藏".to_owned());
        }
        let settings = load_settings(&self.paths()).map_err(|e| e.to_string())?;
        let platforms = settings.enabled_bookmark_platforms.clone();
        if platforms.is_empty() {
            return Err("未启用任何社媒收藏平台，请先在「4 平台外部收藏同步」勾选平台".to_owned());
        }

        let (guard, cleared_count) = {
            if reset_existing {
                // Canonical lock order: sync_status -> active_search_status -> bookmark_sync_status
                let rss_st = self.sync_status.lock().unwrap_or_else(|p| p.into_inner());
                let search_st = self
                    .active_search_status
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                let mut bm_st = self
                    .bookmark_sync_status
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                if self.is_storage_migration_running() {
                    return Err("存储目录正在切换中，请稍后再抓取社媒收藏".to_owned());
                }
                if bm_st.syncing {
                    return Err("社媒收藏抓取正在进行中，请等待完成后重试".to_owned());
                }
                if rss_st.syncing || search_st.syncing || self.interest_gen_runtime().running {
                    return Err(
                        "RSS 采集、主动搜索或关注点生成/冷启动正在进行中，请等待完成后再清空并重新抓取社媒收藏"
                            .to_owned(),
                    );
                }
                let cleared = self
                    .db()
                    .clear_social_bookmarks()
                    .map_err(|e| e.to_string())?;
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
            }
        };
        if self.is_storage_migration_running() {
            drop(guard);
            return Err("存储目录正在切换中，请稍后再抓取社媒收藏".to_owned());
        }

        let job_id = format!("bookmarks_{}", Uuid::new_v4().simple());
        let cap = settings
            .max_bookmarks_per_platform
            .clamp(1, MAX_BOOKMARKS_HARD_CAP);
        let corpus_dirs = settings.corpus_dirs;
        let start_detail = if let Some(cleared) = cleared_count {
            format!(
                "已清空本地 {cleared} 条已抓取社媒收藏，已在独立线程重新全量抓取（{}）…",
                platforms.join(" / ")
            )
        } else {
            format!(
                "已启动独立线程抓取社媒收藏（{}，上限 {cap} 条/平台）…",
                platforms.join(" / ")
            )
        };

        if let Some(app) = self.app_handle() {
            let _ = app.emit(
                "bookmark_sync_progress",
                crate::commands::SyncProgressEvent {
                    job_id: job_id.clone(),
                    stage: "bookmarks".to_owned(),
                    detail: start_detail.clone(),
                    completed: 0,
                    total: platforms.len().max(1) as u32,
                    jev_degraded: false,
                },
            );
        }

        let state = Arc::clone(self);
        let task_job_id = job_id.clone();
        tokio::spawn(async move {
            let _guard = guard;
            let started_at = Utc::now().to_rfc3339();
            let _ = state.db().upsert_job_run(&JobRunRow {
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
            let status_clone = Arc::clone(&state.bookmark_sync_status);
            let app_handle_clone = state.app_handle();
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
                    if let Some(ref app) = app_handle_clone {
                        let _ = app.emit(
                            "bookmark_sync_progress",
                            crate::commands::SyncProgressEvent {
                                job_id: progress_job_id.clone(),
                                stage,
                                detail: prog.message,
                                completed: prog.current as u32,
                                total: prog.total as u32,
                                jev_degraded: false,
                            },
                        );
                    }
                }
            });

            let svc = state.cold_start_service();
            let summary_res = with_llm_priority(
                LlmPriority::Bookmarks,
                svc.sync_bookmarks_for_interests_with_progress(&platforms, cap, Some(tx)),
            )
            .await;
            let _ = forwarder.await;

            let is_auto_trigger = !matches!(trigger, SyncTrigger::Manual);
            match summary_res {
                Ok(summary) if !summary.bridge_connected => {
                    let err_msg = summary
                        .errors
                        .first()
                        .cloned()
                        .unwrap_or_else(|| "Chrome OpenCLI 扩展桥未连接，无法抓取社媒收藏".to_owned());
                    let _ = state.db().upsert_job_run(&JobRunRow {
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
                        state.record_chrome_bridge_offline_skip("4 平台外部收藏同步");
                    }
                    drop(_guard);
                    if let Some(app) = state.app_handle() {
                        let _ = app.emit(
                            "bookmark_sync_progress",
                            crate::commands::SyncProgressEvent {
                                job_id: task_job_id.clone(),
                                stage: "failed".to_owned(),
                                detail: err_msg.clone(),
                                completed: 0,
                                total: 1,
                                jev_degraded: false,
                            },
                        );
                        let _ = app.emit(
                            "job_error",
                            crate::commands::JobErrorEvent {
                                job_id: task_job_id,
                                job_kind: crate::commands::JobKind::BookmarkSync,
                                message: err_msg,
                                recoverable: true,
                            },
                        );
                    }
                }
                Ok(summary) => {
                    state.mark_chrome_bridge_connected();
                    state.set_chrome_unauthenticated_platforms_for_scope(
                        &platforms,
                        &summary.unauthenticated_platforms,
                        is_auto_trigger,
                    );

                    let has_synced = !summary.synced_item_ids.is_empty();
                    let interests_ready = state.has_interests_ready();
                    let mut wiki_committed = 0usize;
                    let mut interest_gen_enqueued = false;
                    let mut queued_behind_active = false;

                    if has_synced {
                        let _ = state.db().set_interest_inputs_dirty(true);
                    }

                    if has_synced && interests_ready {
                        with_llm_priority(LlmPriority::Bookmarks, async {
                            if let Err(err) = state
                                .daily_sync_service()
                                .evaluate_existing_feed_items_for_interests(
                                    &summary.synced_item_ids,
                                )
                                .await
                            {
                                warn!("bookmark incremental interest matching failed: {err}");
                                if let Some(ref err_note) = take_total_llm_failure() {
                                    notify_os::notify_anomaly(
                                        state.app_handle().as_ref(),
                                        "model_all_down",
                                        "模型服务不可用",
                                        err_note,
                                    );
                                }
                            }

                            let feedback = state.feedback_service();
                            for item_id in &summary.synced_item_ids {
                                match feedback
                                    .apply_feedback(item_id, FeedbackAction::ExternalBookmark)
                                    .await
                                {
                                    Ok(res) => {
                                        if let Some(report) = res.wiki_report {
                                            wiki_committed += 1;
                                            if let Some(app) = state.app_handle() {
                                                let _ = app.emit(
                                                    "wiki_evolved",
                                                    crate::commands::WikiEvolvedEvent {
                                                        commit_oid: report.commit_hash,
                                                        summary: report.commit_summary,
                                                        touched_pages: report.touched_slugs,
                                                        trigger_kind: "external_bookmark"
                                                            .to_owned(),
                                                    },
                                                );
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
                        && state.main_llm_usable()
                    {
                        let started = state.enqueue_interest_generation_if_idle(
                            InterestGenTrigger {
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
                            },
                        );
                        interest_gen_enqueued = started;
                        queued_behind_active = false;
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
                        if queued_behind_active {
                            format!(
                                "已抓取 {} 条新收藏（累计 {} 条：{}），已加入关注点更新队列",
                                summary.fetched_count, summary.total_bookmarks, platform_breakdown
                            )
                        } else {
                            format!(
                                "已抓取 {} 条新收藏（累计 {} 条：{}），已自动启动关注点生成",
                                summary.fetched_count, summary.total_bookmarks, platform_breakdown
                            )
                        }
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
                        let mut st = state
                            .bookmark_sync_status
                            .lock()
                            .unwrap_or_else(|p| p.into_inner());
                        st.last_sync_at = Some(now.clone());
                    }
                    let _ = state.db().upsert_job_run(&JobRunRow {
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
                    drop(_guard);
                    if let Some(app) = state.app_handle() {
                        let _ = app.emit(
                            "bookmark_sync_progress",
                            crate::commands::SyncProgressEvent {
                                job_id: task_job_id,
                                stage: "同步完成".to_owned(),
                                detail: done_detail,
                                completed: 1,
                                total: 1,
                                jev_degraded: false,
                            },
                        );
                    }
                }
                Err(err) => {
                    let msg = err.to_string();
                    let _ = state.db().upsert_job_run(&JobRunRow {
                        id: task_job_id.clone(),
                        job_kind: "bookmark_sync".to_owned(),
                        checkpoint_json: None,
                        started_at,
                        finished_at: Some(Utc::now().to_rfc3339()),
                        status: "failed".to_owned(),
                        stats_json: None,
                        error_summary: Some(msg.clone()),
                    });
                    notify_os::notify_anomaly(
                        state.app_handle().as_ref(),
                        "track_failed:bookmark_sync",
                        "外部收藏抓取失败",
                        &msg,
                    );
                    drop(_guard);
                    if let Some(app) = state.app_handle() {
                        let _ = app.emit(
                            "bookmark_sync_progress",
                            crate::commands::SyncProgressEvent {
                                job_id: task_job_id.clone(),
                                stage: "failed".to_owned(),
                                detail: format!("社媒收藏抓取失败：{msg}"),
                                completed: 0,
                                total: 1,
                                jev_degraded: false,
                            },
                        );
                        let _ = app.emit(
                            "job_error",
                            crate::commands::JobErrorEvent {
                                job_id: task_job_id,
                                job_kind: crate::commands::JobKind::BookmarkSync,
                                message: msg,
                                recoverable: true,
                            },
                        );
                    }
                }
            }
            if let Some(err) = take_total_llm_failure() {
                notify_os::notify_anomaly(
                    state.app_handle().as_ref(),
                    "model_all_down",
                    "模型服务不可用",
                    &err,
                );
            }
        });

        Ok((job_id, start_detail))
    }

    /// Launches RSS, 6-platform active search, and 4-platform bookmark sync concurrently as
    /// three independent background threads so none blocks another.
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
            let running = self.interest_gen_runtime().running;
            let msg = if running {
                "正在生成关注点，请等待关注点生成就绪后再开始抓取。".to_owned()
            } else {
                NO_INTERESTS_ERROR.to_owned()
            };
            return Err(msg);
        }

        let filter_set: Option<std::collections::HashSet<String>> = platforms
            .as_ref()
            .filter(|list| !list.is_empty())
            .map(|list| list.iter().map(|p| p.trim().to_ascii_lowercase()).collect());

        let mut started = Vec::new();
        let mut first_err: Option<String> = None;

        if filter_set.as_ref().is_none_or(|s| s.contains("rss")) {
            match self.start_rss_sync_background(trigger, force) {
                Ok(id) => started.push(id),
                Err(err) => {
                    if first_err.is_none() {
                        first_err = Some(err);
                    }
                }
            }
        }

        match self.start_active_search_background(trigger, platforms.clone()) {
            Ok(id) => started.push(id),
            Err(err) => {
                if first_err.is_none() {
                    first_err = Some(err);
                }
            }
        }

        if filter_set.is_none() {
            match self.start_bookmark_sync_background(trigger, false) {
                Ok((id, _)) => started.push(id),
                Err(err) => {
                    if first_err.is_none() {
                        first_err = Some(err);
                    }
                }
            }
        }

        if started.is_empty() {
            return Err(first_err.unwrap_or_else(|| "所有采集任务均已在运行或未启用平台".to_owned()));
        }
        Ok(started)
    }

    /// Runs `DailySyncService::run_daily_sync_with_options`, updating `sync_status` and forwarding
    /// `sync_progress` / `job_error` Tauri events.
    #[allow(dead_code)]
    pub async fn run_daily_sync_with_events(
        self: &Arc<Self>,
        trigger: SyncTrigger,
    ) -> Result<ideadig_core::DailySyncStats, String> {
        self.run_daily_sync_with_options_and_events(
            trigger,
            ideadig_core::daily_sync::SyncOptions {
                force: false,
                platforms: None,
            },
        )
        .await
    }

    pub async fn run_daily_sync_with_options_and_events(
        self: &Arc<Self>,
        trigger: SyncTrigger,
        options: ideadig_core::daily_sync::SyncOptions,
    ) -> Result<ideadig_core::DailySyncStats, String> {
        if self.is_storage_migration_running() {
            return Err("存储目录正在切换中，请等待切换完成后再开始同步".to_owned());
        }
        if !self.has_interests_ready() {
            let running = self.interest_gen_runtime().running;
            let msg = if running {
                "正在生成关注点，请等待关注点生成就绪后再开始抓取。".to_owned()
            } else {
                NO_INTERESTS_ERROR.to_owned()
            };
            return Err(msg);
        }

        {
            let mut st = self
                .sync_status
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if self.is_storage_migration_running() {
                return Err("存储目录正在切换中，请等待切换完成后再开始同步".to_owned());
            }
            if st.syncing {
                return Err("Daily sync is already running".to_owned());
            }
            st.syncing = true;
            st.sync_stage = Some("正在启动同步".to_owned());
            st.sync_progress_pct = Some(0);
        }

        let (tx, mut rx) = mpsc::channel::<SyncProgress>(256);
        let sync_status_clone = Arc::clone(&self.sync_status);
        let app_handle_clone = self.app_handle();
        let temp_job_id = format!("sync_{}", Uuid::new_v4().simple());
        let progress_job_id = temp_job_id.clone();

        let forwarder = tokio::spawn(async move {
            while let Some(prog) = rx.recv().await {
                let total = prog.total.max(1);
                let pct = ((prog.current.min(total) * 100) / total) as u32;
                let degraded_hint = prog.message.contains("降级") || prog.message.contains("P05");
                let degraded = {
                    let mut st = sync_status_clone
                        .lock()
                        .unwrap_or_else(|p| p.into_inner());
                    st.sync_stage = Some(prog.stage.clone());
                    st.sync_progress_pct = Some(pct);
                    if degraded_hint {
                        st.jev_degraded = true;
                    }
                    st.jev_degraded
                };
                if let Some(ref app) = app_handle_clone {
                    let _ = app.emit(
                        "sync_progress",
                        crate::commands::SyncProgressEvent {
                            job_id: progress_job_id.clone(),
                            stage: prog.stage,
                            detail: prog.message,
                            completed: prog.current as u32,
                            total: prog.total as u32,
                            jev_degraded: degraded,
                        },
                    );
                }
            }
        });

        let svc = self.daily_sync_service();
        let result = svc
            .run_daily_sync_with_options(trigger, options, Some(tx))
            .await;
        let _ = forwarder.await;

        match result {
            Ok(stats) => {
                let now = Utc::now().to_rfc3339();
                {
                    let mut st = self
                        .sync_status
                        .lock()
                        .unwrap_or_else(|p| p.into_inner());
                    st.syncing = false;
                    st.sync_stage = None;
                    st.sync_progress_pct = None;
                    st.jev_degraded = stats.jev_degraded;
                    st.last_sync_at = Some(now);
                }
                if let Some(app) = self.app_handle() {
                    let _ = app.emit(
                        "sync_progress",
                        crate::commands::SyncProgressEvent {
                            job_id: stats.job_id.clone(),
                            stage: "同步完成".to_owned(),
                            detail: format!("入流 {} 条内容", stats.jev_passed),
                            completed: 1,
                            total: 1,
                            jev_degraded: stats.jev_degraded,
                        },
                    );
                }
                if stats.bookmarks_fetched > 0 {
                    self.enqueue_interest_generation_background(InterestGenTrigger {
                        reason: format!("每日同步新增 {} 条社媒收藏", stats.bookmarks_fetched),
                        corpus_dirs: Vec::new(),
                        include_bookmarks: false,
                        bookmark_platforms: Vec::new(),
                        max_bookmarks_per_platform: MAX_BOOKMARKS_HARD_CAP,
                        resume_incomplete: false,
                        auto_chain_collection: false,
                        skip_wiki_seed: false,
                    });
                }
                Ok(stats)
            }
            Err(err) => {
                {
                    let mut st = self
                        .sync_status
                        .lock()
                        .unwrap_or_else(|p| p.into_inner());
                    st.syncing = false;
                    st.sync_stage = None;
                    st.sync_progress_pct = None;
                }
                let msg = err.to_string();
                if let Some(app) = self.app_handle() {
                    let _ = app.emit(
                        "job_error",
                        crate::commands::JobErrorEvent {
                            job_id: temp_job_id,
                            job_kind: crate::commands::JobKind::DailySync,
                            message: msg.clone(),
                            recoverable: true,
                        },
                    );
                }
                Err(msg)
            }
        }
    }

    /// Atomically mutates, normalizes, and persists `ui_prefs.json` while holding the mutex,
    /// writing to disk only when `f` returns `true`.
    pub fn update_ui_prefs_if(
        &self,
        f: impl FnOnce(&mut UiPrefs) -> bool,
    ) -> Result<Option<UiPrefs>, StateError> {
        let mut guard = self
            .ui_prefs
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let mut next = guard.clone();
        if !f(&mut next) {
            return Ok(None);
        }
        next.normalize();
        let encoded = serde_json::to_string_pretty(&next)?;
        write_file_atomic(&self.paths().config_dir().join("ui_prefs.json"), &encoded)?;
        *guard = next.clone();
        Ok(Some(next))
    }

    /// Atomically mutates, normalizes, and persists `ui_prefs.json` while holding the mutex.
    pub fn update_ui_prefs(
        &self,
        f: impl FnOnce(&mut UiPrefs),
    ) -> Result<UiPrefs, StateError> {
        self.update_ui_prefs_if(|prefs| {
            f(prefs);
            true
        })
        .map(|opt| opt.expect("closure always returns true"))
    }

    pub fn save_ui_prefs(&self, prefs: &UiPrefs) -> Result<(), StateError> {
        let candidate = prefs.clone();
        self.update_ui_prefs(|cur| *cur = candidate).map(|_| ())
    }

    pub fn record_pi_session(&self, rec: PiSessionRecord) {
        let mut guard = self
            .pi_sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        guard.insert(rec.session_id.clone(), rec);
        let list: Vec<PiSessionRecord> = guard.values().cloned().collect();
        if let Ok(encoded) = serde_json::to_string_pretty(&list) {
            let _ = write_file_atomic(&self.paths().sessions_dir().join("index.json"), &encoded);
        }
    }

    pub fn save_studio_pptx_meta(&self, project_id: &str, meta: StudioPptxMeta) {
        {
            let mut guard = self
                .studio_pptx_meta
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            guard.insert(project_id.to_owned(), meta.clone());
        }
        let dir = self.paths().exports_dir().join(format!("studio-{project_id}"));
        let _ = fs::create_dir_all(&dir);
        if let Ok(encoded) = serde_json::to_string_pretty(&meta) {
            let _ = write_file_atomic(&dir.join("meta.json"), &encoded);
        }
    }
}

impl Drop for AppState {
    fn drop(&mut self) {
        self.local_probe_stop.store(true, Ordering::SeqCst);
        self.local_model_health.unhealthy_notify().notify_waiters();
        self.local_probe_stop_notify.notify_waiters();
    }
}

fn sync_active_pi_models_json(
    paths: &AppPaths,
    settings: &Settings,
    health: &LocalModelHealthRegistry,
) -> Result<(), StateError> {
    if settings.has_local_llm() && health.llm.is_available() {
        let model_id = ensure_openrouter_floor_model(
            &settings.local_llm_base_url,
            &settings.local_llm_model,
        );
        sync_pi_models_json(
            &paths.pi_agent_dir(),
            &settings.local_llm_base_url,
            &model_id,
        )?;
    } else {
        sync_pi_models_json(
            &paths.pi_agent_dir(),
            &settings.llm_base_url,
            &settings.llm_model,
        )?;
    }
    Ok(())
}

fn build_llm_client(
    settings: &Settings,
    secrets: &SecretStore,
    health: &LocalModelHealthRegistry,
) -> Result<LlmClient, StateError> {
    let api_key = secrets.get_openrouter_token().unwrap_or_default();
    let client = LlmClient::new(
        settings.llm_base_url.clone(),
        api_key,
        settings.llm_model.clone(),
    )?;
    if settings.has_local_llm() {
        let local_key = secrets.get_local_llm_api_key().unwrap_or_default();
        return Ok(client.with_local_primary(
            &settings.local_llm_base_url,
            local_key,
            &settings.local_llm_model,
            health.llm.clone(),
        )?);
    }
    Ok(client)
}

fn build_translate_llm_client(
    settings: &Settings,
    secrets: &SecretStore,
    health: &LocalModelHealthRegistry,
) -> Result<LlmClient, StateError> {
    let (api_key, _dedicated) = resolve_translate_api_key(settings, secrets)?;
    let client = LlmClient::new(
        settings.translate_base_url.clone(),
        api_key.unwrap_or_default(),
        settings.translate_model.clone(),
    )?;
    if settings.has_local_translate() {
        let (local_key, _dedicated) = resolve_local_translate_api_key(settings, secrets)?;
        return Ok(client.with_local_primary(
            &settings.local_translate_base_url,
            local_key.unwrap_or_default(),
            &settings.local_translate_model,
            health.translate.clone(),
        )?);
    }
    Ok(client)
}

fn build_asr_config(
    settings: &Settings,
    secrets: &SecretStore,
) -> Result<Option<OpenRouterAsrConfig>, StateError> {
    let (api_key, _dedicated) = resolve_asr_api_key(settings, secrets)?;
    Ok(Some(OpenRouterAsrConfig {
        base_url: settings.asr_base_url.clone(),
        model: ensure_openrouter_floor_asr_model(&settings.asr_base_url, &settings.asr_model),
        api_key,
    }))
}

fn build_local_asr_config(
    settings: &Settings,
    secrets: &SecretStore,
    slot: &LocalHealthSlot,
    app_handle: &Arc<Mutex<Option<AppHandle>>>,
) -> Result<Option<LocalAsrFallbackConfig>, StateError> {
    if !settings.has_local_asr() {
        return Ok(None);
    }
    let (api_key, _dedicated) = resolve_local_asr_api_key(settings, secrets)?;
    let (available, last_error, notify) = slot.raw_parts();
    let app_handle = Arc::clone(app_handle);
    let on_unavailable: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        notify.notify_one();
        if let Some(app) = app_handle
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
        {
            let _ = app.emit("local_model_health_changed", ());
        }
    });
    Ok(Some(LocalAsrFallbackConfig {
        base_url: settings.local_asr_base_url.clone(),
        model: settings.local_asr_model.clone(),
        api_key,
        available,
        last_error,
        on_unavailable: Some(on_unavailable),
    }))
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

fn build_jev_client(
    settings: &Settings,
    secrets: &SecretStore,
    health: &LocalModelHealthRegistry,
) -> Result<JevClient, StateError> {
    let api_key = match &settings.jev_mode {
        JevMode::LocalCpu { .. } => None,
        JevMode::OpenRouterDecisions { .. } => secrets.get_jev_api_key(),
        JevMode::TypeSafeDirect { .. } => secrets.get_typesafe_api_key(),
    };
    let client = JevClient::new(settings.jev_mode.clone(), api_key)?;
    if settings.has_local_jev()
        && let Some(local_mode) = settings.local_jev_mode.clone()
    {
        let local_key = match &local_mode {
            JevMode::LocalCpu { .. } => None,
            JevMode::OpenRouterDecisions { .. } | JevMode::TypeSafeDirect { .. } => {
                secrets.get_local_jev_api_key()
            }
        };
        return Ok(client.with_local_primary(local_mode, local_key, health.jev.clone())?);
    }
    Ok(client)
}

fn has_unhealthy_configured_local_models(
    paths: &Arc<RwLock<AppPaths>>,
    health: &LocalModelHealthRegistry,
) -> bool {
    let current_paths = paths
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    let Ok(settings) = load_settings(&current_paths) else {
        return false;
    };
    (settings.has_local_llm() && !health.llm.is_available())
        || (settings.has_local_translate() && !health.translate.is_available())
        || (settings.has_local_asr() && !health.asr.is_available())
        || (settings.has_local_jev() && !health.jev.is_available())
}

fn spawn_local_model_probe_thread(
    paths: Arc<RwLock<AppPaths>>,
    secrets: Arc<RwLock<SecretStore>>,
    resource_dir: Option<PathBuf>,
    health: LocalModelHealthRegistry,
    stop: Arc<AtomicBool>,
    stop_notify: Arc<Notify>,
) {
    let spawn_res = std::thread::Builder::new()
        .name("ideadig-local-model-probe".to_owned())
        .spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                warn!("failed to build Tokio runtime for local model probe thread");
                return;
            };
            rt.block_on(async move {
                let unhealthy_notify = health.unhealthy_notify();
                loop {
                    if stop.load(Ordering::SeqCst) {
                        break;
                    }
                    let notified = unhealthy_notify.notified();
                    tokio::pin!(notified);
                    notified.as_mut().enable();
                    if !has_unhealthy_configured_local_models(&paths, &health) {
                        tokio::select! {
                            _ = &mut notified => {}
                            _ = stop_notify.notified() => break,
                        }
                        continue;
                    }
                    tokio::select! {
                        _ = tokio::time::sleep(LOCAL_MODEL_PROBE_INTERVAL) => {}
                        _ = stop_notify.notified() => break,
                    }
                    if stop.load(Ordering::SeqCst) {
                        break;
                    }
                    let _ = probe_unhealthy_local_models_once_with(
                        &paths,
                        &secrets,
                        resource_dir.as_deref(),
                        &health,
                    )
                    .await;
                }
            });
        });
    if let Err(err) = spawn_res {
        warn!("failed to spawn local model probe thread: {err}");
    }
}

async fn probe_unhealthy_local_models_once_with(
    paths: &Arc<RwLock<AppPaths>>,
    secrets: &Arc<RwLock<SecretStore>>,
    resource_dir: Option<&std::path::Path>,
    health: &LocalModelHealthRegistry,
) -> usize {
    let current_paths = paths
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    let current_secrets = secrets
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    let Ok(settings) = load_settings(&current_paths) else {
        return 0;
    };

    let mut recovered = 0usize;

    if settings.has_local_llm() && !health.llm.is_available() {
        let key = current_secrets.get_local_llm_api_key().unwrap_or_default();
        if let Ok(client) = LlmClient::with_timeout(
            settings.local_llm_base_url.clone(),
            key,
            settings.local_llm_model.clone(),
            Duration::from_secs(15),
        ) {
            let client = client.without_total_failure_reporting();
            match client
                .chat_text("Reply with a single word OK.", "Ping")
                .await
            {
                Ok(_) => {
                    info!(model = %settings.local_llm_model, "local LLM recovered and rejoined service");
                    health.llm.mark_available();
                    recovered += 1;
                }
                Err(err) => {
                    warn!(model = %settings.local_llm_model, "local LLM probe still failing: {err}");
                }
            }
        }
    }

    if settings.has_local_translate() && !health.translate.is_available() {
        let key = resolve_local_translate_api_key(&settings, &current_secrets)
            .ok()
            .and_then(|(k, _)| k)
            .unwrap_or_default();
        if let Ok(client) = LlmClient::with_timeout(
            settings.local_translate_base_url.clone(),
            key,
            settings.local_translate_model.clone(),
            Duration::from_secs(15),
        ) {
            let client = client.without_total_failure_reporting();
            let res = if is_dedicated_mt_model(&settings.local_translate_model) {
                let msgs = [ChatMessage::user(p19_hy_mt_translate_en_zh_user("Hello"))];
                client.chat_messages(&msgs).await
            } else {
                client
                    .chat_text("Reply with a single word OK.", "Ping")
                    .await
            };
            match res {
                Ok(_) => {
                    info!(model = %settings.local_translate_model, "local translate model recovered and rejoined service");
                    health.translate.mark_available();
                    recovered += 1;
                }
                Err(err) => {
                    warn!(model = %settings.local_translate_model, "local translate probe still failing: {err}");
                }
            }
        }
    }

    if settings.has_local_asr() && !health.asr.is_available() {
        let key = resolve_local_asr_api_key(&settings, &current_secrets)
            .ok()
            .and_then(|(k, _)| k);
        let base = settings.local_asr_base_url.trim().trim_end_matches('/');
        let root = base.strip_suffix("/audio/transcriptions").unwrap_or(base);
        let probe_url = format!("{root}/models");
        let mut builder = reqwest::Client::builder().timeout(Duration::from_secs(10));
        if is_loopback_url(&probe_url) {
            builder = builder.no_proxy();
        }
        if let Ok(http) = builder.build() {
            let mut req = http.get(&probe_url);
            if let Some(api_key) = key.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                req = req.bearer_auth(api_key);
            }
            match req.send().await {
                Ok(resp) if resp.status().is_success() => {
                    info!(model = %settings.local_asr_model, "local ASR recovered and rejoined service");
                    health.asr.mark_available();
                    recovered += 1;
                }
                Ok(resp) => {
                    warn!(status = resp.status().as_u16(), "local ASR probe returned non-2xx");
                }
                Err(err) => {
                    warn!("local ASR probe still failing: {err}");
                }
            }
        }
    }

    if settings.has_local_jev()
        && !health.jev.is_available()
        && let Some(local_mode) = settings.local_jev_mode.clone()
    {
        match local_mode {
            JevMode::LocalCpu { .. } => {
                let res_dir = resource_dir.map(PathBuf::from);
                let data_dir = current_paths.root.clone();
                let probe_res = tokio::task::spawn_blocking(move || {
                    let embedder =
                        LocalEmbedder::load_bundled(res_dir.as_deref(), Some(data_dir.as_path()))?;
                    let _ = embedder.probe();
                    Ok::<(), ideadig_core::CoreError>(())
                })
                .await;
                if matches!(probe_res, Ok(Ok(()))) {
                    info!("local CPU JEV recovered and rejoined service");
                    health.jev.mark_available();
                    recovered += 1;
                }
            }
            JevMode::OpenRouterDecisions { .. } | JevMode::TypeSafeDirect { .. } => {
                let key = current_secrets.get_local_jev_api_key();
                if let Ok(jev) = JevClient::new(local_mode, key) {
                    let probe = JevInput {
                        item_id: "probe_1".to_owned(),
                        platform: "rss".to_owned(),
                        author: Some("probe".to_owned()),
                        title: "Local-first AI knowledge management systems".to_owned(),
                        content: "A concise technical note on local-first SQLite and Markdown knowledge bases."
                            .to_owned(),
                        user_criteria: vec!["Prefer concise engineering notes".to_owned()],
                        nodes: vec![JevNodeSpec {
                            id: "node_probe".to_owned(),
                            name: "AI Tools".to_owned(),
                            description: "Local AI tools".to_owned(),
                        }],
                    };
                    match jev.evaluate(&probe, None).await {
                        Ok(eval) if !eval.degraded => {
                            info!("local JEV recovered and rejoined service");
                            health.jev.mark_available();
                            recovered += 1;
                        }
                        Ok(_) => {
                            warn!("local JEV probe still degraded");
                        }
                        Err(err) => {
                            warn!("local JEV probe still failing: {err}");
                        }
                    }
                }
            }
        }
    }

    recovered
}

fn is_loopback_url(raw: &str) -> bool {
    url::Url::parse(raw.trim())
        .ok()
        .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
        .is_some_and(|host| matches!(host.as_str(), "127.0.0.1" | "localhost" | "::1" | "[::1]"))
}

fn build_approval_callback(
    pending: Arc<Mutex<HashMap<String, oneshot::Sender<bool>>>>,
    app_handle: Arc<Mutex<Option<AppHandle>>>,
) -> ApprovalCallback {
    Arc::new(move |prompt: ApprovalPrompt| {
        let pending = Arc::clone(&pending);
        let app_handle = Arc::clone(&app_handle);
        Box::pin(async move {
            let maybe_app = app_handle
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone();
            let Some(app) = maybe_app else {
                // Headless / test mode with no UI attached: fail-closed.
                return false;
            };

            let request_id = format!("appr_{}", Uuid::new_v4().simple());
            let (tx, rx) = oneshot::channel();
            {
                let mut guard = pending.lock().unwrap_or_else(|p| p.into_inner());
                guard.insert(request_id.clone(), tx);
            }

            let _ = app.emit(
                "pi_approval_request",
                crate::commands::PiApprovalRequestEvent {
                    request_id: request_id.clone(),
                    session_id: String::new(),
                    tool_name: prompt.tool_name,
                    args_preview: prompt.args_preview,
                    reason: "非白名单工具请求执行权限，请确认是否放行。".to_owned(),
                },
            );

            match tokio::time::timeout(APPROVAL_TIMEOUT, rx).await {
                Ok(Ok(approved)) => approved,
                _ => {
                    let mut guard = pending.lock().unwrap_or_else(|p| p.into_inner());
                    guard.remove(&request_id);
                    false
                }
            }
        })
    })
}

fn load_ui_prefs(paths: &AppPaths) -> UiPrefs {
    let path = paths.config_dir().join("ui_prefs.json");
    let mut prefs = fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<UiPrefs>(&raw).ok())
        .unwrap_or_default();
    prefs.normalize();
    prefs
}

fn load_pi_sessions(paths: &AppPaths) -> HashMap<String, PiSessionRecord> {
    let path = paths.sessions_dir().join("index.json");
    let Ok(raw) = fs::read_to_string(path) else {
        return HashMap::new();
    };
    let Ok(list) = serde_json::from_str::<Vec<PiSessionRecord>>(&raw) else {
        return HashMap::new();
    };
    list.into_iter()
        .map(|rec| (rec.session_id.clone(), rec))
        .collect()
}

fn load_all_studio_pptx_meta(paths: &AppPaths) -> HashMap<String, StudioPptxMeta> {
    let mut map = HashMap::new();
    let Ok(entries) = fs::read_dir(paths.exports_dir()) else {
        return map;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if let Some(project_id) = name_str.strip_prefix("studio-") {
            let meta_path = entry.path().join("meta.json");
            if let Ok(raw) = fs::read_to_string(meta_path)
                && let Ok(meta) = serde_json::from_str::<StudioPptxMeta>(&raw)
            {
                map.insert(project_id.to_owned(), meta);
            }
        }
    }
    map
}

async fn run_interest_generation_loop(
    state: Arc<AppState>,
    mut current_req: InterestGenTrigger,
    mut current_waiters: Vec<oneshot::Sender<Result<ColdStartResult, String>>>,
    mut cancel_rx: watch::Receiver<bool>,
) {
    let mut cancel_guard = Some(CancelSlotGuard {
        slot: Arc::clone(&state.cold_start_cancel),
    });
    let mut pending_auto_chain = false;
    loop {
        let was_ready = state.has_interests_ready();
        let _ = state.db().set_interest_inputs_dirty(false);
        pending_auto_chain |= current_req.auto_chain_collection;

        let settings = load_settings(&state.paths()).unwrap_or_default();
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

        let svc = state.cold_start_service();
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
        let state_prog = Arc::clone(&state);
        let prog_forwarder = tokio::spawn(async move {
            while let Some(prog) = prog_rx.recv().await {
                let queued_count = {
                    let mut q = state_prog
                        .interest_queue
                        .lock()
                        .unwrap_or_else(|p| p.into_inner());
                    q.stage = Some(prog.message.clone());
                    q.queued_count
                };
                state_prog.emit_interest_event(crate::commands::InterestGenerationEvent {
                    kind: crate::commands::InterestGenerationEventKind::Progress,
                    stage: prog.stage,
                    detail: prog.message,
                    completed: prog.current as u32,
                    total: prog.total as u32,
                    queued_count,
                    directions_count: 0,
                    nodes_count: 0,
                    interests_ready: state_prog.has_interests_ready(),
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
        if let Some(bm_summary) = bm_report_slot.lock().unwrap_or_else(|p| p.into_inner()).take() {
            let notify_auto = current_req.auto_chain_collection;
            if bm_summary.bridge_connected {
                state.mark_chrome_bridge_connected();
                state.set_chrome_unauthenticated_platforms_for_scope(
                    &bookmark_platforms_used,
                    &bm_summary.unauthenticated_platforms,
                    notify_auto,
                );
            } else if notify_auto {
                state.record_chrome_bridge_offline_skip("首次关注点破冰（社媒收藏）");
            }
        }
        if let Some(err) = take_total_llm_failure() {
            notify_os::notify_anomaly(
                state.app_handle().as_ref(),
                "model_all_down",
                "模型服务不可用",
                &err,
            );
        }

        let Some(run_result) = maybe_run_result else {
            drop(cancel_guard.take());
            let _ = state.db().set_interest_inputs_dirty(true);
            let _ = state
                .db()
                .cancel_running_job_runs_by_kind("cold_start", "用户手动中断");
            let queued_waiters = {
                let mut q = state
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
            state.emit_interest_event(crate::commands::InterestGenerationEvent {
                kind: crate::commands::InterestGenerationEventKind::Cancelled,
                stage: "cancelled".to_owned(),
                detail: cancel_msg,
                completed: 0,
                total: 1,
                queued_count: 0,
                directions_count: 0,
                nodes_count: 0,
                interests_ready: state.has_interests_ready(),
                error: None,
            });
            break;
        };

        if let Ok(ref res) = run_result
            && res.wiki_commits > 0
            && let Some(app) = state.app_handle()
        {
            let _ = app.emit(
                "wiki_evolved",
                crate::commands::WikiEvolvedEvent {
                    commit_oid: res.job_id.clone(),
                    summary: format!("冷启动/关注点更新演化 {} 篇 Wiki", res.wiki_commits),
                    touched_pages: Vec::new(),
                    trigger_kind: "cold_start".to_owned(),
                },
            );
        }

        let next_batch = {
            let mut q = state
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
            state.emit_interest_event(crate::commands::InterestGenerationEvent {
                kind: crate::commands::InterestGenerationEventKind::Started,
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
                interests_ready: state.has_interests_ready(),
                error: None,
            });
            current_req = next_req;
            current_waiters = next_waiters;
            continue;
        }

        match run_result {
            Ok(res) => {
                let ready = state.has_interests_ready();
                let detail = if ready {
                    if pending_auto_chain {
                        format!(
                            "关注点已生成就绪（{} 个方向 / {} 个关注点），正在自动拉起首轮 RSS 与主动搜索采集",
                            res.directions_count, res.interest_nodes_count
                        )
                    } else {
                        format!(
                            "关注点已生成就绪（{} 个方向 / {} 个关注点），可点击「立即同步」开始抓取或等待定时任务触发",
                            res.directions_count, res.interest_nodes_count
                        )
                    }
                } else {
                    "关注点生成已完成，但尚未产出有效关注点，请补充更多个人文档或社媒收藏后重试"
                        .to_owned()
                };
                state.emit_interest_event(crate::commands::InterestGenerationEvent {
                    kind: crate::commands::InterestGenerationEventKind::Completed,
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
                    let _ = state.start_rss_sync_background(SyncTrigger::Scheduled, false);
                    let _ = state.start_active_search_background(SyncTrigger::Scheduled, None);
                }
            }
            Err(msg) => {
                if was_ready {
                    let _ = state.db().set_interest_inputs_dirty(true);
                }
                notify_os::notify_anomaly(
                    state.app_handle().as_ref(),
                    "track_failed:cold_start",
                    "关注点生成失败",
                    &msg,
                );
                state.emit_interest_event(crate::commands::InterestGenerationEvent {
                    kind: crate::commands::InterestGenerationEventKind::Failed,
                    stage: "interest_gen".to_owned(),
                    detail: msg.clone(),
                    completed: 0,
                    total: 1,
                    queued_count: 0,
                    directions_count: 0,
                    nodes_count: 0,
                    interests_ready: state.has_interests_ready(),
                    error: Some(msg.clone()),
                });
                if let Some(app) = state.app_handle() {
                    let _ = app.emit(
                        "job_error",
                        crate::commands::JobErrorEvent {
                            job_id: format!("cold_{}", Uuid::new_v4().simple()),
                            job_kind: crate::commands::JobKind::ColdStart,
                            message: msg,
                            recoverable: true,
                        },
                    );
                }
            }
        }
        break;
    }
}

fn normalize_social_alert_platform(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    if lower == "x" {
        "twitter".to_owned()
    } else {
        lower
    }
}

fn dir_contains_supported_doc(dir: &std::path::Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_dir() {
            if dir_contains_supported_doc(&path) {
                return true;
            }
        } else if ft.is_file()
            && let Some(ext) = path.extension().and_then(|e| e.to_str())
            && matches!(
                ext.to_ascii_lowercase().as_str(),
                "md" | "markdown" | "txt" | "docx" | "pdf" | "html" | "htm"
            )
        {
            return true;
        }
    }
    false
}

fn has_supported_corpus_doc(dirs: &[PathBuf]) -> bool {
    dirs.iter().any(|d| d.is_dir() && dir_contains_supported_doc(d))
}

fn same_origin(a: &str, b: &str) -> bool {
    match (url::Url::parse(a.trim()), url::Url::parse(b.trim())) {
        (Ok(ua), Ok(ub)) => {
            ua.host_str().is_some()
                && ua.scheme() == ub.scheme()
                && ua.host_str() == ub.host_str()
                && ua.port_or_known_default() == ub.port_or_known_default()
        }
        _ => a.trim().eq_ignore_ascii_case(b.trim()),
    }
}
