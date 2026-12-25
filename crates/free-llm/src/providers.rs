use std::borrow::Cow;
use std::time::Duration;

use crate::types::LlmTaskProfile;

/// Built-in provider tier controlling routing priority and agent eligibility.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderTier {
    Mainstream,
    Fallback,
}

/// Static definition of one of the 7 built-in zero-registration providers.
#[derive(Debug, Clone)]
pub struct BuiltinProviderSpec {
    pub id: &'static str,
    pub tier: ProviderTier,
    pub base_url: &'static str,
    pub chat_url: &'static str,
    pub models_url: Option<&'static str>,
    pub key_url: Option<&'static str>,
    pub default_models: &'static [&'static str],
    pub base_weight: f64,
    pub short_timeout: Duration,
    pub compact_batch_max_segments: usize,
    pub compact_batch_max_codepoints: usize,
    pub default_supports_tools: bool,
    pub requires_temp_key: bool,
    pub ai_horde_mode: bool,
    pub pollinations_mode: bool,
}

pub const FLOPMESH_ORIGIN_HOST: &str = "api.flopmesh.com";
pub const FLOPMESH_ORIGIN_PORT: u16 = 443;
pub const FLOPMESH_KEY_TTL_MS: u64 = 86_400_000;
pub const FLOPMESH_KEY_SAFETY_MARGIN_MS: u64 = 60_000;
pub const AI_HORDE_MAX_CODEPOINTS: usize = 120;
pub const AI_HORDE_MAX_TOKENS: u32 = 256;
pub const GREXLABS_MODELS_TTL_MS: u64 = 600_000;

pub const FREE_AI_MODELS: &[&str] = &[
    "auto",
    "auto-fast",
    "auto-chat",
    "auto-coding",
    "auto-reasoning",
    "qwen3-8b",
    "qwen7b",
    "mistral",
    "deepseek-r1",
];

pub const GREXLABS_MODELS: &[&str] = &["auto:free"];

pub const KILO_GATEWAY_MODELS: &[&str] = &[
    "kilo-auto/free",
    "nvidia/nemotron-3.5-super-vl:free",
    "nvidia/nemotron-3.5-lightning:free",
    "upstage/solar-mini-4-5-free",
    "prime-intellect/intellect-4:free",
];

pub const BLOCKRUN_MODELS: &[&str] = &[
    "nvidia/nemotron-3.5-lightning",
    "nvidia/nemotron-3-nano-omni-30b-a3b-reasoning",
    "nvidia/nemotron-3-super-120b",
    "nvidia/nemotron-3-ultra-550b",
    "nvidia/nemotron-3.5-bolt",
    "nvidia/minimax-m3.1-flash",
    "poolside/laguna-xs-2.1",
    "stepfun/step-5-preview",
    "thinkingmachines/inkling-2-small",
];

pub const FLOPMESH_MODELS: &[&str] = &[
    "qwen/qwen3-14b",
    "qwen/qwen3-32b-fp8",
    "qwen/qwen2.5-14b-instruct",
];

pub const POLLINATIONS_MODELS: &[&str] = &["openai"];

