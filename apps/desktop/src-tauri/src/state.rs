//! Central application state managing core stores, connectors, Pi Agent host,
//! approval channels, background scheduler, and filesystem watcher.

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use chrono::{DateTime, Utc};
use free_llm::providers::{ProviderTier, builtin_providers};
use free_llm::{FreeLlmClient, FreeLlmConfig};
use free_translate::{
    FreeTranslator, Tier1Config, Tier1Mode, Tier2Config, Tier3Config, WaterfallConfig,
};
use ideadig_agent::{
    ApprovalCallback, ApprovalPrompt, LOCAL_PROVIDER_ID, OPENAI_COMPLETIONS_API,
    OPENROUTER_PROVIDER_ID, PiAgentHost, PiProviderConfig, PiStaticProviderEntry,
    free_provider_id, sync_pi_models_manifest,
};
use ideadig_connectors::{
    LocalAsrFallbackConfig, OpenRouterAsrConfig, RssConnector, SocialConnector,
};
use ideadig_core::config::{
    ensure_openrouter_floor_asr_model, ensure_openrouter_floor_model, is_openrouter_origin,
    resolve_asr_api_key, resolve_local_asr_api_key,
};
use ideadig_core::{
    AppPaths, ColdStartResult, ColdStartService, ContentProfileCatalog, ContentTranslator,
    CorpusDocRow, DailySyncService, Database, DocStudioService, FeedPoolAndFeedback,
    FeedbackService, InterestDomain, InterestsConfig, LlmClient, LlmPriority, LocalHealthSlot,
    LocalInterestModel, LocalModelHealthRegistry, NO_INTERESTS_ERROR, OrchestratorSnapshot,
    ProfileConfig, RecommenderPipeline, SecretStore, Settings, SyncProgress, SyncTrigger,
    WikiEvolveJob, WikiSourcePayload, WikiStore, WikiTriggerKind, WikiUpdater,
    ensure_default_configs, is_loopback_url, load_interests, load_settings, save_interests,
    save_profile, with_llm_priority, write_file_atomic,
};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter};
use thiserror::Error;
use tokio::sync::{Notify, mpsc, oneshot};
use tracing::{info, warn};
use uuid::Uuid;

use crate::backend_impl::CoreToolBackend;
use crate::host_event::{
    HostEvent, HostEventMessage, HostJobKind, InterestGenerationPayload, SyncTrack,
    TauriHostEventAdapter,
};
use crate::task_coordinator::{
    ChromeDisconnectGate, CoordinatorServices, CoordinatorTaskKind, LlmUsableCheck,
    TaskCoordinator,
};
use crate::watcher::{CorpusWatcherHandle, start_corpus_watcher};

pub use crate::task_coordinator::{
    AtomicFlagGuard, ChromeAlertState, InterestGenRuntimeState, InterestGenTrigger,
    SyncRuntimeState, SyncStatusResetGuard,
};

const APPROVAL_TIMEOUT: Duration = Duration::from_secs(300);
pub const LOCAL_MODEL_PROBE_INTERVAL: Duration = Duration::from_secs(300);
const LOCAL_MODEL_PROBE_BACKOFF_SECS: &[u64] = &[15, 30, 60, 120, 300];

