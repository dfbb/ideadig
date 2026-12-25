use std::time::Duration;

use crate::types::{FailureCategory, ProviderId};

/// Sanitized engine-level error. `reason` is strictly a static literal to prevent leaking
/// upstream response bodies, user content, tokens, or cookies.
#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error("[{provider}] failed ({category:?}, status={status:?}): {reason}")]
    Classified {
        provider: &'static str,
        category: FailureCategory,
        status: Option<u16>,
        retry_after: Option<Duration>,
        reason: &'static str,
        native_batch_structural: bool,
    },
    #[error("attempt timed out after {0:?}")]
    AttemptTimeout(Duration),
    #[error("cancelled")]
    Cancelled,
}

impl EngineError {
    pub fn classified(
        provider: &'static str,
        category: FailureCategory,
        status: Option<u16>,
        retry_after: Option<Duration>,
        reason: &'static str,
    ) -> Self {
        Self::Classified {
            provider,
            category,
            status,
            retry_after,
            reason,
            native_batch_structural: false,
        }
    }

    pub fn structural(provider: &'static str, reason: &'static str) -> Self {
        Self::Classified {
            provider,
            category: FailureCategory::Request,
            status: None,
            retry_after: None,
            reason,
            native_batch_structural: true,
        }
    }

    pub fn category(&self) -> FailureCategory {
        match self {
            Self::Classified { category, .. } => *category,
            Self::AttemptTimeout(_) => FailureCategory::Unavailable,
            Self::Cancelled => FailureCategory::Request,
        }
    }

    pub fn status(&self) -> Option<u16> {
        match self {
            Self::Classified { status, .. } => *status,
            _ => None,
        }
    }

    pub fn retry_after(&self) -> Option<Duration> {
        match self {
            Self::Classified { retry_after, .. } => *retry_after,
            _ => None,
        }
    }

    pub fn reason(&self) -> &'static str {
        match self {
            Self::Classified { reason, .. } => reason,
            Self::AttemptTimeout(_) => "attempt timeout",
            Self::Cancelled => "cancelled",
        }
    }
}

/// Top-level sanitized error returned by `FreeTranslator`.
#[derive(Debug, Clone, thiserror::Error)]
pub enum TranslateError {
    #[error("invalid request: {0}")]
    InvalidInput(&'static str),
    #[error("translation cancelled")]
    Cancelled,
    #[error("deadline exceeded (retry_after: {retry_after:?})")]
    DeadlineExceeded { retry_after: Option<Duration> },
    #[error(
        "all tiers exhausted (retry_after: {earliest_retry_after:?}): T1={tier1}, T2={tier2}, T3={tier3}"
    )]
    AllTiersExhausted {
        tier1: String,
        tier2: String,
        tier3: String,
        earliest_retry_after: Option<Duration>,
        all_request_errors: bool,
    },
    #[error("slot failed on {provider} ({category:?}, status={status:?}): {reason}")]
    SlotFailed {
        provider: ProviderId,
        category: FailureCategory,
        status: Option<u16>,
        retry_after: Option<Duration>,
        reason: &'static str,
    },
}

/// Maps an HTTP status code to FluentRead's five failure categories.
pub fn classify_http_status(status: u16) -> FailureCategory {
    match status {
        429 => FailureCategory::RateLimit,
        402 | 456 => FailureCategory::Quota,
        401 | 403 | 404 | 410 => FailureCategory::Blocked,
        408 | 500..=599 => FailureCategory::Unavailable,
        _ => FailureCategory::Request,
    }
}

/// Parses a numeric `Retry-After` header in seconds into a clamped `Duration`.
pub fn parse_retry_after(value: Option<&str>) -> Option<Duration> {
    let raw = value?.trim();
    if raw.is_empty() {
        return None;
    }
    let secs = raw.parse::<u64>().ok()?;
    if secs == 0 {
        return None;
    }
    let max_secs = 7 * 24 * 60 * 60;
    Some(Duration::from_secs(secs.min(max_secs)))
}
