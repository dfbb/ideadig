use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::error::TranslateError;

pub use free_llm::{FailureCategory, ProviderId};

/// Canonical language code aligned with FluentRead's `codes.ts` and `chinese.ts`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LangCode {
    Auto,
    ZhHans,
    ZhHant,
    Yue,
    En,
    Ja,
    Ko,
    Fr,
    De,
    Es,
    Ru,
    Pt,
    It,
    Ar,
    Hi,
    Vi,
    Th,
    Id,
    Nl,
    Pl,
    Uk,
    Cs,
    Tr,
    Nb,
    Fil,
    SrCyrl,
    SrLatn,
    Other(#[serde(serialize_with = "ser_arc_str", deserialize_with = "de_arc_str")] Arc<str>),
}

fn ser_arc_str<S: serde::Serializer>(val: &Arc<str>, ser: S) -> Result<S::Ok, S::Error> {
    ser.serialize_str(val.as_ref())
}

fn de_arc_str<'de, D: serde::Deserializer<'de>>(de: D) -> Result<Arc<str>, D::Error> {
    let s = String::deserialize(de)?;
    Ok(Arc::from(s))
}

impl LangCode {
    /// Normalizes a BCP-47-like tag into a canonical `LangCode`.
    pub fn from_tag(raw: &str) -> Self {
        let trimmed = raw.trim().replace('_', "-");
        if trimmed.is_empty() {
            return Self::Auto;
        }
        let lower = trimmed.to_ascii_lowercase();
        match lower.as_str() {
            "auto" => Self::Auto,
            "zh" | "zh-cn" | "zh-sg" | "zh-hans" | "zh-chs" => Self::ZhHans,
            "zh-tw" | "zh-hk" | "zh-mo" | "zh-hant" | "zh-cht" => Self::ZhHant,
            "yue" | "zh-yue" => Self::Yue,
            "en" => Self::En,
            "ja" | "jp" => Self::Ja,
            "ko" | "kr" => Self::Ko,
            "fr" => Self::Fr,
            "de" => Self::De,
            "es" => Self::Es,
            "ru" => Self::Ru,
            "pt" => Self::Pt,
            "it" => Self::It,
            "ar" => Self::Ar,
            "hi" => Self::Hi,
            "vi" => Self::Vi,
            "th" => Self::Th,
            "id" | "in" => Self::Id,
            "nl" => Self::Nl,
            "pl" => Self::Pl,
            "uk" => Self::Uk,
            "cs" => Self::Cs,
            "tr" => Self::Tr,
            "no" | "nor" | "nob" | "nb" => Self::Nb,
            "tl" | "tgl" | "fil" => Self::Fil,
            "sr" | "sr-cyrl" => Self::SrCyrl,
            "sr-latn" => Self::SrLatn,
            _ if lower.starts_with("zh-hans-") => Self::ZhHans,
            _ if lower.starts_with("zh-hant-") => Self::ZhHant,
            _ if lower.starts_with("zh-tw-")
                || lower.starts_with("zh-hk-")
                || lower.starts_with("zh-mo-") =>
            {
                Self::ZhHant
            }
            _ if lower.starts_with("sr-latn-") => Self::SrLatn,
            _ if lower.starts_with("sr-cyrl-") => Self::SrCyrl,
            _ => Self::Other(Arc::from(normalize_subtag_case(&lower))),
        }
    }

    /// Returns the canonical BCP-47 tag string.
    pub fn canonical_tag(&self) -> &str {
        match self {
            Self::Auto => "auto",
            Self::ZhHans => "zh-Hans",
            Self::ZhHant => "zh-Hant",
            Self::Yue => "yue",
            Self::En => "en",
            Self::Ja => "ja",
            Self::Ko => "ko",
            Self::Fr => "fr",
            Self::De => "de",
            Self::Es => "es",
            Self::Ru => "ru",
            Self::Pt => "pt",
            Self::It => "it",
            Self::Ar => "ar",
            Self::Hi => "hi",
            Self::Vi => "vi",
            Self::Th => "th",
            Self::Id => "id",
            Self::Nl => "nl",
            Self::Pl => "pl",
            Self::Uk => "uk",
            Self::Cs => "cs",
            Self::Tr => "tr",
            Self::Nb => "nb",
            Self::Fil => "fil",
            Self::SrCyrl => "sr-Cyrl",
            Self::SrLatn => "sr-Latn",
            Self::Other(s) => s.as_ref(),
        }
    }

    /// Returns the primary lowercase language subtag (e.g. `en-US` -> `en`).
    pub fn primary_tag(&self) -> &str {
        let tag = self.canonical_tag();
        tag.split('-').next().unwrap_or(tag)
    }

    /// Returns `true` when this code represents Traditional Chinese.
    pub fn is_traditional_chinese(&self) -> bool {
        matches!(self, Self::ZhHant)
    }

    /// Returns `true` when this code represents Simplified Chinese.
    pub fn is_simplified_chinese(&self) -> bool {
        matches!(self, Self::ZhHans)
    }

    /// Returns `true` when this code represents any Chinese variant (`zh-Hans`, `zh-Hant`, `yue`).
    pub fn is_chinese(&self) -> bool {
        matches!(self, Self::ZhHans | Self::ZhHant | Self::Yue)
    }
}

