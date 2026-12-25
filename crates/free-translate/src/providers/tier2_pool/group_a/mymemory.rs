use std::time::Duration;

use crate::error::{EngineError, classify_http_status};
use crate::ports::{BoxFuture, HttpRequest, SharedClock, SharedTransport};
use crate::providers::tier2_pool::group_a::common::{
    build_query_url, ensure_ok, read_json, remaining_timeout, send_request,
    status_from_business_code,
};
use crate::providers::{Tier2EngineDeps, TranslationEngine};
use crate::text::{
    ChunkError, ChunkOptions, ChunkUnit, detect_language_high_confidence, split_free_text_chunks,
};
use crate::types::{EngineContext, FailureCategory, LangCode};

pub const MY_MEMORY_URL: &str = "https://api.mymemory.translated.net/get";
pub const MY_MEMORY_ID: &str = "myMemory";
pub const MY_MEMORY_MAX_BYTES: usize = 500;

fn map_mymemory_lang(lang: &LangCode) -> &str {
    match lang {
        LangCode::ZhHans => "zh-CN",
        LangCode::ZhHant => "zh-TW",
        other => other.canonical_tag(),
    }
}

fn split_keeping_newlines(text: &str) -> Vec<(&str, bool)> {
    let mut parts = Vec::new();
    let bytes = text.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let is_nl = bytes[i] == b'\r' || bytes[i] == b'\n';
        if is_nl {
            if i > start {
                parts.push((&text[start..i], false));
            }
            let nl_start = i;
            while i < bytes.len() && (bytes[i] == b'\r' || bytes[i] == b'\n') {
                i += 1;
            }
            parts.push((&text[nl_start..i], true));
            start = i;
        } else {
            i += 1;
        }
    }
    if start < bytes.len() {
        parts.push((&text[start..], false));
    }
    parts
}

pub struct MyMemoryEngine {
    transport: SharedTransport,
    clock: SharedClock,
    email: Option<String>,
}

impl MyMemoryEngine {
    pub fn new(deps: &Tier2EngineDeps) -> Self {
        let email = deps
            .mymemory_email
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        Self {
            transport: deps.transport.clone(),
            clock: deps.clock.clone(),
            email,
        }
    }

    async fn fetch_chunk(
        &self,
        content: &str,
        langpair: &str,
        ctx: &EngineContext<'_>,
    ) -> Result<String, EngineError> {
        let mut pairs = vec![("q", content), ("langpair", langpair)];
        if let Some(email) = self.email.as_deref() {
            pairs.push(("de", email));
        }
        let url = build_query_url(MY_MEMORY_URL, &pairs);
        let timeout = remaining_timeout(self.clock.as_ref(), ctx, None)?;
        let req = HttpRequest::get(url, timeout);
        let resp = send_request(MY_MEMORY_ID, &self.transport, req, ctx).await?;
        let resp = ensure_ok(MY_MEMORY_ID, resp)?;
        let value = read_json(MY_MEMORY_ID, resp, ctx).await?;

        if value.get("quotaFinished").and_then(|v| v.as_bool()) == Some(true) {
            return Err(EngineError::classified(
                MY_MEMORY_ID,
                FailureCategory::Quota,
                Some(429),
                None,
                "mymemory free quota exhausted",
            ));
        }

        let status_val = value.get("responseStatus");
        let (status_str, numeric_status) = match status_val {
            Some(serde_json::Value::Number(n)) => {
                if let Some(i) = n.as_i64() {
                    (i.to_string(), Some(i))
                } else if let Some(f) = n.as_f64() {
                    let i = f as i64;
                    (
                        if (f - i as f64).abs() < f64::EPSILON {
                            i.to_string()
                        } else {
                            n.to_string()
                        },
                        Some(i),
                    )
                } else {
                    (n.to_string(), None)
                }
            }
            Some(serde_json::Value::String(s)) => {
                let parsed = s.trim().parse::<i64>().ok();
                (s.trim().to_string(), parsed)
            }
            _ => (String::new(), None),
        };
        if status_str != "200" {
            let status = status_from_business_code(numeric_status);
            return Err(EngineError::classified(
                MY_MEMORY_ID,
                classify_http_status(status),
                Some(status),
                None,
                "mymemory business status failed",
            ));
        }

        let translated = value
            .get("responseData")
            .and_then(|v| v.get("translatedText"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                EngineError::classified(
                    MY_MEMORY_ID,
                    FailureCategory::Unavailable,
                    Some(502),
                    None,
                    "mymemory translation empty",
                )
            })?;
        Ok(translated.to_string())
    }
}

