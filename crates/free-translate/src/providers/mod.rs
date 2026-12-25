pub mod tier1_deepl;
pub mod tier2_pool;
pub mod tier3_llm;

use std::time::Duration;

use crate::error::EngineError;
use crate::ports::{BoxFuture, SharedClock, SharedRng, SharedTransport};
use crate::scheduler::GoogleRequestGate;
use crate::types::{EngineContext, LangCode};

/// Dependencies injected into Tier 2 engines (production or Wiremock test doubles).
#[derive(Clone)]
pub struct Tier2EngineDeps {
    pub transport: SharedTransport,
    pub clock: SharedClock,
    pub rng: SharedRng,
    pub google_gate: GoogleRequestGate,
    pub mymemory_email: Option<String>,
}

/// Prompt payload passed to Tier 3 `LlmProvider` implementations.
#[derive(Debug, Clone)]
pub struct LlmPromptPayload<'a> {
    pub system_instruction: Option<&'a str>,
    pub user_prompt: &'a str,
    pub max_tokens: Option<u32>,
    pub expects_compact_batch: bool,
}

/// Object-safe trait implemented by every Tier 1/Tier 2 translation engine.
pub trait TranslationEngine: Send + Sync + 'static {
    fn id(&self) -> &'static str;
    fn label(&self) -> &'static str;
    fn default_weight(&self) -> f64;
    fn max_concurrency(&self) -> usize {
        1
    }
    fn min_interval(&self) -> Duration {
        Duration::from_millis(300)
    }
    fn supports_direction(&self, source: &LangCode, target: &LangCode) -> bool;
    fn translate_scalar<'a>(
        &'a self,
        text: &'a str,
        ctx: &'a EngineContext<'a>,
    ) -> BoxFuture<'a, Result<String, EngineError>>;
    fn as_batch(&self) -> Option<&dyn BatchTranslationEngine> {
        None
    }
}

/// Extension trait for engines supporting native multi-slot batch translation.
pub trait BatchTranslationEngine: TranslationEngine {
    fn translate_native_batch<'a>(
        &'a self,
        texts: &'a [String],
        image_label_slots: Option<&'a [usize]>,
        ctx: &'a EngineContext<'a>,
    ) -> BoxFuture<'a, Result<Vec<String>, EngineError>>;
}

/// Object-safe trait implemented by Tier 3 LLM translation adapters.
pub trait LlmProvider: Send + Sync + 'static {
    fn id(&self) -> &'static str;
    fn base_weight(&self) -> f64;
    fn default_attempt_timeout(&self) -> Duration;
    fn supports_multi_segment(&self) -> bool {
        true
    }
    fn try_acquire_local_gate(&self, _now_ms: u64) -> bool {
        true
    }
    fn complete_translation<'a>(
        &'a self,
        prompt: LlmPromptPayload<'a>,
        ctx: &'a EngineContext<'a>,
    ) -> BoxFuture<'a, Result<String, EngineError>>;
}
