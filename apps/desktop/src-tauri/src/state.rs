//! Central application state managing core stores, connectors, Pi Agent host,
//! approval channels, background scheduler, and filesystem watcher.

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use chrono::Utc;
use ideadig_agent::{
    ApprovalCallback, ApprovalPrompt, PiAgentHost, PiProviderConfig, sync_pi_models_json,
};
use ideadig_connectors::{RssConnector, SocialConnector};
use ideadig_core::{
    AppPaths, ColdStartService, DailyScheduler, DailySyncService, Database, DocStudioService,
    FeedbackService, JevClient, JevMode, LlmClient, SchedulerHandle, SecretStore, Settings,
    SyncProgress, SyncTrigger, WikiStore, WikiUpdater, ensure_default_configs, load_settings,
    write_file_atomic,
};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter};
use thiserror::Error;
use tokio::sync::{mpsc, oneshot};
use tracing::{info, warn};
use uuid::Uuid;

use crate::backend_impl::CoreToolBackend;
use crate::watcher::{CorpusWatcherHandle, start_corpus_watcher};

const APPROVAL_TIMEOUT: Duration = Duration::from_secs(300);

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

impl Default for UiPrefs {
    fn default() -> Self {
        Self {
            tray_enabled: true,
            catch_up_on_start: true,
            theme: default_theme(),
            schedule_time_label: default_schedule_label(),
        }
    }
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

/// Shared Tauri managed state owning all IdeaDig services.
pub struct AppState {
    pub paths: AppPaths,
    pub secrets: SecretStore,
    pub db: Arc<Database>,
    pub wiki_store: Arc<WikiStore>,
    pub social: Arc<SocialConnector>,
    pub rss: RssConnector,
    wiki_updater: RwLock<WikiUpdater>,
    feedback: RwLock<FeedbackService>,
    cold_start: RwLock<ColdStartService>,
    daily_sync: RwLock<DailySyncService>,
    doc_studio: RwLock<DocStudioService>,
    pub tool_backend: Arc<CoreToolBackend>,
    pub pi_host: Arc<PiAgentHost>,
    pub pending_approvals: Arc<Mutex<HashMap<String, oneshot::Sender<bool>>>>,
    pub sync_status: Arc<Mutex<SyncRuntimeState>>,
    pub pi_sessions: Arc<Mutex<HashMap<String, PiSessionRecord>>>,
    pub studio_pptx_meta: Arc<Mutex<HashMap<String, StudioPptxMeta>>>,
    pub ui_prefs: Arc<Mutex<UiPrefs>>,
    pub app_handle: Arc<Mutex<Option<AppHandle>>>,
    scheduler_handle: Mutex<Option<SchedulerHandle>>,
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
        ensure_default_configs(&paths)?;

        let db = Arc::new(Database::open(&paths.db_path())?);
        let wiki_store = Arc::new(WikiStore::open(&paths)?);
        let social = Arc::new(SocialConnector::new(
            paths.cache_dir().join("webcli"),
            paths.adapters_dir(),
        )?);
        let rss = RssConnector::new()?;

        let settings = load_settings(&paths)?;
        sync_pi_models_json(
            &paths.pi_agent_dir(),
            &settings.llm_base_url,
            &settings.llm_model,
        )?;

        let llm = build_llm_client(&settings, &secrets)?;
        let jev = build_jev_client(&settings, &secrets)?;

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
        );
        let daily_sync = DailySyncService::new(
            paths.clone(),
            Arc::clone(&db),
            llm.clone(),
            jev,
            rss.clone(),
            Some((*social).clone()),
            Some(Arc::clone(&wiki_store)),
            Some(feedback.clone()),
        );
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
        let app_handle: Arc<Mutex<Option<AppHandle>>> = Arc::new(Mutex::new(None));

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

        let ui_prefs = load_ui_prefs(&paths);
        let last_sync_at = db
            .get_latest_job_run("daily_sync")
            .ok()
            .flatten()
            .and_then(|r| r.finished_at.or(Some(r.started_at)));

        let pi_sessions = load_pi_sessions(&paths);
        let studio_pptx_meta = load_all_studio_pptx_meta(&paths);