/// Compat shim removed in Wave 6 Ticket 10.
#[derive(Debug, Error)]
pub enum StateError {
    #[error("core error: {0}")]
    Core(#[from] ideadig_core::CoreError),
    #[error("connector error: {0}")]
    Connector(#[from] ideadig_connectors::ConnectorError),
    #[error("agent error: {0}")]
    Agent(#[from] ideadig_agent::AgentError),
    #[error("free llm error: {0}")]
    FreeLlm(#[from] free_llm::FreeLlmError),
    #[error("free translate error: {0}")]
    FreeTranslate(#[from] free_translate::TranslateError),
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
    #[serde(default = "default_locale_pref")]
    pub locale: String,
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

fn default_locale_pref() -> String {
    "auto".to_owned()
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
        self.locale = crate::i18n::LocaleMode::from_preference(&self.locale).preference();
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
            locale: default_locale_pref(),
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

/// Shared Tauri managed state owning all IdeaDig services and delegating background
/// multi-track orchestration to [`TaskCoordinator`].
pub struct AppState {
    paths: Arc<RwLock<AppPaths>>,
    pub resource_dir: Option<PathBuf>,
    secrets: Arc<RwLock<SecretStore>>,
    db: RwLock<Arc<Database>>,
    wiki_store: RwLock<Arc<WikiStore>>,
    social: RwLock<Arc<SocialConnector>>,
    pub rss: RssConnector,
    free_llm: Arc<FreeLlmClient>,
    free_translator: Arc<FreeTranslator>,
    synced_free_models: Mutex<HashMap<String, Vec<String>>>,
    free_service_health_cache: Mutex<crate::commands::FreeServiceHealthSummary>,
    wiki_updater: RwLock<WikiUpdater>,
    feedback: RwLock<FeedbackService>,
    doc_studio: RwLock<DocStudioService>,
    pub local_model_health: LocalModelHealthRegistry,
    local_probe_stop: Arc<AtomicBool>,
    local_probe_stop_notify: Arc<Notify>,
    pub tool_backend: Arc<CoreToolBackend>,
    pub pi_host: Arc<PiAgentHost>,
    pub pending_approvals: Arc<Mutex<HashMap<String, oneshot::Sender<bool>>>>,
    host_event: Arc<TauriHostEventAdapter>,
    coordinator: Arc<TaskCoordinator>,
    // Compat aliases pointing directly to TaskCoordinator status handles until Wave 6 Ticket 10.
    pub sync_status: Arc<Mutex<SyncRuntimeState>>,
    pub active_search_status: Arc<Mutex<SyncRuntimeState>>,
    pub bookmark_sync_status: Arc<Mutex<SyncRuntimeState>>,
    pub pi_sessions: Arc<Mutex<HashMap<String, PiSessionRecord>>>,
    pub studio_pptx_meta: Arc<Mutex<HashMap<String, StudioPptxMeta>>>,
    pub ui_prefs: Arc<Mutex<UiPrefs>>,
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
        let host_event = Arc::new(TauriHostEventAdapter::default());
        {
            let he = Arc::clone(&host_event);
            local_model_health.set_on_change(Some(Arc::new(move || {
                he.emit(HostEventMessage::LocalModelHealthChanged);
            })));
        }

        let settings = load_settings(&paths)?;
        social.set_diting_auto_update(settings.diting_auto_update);
        let synced_free_models = Mutex::new(HashMap::new());
        sync_active_pi_models_manifest(&paths, &settings, &secrets, &synced_free_models)?;

        let free_llm = Arc::new(
            FreeLlmClient::builder()
                .config(build_free_llm_config(&paths, &settings))
                .build()?,
        );
        {
            let _enter = tokio_handle.enter();
            free_llm.start_background_discovery();
        }
        let free_translator = Arc::new(
            FreeTranslator::builder()
                .config(build_waterfall_config(&paths, &settings, &secrets))
                .free_llm(Arc::clone(&free_llm))
                .build()?,
        );

        let llm = build_llm_client(
            &settings,
            &secrets,
            &local_model_health,
            Arc::clone(&free_llm),
        )?;
        social.set_asr_config(build_asr_config(&settings, &secrets)?);
        social.set_local_asr_config(build_local_asr_config(
            &settings,
            &secrets,
            &local_model_health.asr,
            &(Arc::clone(&host_event) as Arc<dyn HostEvent>),
        )?);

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
        let interest_model = Arc::new(LocalInterestModel::load_bundled(
            &db,
            resource_dir.as_deref(),
            Some(&paths.root),
        )?);
        let profile_catalog = Arc::new(ContentProfileCatalog::load(
            paths.clone(),
            resource_dir.clone(),
        )?);
        let coord_services = build_coordinator_services(
            paths.clone(),
            resource_dir.clone(),
            Arc::clone(&db),
            Arc::clone(&wiki_store),
            Arc::clone(&social),
            rss.clone(),
            llm.clone(),
            Arc::clone(&free_translator),
            wiki_updater.clone(),
            feedback.clone(),
            interest_model,
            profile_catalog,
            &settings,
        )?;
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
            host_event.handle_slot(),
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

        let loaded_ui_prefs = load_ui_prefs(&paths);
        crate::i18n::apply_locale_mode(crate::i18n::LocaleMode::from_preference(
            &loaded_ui_prefs.locale,
        ));
        let ui_prefs = Arc::new(Mutex::new(loaded_ui_prefs));
        let pi_sessions = load_pi_sessions(&paths);
        let studio_pptx_meta = load_all_studio_pptx_meta(&paths);

        let paths_arc = Arc::new(RwLock::new(paths));
        let secrets_arc = Arc::new(RwLock::new(secrets));

        let ui_prefs_for_gate = Arc::clone(&ui_prefs);
        let chrome_gate: ChromeDisconnectGate = Arc::new(move |today| {
            ui_prefs_for_gate
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .last_chrome_disconnect_prompt_date
                .as_deref()
                != Some(today)
        });
        let paths_for_llm = Arc::clone(&paths_arc);
        let secrets_for_llm = Arc::clone(&secrets_arc);
        let health_for_llm = local_model_health.clone();
        let free_llm_for_check = Arc::clone(&free_llm);
        let llm_usable_check: LlmUsableCheck = Arc::new(move || {
            let p = paths_for_llm.read().unwrap_or_else(|e| e.into_inner()).clone();
            let s = secrets_for_llm.read().unwrap_or_else(|e| e.into_inner()).clone();
            load_settings(&p)
                .ok()
                .and_then(|cfg| {
                    build_llm_client(&cfg, &s, &health_for_llm, Arc::clone(&free_llm_for_check))
                        .ok()
                })
                .map(|c| c.is_usable())
                .unwrap_or(false)
        });

        let coordinator = Arc::new(
            TaskCoordinator::new(
                coord_services,
                Arc::clone(&host_event) as Arc<dyn HostEvent>,
            )
            .with_chrome_disconnect_gate(chrome_gate)
            .with_llm_usable_check(llm_usable_check),
        );
        let sync_status = coordinator.rss_status_handle();
        let active_search_status = coordinator.active_search_status_handle();
        let bookmark_sync_status = coordinator.bookmark_sync_status_handle();

        let local_probe_stop = Arc::new(AtomicBool::new(false));
        let local_probe_stop_notify = Arc::new(Notify::new());
        spawn_local_model_probe_thread(
            Arc::clone(&paths_arc),
            Arc::clone(&secrets_arc),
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
            free_llm,
            free_translator,
            synced_free_models,
            free_service_health_cache: Mutex::new(crate::commands::FreeServiceHealthSummary::default()),
            wiki_updater: RwLock::new(wiki_updater),
            feedback: RwLock::new(feedback),
            doc_studio: RwLock::new(doc_studio),
            local_model_health,
            local_probe_stop,
            local_probe_stop_notify,
            tool_backend,
            pi_host,
            pending_approvals,
            host_event,
            coordinator,
            sync_status,
            active_search_status,
            bookmark_sync_status,
            pi_sessions: Arc::new(Mutex::new(pi_sessions)),
            studio_pptx_meta: Arc::new(Mutex::new(studio_pptx_meta)),
            ui_prefs,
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

    pub fn free_llm(&self) -> Arc<FreeLlmClient> {
        Arc::clone(&self.free_llm)
    }

    pub fn free_translator(&self) -> Arc<FreeTranslator> {
        Arc::clone(&self.free_translator)
    }

    pub fn content_translator(&self) -> Result<ContentTranslator, StateError> {
        let paths = self.paths();
        let secrets = self.secrets();
        let settings = load_settings(&paths)?;
        let primary_only = build_llm_client(
            &settings,
            &secrets,
            &self.local_model_health,
            Arc::clone(&self.free_llm),
        )?
        .without_free_fallback();
        Ok(ContentTranslator::with_free_translator(
            Arc::clone(&self.free_translator),
            primary_only,
        ))
    }

    pub fn flush_degraded_llm_notice(&self) {
        self.coordinator.emit_degraded_llm_notice_if_any();
    }

    pub fn cached_free_service_health(&self) -> crate::commands::FreeServiceHealthSummary {
        self.free_service_health_cache
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    pub async fn refresh_free_service_health(&self) -> crate::commands::FreeServiceHealthSummary {
        let tr_snap = self.free_translator.health_snapshot().await;
        let tr_cooling = tr_snap
            .providers
            .iter()
            .filter(|p| p.retry_at_ms > tr_snap.captured_at_ms)
            .count();
        let tr_available = tr_snap.providers.len().saturating_sub(tr_cooling);
        let llm_snap = self.free_llm.health_snapshot().await;
        let deeplx_active = load_settings(&self.paths())
            .map(|s| !s.deeplx_urls.is_empty())
            .unwrap_or(false);
        let summary = crate::commands::FreeServiceHealthSummary {
            free_translate_available_count: tr_available as u32,
            free_translate_cooling_count: tr_cooling as u32,
            deeplx_active,
            free_llm_available_count: llm_snap.available_providers as u32,
            free_llm_cooling_count: llm_snap.cooling_providers as u32,
            free_llm_discovered_count: llm_snap.discovered_count as u32,
        };
        *self
            .free_service_health_cache
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = summary.clone();
        summary
    }

    pub fn reconfigure_free_services(
        &self,
        paths: &AppPaths,
        settings: &Settings,
        secrets: &SecretStore,
    ) {
        self.free_llm
            .reconfigure(build_free_llm_config(paths, settings));
        self.free_translator
            .reconfigure(build_waterfall_config(paths, settings, secrets));
    }

    pub async fn submit_translation(
        &self,
        trigger: crate::task_coordinator::TranslationTrigger,
    ) -> Result<crate::task_coordinator::TranslationSubmitResult, String> {
        self.coordinator.submit_translation(trigger).await
    }

    pub fn pause_translation(&self) -> u32 {
        self.coordinator.pause_translation()
    }

    pub fn evict_translation_source(&self, source: ideadig_core::TranslationSource) -> u32 {
        self.coordinator.evict_translation_source(source)
    }

    pub fn translation_snapshot(&self) -> crate::commands::ContentTranslationStatus {
        self.coordinator.translation_snapshot()
    }

    pub fn task_coordinator(&self) -> &Arc<TaskCoordinator> {
        &self.coordinator
    }

    pub fn host_event(&self) -> Arc<dyn HostEvent> {
        Arc::clone(&self.host_event) as Arc<dyn HostEvent>
    }

    pub fn interest_model(&self) -> Arc<LocalInterestModel> {
        self.coordinator.interest_model()
    }

    pub fn profile_catalog(&self) -> Arc<ContentProfileCatalog> {
        self.coordinator.profile_catalog()
    }

    pub fn interest_domain(&self) -> Arc<InterestDomain> {
        self.coordinator.interest_domain()
    }

    pub fn feed_pool(&self) -> Arc<FeedPoolAndFeedback> {
        self.coordinator.feed_pool()
    }

    pub fn recommender_pipeline(&self) -> Arc<RecommenderPipeline> {
        self.coordinator.recommender_pipeline()
    }

    pub fn is_syncing(&self) -> bool {
        self.coordinator.is_rss_sync_running()
    }

    pub fn is_interest_gen_running(&self) -> bool {
        self.coordinator.is_interest_gen_running()
    }

    pub fn is_active_search_running(&self) -> bool {
        self.coordinator.is_active_search_running()
    }

    pub fn is_bookmark_sync_running(&self) -> bool {
        self.coordinator.is_bookmark_sync_running()
    }

    pub fn is_storage_migration_running(&self) -> bool {
        self.coordinator.is_storage_migration_running()
    }

    pub fn try_acquire_bookmark_sync(&self) -> Result<SyncStatusResetGuard, String> {
        self.coordinator.try_acquire_bookmark_sync()
    }

    pub fn try_acquire_storage_migration(&self) -> Result<AtomicFlagGuard, String> {
        self.coordinator.try_acquire_storage_migration()
    }

    pub fn try_acquire_maintenance_guard(&self) -> Result<AtomicFlagGuard, String> {
        self.coordinator.try_acquire_maintenance_guard()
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
        if self.task_coordinator().is_persona_evolve_running() {
            return Err(StateError::Busy(
                "兴趣画像演化正在进行中，请等待完成后再切换存储目录".to_owned(),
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
        let old_social = self.social();
        let new_social = Arc::new(
            SocialConnector::new(
                new_paths.cache_dir().join("webcli"),
                new_paths.adapters_dir(),
            )?
            .with_vidcli_temp_dir(new_paths.cache_dir().join("vidcli_tmp")),
        );
        new_social.set_media_dir(new_paths.media_dir());

        let settings = load_settings(&new_paths)?;
        new_social.set_diting_auto_update(settings.diting_auto_update);
        self.free_llm
            .rebind_cache_dir(new_paths.cache_dir())
            .await;
        self.free_translator
            .rebind_cache_dir(new_paths.cache_dir())
            .await;
        self.reconfigure_free_services(&new_paths, &settings, &new_secrets);
        sync_active_pi_models_manifest(
            &new_paths,
            &settings,
            &new_secrets,
            &self.synced_free_models,
        )?;

        let llm = build_llm_client(
            &settings,
            &new_secrets,
            &self.local_model_health,
            Arc::clone(&self.free_llm),
        )?;
        new_social.set_asr_config(build_asr_config(&settings, &new_secrets)?);
        new_social.set_local_asr_config(build_local_asr_config(
            &settings,
            &new_secrets,
            &self.local_model_health.asr,
            &(Arc::clone(&self.host_event) as Arc<dyn HostEvent>),
        )?);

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
        let new_interest_model = Arc::new(LocalInterestModel::load_bundled(
            &new_db,
            self.resource_dir.as_deref(),
            Some(&new_paths.root),
        )?);
        let new_profile_catalog = Arc::new(ContentProfileCatalog::load(
            new_paths.clone(),
            self.resource_dir.clone(),
        )?);
        let coord_services = build_coordinator_services(
            new_paths.clone(),
            self.resource_dir.clone(),
            Arc::clone(&new_db),
            Arc::clone(&new_wiki_store),
            Arc::clone(&new_social),
            self.rss.clone(),
            llm.clone(),
            Arc::clone(&self.free_translator),
            new_updater.clone(),
            new_feedback.clone(),
            new_interest_model,
            new_profile_catalog,
            &settings,
        )?;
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
        crate::i18n::apply_locale_mode(crate::i18n::LocaleMode::from_preference(
            &new_ui_prefs.locale,
        ));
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
        old_social.webcli().shutdown_nonblocking();
        *self
            .wiki_updater
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = new_updater;
        *self
            .feedback
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = new_feedback;
        *self
            .doc_studio
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = new_doc_studio;
        self.coordinator.replace_services(coord_services);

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
        self.coordinator.reset_status_after_storage_reload(last_sync_at);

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
        self.host_event.attach_app_handle(handle);
    }

    pub fn app_handle(&self) -> Option<AppHandle> {
        self.host_event.app_handle()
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
        self.coordinator.cold_start_service()
    }

    pub fn daily_sync_service(&self) -> DailySyncService {
        self.coordinator.daily_sync_service()
    }

    pub fn doc_studio_service(&self) -> DocStudioService {
        self.doc_studio
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Rebuilds LLM-dependent core services while reusing the resident `LocalInterestModel`
    /// and reloading `ContentProfileCatalog` in place.
    pub async fn refresh_clients(&self) -> Result<(), StateError> {
        let paths = self.paths();
        let secrets = self.secrets();
        let db = self.db();
        let wiki_store = self.wiki_store();
        let social = self.social();

        let settings = load_settings(&paths)?;
        self.reconfigure_free_services(&paths, &settings, &secrets);
        sync_active_pi_models_manifest(&paths, &settings, &secrets, &self.synced_free_models)?;

        let llm = build_llm_client(
            &settings,
            &secrets,
            &self.local_model_health,
            Arc::clone(&self.free_llm),
        )?;
        social.set_asr_config(build_asr_config(&settings, &secrets)?);
        social.set_local_asr_config(build_local_asr_config(
            &settings,
            &secrets,
            &self.local_model_health.asr,
            &(Arc::clone(&self.host_event) as Arc<dyn HostEvent>),
        )?);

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
        let resident_model = self.coordinator.interest_model();
        let resident_catalog = self.coordinator.profile_catalog();
        let _ = resident_catalog.reload();
        let coord_services = build_coordinator_services(
            paths.clone(),
            self.resource_dir.clone(),
            Arc::clone(&db),
            Arc::clone(&wiki_store),
            social,
            self.rss.clone(),
            llm.clone(),
            Arc::clone(&self.free_translator),
            new_updater.clone(),
            new_feedback.clone(),
            resident_model,
            resident_catalog,
            &settings,
        )?;
        let new_doc_studio = DocStudioService::new(paths, db, llm, Some(wiki_store));

        self.tool_backend
            .update_services(new_updater.clone(), new_doc_studio.clone());

        *self
            .wiki_updater
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = new_updater;
        *self
            .feedback
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = new_feedback;
        *self
            .doc_studio
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = new_doc_studio;
        self.coordinator.replace_services(coord_services);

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
        .without_free_fallback()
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
        let kind = match task {
            crate::commands::CollectionTaskKind::ColdStart => CoordinatorTaskKind::ColdStart,
            crate::commands::CollectionTaskKind::RssSync => CoordinatorTaskKind::RssSync,
            crate::commands::CollectionTaskKind::ActiveSearch => CoordinatorTaskKind::ActiveSearch,
        };
        self.coordinator.cancel_task(kind)
    }

    /// Shared helper: drains `WikiUpdater`, resets generated directions/candidates (keeping
    /// `custom_keywords`) and `profile.yaml`, deletes `<data_root>/wiki` and `<data_root>/cache/llm-wiki`,
    /// reopens a clean `WikiStore`, and hot-swaps all Wiki-dependent services.
    /// Atomically resets generated profile/Wiki AND clears social bookmarks + watched-dir corpus
    /// cache + cold-start checkpoints under a single storage-migration mutex guard for Ctrl+click
    /// cold-start reruns.
    pub async fn reset_for_cold_start_rerun(&self) -> Result<(usize, usize, usize), StateError> {
        let _mig_guard = self
            .try_acquire_maintenance_guard()
            .map_err(StateError::Busy)?;
        let preserved = self.reset_generated_profile_and_reinit_wiki_locked().await?;
        self.coordinator
            .evict_translation_source(ideadig_core::TranslationSource::Bookmarks);
        let (cleared_bm, cleared_docs) = self.db().clear_for_cold_start_reset()?;
        ideadig_core::clear_track_filter_logs(&self.paths(), ideadig_core::FilterTrack::Bookmarks);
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
        let llm = build_llm_client(
            &settings,
            &secrets,
            &self.local_model_health,
            Arc::clone(&self.free_llm),
        )?;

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
        let resident_model = self.coordinator.interest_model();
        let resident_catalog = self.coordinator.profile_catalog();
        let _ = resident_catalog.reload();
        let coord_services = build_coordinator_services(
            paths.clone(),
            self.resource_dir.clone(),
            Arc::clone(&db),
            Arc::clone(&new_wiki_store),
            Arc::clone(&social),
            self.rss.clone(),
            llm.clone(),
            Arc::clone(&self.free_translator),
            new_updater.clone(),
            new_feedback.clone(),
            resident_model,
            resident_catalog,
            &settings,
        )?;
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
            .doc_studio
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = new_doc_studio;
        self.coordinator.replace_services(coord_services);

        self.host_event.emit(HostEventMessage::WikiEvolved {
            commit_oid: String::new(),
            summary: "已重置个人知识库与自动生成画像".to_owned(),
            touched_pages: Vec::new(),
            trigger_kind: "clear_wiki".to_owned(),
        });

        Ok(preserved_custom_keywords)
    }

    /// Clears generated directions/candidates (preserving `custom_keywords`), cognitive profile,
    /// watched-dir cold-start corpus cache (preserving uploaded docs and social bookmarks),
    /// and hot-rebuilds a blank LLM Wiki, then notifies UI views.
    pub async fn clear_generated_profile_and_wiki(&self) -> Result<(usize, usize), StateError> {
        let (cleared_watched_docs, preserved_custom_keywords) = {
            let _mig_guard = self
                .try_acquire_maintenance_guard()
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

    /// Builds in-memory `(primary_provider, fallback_provider)` configs for a Pi Agent turn
    /// using the static 4-row primary/fallback table (`"ideadig-local"`, `"openrouter"`, and
    /// healthy tool-capable `"ideadig-free-<provider>"` routes). Never writes secrets to disk.
    pub async fn build_pi_provider_configs(
        &self,
    ) -> Result<(PiProviderConfig, Option<PiProviderConfig>), StateError> {
        let paths = self.paths();
        let settings = load_settings(&paths)?;
        let secrets = self.secrets();
        let ext_api_key = secrets.get_openrouter_token().unwrap_or_default();
        let ext_model_id =
            ensure_openrouter_floor_model(&settings.llm_base_url, &settings.llm_model);
        let cloud_configured =
            !ext_api_key.trim().is_empty() || is_loopback_url(&settings.llm_base_url);
        let cloud_provider = PiProviderConfig {
            provider_id: OPENROUTER_PROVIDER_ID.to_owned(),
            base_url: settings.llm_base_url.clone(),
            model_id: ext_model_id,
            api_key: ext_api_key,
            auth_header: true,
        };

        let configured_local = settings.has_local_llm().then(|| {
            let local_api_key = secrets.get_local_llm_api_key().unwrap_or_default();
            let local_model_id = ensure_openrouter_floor_model(
                &settings.local_llm_base_url,
                &settings.local_llm_model,
            );
            PiProviderConfig {
                provider_id: LOCAL_PROVIDER_ID.to_owned(),
                base_url: settings.local_llm_base_url.clone(),
                model_id: local_model_id,
                auth_header: !local_api_key.trim().is_empty(),
                api_key: local_api_key,
            }
        });
        let local_provider = self
            .local_model_health
            .llm
            .is_available()
            .then(|| configured_local.clone())
            .flatten();

        let free_routes = if settings.free_llm_fallback_enabled {
            self.free_llm.select_agent_routes().await
        } else {
            Vec::new()
        };
        if !free_routes.is_empty() {
            let mut expanded = false;
            {
                let mut map = self
                    .synced_free_models
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                for route in &free_routes {
                    let entry = map.entry(route.provider_id.to_string()).or_default();
                    if !entry.iter().any(|m| m == &route.model_id) {
                        entry.push(route.model_id.clone());
                        expanded = true;
                    }
                }
            }
            if expanded {
                let _ = sync_active_pi_models_manifest(
                    &paths,
                    &settings,
                    &secrets,
                    &self.synced_free_models,
                );
            }
        }
        let free_primary = free_routes.first().map(|r| PiProviderConfig {
            provider_id: free_provider_id(&r.provider_id),
            base_url: r.base_url.clone(),
            model_id: r.model_id.clone(),
            api_key: String::new(),
            auth_header: false,
        });
        let free_secondary = free_routes.first().and_then(|first| {
            free_routes
                .iter()
                .skip(1)
                .find(|r| r.provider_id != first.provider_id)
                .or_else(|| free_routes.get(1))
                .map(|r| PiProviderConfig {
                    provider_id: free_provider_id(&r.provider_id),
                    base_url: r.base_url.clone(),
                    model_id: r.model_id.clone(),
                    api_key: String::new(),
                    auth_header: false,
                })
        });

        match (local_provider, cloud_configured) {
            (Some(local), true) => Ok((local, Some(cloud_provider))),
            (Some(local), false) => Ok((local, free_primary)),
            (None, true) => Ok((cloud_provider, free_primary)),
            (None, false) => {
                if settings.free_llm_fallback_enabled
                    && let Some(primary) = free_primary
                {
                    Ok((primary, configured_local.or(free_secondary)))
                } else {
                    Ok((cloud_provider, None))
                }
            }
        }
    }

    /// Builds an in-memory `PiProviderConfig` for a Pi Agent turn (never persisted to disk).
    pub async fn build_pi_provider_config(&self) -> Result<PiProviderConfig, StateError> {
        Ok(self.build_pi_provider_configs().await?.0)
    }

    /// Returns the UTC timestamp until which automatic background orchestration stays quiet
    /// after app bootstrap or system sleep/wake.
    pub fn quiet_until_utc(&self) -> DateTime<Utc> {
        self.coordinator.quiet_until_utc()
    }

    /// Returns a snapshot of the current Chrome `19825` bridge & auth alert state.
    pub fn chrome_alert_snapshot(&self) -> ChromeAlertState {
        self.coordinator.chrome_alert_snapshot()
    }

    /// Clears the pending daily Chrome disconnect modal when the bridge reconnects.
    pub fn mark_chrome_bridge_connected(&self) {
        self.coordinator.mark_chrome_bridge_connected();
    }

    /// Updates unauthenticated social platforms strictly for `scope` and emits an OS anomaly
    /// notification on automatic runs when non-empty.
    pub fn set_chrome_unauthenticated_platforms_for_scope(
        &self,
        scope: &[String],
        unauth: &[String],
        notify_skip: bool,
    ) {
        self.coordinator
            .set_chrome_unauthenticated_platforms_for_scope(scope, unauth, notify_skip);
    }

    /// Records a Chrome `19825` bridge offline skip during an automatic task.
    pub fn record_chrome_bridge_offline_skip(&self, source_label: &str) {
        self.coordinator
            .record_chrome_bridge_offline_skip(source_label);
    }

    /// Dismisses today's Chrome disconnect dialog and persists the local calendar date.
    pub fn dismiss_chrome_disconnect_dialog(&self) -> Result<(), StateError> {
        let today = chrono::Local::now().format("%Y-%m-%d").to_string();
        self.update_ui_prefs(|prefs| {
            prefs.last_chrome_disconnect_prompt_date = Some(today.clone());
            self.coordinator.clear_pending_disconnect_dialog();
        })?;
        Ok(())
    }

    /// Returns `true` when the configured primary/fallback LLM client is usable.
    pub fn main_llm_usable(&self) -> bool {
        self.coordinator.main_llm_usable()
    }

    /// Builds an [`OrchestratorSnapshot`] shared by the 30s orchestrator loop and `AppStatus`.
    pub async fn build_orchestrator_snapshot(
        &self,
        now: DateTime<Utc>,
        bridge_connected_override: Option<bool>,
        probe_bridge_if_offline_candidate: bool,
    ) -> Result<(OrchestratorSnapshot, Settings), StateError> {
        self.coordinator
            .build_orchestrator_snapshot(
                now,
                bridge_connected_override,
                probe_bridge_if_offline_candidate,
            )
            .await
            .map_err(StateError::Busy)
    }

    /// Immediately triggers Phase A icebreaker when `!interests_ready`, main LLM is usable,
    /// and valid corpus/bookmark inputs exist.
    pub async fn try_trigger_immediate_icebreaker_if_needed(self: &Arc<Self>, reason: &str) {
        self.coordinator
            .try_trigger_immediate_icebreaker_if_needed(reason)
            .await;
    }

    /// Handles newly ingested/updated personal corpus docs incrementally.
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
                            state.host_event.emit(HostEventMessage::WikiEvolved {
                                commit_oid: report.commit_hash,
                                summary: report.commit_summary,
                                touched_pages: report.touched_slugs,
                                trigger_kind: "personal_doc".to_owned(),
                            });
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

    /// Starts (or restarts) the 30s `PipelineOrchestrator` background loop via `TaskCoordinator`.
    pub fn restart_scheduler(self: &Arc<Self>) {
        self.coordinator.restart_scheduler();
    }

    /// Returns `true` if `interests.yaml` contains at least one active interest node.
    pub fn has_interests_ready(&self) -> bool {
        self.coordinator.has_interests_ready()
    }

    /// Returns a snapshot of the exclusive singleton interest-generation worker & queue.
    pub fn interest_gen_runtime(&self) -> InterestGenRuntimeState {
        self.coordinator.interest_gen_runtime()
    }

    pub fn enqueue_interest_generation_if_idle(
        self: &Arc<Self>,
        req: InterestGenTrigger,
    ) -> bool {
        self.coordinator.enqueue_interest_generation_if_idle(req)
    }

    pub fn enqueue_interest_generation_background(
        self: &Arc<Self>,
        req: InterestGenTrigger,
    ) -> bool {
        self.coordinator.enqueue_interest_generation_background(req)
    }

    pub async fn enqueue_interest_generation_and_wait(
        self: &Arc<Self>,
        req: InterestGenTrigger,
    ) -> Result<ColdStartResult, String> {
        self.coordinator
            .enqueue_interest_generation_and_wait(req)
            .await
    }

    pub(crate) fn emit_interest_event(&self, event: crate::commands::InterestGenerationEvent) {
        self.coordinator
            .emit_interest_event(InterestGenerationPayload::from(event));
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

    /// Probes every configured local model slot currently marked unavailable once.
    pub async fn probe_unhealthy_local_models_once(&self) -> usize {
        probe_unhealthy_local_models_once_with(
            &self.paths,
            &self.secrets,
            &self.local_model_health,
        )
        .await
    }

    /// Stops scheduler and corpus directory watcher.
    pub fn stop_scheduler_and_watcher(&self) {
        if self.coordinator.is_storage_migration_running() {
            self.coordinator.stop_scheduler_loop_only();
        } else {
            self.coordinator.stop_scheduler();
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
        self.social().webcli().shutdown_nonblocking();
    }

    pub fn start_rss_sync_background(
        self: &Arc<Self>,
        trigger: SyncTrigger,
        force: bool,
    ) -> Result<String, String> {
        self.coordinator.start_rss_sync_background(trigger, force)
    }

    pub fn start_active_search_background(
        self: &Arc<Self>,
        trigger: SyncTrigger,
        platforms: Option<Vec<String>>,
    ) -> Result<String, String> {
        self.coordinator
            .start_active_search_background(trigger, platforms)
    }

    pub fn start_bookmark_sync_background(
        self: &Arc<Self>,
        trigger: SyncTrigger,
        reset_existing: bool,
    ) -> Result<(String, String), String> {
        self.coordinator
            .start_bookmark_sync_background(trigger, reset_existing)
    }

    pub fn start_all_collection_tracks_background(
        self: &Arc<Self>,
        trigger: SyncTrigger,
        force: bool,
        platforms: Option<Vec<String>>,
    ) -> Result<Vec<String>, String> {
        self.coordinator
            .start_all_collection_tracks_background(trigger, force, platforms)
    }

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
            let msg = if self.is_interest_gen_running() {
                "正在生成关注点，请等待关注点生成就绪后再开始抓取。".to_owned()
            } else {
                NO_INTERESTS_ERROR.to_owned()
            };
            return Err(msg);
        }

        let _guard = {
            let mut st = self.sync_status.lock().unwrap_or_else(|p| p.into_inner());
            if st.syncing {
                return Err("Daily sync is already running".to_owned());
            }
            st.syncing = true;
            st.sync_stage = Some("正在启动同步".to_owned());
            st.sync_progress_pct = Some(0);
            SyncStatusResetGuard::new(Arc::clone(&self.sync_status))
        };

        let (tx, mut rx) = mpsc::channel::<SyncProgress>(256);
        let sync_status_clone = Arc::clone(&self.sync_status);
        let host_event = self.host_event();
        let temp_job_id = format!("sync_{}", Uuid::new_v4().simple());
        let progress_job_id = temp_job_id.clone();

        let forwarder = tokio::spawn(async move {
            while let Some(prog) = rx.recv().await {
                let total = prog.total.max(1);
                let pct = ((prog.current.min(total) * 100) / total) as u32;
                {
                    let mut st = sync_status_clone.lock().unwrap_or_else(|p| p.into_inner());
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

        let result = self
            .daily_sync_service()
            .run_daily_sync_with_options(trigger, options, Some(tx))
            .await;
        let _ = forwarder.await;

        match result {
            Ok(stats) => {
                let now = Utc::now().to_rfc3339();
                {
                    let mut st = self.sync_status.lock().unwrap_or_else(|p| p.into_inner());
                    st.last_sync_at = Some(now);
                }
                self.host_event.emit(HostEventMessage::SyncProgress {
                    track: SyncTrack::Rss,
                    job_id: stats.job_id.clone(),
                    stage: "同步完成".to_owned(),
                    detail: format!("入池 {} 条内容", stats.recommended),
                    completed: 1,
                    total: 1,
                });
                Ok(stats)
            }
            Err(err) => {
                let msg = err.to_string();
                self.host_event.emit(HostEventMessage::JobError {
                    job_id: temp_job_id,
                    job_kind: HostJobKind::DailySync,
                    message: msg.clone(),
                    recoverable: true,
                });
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

#[allow(clippy::too_many_arguments)]
fn build_coordinator_services(
    paths: AppPaths,
    resource_dir: Option<PathBuf>,
    db: Arc<Database>,
    wiki_store: Arc<WikiStore>,
    social: Arc<SocialConnector>,
    rss: RssConnector,
    llm: LlmClient,
    free_translator: Arc<FreeTranslator>,
    wiki_updater: WikiUpdater,
    feedback: FeedbackService,
    interest_model: Arc<LocalInterestModel>,
    profile_catalog: Arc<ContentProfileCatalog>,
    settings: &Settings,
) -> Result<CoordinatorServices, StateError> {
    let interest_domain = Arc::new(InterestDomain::new(
        paths.clone(),
        Arc::clone(&db),
        llm.clone(),
        Arc::clone(&interest_model),
        Arc::clone(&profile_catalog),
    ));
    let feed_pool = Arc::new(
        FeedPoolAndFeedback::new(
            Arc::clone(&db),
            Arc::clone(&interest_model),
            Some(wiki_updater.clone()),
        )
        .with_catalog(Arc::clone(&profile_catalog))
        .with_recommendation(settings.recommendation.clone()),
    );
    let recommender_pipeline = Arc::new(
        RecommenderPipeline::new(
            paths.clone(),
            Arc::clone(&db),
            llm.clone(),
            Arc::clone(&interest_model),
            Arc::clone(&profile_catalog),
            Some((*social).clone()),
            Some(Arc::clone(&wiki_store)),
        )
        .with_recommendation(settings.recommendation.clone()),
    );
    let cold_start = ColdStartService::new(
        paths.clone(),
        Arc::clone(&db),
        llm.clone(),
        Some(wiki_updater.clone()),
        Some((*social).clone()),
    )
    .with_interest_model(Arc::clone(&interest_model))
    .with_content_profile_catalog(Arc::clone(&profile_catalog));
    let daily_sync = DailySyncService::new(
        paths.clone(),
        Arc::clone(&db),
        llm.clone(),
        rss.clone(),
        Some((*social).clone()),
        Some(Arc::clone(&wiki_store)),
        Some(feedback),
    )
    .with_resource_dir(resource_dir.clone())
    .with_interest_model(Arc::clone(&interest_model))
    .with_content_profile_catalog(Arc::clone(&profile_catalog));

    Ok(CoordinatorServices {
        paths,
        resource_dir,
        db,
        wiki_store,
        social,
        rss,
        llm,
        free_translator,
        wiki_updater,
        interest_model,
        profile_catalog,
        interest_domain,
        feed_pool,
        recommender_pipeline,
        daily_sync,
        cold_start,
    })
}

fn build_free_llm_config(paths: &AppPaths, settings: &Settings) -> FreeLlmConfig {
    FreeLlmConfig {
        enabled: settings.free_llm_fallback_enabled,
        auto_discover: settings.free_llm_auto_discover,
        cache_dir: Some(paths.cache_dir()),
        ..FreeLlmConfig::default()
    }
}

fn build_waterfall_config(
    paths: &AppPaths,
    settings: &Settings,
    secrets: &SecretStore,
) -> WaterfallConfig {
    WaterfallConfig {
        tier1: Tier1Config {
            mode: Tier1Mode::SelfHostedOnly,
            skip_warm: true,
            dl_session: None,
            self_hosted_deeplx_urls: settings.deeplx_urls.clone(),
            self_hosted_token: secrets.get_deeplx_token(),
            ..Tier1Config::default()
        },
        tier2: Tier2Config::default(),
        tier3: Tier3Config {
            enabled: settings.free_llm_fallback_enabled,
        },
        persist_path: Some(paths.free_translate_health_path()),
        ..WaterfallConfig::default()
    }
}

fn sync_active_pi_models_manifest(
    paths: &AppPaths,
    settings: &Settings,
    secrets: &SecretStore,
    synced_free_models: &Mutex<HashMap<String, Vec<String>>>,
) -> Result<(), StateError> {
    let mut free_map = synced_free_models
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    let mut custom_providers = Vec::new();
    if settings.has_local_llm() {
        let local_key = secrets.get_local_llm_api_key().unwrap_or_default();
        let local_model_id = ensure_openrouter_floor_model(
            &settings.local_llm_base_url,
            &settings.local_llm_model,
        );
        custom_providers.push(PiStaticProviderEntry {
            provider_id: LOCAL_PROVIDER_ID.to_owned(),
            base_url: settings.local_llm_base_url.clone(),
            api: OPENAI_COMPLETIONS_API.to_owned(),
            auth_header: !local_key.trim().is_empty(),
            models: vec![local_model_id],
        });
    }
    for spec in builtin_providers() {
        if spec.tier != ProviderTier::Mainstream {
            continue;
        }
        let entry = free_map
            .entry(spec.id.to_owned())
            .or_insert_with(|| spec.default_models.iter().map(|s| (*s).to_owned()).collect());
        for default_model in spec.default_models {
            if !entry.iter().any(|m| m == default_model) {
                entry.push((*default_model).to_owned());
            }
        }
        custom_providers.push(PiStaticProviderEntry {
            provider_id: free_provider_id(spec.id),
            base_url: spec.base_url.to_owned(),
            api: OPENAI_COMPLETIONS_API.to_owned(),
            auth_header: false,
            models: entry.clone(),
        });
    }
    let ext_model_id =
        ensure_openrouter_floor_model(&settings.llm_base_url, &settings.llm_model);
    sync_pi_models_manifest(
        &paths.pi_agent_dir(),
        &settings.llm_base_url,
        &ext_model_id,
        &custom_providers,
    )?;
    Ok(())
}

fn build_llm_client(
    settings: &Settings,
    secrets: &SecretStore,
    health: &LocalModelHealthRegistry,
    free_llm: Arc<FreeLlmClient>,
) -> Result<LlmClient, StateError> {
    let api_key = secrets.get_openrouter_token().unwrap_or_default();
    let client = LlmClient::new(
        settings.llm_base_url.clone(),
        api_key,
        settings.llm_model.clone(),
    )?
    .with_free_llm(free_llm);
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
    host_event: &Arc<dyn HostEvent>,
) -> Result<Option<LocalAsrFallbackConfig>, StateError> {
    if !settings.has_local_asr() {
        return Ok(None);
    }
    let (api_key, _dedicated) = resolve_local_asr_api_key(settings, secrets)?;
    let (available, last_error, notify) = slot.raw_parts();
    let host_event = Arc::clone(host_event);
    let on_unavailable: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        notify.notify_one();
        host_event.emit(HostEventMessage::LocalModelHealthChanged);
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

fn has_unhealthy_configured_local_models(
    paths: &Arc<RwLock<AppPaths>>,
    health: &LocalModelHealthRegistry,
) -> bool {
    let current_paths = paths.read().unwrap_or_else(|p| p.into_inner()).clone();
    let Ok(settings) = load_settings(&current_paths) else {
        return false;
    };
    (settings.has_local_llm() && !health.llm.is_available())
        || (settings.has_local_asr() && !health.asr.is_available())
}

fn spawn_local_model_probe_thread(
    paths: Arc<RwLock<AppPaths>>,
    secrets: Arc<RwLock<SecretStore>>,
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
                let mut backoff_idx = 0usize;
                loop {
                    if stop.load(Ordering::SeqCst) {
                        break;
                    }
                    let notified = unhealthy_notify.notified();
                    tokio::pin!(notified);
                    notified.as_mut().enable();
                    if !has_unhealthy_configured_local_models(&paths, &health) {
                        backoff_idx = 0;
                        tokio::select! {
                            _ = &mut notified => {}
                            _ = stop_notify.notified() => break,
                        }
                        continue;
                    }
                    let wait = Duration::from_secs(
                        LOCAL_MODEL_PROBE_BACKOFF_SECS
                            [backoff_idx.min(LOCAL_MODEL_PROBE_BACKOFF_SECS.len() - 1)],
                    )
                    .min(LOCAL_MODEL_PROBE_INTERVAL);
                    tokio::select! {
                        _ = tokio::time::sleep(wait) => {}
                        _ = stop_notify.notified() => break,
                    }
                    if stop.load(Ordering::SeqCst) {
                        break;
                    }
                    let recovered =
                        probe_unhealthy_local_models_once_with(&paths, &secrets, &health).await;
                    if recovered > 0 {
                        backoff_idx = 0;
                    } else {
                        backoff_idx =
                            (backoff_idx + 1).min(LOCAL_MODEL_PROBE_BACKOFF_SECS.len() - 1);
                    }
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

    recovered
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