impl TranslationEngine for MyMemoryEngine {
    fn id(&self) -> &'static str {
        MY_MEMORY_ID
    }

    fn label(&self) -> &'static str {
        "MyMemory"
    }

    fn default_weight(&self) -> f64 {
        1.0
    }

    fn min_interval(&self) -> Duration {
        Duration::from_millis(1_000)
    }

    fn supports_direction(&self, source: &LangCode, target: &LangCode) -> bool {
        *target != LangCode::Auto
            && (*source == LangCode::Auto || map_mymemory_lang(source) != map_mymemory_lang(target))
    }

    fn translate_scalar<'a>(
        &'a self,
        text: &'a str,
        ctx: &'a EngineContext<'a>,
    ) -> BoxFuture<'a, Result<String, EngineError>> {
        Box::pin(async move {
            if ctx.cancel.is_cancelled() {
                return Err(EngineError::Cancelled);
            }
            if *ctx.target_lang == LangCode::Auto {
                return Err(EngineError::classified(
                    MY_MEMORY_ID,
                    FailureCategory::Request,
                    Some(400),
                    None,
                    "target language cannot be auto",
                ));
            }
            if text.trim().is_empty() {
                return Ok(text.to_string());
            }
            let detected_source;
            let from = if *ctx.source_lang == LangCode::Auto {
                detected_source = detect_language_high_confidence(text).ok_or_else(|| {
                    EngineError::classified(
                        MY_MEMORY_ID,
                        FailureCategory::Request,
                        Some(400),
                        None,
                        "mymemory auto detection inconclusive",
                    )
                })?;
                map_mymemory_lang(&detected_source)
            } else {
                map_mymemory_lang(ctx.source_lang)
            };
            let to = map_mymemory_lang(ctx.target_lang);
            if from == to {
                return Err(EngineError::classified(
                    MY_MEMORY_ID,
                    FailureCategory::Request,
                    Some(400),
                    None,
                    "source and target languages match",
                ));
            }
            let langpair = format!("{from}|{to}");
            let mut out = String::with_capacity(text.len());
            for (segment, is_newline) in split_keeping_newlines(text) {
                if is_newline || segment.trim().is_empty() {
                    out.push_str(segment);
                    continue;
                }
                let chunks = split_free_text_chunks(
                    segment,
                    ChunkOptions {
                        max_len: MY_MEMORY_MAX_BYTES,
                        unit: ChunkUnit::Utf8Bytes,
                        split_lines: false,
                    },
                )
                .map_err(|err| {
                    let reason = match err {
                        ChunkError::ZeroBudget => "chunk budget must be positive",
                        ChunkError::AtomExceedsBudget => "atomic segment exceeds 500 utf8 bytes",
                    };
                    EngineError::classified(
                        MY_MEMORY_ID,
                        FailureCategory::Request,
                        Some(400),
                        None,
                        reason,
                    )
                })?;
                for chunk in chunks {
                    if ctx.cancel.is_cancelled() {
                        return Err(EngineError::Cancelled);
                    }
                    let trimmed = chunk.trim();
                    if trimmed.is_empty() {
                        out.push_str(&chunk);
                        continue;
                    }
                    let leading_len = chunk.find(trimmed).unwrap_or(0);
                    let prefix = &chunk[..leading_len];
                    let suffix = &chunk[leading_len + trimmed.len()..];
                    let translated = self.fetch_chunk(trimmed, &langpair, ctx).await?;
                    out.push_str(prefix);
                    out.push_str(&translated);
                    out.push_str(suffix);
                }
            }
            Ok(out)
        })
    }
}
