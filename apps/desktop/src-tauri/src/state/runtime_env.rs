//! Single generation-scoped immutable runtime snapshot (`RuntimeEnv`) shared across
//! `AppState`, `TaskCoordinator`, `CoreToolBackend`, and the local model recovery probe.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use free_llm::FreeLlmClient;
use free_translate::FreeTranslator;
use ideadig_connectors::{RssConnector, SocialConnector};
use ideadig_core::{
    AppPaths, ColdStartService, ContentProfileCatalog, DailySyncService, Database,
    DocStudioService, FeedPoolAndFeedback, FeedbackService, InterestDomain, LlmClient,
    LlmRoutingPlan, LocalInterestModel, LocalModelHealthRegistry, RecommenderPipeline,
    SecretStore, Settings, TextEncoder, WikiStore, WikiUpdater,
};

use super::{
    StateError, build_asr_config, build_local_asr_config, sync_active_pi_models_manifest,
};
use crate::host_event::HostEvent;

/// Immutable generation-stamped snapshot of IdeaDig's storage- and LLM-backed services.
///
/// Readers clone a single `Arc<RuntimeEnv>` via [`RuntimeEnvHandle::snapshot`] so every handle
/// observed inside one operation belongs to the same generation.
pub struct RuntimeEnv {
    pub generation: u64,
    pub paths: AppPaths,
    pub secrets: SecretStore,
    pub settings: Settings,
    pub routing: LlmRoutingPlan,
    pub db: Arc<Database>,
    pub wiki_store: Arc<WikiStore>,
    pub social: Arc<SocialConnector>,
    pub llm: LlmClient,
    pub primary_only_llm: LlmClient,
    pub free_translator: Arc<FreeTranslator>,
    pub wiki_updater: WikiUpdater,
    pub feedback: FeedbackService,
    pub doc_studio: DocStudioService,
    pub interest_model: Arc<LocalInterestModel>,
    pub profile_catalog: Arc<ContentProfileCatalog>,
    pub interest_domain: Arc<InterestDomain>,
    pub feed_pool: Arc<FeedPoolAndFeedback>,
    pub recommender_pipeline: Arc<RecommenderPipeline>,
    pub daily_sync: DailySyncService,
    pub cold_start: ColdStartService,
}

/// Shared atomic handle replacing the 28 mirrored field-level `RwLock`s across `AppState`,
/// `TaskCoordinator`, `CoreToolBackend`, and `state::local_probe`.
#[derive(Clone)]
pub struct RuntimeEnvHandle {
    inner: Arc<RwLock<Arc<RuntimeEnv>>>,
    next_gen: Arc<AtomicU64>,
}

impl RuntimeEnvHandle {
    pub fn new(initial: Arc<RuntimeEnv>) -> Self {
        let next = initial.generation.saturating_add(1);
        Self {
            inner: Arc::new(RwLock::new(initial)),
            next_gen: Arc::new(AtomicU64::new(next)),
        }
    }

    pub fn snapshot(&self) -> Arc<RuntimeEnv> {
        Arc::clone(&self.inner.read().unwrap_or_else(|p| p.into_inner()))
    }

    pub fn swap(&self, next: Arc<RuntimeEnv>) -> Arc<RuntimeEnv> {
        let mut guard = self.inner.write().unwrap_or_else(|p| p.into_inner());
        std::mem::replace(&mut *guard, next)
    }

    pub fn next_generation(&self) -> u64 {
        self.next_gen.fetch_add(1, Ordering::Relaxed)
    }
}

/// Explicit lifecycle modes covering all 4 runtime assembly paths.
pub enum BuildMode<'a> {
    /// Opens fresh stores, resident models, and a single `WikiUpdater` (`bootstrap`, `reload_storage_paths`).
    Fresh {
        paths: AppPaths,
        secrets: SecretStore,
    },
    /// Reuses stores, resident models, and the existing `WikiUpdater` via in-place `set_llm` (`refresh_clients`).
    RefreshClients { prev: &'a RuntimeEnv },
    /// Reuses DB/social/models after disk Wiki reset and spawns one new `WikiUpdater` on `new_wiki_store`.
    ReinitWiki {
        prev: &'a RuntimeEnv,
        new_wiki_store: Arc<WikiStore>,
    },
}