fn normalize_subtag_case(lower: &str) -> String {
    let mut parts = lower.split('-');
    let Some(first) = parts.next() else {
        return String::new();
    };
    let mut out = first.to_string();
    for part in parts {
        out.push('-');
        if part.len() == 2 && part.bytes().all(|b| b.is_ascii_alphabetic()) {
            out.push_str(&part.to_ascii_uppercase());
        } else if part.len() == 4 && part.bytes().all(|b| b.is_ascii_alphabetic()) {
            let mut chars = part.chars();
            if let Some(c0) = chars.next() {
                out.push(c0.to_ascii_uppercase());
                out.extend(chars);
            }
        } else {
            out.push_str(part);
        }
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Priority {
    Interactive,
    #[default]
    Batch,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum BatchMode {
    #[default]
    Standard,
    /// Excludes crowdsourced short-sentence engines (MyMemory, AI Horde, Pollinations) and
    /// auto-discovered unvetted free-LLM endpoints per ADR 0001.
    StrictPrivacy,
    Document,
    Image {
        label_slots: Option<Vec<usize>>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PoolRoutingMode {
    #[default]
    Balanced,
    Sequential,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum TierKind {
    Tier1DeepL,
    Tier2FreePool,
    Tier3KeylessLlm,
}

/// Sanitized record of a single provider attempt (never contains response bodies or prompts).
#[derive(Debug, Clone, Serialize)]
pub struct AttemptTrace {
    pub tier: TierKind,
    pub provider_id: ProviderId,
    pub status: Option<u16>,
    pub category: Option<FailureCategory>,
    pub elapsed: Duration,
    pub reason: &'static str,
}

#[derive(Debug, Clone)]
pub struct TranslateRequest {
    pub text: String,
    pub source_lang: LangCode,
    pub target_lang: LangCode,
    pub priority: Priority,
    pub timeout: Option<Duration>,
    pub accept_unchanged: bool,
    pub protected_tokens: Vec<String>,
    pub cancel: Option<CancellationToken>,
}

#[derive(Debug, Clone)]
pub struct TranslateBatchRequest {
    pub texts: Vec<String>,
    pub source_lang: LangCode,
    pub target_lang: LangCode,
    pub priority: Priority,
    pub batch_mode: BatchMode,
    pub timeout: Option<Duration>,
    pub accept_unchanged: bool,
    pub cancel: Option<CancellationToken>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TranslateResponse<T> {
    pub data: T,
    pub tier_used: TierKind,
    pub provider_id: ProviderId,
    pub elapsed: Duration,
    pub attempts: Vec<AttemptTrace>,
}

/// Per-slot batch translation outcome allowing callers to fall back only on failed slots.
#[derive(Debug, Clone)]
pub struct BatchSlotOutcome {
    pub slots: Vec<Result<String, TranslateError>>,
    pub primary_tier_used: Option<TierKind>,
    pub primary_provider_id: Option<ProviderId>,
    pub elapsed: Duration,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ProviderWeightSnapshot {
    pub provider_id: ProviderId,
    pub weight_tenths_percent: u16,
    pub failures: u32,
    pub retry_at_ms: u64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct HealthSnapshot {
    pub captured_at_ms: u64,
    pub providers: Vec<ProviderWeightSnapshot>,
}

/// Persisted health metrics for a single provider/endpoint.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PersistedMetrics {
    pub reliability: Option<f64>,
    pub latency_ms: Option<f64>,
    pub observed_at_ms: u64,
    pub last_used_ms: u64,
    pub failures: u32,
    pub generation: u64,
    pub retry_at_ms: u64,
}

/// Persisted degradation state for `FreeStrategyMemory`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PersistedStrategyState {
    Normal,
    Reduced,
    Disabled,
    Probing,
}

/// Persisted entry for `FreeStrategyMemory`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedStrategyEntry {
    pub state: PersistedStrategyState,
    pub failures: u32,
    pub retry_at_ms: u64,
    pub updated_at_ms: u64,
}

/// Root persisted snapshot stored at `<data_root>/cache/free-translate-health.json`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PersistedHealth {
    #[serde(default)]
    pub providers: BTreeMap<String, PersistedMetrics>,
    #[serde(default)]
    pub strategies: BTreeMap<String, PersistedStrategyEntry>,
}

/// Concurrency lease held until an underlying response stream is dropped.
#[derive(Clone)]
pub struct TransportLease(#[allow(dead_code)] Arc<dyn Send + Sync>);

impl TransportLease {
    pub fn new(guard: impl Send + Sync + 'static) -> Self {
        Self(Arc::new(guard))
    }

    pub fn noop() -> Self {
        Self(Arc::new(()))
    }
}

/// Per-attempt execution context passed into translation engines.
pub struct EngineContext<'a> {
    pub source_lang: &'a LangCode,
    pub target_lang: &'a LangCode,
    pub attempt_timeout: Duration,
    pub deadline_at_ms: u64,
    pub cancel: CancellationToken,
    pub lease: TransportLease,
    pub strict_lines: bool,
    pub split_lines: bool,
}
