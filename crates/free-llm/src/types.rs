use std::borrow::Cow;
use std::path::PathBuf;
use std::time::Duration;

use futures_util::stream::BoxStream;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

/// Provider identifier supporting both built-in static IDs and dynamically discovered IDs.
pub type ProviderId = Cow<'static, str>;

/// Task profile governing provider capability admission and trust boundaries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LlmTaskProfile {
    /// General reasoning (cold start, scoring, reranking, persona evolution, deep analysis, wiki, studio).
    LongGeneral {
        needs_json: bool,
        estimated_input_chars: usize,
        allow_unvetted_discovered: bool,
    },
    /// Public-article compact batch or sentinel-slot translation.
    BatchTranslation {
        segment_count: usize,
        total_codepoints: usize,
    },
    /// Public-article single-sentence translation or synthetic health probe.
    ShortScalar { codepoints: usize },
}

/// Chat message role compatible with OpenAI chat completions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChatRole {
    System,
    User,
    Assistant,
    Tool,
}

/// A single chat message sent to a free LLM provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: ChatRole,
    pub content: String,
}

impl ChatMessage {
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: ChatRole::System,
            content: content.into(),
        }
    }

    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: ChatRole::User,
            content: content.into(),
        }
    }
}

/// Outbound chat completion or streaming request.
#[derive(Debug, Clone)]
pub struct ChatRequest {
    pub messages: Vec<ChatMessage>,
    pub profile: LlmTaskProfile,
    pub max_tokens: Option<u32>,
    pub temperature: Option<f32>,
    pub tools: Option<serde_json::Value>,
    pub timeout: Option<Duration>,
    pub cancel: Option<CancellationToken>,
}

/// Failure classification aligned with FluentRead's five-category backoff table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FailureCategory {
    Request,
    RateLimit,
    Quota,
    Blocked,
    Unavailable,
}

/// Sanitized record of a single provider/model attempt (no response bodies or prompts).
#[derive(Debug, Clone, Serialize)]
pub struct AttemptTrace {
    pub provider_id: ProviderId,
    pub model_id: String,
    pub status: Option<u16>,
    pub category: Option<FailureCategory>,
    pub elapsed: Duration,
    pub reason: &'static str,
}

/// Completed non-streaming chat response.
#[derive(Debug, Clone)]
pub struct ChatResponse {
    pub content: String,
    pub provider_id: ProviderId,
    pub model_id: String,
    pub resolved_model: Option<String>,
    pub elapsed: Duration,
    pub attempts: Vec<AttemptTrace>,
}

/// Active streaming chat response after the first non-empty visible chunk has arrived.
pub struct FreeLlmStream {
    pub provider_id: ProviderId,
    pub model_id: String,
    pub elapsed_to_first_chunk: Duration,
    pub attempts: Vec<AttemptTrace>,
    pub chunks: BoxStream<'static, Result<String, FreeLlmError>>,
}

