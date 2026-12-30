//! OpenAI-compatible LLM client (`/chat/completions`) supporting text, robust JSON parsing,
//! reasoning-model responses, and SSE streaming.

mod client;
mod health;
mod limiter;
mod routing;
mod sanitize;
#[cfg(test)]
mod tests;

pub use ideadig_connectors::is_loopback_url;

pub use client::{ChatMessage, LlmClient, LlmJsonTrace};
pub use health::{
    DEGRADED_LLM_NOTICE_KEY, LocalHealthSlot, LocalModelHealthRegistry, ModelSlotKind,
    record_degraded_llm_notice, record_total_llm_failure, take_degraded_llm_notice,
    take_total_llm_failure,
};
pub use limiter::{
    ConcurrencyBackoff, DEFAULT_LLM_INITIAL_CONCURRENCY, LLM_CONCURRENCY_BACKOFF_STEP,
    LlmConcurrencyLimiter, LlmConcurrencyPermit, LlmPriority, LocalGpuPriorityLimiter,
    MIN_LLM_CONCURRENCY, current_llm_priority, has_held_local_gpu_permit,
    step_down_llm_concurrency, with_llm_priority,
};
pub use routing::{
    AgentFreeRoute, AgentRoutingDecision, AgentTierEndpoint, LlmRoutingPlan, ResolvedLlmEndpoint,
};
pub use sanitize::{extract_json_payload, strip_think_tags};
