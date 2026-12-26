//! In-process multi-tier zero-config free translation module.

pub mod client;
pub mod config;
pub mod error;
pub mod orchestrator;
pub mod ports;
pub mod providers;
pub mod scheduler;
pub mod text;
pub mod types;

use std::sync::Arc;

pub use client::{FreeTranslator, FreeTranslatorBuilder};
pub use tokio_util::sync::CancellationToken;
pub use config::{Tier1Config, Tier1Mode, Tier2Config, Tier3Config, WaterfallConfig};
pub use error::{EngineError, TranslateError, classify_http_status, parse_retry_after};
pub use orchestrator::{InFlightDeduper, RECOVERY_CONCURRENCY, WaterfallOrchestrator};
#[cfg(feature = "persistence-json")]
pub use ports::JsonFileHealthStore;
pub use ports::{
    BoxFuture, Clock, HEALTH_LOAD_TIMEOUT, HEALTH_SAVE_THROTTLE, HealthLoadResult, HealthStore,
    HttpError, HttpMethod, HttpRequest, HttpResponse, HttpTransport, InMemoryHealthStore,
    ReqwestTransport, RngSource, SharedClock, SharedHealthStore, SharedRng, SharedTransport,
    SystemClock, SystemRng,
};
pub use providers::tier2_pool::{
    build_all_engines as build_tier2_all_engines,
    build_group_a_engines as build_tier2_group_a_engines,
    build_group_b_engines as build_tier2_group_b_engines,
    candidate_for_engine as tier2_candidate_for_engine, find_engine as find_tier2_engine,
};
pub use providers::tier3_llm::{
    COMPACT_BATCH_CIRCUIT_MS, COMPACT_BATCH_MAX_CODEPOINTS, COMPACT_BATCH_MAX_SEGMENTS,
    Tier3LlmAdapter,
};
pub use providers::{
    BatchTranslationEngine, LlmPromptPayload, LlmProvider, Tier2EngineDeps, TranslationEngine,
};
pub use scheduler::{GoogleGateLease, GoogleRequestGate};
pub use text::{
    PlaceholderCodec, PlaceholderError, contains_frterm_token, verify_placeholder_multiset,
};
pub use types::{
    AttemptTrace, BatchMode, BatchSlotOutcome, EngineContext, FailureCategory, HealthSnapshot,
    LangCode, PersistedHealth, PersistedMetrics, PersistedStrategyEntry, PersistedStrategyState,
    PoolRoutingMode, Priority, ProviderId, ProviderWeightSnapshot, TierKind, TranslateBatchRequest,
    TranslateRequest, TranslateResponse, TransportLease,
};

/// External test hook to invoke any registered Tier 2 engine's scalar path directly.
pub async fn translate_tier2_engine_scalar(
    engine: &Arc<dyn TranslationEngine>,
    text: &str,
    ctx: &EngineContext<'_>,
) -> Result<String, EngineError> {
    engine.translate_scalar(text, ctx).await
}

/// External test hook to invoke any registered Tier 2 engine's native batch path directly.
pub async fn translate_tier2_engine_batch(
    engine: &Arc<dyn TranslationEngine>,
    texts: &[String],
    image_label_slots: Option<&[usize]>,
    ctx: &EngineContext<'_>,
) -> Result<Vec<String>, EngineError> {
    let Some(batch) = engine.as_batch() else {
        return Err(EngineError::classified(
            engine.id(),
            FailureCategory::Request,
            None,
            None,
            "engine does not support native batch",
        ));
    };
    batch
        .translate_native_batch(texts, image_label_slots, ctx)
        .await
}
