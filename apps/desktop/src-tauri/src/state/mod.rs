//! Central application state managing core stores, connectors, Pi Agent host,
//! approval channels, background scheduler, and filesystem watcher.

mod local_probe;
mod prefs;
mod runtime_env;

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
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
    ensure_openrouter_floor_asr_model, is_openrouter_origin, resolve_asr_api_key,
    resolve_local_asr_api_key,
};
use ideadig_core::{
    AgentFreeRoute, AgentTierEndpoint, AppPaths, ContentTranslator, CorpusDocRow, Database,
    DocStudioService, FeedbackService, InterestsConfig, LlmClient, LlmPriority, LlmRoutingPlan,
    LocalHealthSlot, LocalModelHealthRegistry, NO_INTERESTS_ERROR, OrchestratorSnapshot,
    ProfileConfig, SecretStore, Settings, SyncProgress, SyncTrigger, WikiEvolveJob,
    WikiSourcePayload, WikiStore, WikiTriggerKind, WikiUpdater, ensure_default_configs,
    load_interests, load_settings, same_url_origin, save_interests, save_profile,
    with_llm_priority,
};
use tauri::{AppHandle, Emitter};
use thiserror::Error;
use tokio::sync::{Notify, mpsc, oneshot};
use tracing::warn;
use uuid::Uuid;

use self::local_probe::spawn_local_model_probe_thread;
use self::prefs::{load_all_studio_pptx_meta, load_pi_sessions, load_ui_prefs};
use crate::backend_impl::CoreToolBackend;
use crate::host_event::{
    HostEvent, HostEventMessage, HostJobKind, InterestGenerationPayload, SyncTrack,
    TauriHostEventAdapter,
};
use crate::task_coordinator::{ChromeDisconnectGate, CoordinatorTaskKind, TaskCoordinator};
use crate::watcher::{CorpusWatcherHandle, start_corpus_watcher};

pub use self::local_probe::LOCAL_MODEL_PROBE_INTERVAL;
pub use self::prefs::{PiSessionRecord, StudioPptxMeta, UiPrefs};
pub use self::runtime_env::{BuildMode, RuntimeEnv, RuntimeEnvBuildContext, RuntimeEnvHandle};
pub use crate::task_coordinator::{
    AtomicFlagGuard, ChromeAlertState, InterestGenRuntimeState, InterestGenTrigger,
    SyncRuntimeState, SyncStatusResetGuard,
};

const APPROVAL_TIMEOUT: Duration = Duration::from_secs(300);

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