/// Canonical ordered list of the 7 built-in zero-registration providers.
pub fn builtin_providers() -> &'static [BuiltinProviderSpec] {
    static SPECS: [BuiltinProviderSpec; 7] = [
        BuiltinProviderSpec {
            id: "free_ai",
            tier: ProviderTier::Mainstream,
            base_url: "https://api.free.ai:443/v1",
            chat_url: "https://api.free.ai:443/v1/chat/completions",
            models_url: Some("https://api.free.ai:443/v1/models"),
            key_url: None,
            default_models: FREE_AI_MODELS,
            base_weight: 5.0,
            short_timeout: Duration::from_secs(15),
            compact_batch_max_segments: 16,
            compact_batch_max_codepoints: 3_000,
            default_supports_tools: true,
            requires_temp_key: false,
            ai_horde_mode: false,
            pollinations_mode: false,
        },
        BuiltinProviderSpec {
            id: "grexlabs",
            tier: ProviderTier::Mainstream,
            base_url: "https://www.grexlabs.in:443/api/v1",
            chat_url: "https://www.grexlabs.in:443/api/v1/chat/completions",
            models_url: Some("https://www.grexlabs.in:443/api/v1/models"),
            key_url: None,
            default_models: GREXLABS_MODELS,
            base_weight: 4.5,
            short_timeout: Duration::from_secs(20),
            compact_batch_max_segments: 16,
            compact_batch_max_codepoints: 3_000,
            default_supports_tools: true,
            requires_temp_key: false,
            ai_horde_mode: false,
            pollinations_mode: false,
        },
        BuiltinProviderSpec {
            id: "kilo_gateway",
            tier: ProviderTier::Mainstream,
            base_url: "https://ai-gateway.kilo.ai:443/api/v1",
            chat_url: "https://ai-gateway.kilo.ai:443/api/v1/chat/completions",
            models_url: Some("https://ai-gateway.kilo.ai:443/api/v1/models"),
            key_url: None,
            default_models: KILO_GATEWAY_MODELS,
            base_weight: 3.0,
            short_timeout: Duration::from_secs(20),
            compact_batch_max_segments: 12,
            compact_batch_max_codepoints: 2_500,
            default_supports_tools: true,
            requires_temp_key: false,
            ai_horde_mode: false,
            pollinations_mode: false,
        },
        BuiltinProviderSpec {
            id: "blockrun",
            tier: ProviderTier::Mainstream,
            base_url: "https://blockrun.ai:443/api/v1",
            chat_url: "https://blockrun.ai:443/api/v1/chat/completions",
            models_url: Some("https://blockrun.ai:443/api/v1/models"),
            key_url: None,
            default_models: BLOCKRUN_MODELS,
            base_weight: 3.0,
            short_timeout: Duration::from_secs(20),
            compact_batch_max_segments: 12,
            compact_batch_max_codepoints: 2_500,
            default_supports_tools: true,
            requires_temp_key: false,
            ai_horde_mode: false,
            pollinations_mode: false,
        },
        BuiltinProviderSpec {
            id: "flopmesh",
            tier: ProviderTier::Fallback,
            base_url: "https://api.flopmesh.com:443/v1",
            chat_url: "https://api.flopmesh.com:443/v1/chat/completions",
            models_url: None,
            key_url: Some("https://api.flopmesh.com:443/v1/free/keys"),
            default_models: FLOPMESH_MODELS,
            base_weight: 2.0,
            short_timeout: Duration::from_secs(25),
            compact_batch_max_segments: 12,
            compact_batch_max_codepoints: 2_500,
            default_supports_tools: false,
            requires_temp_key: true,
            ai_horde_mode: false,
            pollinations_mode: false,
        },
        BuiltinProviderSpec {
            id: "ai_horde",
            tier: ProviderTier::Fallback,
            base_url: "https://oai.aihorde.net:443/v1",
            chat_url: "https://oai.aihorde.net:443/v1/chat/completions",
            models_url: Some("https://oai.aihorde.net:443/v1/models"),
            key_url: None,
            default_models: &[],
            base_weight: 1.0,
            short_timeout: Duration::from_secs(45),
            compact_batch_max_segments: 1,
            compact_batch_max_codepoints: AI_HORDE_MAX_CODEPOINTS,
            default_supports_tools: false,
            requires_temp_key: false,
            ai_horde_mode: true,
            pollinations_mode: false,
        },
        BuiltinProviderSpec {
            id: "pollinations_classic",
            tier: ProviderTier::Fallback,
            base_url: "https://text.pollinations.ai:443",
            chat_url: "https://text.pollinations.ai:443/openai",
            models_url: None,
            key_url: None,
            default_models: POLLINATIONS_MODELS,
            base_weight: 0.5,
            short_timeout: Duration::from_secs(15),
            compact_batch_max_segments: 1,
            compact_batch_max_codepoints: 1_000,
            default_supports_tools: false,
            requires_temp_key: false,
            ai_horde_mode: false,
            pollinations_mode: true,
        },
    ];
    &SPECS
}

/// Checks whether a built-in provider is admissible for the given task profile.
pub fn spec_supports_profile(spec: &BuiltinProviderSpec, profile: &LlmTaskProfile) -> bool {
    match profile {
        LlmTaskProfile::LongGeneral { .. } | LlmTaskProfile::BatchTranslation { .. } => {
            !spec.ai_horde_mode && !spec.pollinations_mode
        }
        LlmTaskProfile::ShortScalar { codepoints } => {
            if spec.ai_horde_mode {
                *codepoints <= AI_HORDE_MAX_CODEPOINTS
            } else {
                true
            }
        }
    }
}

/// Strictly verifies that a URL belongs to `https://api.flopmesh.com:443` before attaching a bearer token.
pub fn is_flopmesh_same_origin(raw_url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(raw_url) else {
        return false;
    };
    if parsed.scheme() != "https" {
        return false;
    }
    let host_ok = parsed
        .host_str()
        .is_some_and(|h| h.eq_ignore_ascii_case(FLOPMESH_ORIGIN_HOST));
    let port_ok = parsed.port_or_known_default() == Some(FLOPMESH_ORIGIN_PORT);
    host_ok && port_ok
}