        Ok(Self {
            paths,
            secrets,
            db,
            wiki_store,
            social,
            rss,
            wiki_updater: RwLock::new(wiki_updater),
            feedback: RwLock::new(feedback),
            cold_start: RwLock::new(cold_start),
            daily_sync: RwLock::new(daily_sync),
            doc_studio: RwLock::new(doc_studio),
            tool_backend,
            pi_host,
            pending_approvals,
            sync_status: Arc::new(Mutex::new(SyncRuntimeState {
                last_sync_at,
                ..Default::default()
            })),
            pi_sessions: Arc::new(Mutex::new(pi_sessions)),
            studio_pptx_meta: Arc::new(Mutex::new(studio_pptx_meta)),
            ui_prefs: Arc::new(Mutex::new(ui_prefs)),
            app_handle,
            scheduler_handle: Mutex::new(None),
            watcher_handle: Mutex::new(None),
        })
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
        let settings = load_settings(&self.paths)?;
        sync_pi_models_json(
            &self.paths.pi_agent_dir(),
            &settings.llm_base_url,
            &settings.llm_model,
        )?;

        let llm = build_llm_client(&settings, &self.secrets)?;
        let jev = build_jev_client(&settings, &self.secrets)?;

        let new_updater = WikiUpdater::spawn(
            Arc::clone(&self.wiki_store),
            Arc::clone(&self.db),
            self.paths.clone(),
            llm.clone(),
        );
        let new_feedback = FeedbackService::new(
            self.paths.clone(),
            Arc::clone(&self.db),
            Some(new_updater.clone()),
        );
        let new_cold_start = ColdStartService::new(
            self.paths.clone(),
            Arc::clone(&self.db),
            llm.clone(),
            Some(new_updater.clone()),
            Some((*self.social).clone()),
        );
        let new_daily_sync = DailySyncService::new(
            self.paths.clone(),
            Arc::clone(&self.db),
            llm.clone(),
            jev,
            self.rss.clone(),
            Some((*self.social).clone()),
            Some(Arc::clone(&self.wiki_store)),
            Some(new_feedback.clone()),
        );
        let new_doc_studio = DocStudioService::new(
            self.paths.clone(),
            Arc::clone(&self.db),
            llm,
            Some(Arc::clone(&self.wiki_store)),
        );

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
        let settings = load_settings(&self.paths)?;
        build_llm_client(&settings, &self.secrets)
    }

    /// Resolves current JEV client for connectivity checks.
    pub fn build_current_jev_client(&self) -> Result<JevClient, StateError> {
        let settings = load_settings(&self.paths)?;
        build_jev_client(&settings, &self.secrets)
    }

    /// Builds an in-memory `PiProviderConfig` for a Pi Agent turn (never persisted to disk).
    pub fn build_pi_provider_config(&self) -> Result<PiProviderConfig, StateError> {
        let settings = load_settings(&self.paths)?;
        let api_key = self
            .secrets
            .get_openrouter_token()
            .unwrap_or_default();
        Ok(PiProviderConfig {
            base_url: settings.llm_base_url,
            model_id: settings.llm_model,
            api_key,
        })
    }

    /// Starts (or restarts) the background `DailyScheduler` using current settings.
    pub fn restart_scheduler(self: &Arc<Self>) {
        let settings = match load_settings(&self.paths) {
            Ok(s) => s,
            Err(err) => {
                warn!("failed to load settings for scheduler: {err}");
                return;
            }
        };

        let scheduler = match DailyScheduler::new(
            settings.schedule_cron.clone(),
            settings.daily_time.clone(),
            Arc::clone(&self.db),
        ) {
            Ok(s) => s,
            Err(err) => {
                warn!("invalid daily schedule config: {err}");
                return;
            }
        };

        let state = Arc::clone(self);
        let handle = scheduler.spawn(move |trigger| {
            let state = Arc::clone(&state);
            async move {
                let catch_up_enabled = state
                    .ui_prefs
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .catch_up_on_start;
                if trigger == SyncTrigger::CatchUp && !catch_up_enabled {
                    info!("skipping catch-up daily sync (disabled in settings)");
                    return;
                }
                if let Err(err) = state.run_daily_sync_with_events(trigger).await {
                    warn!("scheduled daily sync failed: {err}");
                }
            }
        });

        let mut guard = self
            .scheduler_handle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(old) = guard.replace(handle) {
            old.cancel();
        }
    }

    /// Starts (or restarts) the 2s-debounced `notify` watcher on `corpus_dirs`.
    pub fn restart_watcher(&self, dirs: Vec<PathBuf>) {
        let new_handle = start_corpus_watcher(self.paths.clone(), Arc::clone(&self.db), dirs);
        let mut guard = self
            .watcher_handle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(old) = guard.replace(new_handle) {
            old.stop();
        }
    }

    /// Cancels background scheduler & watcher cleanly during app exit.
    pub fn shutdown_background_tasks(&self) {
        if let Some(h) = self
            .scheduler_handle
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
        {
            h.cancel();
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

    /// Runs `DailySyncService::run_daily_sync_with_options`, updating `sync_status` and forwarding
    /// `sync_progress` / `job_error` Tauri events.
    pub async fn run_daily_sync_with_events(
        &self,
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
        &self,
        trigger: SyncTrigger,
        options: ideadig_core::daily_sync::SyncOptions,
    ) -> Result<ideadig_core::DailySyncStats, String> {
        {
            let mut st = self
                .sync_status
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if st.syncing {
                return Err("Daily sync is already running".to_owned());
            }
            st.syncing = true;
            st.sync_stage = Some("正在启动同步".to_owned());
            st.sync_progress_pct = Some(0);
        }

        let (tx, mut rx) = mpsc::channel::<SyncProgress>(32);
        let sync_status_clone = Arc::clone(&self.sync_status);
        let app_handle_clone = self.app_handle();
        let temp_job_id = format!("sync_{}", Uuid::new_v4().simple());
        let progress_job_id = temp_job_id.clone();

        let forwarder = tokio::spawn(async move {
            while let Some(prog) = rx.recv().await {
                let total = prog.total.max(1);
                let pct = ((prog.current.min(total) * 100) / total) as u32;
                let degraded = {
                    let mut st = sync_status_clone
                        .lock()
                        .unwrap_or_else(|p| p.into_inner());
                    st.sync_stage = Some(prog.stage.clone());
                    st.sync_progress_pct = Some(pct);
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

    pub fn save_ui_prefs(&self, prefs: &UiPrefs) -> Result<(), StateError> {
        let encoded = serde_json::to_string_pretty(prefs)?;
        write_file_atomic(&self.paths.config_dir().join("ui_prefs.json"), &encoded)?;
        *self
            .ui_prefs
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = prefs.clone();
        Ok(())
    }

    pub fn record_pi_session(&self, rec: PiSessionRecord) {
        let mut guard = self
            .pi_sessions
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        guard.insert(rec.session_id.clone(), rec);
        let list: Vec<PiSessionRecord> = guard.values().cloned().collect();
        if let Ok(encoded) = serde_json::to_string_pretty(&list) {
            let _ = write_file_atomic(&self.paths.sessions_dir().join("index.json"), &encoded);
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
        let dir = self.paths.exports_dir().join(format!("studio-{project_id}"));
        let _ = fs::create_dir_all(&dir);
        if let Ok(encoded) = serde_json::to_string_pretty(&meta) {
            let _ = write_file_atomic(&dir.join("meta.json"), &encoded);
        }
    }
}

fn build_llm_client(settings: &Settings, secrets: &SecretStore) -> Result<LlmClient, StateError> {
    let api_key = secrets.get_openrouter_token().unwrap_or_default();
    Ok(LlmClient::new(
        settings.llm_base_url.clone(),
        api_key,
        settings.llm_model.clone(),
    )?)
}

fn build_jev_client(settings: &Settings, secrets: &SecretStore) -> Result<JevClient, StateError> {
    let api_key = match &settings.jev_mode {
        JevMode::OpenRouterDecisions { .. } => secrets.get_openrouter_token(),
        JevMode::TypeSafeDirect { .. } => secrets.get_typesafe_api_key(),
    };
    Ok(JevClient::new(settings.jev_mode.clone(), api_key)?)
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
    fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<UiPrefs>(&raw).ok())
        .unwrap_or_default()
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