/// Shared Tauri managed state owning all IdeaDig services and delegating background
/// multi-track orchestration to [`TaskCoordinator`].
pub struct AppState {
    env: RuntimeEnvHandle,
    pub resource_dir: Option<PathBuf>,
    pub rss: RssConnector,
    free_llm: Arc<FreeLlmClient>,
    free_translator: Arc<FreeTranslator>,
    synced_free_models: Mutex<HashMap<String, Vec<String>>>,
    free_service_health_cache: Mutex<crate::commands::FreeServiceHealthSummary>,
    pub local_model_health: LocalModelHealthRegistry,
    local_probe_stop: Arc<AtomicBool>,
    local_probe_stop_notify: Arc<Notify>,
    pub tool_backend: Arc<CoreToolBackend>,
    pub pi_host: Arc<PiAgentHost>,
    pub pending_approvals: Arc<Mutex<HashMap<String, oneshot::Sender<bool>>>>,
    host_event: Arc<dyn HostEvent>,
    tauri_host_event: Option<Arc<TauriHostEventAdapter>>,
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
        Self::bootstrap_inner(paths, secrets, tokio_handle, resource_dir, None)
    }

    /// Bootstraps `AppState` with a custom [`HostEvent`] adapter (e.g. `MemoryHostEventAdapter`).
    pub fn bootstrap_with_host_event(
        paths: AppPaths,
        secrets: SecretStore,
        tokio_handle: tokio::runtime::Handle,
        host_event: Arc<dyn HostEvent>,
    ) -> Result<Self, StateError> {
        Self::bootstrap_inner(paths, secrets, tokio_handle, None, Some(host_event))
    }

    fn bootstrap_inner(
        paths: AppPaths,
        secrets: SecretStore,
        tokio_handle: tokio::runtime::Handle,
        resource_dir: Option<PathBuf>,
        custom_host_event: Option<Arc<dyn HostEvent>>,
    ) -> Result<Self, StateError> {
        ensure_default_configs(&paths)?;

        let rss = RssConnector::new()?;
        let local_model_health = LocalModelHealthRegistry::new();
        let (host_event, tauri_host_event): (Arc<dyn HostEvent>, Option<Arc<TauriHostEventAdapter>>) =
            match custom_host_event {
                Some(he) => (he, None),
                None => {
                    let adapter = Arc::new(TauriHostEventAdapter::default());
                    (Arc::clone(&adapter) as Arc<dyn HostEvent>, Some(adapter))
                }
            };
        {
            let he = Arc::clone(&host_event);
            local_model_health.set_on_change(Some(Arc::new(move || {
                he.emit(HostEventMessage::LocalModelHealthChanged);
            })));
        }

        let settings = load_settings(&paths)?;
        let synced_free_models = Mutex::new(HashMap::new());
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

        let initial_env = Arc::new(RuntimeEnv::build(
            BuildMode::Fresh {
                paths: paths.clone(),
                secrets,
            },
            RuntimeEnvBuildContext {
                generation: 1,
                settings: settings.clone(),
                resource_dir: resource_dir.as_ref(),
                rss: &rss,
                free_llm: &free_llm,
                free_translator: &free_translator,
                local_model_health: &local_model_health,
                host_event: &host_event,
                synced_free_models: &synced_free_models,
                persona_evolve_running: None,
                tokio_handle: Some(&tokio_handle),
            },
        )?);
        let env = RuntimeEnvHandle::new(initial_env);

        let tool_backend = Arc::new(CoreToolBackend::new(env.clone()));
        let pending_approvals: Arc<Mutex<HashMap<String, oneshot::Sender<bool>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let handle_slot = tauri_host_event
            .as_ref()
            .map(|a| a.handle_slot())
            .unwrap_or_else(|| Arc::new(Mutex::new(None)));
        let approval_cb = build_approval_callback(Arc::clone(&pending_approvals), handle_slot);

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

        let ui_prefs_for_gate = Arc::clone(&ui_prefs);
        let chrome_gate: ChromeDisconnectGate = Arc::new(move |today| {
            ui_prefs_for_gate
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .last_chrome_disconnect_prompt_date
                .as_deref()
                != Some(today)
        });

        let coordinator = Arc::new(
            TaskCoordinator::new(
                env.clone(),
                resource_dir.clone(),
                rss.clone(),
                Arc::clone(&host_event),
            )
            .with_chrome_disconnect_gate(chrome_gate)
            .with_free_llm(Arc::clone(&free_llm)),
        );
        let sync_status = coordinator.rss_status_handle();
        let active_search_status = coordinator.active_search_status_handle();
        let bookmark_sync_status = coordinator.bookmark_sync_status_handle();

        let local_probe_stop = Arc::new(AtomicBool::new(false));
        let local_probe_stop_notify = Arc::new(Notify::new());
        spawn_local_model_probe_thread(
            env.clone(),
            local_model_health.clone(),
            Arc::clone(&local_probe_stop),
            Arc::clone(&local_probe_stop_notify),
        );

        Ok(Self {
            env,
            resource_dir,
            rss,
            free_llm,
            free_translator,
            synced_free_models,
            free_service_health_cache: Mutex::new(crate::commands::FreeServiceHealthSummary::default()),
            local_model_health,
            local_probe_stop,
            local_probe_stop_notify,
            tool_backend,
            pi_host,
            pending_approvals,
            host_event,
            tauri_host_event,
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

    pub fn env_snapshot(&self) -> Arc<RuntimeEnv> {
        self.env.snapshot()
    }

    pub fn paths(&self) -> AppPaths {
        self.env.snapshot().paths.clone()
    }

    pub fn secrets(&self) -> SecretStore {
        self.env.snapshot().secrets.clone()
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

    pub fn free_llm(&self) -> Arc<FreeLlmClient> {
        Arc::clone(&self.free_llm)
    }

    pub fn free_translator(&self) -> Arc<FreeTranslator> {
        Arc::clone(&self.free_translator)
    }

    pub fn content_translator(&self) -> Result<ContentTranslator, StateError> {
        let env = self.env.snapshot();
        Ok(ContentTranslator::with_free_translator(
            Arc::clone(&self.free_translator),
            env.primary_only_llm.clone(),
        ))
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

    pub fn task_coordinator(&self) -> &Arc<TaskCoordinator> {
        &self.coordinator
    }

    pub fn host_event(&self) -> Arc<dyn HostEvent> {
        Arc::clone(&self.host_event)
    }

    pub fn is_syncing(&self) -> bool {
        self.coordinator.is_rss_sync_running()
    }

    /// Hot-reloads all storage-backed handles, services, runtime metadata, watcher, and scheduler
    /// onto `new_paths`. Rejects if RSS sync, active search, bookmark sync, or interest generation is running.
    pub async fn reload_storage_paths(
        self: &Arc<Self>,
        new_paths: AppPaths,
    ) -> Result<(), StateError> {
        self.coordinator
            .assert_idle_for_storage_reload()
            .map_err(StateError::Busy)?;

        self.stop_scheduler_and_watcher();
        let prev_env = self.env.snapshot();
        prev_env.wiki_updater.abort_and_shutdown().await;
        if let Err(err) = prev_env.db.checkpoint_wal() {
            warn!("failed to checkpoint SQLite WAL before storage reload: {err}");
        }

        ensure_default_configs(&new_paths)?;

        let new_secrets = SecretStore::encrypted_file(new_paths.secrets_path());
        let settings = load_settings(&new_paths)?;
        self.free_llm
            .rebind_cache_dir(new_paths.cache_dir())
            .await;
        self.free_translator
            .rebind_cache_dir(new_paths.cache_dir())
            .await;
        self.reconfigure_free_services(&new_paths, &settings, &new_secrets);

        let next_env = Arc::new(RuntimeEnv::build(
            BuildMode::Fresh {
                paths: new_paths.clone(),
                secrets: new_secrets,
            },
            RuntimeEnvBuildContext {
                generation: self.env.next_generation(),
                settings: settings.clone(),
                resource_dir: self.resource_dir.as_ref(),
                rss: &self.rss,
                free_llm: &self.free_llm,
                free_translator: &self.free_translator,
                local_model_health: &self.local_model_health,
                host_event: &self.host_event,
                synced_free_models: &self.synced_free_models,
                persona_evolve_running: Some(self.coordinator.persona_evolve_flag()),
                tokio_handle: None,
            },
        )?);
        let new_db = Arc::clone(&next_env.db);

        let new_ui_prefs = load_ui_prefs(&new_paths);
        crate::i18n::apply_locale_mode(crate::i18n::LocaleMode::from_preference(
            &new_ui_prefs.locale,
        ));
        let old_env = {
            let mut ui_prefs_guard = self.ui_prefs.lock().unwrap_or_else(|p| p.into_inner());
            crate::widget::cancel_pending_move_persist();
            let old = self.env.swap(next_env);
            *ui_prefs_guard = new_ui_prefs;
            old
        };
        old_env.social.webcli().shutdown_nonblocking();

        let new_pi_sessions = load_pi_sessions(&new_paths);
        *self.pi_sessions.lock().unwrap_or_else(|p| p.into_inner()) = new_pi_sessions;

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
        self.coordinator
            .reset_status_after_storage_reload(last_sync_at);

        if let Err(err) = self
            .pi_host
            .reload_skills(settings.extra_skill_dirs.clone())
            .await
        {
            warn!("failed to reload Pi skills after storage path switch: {err}");
        }

        self.restart_watcher(settings.corpus_dirs.clone());
        self.coordinator.restart_scheduler();

        Ok(())
    }

    pub fn attach_app_handle(&self, handle: AppHandle) {
        if let Some(adapter) = &self.tauri_host_event {
            adapter.attach_app_handle(handle);
        }
    }

    pub fn app_handle(&self) -> Option<AppHandle> {
        self.tauri_host_event
            .as_ref()
            .and_then(|a| a.app_handle())
    }

    pub fn wiki_updater(&self) -> WikiUpdater {
        self.env.snapshot().wiki_updater.clone()
    }

    pub fn feedback_service(&self) -> FeedbackService {
        self.env.snapshot().feedback.clone()
    }

    pub fn doc_studio_service(&self) -> DocStudioService {
        self.env.snapshot().doc_studio.clone()
    }

    /// Rebuilds LLM-dependent core services while reusing the resident `LocalInterestModel`,
    /// reloading `ContentProfileCatalog` in place, and hot-swapping `WikiUpdater`'s LLM.
    pub async fn refresh_clients(&self) -> Result<(), StateError> {
        let prev = self.env.snapshot();
        let settings = load_settings(&prev.paths)?;
        self.reconfigure_free_services(&prev.paths, &settings, &prev.secrets);

        let next_env = Arc::new(RuntimeEnv::build(
            BuildMode::RefreshClients { prev: &prev },
            RuntimeEnvBuildContext {
                generation: self.env.next_generation(),
                settings: settings.clone(),
                resource_dir: self.resource_dir.as_ref(),
                rss: &self.rss,
                free_llm: &self.free_llm,
                free_translator: &self.free_translator,
                local_model_health: &self.local_model_health,
                host_event: &self.host_event,
                synced_free_models: &self.synced_free_models,
                persona_evolve_running: Some(self.coordinator.persona_evolve_flag()),
                tokio_handle: None,
            },
        )?);
        self.env.swap(next_env);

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
        Ok(LlmRoutingPlan::build_cloud_probe_client(
            &settings,
            &secrets,
            base_url,
            model,
            api_key_input,
        )?)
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
            base_url_override.is_none() || same_url_origin(&resolved_base_url, &saved_base_url);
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
                if same_url_origin(&resolved_base_url, effective_llm_base_url) {
                    if let Some(k) = req
                        .and_then(|r| r.llm_api_key_input.as_deref())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        return Some(k.to_owned());
                    }
                    if same_url_origin(&resolved_base_url, &settings.llm_base_url)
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
        let _mig_guard = self.coordinator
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
        if self.coordinator.is_interest_gen_running()
            || self.is_syncing()
            || self.coordinator.is_active_search_running()
            || self.coordinator.is_bookmark_sync_running()
        {
            return Err(StateError::Busy(
                "存在正在运行的采集或关注点生成任务，请先中断或等待完成后再清除".to_owned(),
            ));
        }

        let prev = self.env.snapshot();
        let paths = &prev.paths;
        let existing_interests = load_interests(paths)?;

        prev.wiki_updater.abort_and_shutdown().await;

        let preserved_custom_keywords = existing_interests.custom_keywords.len();
        let reset_interests = InterestsConfig {
            directions: Vec::new(),
            custom_keywords: existing_interests.custom_keywords,
            pending_candidates: Vec::new(),
        };
        save_interests(paths, &reset_interests)?;
        save_profile(paths, &ProfileConfig::default())?;

        let wiki_dir = paths.wiki_dir();
        if wiki_dir.exists() {
            fs::remove_dir_all(&wiki_dir)?;
        }
        let wiki_cache_dir = paths.cache_dir().join("llm-wiki");
        if wiki_cache_dir.exists() {
            fs::remove_dir_all(&wiki_cache_dir)?;
        }
        paths.ensure_dirs()?;

        let settings = load_settings(paths)?;
        let new_wiki_store = Arc::new(WikiStore::open(paths)?);
        let next_env = Arc::new(RuntimeEnv::build(
            BuildMode::ReinitWiki {
                prev: &prev,
                new_wiki_store,
            },
            RuntimeEnvBuildContext {
                generation: self.env.next_generation(),
                settings,
                resource_dir: self.resource_dir.as_ref(),
                rss: &self.rss,
                free_llm: &self.free_llm,
                free_translator: &self.free_translator,
                local_model_health: &self.local_model_health,
                host_event: &self.host_event,
                synced_free_models: &self.synced_free_models,
                persona_evolve_running: Some(self.coordinator.persona_evolve_flag()),
                tokio_handle: None,
            },
        )?);
        self.env.swap(next_env);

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
            let _mig_guard = self.coordinator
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
            interests_ready: self.coordinator.has_interests_ready(),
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
        let routing =
            LlmRoutingPlan::resolve(&settings, &secrets, self.local_model_health.llm.clone());

        let free_routes = if routing.free_fallback_enabled() {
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
                let _ = sync_active_pi_models_manifest(&paths, &routing, &self.synced_free_models);
            }
        }
        let agent_free_routes: Vec<AgentFreeRoute> = free_routes
            .into_iter()
            .map(|r| AgentFreeRoute {
                provider_id: r.provider_id.to_string(),
                base_url: r.base_url,
                model_id: r.model_id,
            })
            .collect();
        let decision = routing.resolve_agent_tiers(&agent_free_routes);
        let to_pi = |tier: AgentTierEndpoint| match tier {
            AgentTierEndpoint::Local(ep) => PiProviderConfig {
                provider_id: LOCAL_PROVIDER_ID.to_owned(),
                base_url: ep.base_url,
                model_id: ep.model,
                api_key: ep.api_key,
                auth_header: ep.auth_header,
            },
            AgentTierEndpoint::Cloud(ep) => PiProviderConfig {
                provider_id: OPENROUTER_PROVIDER_ID.to_owned(),
                base_url: ep.base_url,
                model_id: ep.model,
                api_key: ep.api_key,
                auth_header: ep.auth_header,
            },
            AgentTierEndpoint::Free(r) => PiProviderConfig {
                provider_id: free_provider_id(&r.provider_id),
                base_url: r.base_url,
                model_id: r.model_id,
                api_key: String::new(),
                auth_header: false,
            },
        };
        Ok((to_pi(decision.primary), decision.fallback.map(to_pi)))
    }

    /// Builds an in-memory `PiProviderConfig` for a Pi Agent turn (never persisted to disk).
    pub async fn build_pi_provider_config(&self) -> Result<PiProviderConfig, StateError> {
        Ok(self.build_pi_provider_configs().await?.0)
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
        if !self.coordinator.has_interests_ready() {
            let state = Arc::clone(self);
            let reason = reason.to_owned();
            tokio::spawn(async move {
                state.task_coordinator()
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
        if self.coordinator.is_storage_migration_running() {
            return Err("存储目录正在切换中，请等待切换完成后再开始同步".to_owned());
        }
        if !self.coordinator.has_interests_ready() {
            let msg = if self.coordinator.is_interest_gen_running() {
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

        let result = self.coordinator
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
}

impl Drop for AppState {
    fn drop(&mut self) {
        self.local_probe_stop.store(true, Ordering::SeqCst);
        self.local_model_health.unhealthy_notify().notify_waiters();
        self.local_probe_stop_notify.notify_waiters();
    }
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

pub(super) fn sync_active_pi_models_manifest(
    paths: &AppPaths,
    routing: &LlmRoutingPlan,
    synced_free_models: &Mutex<HashMap<String, Vec<String>>>,
) -> Result<(), StateError> {
    let mut free_map = synced_free_models
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    let mut custom_providers = Vec::new();
    if let Some(local) = routing.local_endpoint() {
        custom_providers.push(PiStaticProviderEntry {
            provider_id: LOCAL_PROVIDER_ID.to_owned(),
            base_url: local.base_url.clone(),
            api: OPENAI_COMPLETIONS_API.to_owned(),
            auth_header: local.auth_header,
            models: vec![local.model.clone()],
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
    let cloud = routing.cloud_endpoint();
    sync_pi_models_manifest(
        &paths.pi_agent_dir(),
        &cloud.base_url,
        &cloud.model,
        &custom_providers,
    )?;
    Ok(())
}

pub(super) fn build_asr_config(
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

pub(super) fn build_local_asr_config(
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

