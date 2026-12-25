use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use free_llm::FreeLlmClient;

use crate::config::WaterfallConfig;
use crate::error::TranslateError;
use crate::orchestrator::WaterfallOrchestrator;
#[cfg(feature = "persistence-json")]
use crate::ports::JsonFileHealthStore;
use crate::ports::{
    InMemoryHealthStore, ReqwestTransport, SharedClock, SharedHealthStore, SharedRng,
    SharedTransport, SystemClock, SystemRng,
};
use crate::types::{
    BatchSlotOutcome, HealthSnapshot, TranslateBatchRequest, TranslateRequest, TranslateResponse,
};

#[derive(Default)]
pub struct FreeTranslatorBuilder {
    config: Option<WaterfallConfig>,
    public_transport: Option<SharedTransport>,
    self_hosted_transport: Option<SharedTransport>,
    clock: Option<SharedClock>,
    rng: Option<SharedRng>,
    health_store: Option<SharedHealthStore>,
    free_llm: Option<Arc<FreeLlmClient>>,
}

impl FreeTranslatorBuilder {
    pub fn config(mut self, config: WaterfallConfig) -> Self {
        self.config = Some(config);
        self
    }

    pub fn public_transport(mut self, transport: SharedTransport) -> Self {
        self.public_transport = Some(transport);
        self
    }

    pub fn self_hosted_transport(mut self, transport: SharedTransport) -> Self {
        self.self_hosted_transport = Some(transport);
        self
    }

    pub fn clock(mut self, clock: SharedClock) -> Self {
        self.clock = Some(clock);
        self
    }

    pub fn rng(mut self, rng: SharedRng) -> Self {
        self.rng = Some(rng);
        self
    }

    pub fn health_store(mut self, store: SharedHealthStore) -> Self {
        self.health_store = Some(store);
        self
    }

    pub fn free_llm(mut self, client: Arc<FreeLlmClient>) -> Self {
        self.free_llm = Some(client);
        self
    }

    pub fn build(self) -> Result<FreeTranslator, TranslateError> {
        let config = self.config.unwrap_or_default();
        if config.total_timeout.is_zero() {
            return Err(TranslateError::InvalidInput("total_timeout must be > 0"));
        }
        let public_transport = match self.public_transport {
            Some(t) => t,
            None => Arc::new(
                ReqwestTransport::public_only()
                    .map_err(|_| TranslateError::InvalidInput("failed to init public transport"))?,
            ),
        };
        let self_hosted_transport = match self.self_hosted_transport {
            Some(t) => t,
            None => Arc::new(ReqwestTransport::self_hosted().map_err(|_| {
                TranslateError::InvalidInput("failed to init self-hosted transport")
            })?),
        };
        let clock = self.clock.unwrap_or_else(|| Arc::new(SystemClock));
        let rng = self.rng.unwrap_or_else(|| Arc::new(SystemRng));
        let health_store = self.health_store.unwrap_or_else(|| {
            #[cfg(feature = "persistence-json")]
            if let Some(ref path) = config.persist_path {
                return Arc::new(JsonFileHealthStore::new(path.clone()));
            }
            Arc::new(InMemoryHealthStore)
        });
        let orchestrator = WaterfallOrchestrator::new(
            config,
            public_transport,
            self_hosted_transport,
            clock,
            rng,
            health_store,
            self.free_llm,
        );
        Ok(FreeTranslator { orchestrator })
    }
}

/// Deep module entrypoint for multi-tier zero-config free translation.
#[derive(Clone)]
pub struct FreeTranslator {
    orchestrator: WaterfallOrchestrator,
}

impl FreeTranslator {
    pub fn new(config: WaterfallConfig) -> Result<Self, TranslateError> {
        Self::builder().config(config).build()
    }

    pub fn builder() -> FreeTranslatorBuilder {
        FreeTranslatorBuilder::default()
    }

    pub async fn translate(
        &self,
        req: TranslateRequest,
    ) -> Result<TranslateResponse<String>, TranslateError> {
        self.orchestrator.translate(req).await
    }

    pub async fn translate_batch(
        &self,
        req: TranslateBatchRequest,
    ) -> Result<TranslateResponse<Vec<String>>, TranslateError> {
        self.orchestrator.translate_batch(req).await
    }

    /// Translates a batch and preserves every succeeded slot even when individual slots fail.
    pub async fn translate_batch_slots(
        &self,
        req: TranslateBatchRequest,
    ) -> Result<BatchSlotOutcome, TranslateError> {
        self.orchestrator.translate_batch_slots(req).await
    }

    pub async fn health_snapshot(&self) -> HealthSnapshot {
        self.orchestrator.health_snapshot().await
    }

    /// Hot-updates runtime configuration in place without losing EMA metrics or cooldowns.
    pub fn reconfigure(&self, config: WaterfallConfig) {
        self.orchestrator.reconfigure(config);
    }

    /// Atomically rebinds health persistence to `<new_cache_dir>/free-translate-health.json`.
    pub async fn rebind_cache_dir(&self, new_cache_dir: PathBuf) {
        self.orchestrator.rebind_cache_dir(new_cache_dir).await;
    }

    /// Clears cooldowns across Tier 1, Tier 2, and Tier 3 compactBatch circuit breakers.
    pub async fn reset_cooldowns(&self) {
        self.orchestrator.reset_cooldowns().await;
    }

    pub async fn reset_strategy_memory(&self, provider_id: Option<&str>) {
        self.orchestrator.reset_strategy_memory(provider_id).await;
    }

    pub fn config(&self) -> WaterfallConfig {
        self.orchestrator.config()
    }

    pub fn elapsed_hint(&self) -> Duration {
        self.orchestrator.config().total_timeout
    }
}
