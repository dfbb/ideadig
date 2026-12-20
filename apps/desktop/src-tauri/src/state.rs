//! Central application state managing core stores, connectors, Pi Agent host,
//! approval channels, background scheduler, and filesystem watcher.

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use chrono::Utc;
use ideadig_agent::{
    ApprovalCallback, ApprovalPrompt, PiAgentHost, PiProviderConfig, sync_pi_models_json,
};
use ideadig_connectors::{RssConnector, SocialConnector};
use ideadig_core::{
    AppPaths, ColdStartOptions, ColdStartResult, ColdStartService, DEFAULT_JEV_MODEL,
    DailyScheduler, DailySyncService, Database, DocStudioService, FeedbackService, JevClient,
    JevMode, LlmClient, MAX_BOOKMARKS_HARD_CAP, NO_INTERESTS_ERROR, SchedulerHandle, SecretStore,
    Settings, SyncProgress, SyncTrigger, WikiStore, WikiUpdater, default_openrouter_base_url,
    ensure_default_configs, load_interests, load_settings, write_file_atomic,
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

/// Request describing an interest-generation or follow-up update trigger.
#[derive(Debug, Clone, Default)]
pub struct InterestGenTrigger {
    pub reason: String,
    pub corpus_dirs: Vec<PathBuf>,
    pub include_bookmarks: bool,
    pub bookmark_platforms: Vec<String>,
    pub max_bookmarks_per_platform: usize,
    pub resume_incomplete: bool,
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

/// Shared Tauri managed state owning all IdeaDig services.
pub struct AppState {
    paths: RwLock<AppPaths>,
    pub resource_dir: Option<PathBuf>,
    secrets: RwLock<SecretStore>,
    db: RwLock<Arc<Database>>,
    wiki_store: RwLock<Arc<WikiStore>>,
    social: RwLock<Arc<SocialConnector>>,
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
    interest_queue: Arc<Mutex<InterestGenQueueInner>>,
    bookmark_sync_running: Arc<AtomicBool>,
    storage_migration_running: Arc<AtomicBool>,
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
        let social = Arc::new(SocialConnector::new(
            paths.cache_dir().join("webcli"),
            paths.adapters_dir(),
        )?);
        social.set_media_dir(paths.media_dir());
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
        )
        .with_resource_dir(resource_dir.clone());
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
            paths: RwLock::new(paths),
            resource_dir,
            secrets: RwLock::new(secrets),
            db: RwLock::new(db),
            wiki_store: RwLock::new(wiki_store),
            social: RwLock::new(social),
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
            interest_queue: Arc::new(Mutex::new(InterestGenQueueInner::default())),
            bookmark_sync_running: Arc::new(AtomicBool::new(false)),
            storage_migration_running: Arc::new(AtomicBool::new(false)),
            pi_sessions: Arc::new(Mutex::new(pi_sessions)),
            studio_pptx_meta: Arc::new(Mutex::new(studio_pptx_meta)),
            ui_prefs: Arc::new(Mutex::new(ui_prefs)),
            app_handle,
            scheduler_handle: Mutex::new(None),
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

    pub fn is_bookmark_sync_running(&self) -> bool {
        self.bookmark_sync_running.load(Ordering::SeqCst)
    }

    pub fn is_storage_migration_running(&self) -> bool {
        self.storage_migration_running.load(Ordering::SeqCst)
    }

    /// Acquires exclusive guard for manual bookmark sync; fails if storage migration or
    /// another manual bookmark sync is active.
    pub fn try_acquire_bookmark_sync(&self) -> Result<AtomicFlagGuard, String> {
        if self.is_storage_migration_running() {
            return Err("存储目录正在切换中，请稍后再抓取社媒收藏".to_owned());
        }
        if self
            .bookmark_sync_running
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Err("社媒收藏抓取正在进行中，请等待完成后重试".to_owned());
        }
        let guard = AtomicFlagGuard {
            flag: Arc::clone(&self.bookmark_sync_running),
        };
        if self.is_storage_migration_running() {
            return Err("存储目录正在切换中，请稍后再抓取社媒收藏".to_owned());
        }
        Ok(guard)
    }

    /// Acquires exclusive guard for storage directory switching/migration; fails if another
    /// migration, daily sync, interest generation, or manual bookmark sync is running.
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
            let st = self
                .sync_status
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if st.syncing {
                return Err("每日同步正在进行中，请等待同步完成后再切换存储目录".to_owned());
            }
        }
        if self.interest_gen_runtime().running {
            return Err("关注点生成/冷启动正在进行中，请等待完成后再切换存储目录".to_owned());
        }
        if self.is_bookmark_sync_running() {
            return Err("社媒收藏抓取正在进行中，请等待完成后再切换存储目录".to_owned());
        }
        Ok(guard)
    }

    /// Hot-reloads all storage-backed handles, services, runtime metadata, watcher, and scheduler
    /// onto `new_paths`. Rejects if daily sync, interest generation, or bookmark sync is running.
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
                    "每日同步正在进行中，请等待同步完成后再切换存储目录".to_owned(),
                ));
            }
        }
        if self.interest_gen_runtime().running {
            return Err(StateError::Busy(
                "关注点生成/冷启动正在进行中，请等待完成后再切换存储目录".to_owned(),
            ));
        }
        if self.is_bookmark_sync_running() {
            return Err(StateError::Busy(
                "社媒收藏抓取正在进行中，请等待完成后再切换存储目录".to_owned(),
            ));
        }

        self.shutdown_background_tasks();
        if let Err(err) = self.db().checkpoint_wal() {
            warn!("failed to checkpoint SQLite WAL before storage reload: {err}");
        }

        ensure_default_configs(&new_paths)?;

        let new_secrets = SecretStore::encrypted_file(new_paths.secrets_path());
        let new_db = Arc::new(Database::open(&new_paths.db_path())?);
        let new_wiki_store = Arc::new(WikiStore::open(&new_paths)?);
        let new_social = Arc::new(SocialConnector::new(
            new_paths.cache_dir().join("webcli"),
            new_paths.adapters_dir(),
        )?);
        new_social.set_media_dir(new_paths.media_dir());

        let settings = load_settings(&new_paths)?;
        sync_pi_models_json(
            &new_paths.pi_agent_dir(),
            &settings.llm_base_url,
            &settings.llm_model,
        )?;

        let llm = build_llm_client(&settings, &new_secrets)?;
        let jev = build_jev_client(&settings, &new_secrets)?;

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
        );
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
        .with_resource_dir(self.resource_dir.clone());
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

        *self
            .paths
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = new_paths.clone();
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

        let new_ui_prefs = load_ui_prefs(&new_paths);
        *self
            .ui_prefs
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = new_ui_prefs;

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
        sync_pi_models_json(
            &paths.pi_agent_dir(),
            &settings.llm_base_url,
            &settings.llm_model,
        )?;

        let llm = build_llm_client(&settings, &secrets)?;
        let jev = build_jev_client(&settings, &secrets)?;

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
        );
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
        .with_resource_dir(self.resource_dir.clone());
        let new_doc_studio = DocStudioService::new(
            paths,
            db,
            llm,
            Some(wiki_store),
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
        .with_initial_concurrency(1))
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

    /// Builds an in-memory `PiProviderConfig` for a Pi Agent turn (never persisted to disk).
    pub fn build_pi_provider_config(&self) -> Result<PiProviderConfig, StateError> {
        let paths = self.paths();
        let settings = load_settings(&paths)?;
        let api_key = self
            .secrets()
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
        let paths = self.paths();
        let settings = match load_settings(&paths) {
            Ok(s) => s,
            Err(err) => {
                warn!("failed to load settings for scheduler: {err}");
                return;
            }
        };

        let scheduler = match DailyScheduler::new(
            settings.schedule_cron.clone(),
            settings.daily_time.clone(),
            self.db(),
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
                if !state.has_interests_ready() {
                    info!(
                        trigger = trigger.as_str(),
                        "skipping scheduled daily sync: no interest nodes generated yet"
                    );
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
        let (should_spawn, queued_count) = {
            let mut q = self
                .interest_queue
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if q.running {
                q.queued_count = q.queued_count.saturating_add(1);
                match q.pending.as_mut() {
                    Some(existing) => existing.merge_from(req.clone()),
                    None => q.pending = Some(req.clone()),
                }
                (false, q.queued_count)
            } else {
                q.running = true;
                q.queued_count = 0;
                q.last_error = None;
                q.stage = Some(format!("正在生成关注点（{}）", req.reason));
                (true, 0)
            }
        };

        if should_spawn {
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
                run_interest_generation_loop(state, req, Vec::new()).await;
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
                (Some(tx), 0)
            }
        };

        if let Some(tx) = spawn_tx {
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
                run_interest_generation_loop(state, req, vec![tx]).await;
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
        let watched_for_cb = dirs.clone();
        let on_ingested: Arc<dyn Fn(usize) + Send + Sync> = Arc::new(move |count| {
            state_cb.enqueue_interest_generation_background(InterestGenTrigger {
                reason: format!("本地写作目录检测到 {count} 篇文档更新"),
                corpus_dirs: watched_for_cb.clone(),
                include_bookmarks: false,
                bookmark_platforms: Vec::new(),
                max_bookmarks_per_platform: MAX_BOOKMARKS_HARD_CAP,
                resume_incomplete: false,
            });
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

    pub fn save_ui_prefs(&self, prefs: &UiPrefs) -> Result<(), StateError> {
        let encoded = serde_json::to_string_pretty(prefs)?;
        write_file_atomic(&self.paths().config_dir().join("ui_prefs.json"), &encoded)?;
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
        JevMode::LocalCpu { .. } => None,
        JevMode::OpenRouterDecisions { .. } => secrets.get_jev_api_key(),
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

async fn run_interest_generation_loop(
    state: Arc<AppState>,
    mut current_req: InterestGenTrigger,
    mut current_waiters: Vec<oneshot::Sender<Result<ColdStartResult, String>>>,
) {
    loop {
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
        let resume_job_id = if current_req.resume_incomplete && !state.has_interests_ready() {
            svc.find_best_resumable_job_id().ok().flatten()
        } else {
            None
        };

        let opts = ColdStartOptions {
            corpus_dirs: merged_dirs,
            bookmark_platforms,
            max_bookmarks_per_platform: max_bm,
            resume_job_id,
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

        let run_result = svc
            .run_cold_start_with_progress(opts, Some(prog_tx))
            .await
            .map_err(|e| e.to_string());
        let _ = prog_forwarder.await;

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

        for tx in current_waiters.drain(..) {
            let _ = tx.send(run_result.clone());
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
                    format!(
                        "关注点已生成就绪（{} 个方向 / {} 个关注点），可点击「立即同步」开始抓取或等待定时任务触发",
                        res.directions_count, res.interest_nodes_count
                    )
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
            }
            Err(msg) => {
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