/// Sanitized error returned by `FreeLlmClient`.
#[derive(Debug, thiserror::Error)]
pub enum FreeLlmError {
    #[error("invalid request: {0}")]
    InvalidInput(&'static str),
    #[error("free LLM service is disabled")]
    Disabled,
    #[error("free LLM request cancelled")]
    Cancelled,
    #[error("endpoint discovery failed: {0}")]
    DiscoveryFailed(&'static str),
    #[error("all free LLM providers exhausted (retry_after: {earliest_retry_after:?}, attempts: {})", attempts.len())]
    AllProvidersExhausted {
        earliest_retry_after: Option<Duration>,
        attempts: Vec<AttemptTrace>,
    },
    #[error("stream interrupted on {provider_id}: {reason}")]
    StreamInterrupted {
        provider_id: ProviderId,
        reason: &'static str,
    },
}

/// Static route candidate exposed to embedded Agent hosts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AgentRoute {
    pub provider_id: ProviderId,
    pub base_url: String,
    pub model_id: String,
    pub supports_tools: bool,
    pub weight_tenths_percent: u16,
}

/// Per-provider health summary exposed to UI and diagnostics.
#[derive(Debug, Clone, Default, Serialize)]
pub struct ProviderHealthSnapshot {
    pub provider_id: ProviderId,
    pub weight_tenths_percent: u16,
    pub failures: u32,
    pub retry_at_ms: u64,
    pub cooling_models: usize,
    pub supports_tools: bool,
    pub is_discovered: bool,
}

/// Aggregate health snapshot across built-in and discovered providers.
#[derive(Debug, Clone, Default, Serialize)]
pub struct FreeLlmHealthSnapshot {
    pub captured_at_ms: u64,
    pub available_providers: usize,
    pub cooling_providers: usize,
    pub discovered_count: usize,
    pub last_discovery_ms: Option<u64>,
    pub providers: Vec<ProviderHealthSnapshot>,
}

/// Runtime configuration for `FreeLlmClient`.
#[derive(Debug, Clone)]
pub struct FreeLlmConfig {
    pub enabled: bool,
    pub auto_discover: bool,
    pub max_long_concurrency: usize,
    pub transient_cooldown_base: Duration,
    pub default_attempt_timeout_cap: Duration,
    pub ai_horde_models_ttl: Duration,
    pub pollinations_min_interval: Duration,
    pub flopmesh_rpm: usize,
    pub cache_dir: Option<PathBuf>,
}

impl Default for FreeLlmConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            auto_discover: true,
            max_long_concurrency: 4,
            transient_cooldown_base: Duration::from_secs(60),
            default_attempt_timeout_cap: Duration::from_secs(60),
            ai_horde_models_ttl: Duration::from_secs(60),
            pollinations_min_interval: Duration::from_millis(45_000),
            flopmesh_rpm: 30,
            cache_dir: None,
        }
    }
}

/// Metadata for a temporary zero-registration bearer token (used by FLOPMesh).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedTempToken {
    pub token: String,
    pub expires_at_ms: u64,
}

/// Persisted EMA and cooldown state for a single provider or model bucket.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PersistedMetrics {
    pub reliability: Option<f64>,
    pub latency_ms: Option<f64>,
    pub observed_at_ms: u64,
    pub failures: u32,
    pub retry_at_ms: u64,
    pub generation: u64,
    #[serde(default)]
    pub last_used_ms: u64,
    #[serde(default)]
    pub supports_tools: Option<bool>,
}

/// Full JSON snapshot persisted to `<cache_dir>/free-llm-health.json`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PersistedHealth {
    #[serde(default)]
    pub providers: std::collections::BTreeMap<String, PersistedMetrics>,
    #[serde(default)]
    pub models: std::collections::BTreeMap<String, PersistedMetrics>,
    #[serde(default)]
    pub flopmesh_token: Option<CachedTempToken>,
    #[serde(default)]
    pub updated_at_ms: u64,
}

/// Active auto-discovered endpoint verified by `/models` and synthetic `"Reply OK"` probe.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiscoveredEndpoint {
    pub id: ProviderId,
    pub base_url: String,
    pub chat_url: String,
    pub models_url: String,
    pub models: Vec<String>,
    pub base_weight: f64,
    pub probe_latency_ms: f64,
    pub discovered_at_ms: u64,
    #[serde(default)]
    pub supports_tools: bool,
}

/// Full JSON snapshot persisted to `<cache_dir>/free-llm-discovered.json`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PersistedDiscovery {
    #[serde(default)]
    pub etag: Option<String>,
    #[serde(default)]
    pub last_checked_ms: u64,
    #[serde(default)]
    pub endpoints: Vec<DiscoveredEndpoint>,
}

/// Summary returned by manual or background endpoint discovery runs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct DiscoveryReport {
    pub etag: Option<String>,
    pub not_modified: bool,
    pub candidates_found: usize,
    pub probed_count: usize,
    pub active_count: usize,
    pub checked_at_ms: u64,
}