/// Extracts a FLOPMesh temporary key and expiry timestamp from `POST /v1/free/keys`.
pub fn parse_flopmesh_token(body: &[u8], now_ms: u64) -> Option<(String, u64)> {
    let value: serde_json::Value = serde_json::from_slice(body).ok()?;
    let token = value
        .get("api_key")
        .or_else(|| value.get("key"))
        .or_else(|| value.get("token"))
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.trim().is_empty())?
        .trim()
        .to_string();

    let expires_at_ms = if let Some(secs) = value
        .get("expires_in")
        .and_then(serde_json::Value::as_u64)
        .filter(|v| *v > 0)
    {
        now_ms.saturating_add(secs.saturating_mul(1_000))
    } else if let Some(raw_ts) = value
        .get("expires_at")
        .and_then(serde_json::Value::as_u64)
        .filter(|v| *v > 0)
    {
        if raw_ts < 10_000_000_000 {
            raw_ts.saturating_mul(1_000)
        } else {
            raw_ts
        }
    } else {
        now_ms.saturating_add(FLOPMESH_KEY_TTL_MS)
    };
    Some((token, expires_at_ms))
}

/// Parses parameter scale in billions from an AI Horde model ID (e.g. `Qwen3.5-4B` -> `Some(4.0)`).
pub fn parse_param_billions(model_id: &str) -> Option<f64> {
    let bytes = model_id.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if !matches!(b, b'b' | b'B') {
            continue;
        }
        // Must be followed by end or non-alphabetic character.
        if bytes.get(idx + 1).is_some_and(u8::is_ascii_alphabetic) {
            continue;
        }
        // Walk backwards over digits and at most one decimal point.
        let mut start = idx;
        let mut seen_dot = false;
        while start > 0 {
            let prev = bytes[start - 1];
            if prev.is_ascii_digit() {
                start -= 1;
            } else if prev == b'.' && !seen_dot {
                seen_dot = true;
                start -= 1;
            } else {
                break;
            }
        }
        if start == idx {
            continue;
        }
        // Must be preceded by start-of-string or a separator (not a letter/digit/dot).
        if start > 0 && (bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'.') {
            continue;
        }
        if let Ok(num) = model_id[start..idx].parse::<f64>()
            && num.is_finite()
            && num > 0.0
        {
            return Some(num);
        }
    }
    None
}

/// Extracts online AI Horde models matching `x_horde.queued == 0 && params >= 4B`.
pub fn parse_ai_horde_models(body: &[u8]) -> Vec<String> {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(body) else {
        return Vec::new();
    };
    let Some(items) = value.get("data").and_then(serde_json::Value::as_array) else {
        return Vec::new();
    };
    let mut models = Vec::new();
    for item in items {
        let Some(id) = item.get("id").and_then(serde_json::Value::as_str) else {
            continue;
        };
        let queued = item
            .get("x_horde")
            .and_then(|x| x.get("queued"))
            .and_then(serde_json::Value::as_u64);
        if queued != Some(0) {
            continue;
        }
        if parse_param_billions(id).is_some_and(|b| b >= 4.0) {
            models.push(id.to_string());
        }
    }
    models
}

/// Extracts `:free` models from a GrexLabs `/models` response, keeping `"auto:free"` first.
pub fn parse_grexlabs_free_models(body: &[u8]) -> Vec<String> {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(body) else {
        return Vec::new();
    };
    let Some(items) = value.get("data").and_then(serde_json::Value::as_array) else {
        return Vec::new();
    };
    let mut out = vec!["auto:free".to_string()];
    for item in items {
        let Some(id) = item.get("id").and_then(serde_json::Value::as_str) else {
            continue;
        };
        if id.contains(":free") && !out.iter().any(|existing| existing == id) {
            out.push(id.to_string());
        }
    }
    out
}

/// Checks whether a Pollinations HTTP 402 response body represents `FREE_LIMIT` (RateLimit, not Quota).
pub fn is_pollinations_free_limit(body: &[u8]) -> bool {
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(body) else {
        return false;
    };
    value
        .get("error")
        .and_then(|e| e.get("code"))
        .and_then(serde_json::Value::as_str)
        == Some("FREE_LIMIT")
}

/// Parses `Retry-After` header in integer seconds.
pub fn parse_retry_after(raw: Option<&str>) -> Option<Duration> {
    let secs = raw?.trim().parse::<u64>().ok()?;
    if secs == 0 {
        None
    } else {
        Some(Duration::from_secs(secs))
    }
}

/// Checks whether a 400 error body looks like an OpenAI tool-protocol rejection without leaking text.
pub fn is_tool_protocol_rejection(body: &[u8]) -> bool {
    let text = String::from_utf8_lossy(body).to_ascii_lowercase();
    text.contains("tool") || text.contains("function_call") || text.contains("function calling")
}

pub fn model_key(provider_id: &str, model_id: &str) -> String {
    format!("{provider_id}\0{model_id}")
}

pub fn static_provider_id(id: &'static str) -> Cow<'static, str> {
    Cow::Borrowed(id)
}