/// Process-lifetime handles passed into [`RuntimeEnv::build`].
pub struct RuntimeEnvBuildContext<'a> {
    pub generation: u64,
    pub settings: Settings,
    pub resource_dir: Option<&'a PathBuf>,
    pub rss: &'a RssConnector,
    pub free_llm: &'a Arc<FreeLlmClient>,
    pub free_translator: &'a Arc<FreeTranslator>,
    pub local_model_health: &'a LocalModelHealthRegistry,
    pub host_event: &'a Arc<dyn HostEvent>,
    pub synced_free_models: &'a Mutex<HashMap<String, Vec<String>>>,
    pub persona_evolve_running: Option<Arc<AtomicBool>>,
    pub tokio_handle: Option<&'a tokio::runtime::Handle>,
}

impl RuntimeEnv {
    /// Assembles a complete generation-scoped [`RuntimeEnv`] snapshot for the requested [`BuildMode`].
    pub fn build(mode: BuildMode<'_>, ctx: RuntimeEnvBuildContext<'_>) -> Result<Self, StateError> {
        let settings = ctx.settings;
        let resource_dir_opt = ctx.resource_dir.cloned();

        let (paths, secrets, db, wiki_store, social, routing, llm, primary_only_llm, wiki_updater, interest_model, profile_catalog) =
            match mode {
                BuildMode::Fresh { paths, secrets } => {
                    let db = Arc::new(Database::open(&paths.db_path())?);
                    if let Some(dir) = ctx.resource_dir {
                        let opml_path = dir.join("opml/bestblogs.opml");
                        match std::fs::read_to_string(&opml_path) {
                            Ok(xml) => match db.sync_builtin_opml(&xml) {
                                Ok(outcome) => {
                                    tracing::info!(?outcome, "builtin OPML sync finished");
                                }
                                Err(err) => {
                                    tracing::warn!(
                                        path = %opml_path.display(),
                                        "builtin OPML sync failed: {err}"
                                    );
                                }
                            },
                            Err(err) => {
                                tracing::warn!(
                                    path = %opml_path.display(),
                                    "builtin OPML file unavailable: {err}"
                                );
                            }
                        }
                    }
                    let wiki_store = Arc::new(WikiStore::open(&paths)?);
                    let social = Arc::new(
                        SocialConnector::new(paths.cache_dir().join("webcli"), paths.adapters_dir())?
                            .with_vidcli_temp_dir(paths.cache_dir().join("vidcli_tmp")),
                    );
                    social.set_media_dir(paths.media_dir());
                    social.set_diting_auto_update(settings.diting_auto_update);
                    let routing = LlmRoutingPlan::resolve(
                        &settings,
                        &secrets,
                        ctx.local_model_health.llm.clone(),
                    );
                    sync_active_pi_models_manifest(&paths, &routing, ctx.synced_free_models)?;
                    let llm = routing.build_general_client(Arc::clone(ctx.free_llm))?;
                    let primary_only_llm = routing.build_primary_only_client()?;
                    social.set_asr_config(build_asr_config(&settings, &secrets)?);
                    social.set_local_asr_config(build_local_asr_config(
                        &settings,
                        &secrets,
                        &ctx.local_model_health.asr,
                        ctx.host_event,
                    )?);
                    let interest_model = Arc::new(LocalInterestModel::load_bundled(
                        &db,
                        ctx.resource_dir.map(PathBuf::as_path),
                        Some(&paths.root),
                    )?);
                    let wiki_updater = spawn_wiki_updater(
                        ctx.tokio_handle,
                        Arc::clone(&wiki_store),
                        Arc::clone(&db),
                        paths.clone(),
                        llm.clone(),
                        Some(interest_model.encoder()),
                    );
                    let profile_catalog = Arc::new(ContentProfileCatalog::load(
                        paths.clone(),
                        resource_dir_opt.clone(),
                    )?);
                    (
                        paths,
                        secrets,
                        db,
                        wiki_store,
                        social,
                        routing,
                        llm,
                        primary_only_llm,
                        wiki_updater,
                        interest_model,
                        profile_catalog,
                    )
                }
                BuildMode::RefreshClients { prev } => {
                    let paths = prev.paths.clone();
                    let secrets = prev.secrets.clone();
                    let db = Arc::clone(&prev.db);
                    let wiki_store = Arc::clone(&prev.wiki_store);
                    let social = Arc::clone(&prev.social);
                    let routing = LlmRoutingPlan::resolve(
                        &settings,
                        &secrets,
                        ctx.local_model_health.llm.clone(),
                    );
                    sync_active_pi_models_manifest(&paths, &routing, ctx.synced_free_models)?;
                    let llm = routing.build_general_client(Arc::clone(ctx.free_llm))?;
                    let primary_only_llm = routing.build_primary_only_client()?;
                    social.set_asr_config(build_asr_config(&settings, &secrets)?);
                    social.set_local_asr_config(build_local_asr_config(
                        &settings,
                        &secrets,
                        &ctx.local_model_health.asr,
                        ctx.host_event,
                    )?);
                    // Preserve the single WikiUpdater worker; swap its LLM in place.
                    prev.wiki_updater.set_llm(llm.clone());
                    let wiki_updater = prev.wiki_updater.clone();
                    let interest_model = Arc::clone(&prev.interest_model);
                    let profile_catalog = Arc::clone(&prev.profile_catalog);
                    let _ = profile_catalog.reload();
                    (
                        paths,
                        secrets,
                        db,
                        wiki_store,
                        social,
                        routing,
                        llm,
                        primary_only_llm,
                        wiki_updater,
                        interest_model,
                        profile_catalog,
                    )
                }
                BuildMode::ReinitWiki {
                    prev,
                    new_wiki_store,
                } => {
                    let paths = prev.paths.clone();
                    let secrets = prev.secrets.clone();
                    let db = Arc::clone(&prev.db);
                    let social = Arc::clone(&prev.social);
                    let routing = LlmRoutingPlan::resolve(
                        &settings,
                        &secrets,
                        ctx.local_model_health.llm.clone(),
                    );
                    let llm = routing.build_general_client(Arc::clone(ctx.free_llm))?;
                    let primary_only_llm = routing.build_primary_only_client()?;
                    let wiki_updater = spawn_wiki_updater(
                        ctx.tokio_handle,
                        Arc::clone(&new_wiki_store),
                        Arc::clone(&db),
                        paths.clone(),
                        llm.clone(),
                        Some(prev.interest_model.encoder()),
                    );
                    let interest_model = Arc::clone(&prev.interest_model);
                    let profile_catalog = Arc::clone(&prev.profile_catalog);
                    let _ = profile_catalog.reload();
                    (
                        paths,
                        secrets,
                        db,
                        new_wiki_store,
                        social,
                        routing,
                        llm,
                        primary_only_llm,
                        wiki_updater,
                        interest_model,
                        profile_catalog,
                    )
                }
            };

        let feedback = FeedbackService::new(
            paths.clone(),
            Arc::clone(&db),
            Some(wiki_updater.clone()),
        );
        let doc_studio = DocStudioService::new(
            paths.clone(),
            Arc::clone(&db),
            llm.clone(),
            Some(Arc::clone(&wiki_store)),
        );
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
        let mut daily_sync = DailySyncService::new(
            paths.clone(),
            Arc::clone(&db),
            llm.clone(),
            ctx.rss.clone(),
            Some((*social).clone()),
            Some(Arc::clone(&wiki_store)),
            Some(feedback.clone()),
        )
        .with_resource_dir(resource_dir_opt)
        .with_interest_model(Arc::clone(&interest_model))
        .with_content_profile_catalog(Arc::clone(&profile_catalog));
        if let Some(flag) = ctx.persona_evolve_running {
            daily_sync = daily_sync.with_persona_evolve_flag(flag);
        }

        Ok(Self {
            generation: ctx.generation,
            paths,
            secrets,
            settings,
            routing,
            db,
            wiki_store,
            social,
            llm,
            primary_only_llm,
            free_translator: Arc::clone(ctx.free_translator),
            wiki_updater,
            feedback,
            doc_studio,
            interest_model,
            profile_catalog,
            interest_domain,
            feed_pool,
            recommender_pipeline,
            daily_sync,
            cold_start,
        })
    }
}

fn spawn_wiki_updater(
    tokio_handle: Option<&tokio::runtime::Handle>,
    store: Arc<WikiStore>,
    db: Arc<Database>,
    paths: AppPaths,
    llm: LlmClient,
    encoder: Option<Arc<dyn TextEncoder>>,
) -> WikiUpdater {
    if let Some(handle) = tokio_handle {
        let _enter = handle.enter();
        WikiUpdater::spawn_with_encoder(store, db, paths, llm, encoder)
    } else {
        WikiUpdater::spawn_with_encoder(store, db, paths, llm, encoder)
    }
}
