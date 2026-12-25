use std::sync::{Arc, LazyLock};
use std::time::Duration;

use parking_lot::Mutex;
use regex::Regex;
use serde_json::json;

use crate::error::{EngineError, classify_http_status};
use crate::ports::{BoxFuture, HttpRequest, SharedClock, SharedTransport};
use crate::providers::tier2_pool::group_a::common::{
    ensure_ok, read_json, remaining_timeout, send_request, status_from_business_code,
    translate_chunked,
};
use crate::providers::{Tier2EngineDeps, TranslationEngine};
use crate::text::ChunkUnit;
use crate::types::{EngineContext, FailureCategory, LangCode};

pub const ALIBABA_CSRF_URL: &str = "https://translate.alibaba.com/api/translate/csrftoken";
pub const ALIBABA_TEXT_URL: &str = "https://translate.alibaba.com/api/translate/text";
pub const ALIBABA_FREE_ID: &str = "alibabaFree";
pub const ALIBABA_CSRF_HEADER: &str = "X-XSRF-TOKEN_PROPERTY_ITEM";

pub const LARA_FREE_URL: &str = "https://webapi.laratranslate.com/translate/segmented";
pub const LARA_FREE_ID: &str = "laraFree";

const MAX_CHUNK_CODEPOINTS: usize = 1_000;
const ALIBABA_CSRF_TTL_MS: u64 = 5 * 60_000;

static CSRF_HINT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)[cx]srf").unwrap_or_else(|_| unreachable!()));

#[derive(Clone)]
struct AlibabaCsrfEntry {
    token: String,
    expires_at_ms: u64,
}

fn is_valid_csrf_token(token: &str) -> bool {
    !token.is_empty()
        && token.len() <= 128
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

fn map_alibaba_lang(lang: &LangCode, is_target: bool) -> Result<String, EngineError> {
    if is_target && *lang == LangCode::Auto {
        return Err(EngineError::classified(
            ALIBABA_FREE_ID,
            FailureCategory::Request,
            Some(400),
            None,
            "target language cannot be auto",
        ));
    }
    Ok(match lang {
        LangCode::Auto => "auto".to_string(),
        LangCode::ZhHans => "zh".to_string(),
        LangCode::ZhHant => "zh-tw".to_string(),
        other => other.canonical_tag().to_ascii_lowercase(),
    })
}

fn map_lara_lang(lang: &LangCode, is_target: bool) -> Result<String, EngineError> {
    if is_target && *lang == LangCode::Auto {
        return Err(EngineError::classified(
            LARA_FREE_ID,
            FailureCategory::Request,
            Some(400),
            None,
            "target language cannot be auto",
        ));
    }
    Ok(match lang {
        LangCode::Auto => String::new(),
        LangCode::ZhHans => "zh-CN".to_string(),
        LangCode::ZhHant => "zh-TW".to_string(),
        other => other.canonical_tag().to_ascii_lowercase(),
    })
}

struct ChunkOutcomeError {
    err: EngineError,
    csrf_invalid: bool,
}

pub struct AlibabaFreeEngine {
    transport: SharedTransport,
    clock: SharedClock,
    csrf_cache: Arc<Mutex<Option<AlibabaCsrfEntry>>>,
}

impl AlibabaFreeEngine {
    pub fn new(deps: &Tier2EngineDeps) -> Self {
        Self {
            transport: deps.transport.clone(),
            clock: deps.clock.clone(),
            csrf_cache: Arc::new(Mutex::new(None)),
        }
    }

    async fn fetch_csrf(&self, ctx: &EngineContext<'_>) -> Result<AlibabaCsrfEntry, EngineError> {
        let timeout = remaining_timeout(self.clock.as_ref(), ctx, None)?;
        let req = HttpRequest::get(ALIBABA_CSRF_URL, timeout);
        let resp = send_request(ALIBABA_FREE_ID, &self.transport, req, ctx).await?;
        let resp = ensure_ok(ALIBABA_FREE_ID, resp)?;
        let value = read_json(ALIBABA_FREE_ID, resp, ctx).await?;
        let header_name = value.get("headerName").and_then(|v| v.as_str());
        let token = value.get("token").and_then(|v| v.as_str());
        let (Some(header_name), Some(token)) = (header_name, token) else {
            return Err(EngineError::classified(
                ALIBABA_FREE_ID,
                FailureCategory::Unavailable,
                Some(502),
                None,
                "alibaba csrf response incomplete",
            ));
        };
        if header_name != ALIBABA_CSRF_HEADER || !is_valid_csrf_token(token) {
            return Err(EngineError::classified(
                ALIBABA_FREE_ID,
                FailureCategory::Unavailable,
                Some(502),
                None,
                "alibaba csrf response invalid",
            ));
        }
        let entry = AlibabaCsrfEntry {
            token: token.to_string(),
            expires_at_ms: self.clock.now_ms().saturating_add(ALIBABA_CSRF_TTL_MS),
        };
        *self.csrf_cache.lock() = Some(entry.clone());
        Ok(entry)
    }

    fn clear_cache_if_matches(&self, token: &str) {
        let mut guard = self.csrf_cache.lock();
        if guard.as_ref().is_some_and(|e| e.token == token) {
            *guard = None;
        }
    }

    async fn post_chunk(
        &self,
        chunk: &str,
        from: &str,
        to: &str,
        csrf: &AlibabaCsrfEntry,
        ctx: &EngineContext<'_>,
    ) -> Result<String, ChunkOutcomeError> {
        let timeout =
            remaining_timeout(self.clock.as_ref(), ctx, None).map_err(|err| ChunkOutcomeError {
                err,
                csrf_invalid: false,
            })?;
        let req = HttpRequest::post_multipart(
            ALIBABA_TEXT_URL,
            &[
                ("query", chunk),
                ("srcLang", from),
                ("tgtLang", to),
                ("domain", "general"),
                ("_csrf", &csrf.token),
            ],
            timeout,
        )
        .with_header(ALIBABA_CSRF_HEADER, &csrf.token);

        let resp = send_request(ALIBABA_FREE_ID, &self.transport, req, ctx)
            .await
            .map_err(|err| ChunkOutcomeError {
                err,
                csrf_invalid: false,
            })?;
        if resp.status == 401 || resp.status == 403 {
            let err = ensure_ok(ALIBABA_FREE_ID, resp).err().unwrap_or_else(|| {
                EngineError::classified(
                    ALIBABA_FREE_ID,
                    FailureCategory::Blocked,
                    Some(403),
                    None,
                    "alibaba csrf rejected",
                )
            });
            return Err(ChunkOutcomeError {
                err,
                csrf_invalid: true,
            });
        }
        let resp = ensure_ok(ALIBABA_FREE_ID, resp).map_err(|err| ChunkOutcomeError {
            err,
            csrf_invalid: false,
        })?;
        let value =
            read_json(ALIBABA_FREE_ID, resp, ctx)
                .await
                .map_err(|err| ChunkOutcomeError {
                    err,
                    csrf_invalid: false,
                })?;
        if value.get("success").and_then(|v| v.as_bool()) != Some(true) {
            let status =
                status_from_business_code(value.get("httpStatusCode").and_then(|v| v.as_i64()));
            let code = value.get("code").and_then(|v| v.as_str()).unwrap_or("");
            let msg = value.get("message").and_then(|v| v.as_str()).unwrap_or("");
            let csrf_invalid = CSRF_HINT_RE.is_match(code) || CSRF_HINT_RE.is_match(msg);
            return Err(ChunkOutcomeError {
                err: EngineError::classified(
                    ALIBABA_FREE_ID,
                    classify_http_status(status),
                    Some(status),
                    None,
                    if csrf_invalid {
                        "alibaba csrf business rejection"
                    } else {
                        "alibaba business status failed"
                    },
                ),
                csrf_invalid,
            });
        }
        let translated = value
            .get("data")
            .and_then(|v| v.get("translateText"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| ChunkOutcomeError {
                err: EngineError::classified(
                    ALIBABA_FREE_ID,
                    FailureCategory::Unavailable,
                    Some(502),
                    None,
                    "alibaba translation empty",
                ),
                csrf_invalid: false,
            })?;
        Ok(translated.to_string())
    }

    async fn translate_chunk(
        &self,
        chunk: String,
        from: &str,
        to: &str,
        ctx: &EngineContext<'_>,
    ) -> Result<String, EngineError> {
        let now_ms = self.clock.now_ms();
        let cached = self
            .csrf_cache
            .lock()
            .as_ref()
            .filter(|e| now_ms < e.expires_at_ms)
            .cloned();
        let used_cache = cached.is_some();
        let csrf = match cached {
            Some(entry) => entry,
            None => self.fetch_csrf(ctx).await?,
        };
        match self.post_chunk(&chunk, from, to, &csrf, ctx).await {
            Ok(out) => Ok(out),
            Err(first) => {
                if !ctx.cancel.is_cancelled() && first.csrf_invalid {
                    self.clear_cache_if_matches(&csrf.token);
                    if used_cache {
                        let refreshed = self.fetch_csrf(ctx).await?;
                        return self
                            .post_chunk(&chunk, from, to, &refreshed, ctx)
                            .await
                            .map_err(|retry| {
                                if retry.csrf_invalid {
                                    self.clear_cache_if_matches(&refreshed.token);
                                }
                                retry.err
                            });
                    }
                }
                Err(first.err)
            }
        }
    }
}

impl TranslationEngine for AlibabaFreeEngine {
    fn id(&self) -> &'static str {
        ALIBABA_FREE_ID
    }

    fn label(&self) -> &'static str {
        "Alibaba Free"
    }

    fn default_weight(&self) -> f64 {
        3.0
    }

    fn min_interval(&self) -> Duration {
        Duration::from_millis(300)
    }

    fn supports_direction(&self, source: &LangCode, target: &LangCode) -> bool {
        let (Ok(from), Ok(to)) = (
            map_alibaba_lang(source, false),
            map_alibaba_lang(target, true),
        ) else {
            return false;
        };
        from != to
    }

    fn translate_scalar<'a>(
        &'a self,
        text: &'a str,
        ctx: &'a EngineContext<'a>,
    ) -> BoxFuture<'a, Result<String, EngineError>> {
        Box::pin(async move {
            let from = map_alibaba_lang(ctx.source_lang, false)?;
            let to = map_alibaba_lang(ctx.target_lang, true)?;
            if from == to {
                return Ok(text.to_string());
            }
            translate_chunked(
                ALIBABA_FREE_ID,
                text,
                MAX_CHUNK_CODEPOINTS,
                ChunkUnit::Codepoints,
                ctx,
                |chunk| self.translate_chunk(chunk, &from, &to, ctx),
            )
            .await
        })
    }
}

pub struct LaraFreeEngine {
    transport: SharedTransport,
    clock: SharedClock,
}

impl LaraFreeEngine {
    pub fn new(deps: &Tier2EngineDeps) -> Self {
        Self {
            transport: deps.transport.clone(),
            clock: deps.clock.clone(),
        }
    }

    async fn translate_chunk(
        &self,
        chunk: String,
        from: &str,
        to: &str,
        ctx: &EngineContext<'_>,
    ) -> Result<String, EngineError> {
        let payload = json!({
            "q": chunk,
            "source": from,
            "target": to,
            "source_hint": "",
            "style": "faithful",
            "content_type": "text/plain",
            "adapt_to": [],
            "glossaries": [],
            "instructions": [],
        });
        let body = serde_json::to_vec(&payload).map_err(|_| {
            EngineError::classified(
                LARA_FREE_ID,
                FailureCategory::Request,
                Some(400),
                None,
                "failed to encode lara request",
            )
        })?;
        let timeout = remaining_timeout(self.clock.as_ref(), ctx, None)?;
        let req = HttpRequest::post_json(LARA_FREE_URL, body, timeout)
            .with_header("x-lara-client", "Webapp");
        let resp = send_request(LARA_FREE_ID, &self.transport, req, ctx).await?;
        let resp = ensure_ok(LARA_FREE_ID, resp)?;
        let value = read_json(LARA_FREE_ID, resp, ctx).await?;
        let status = value.get("status").and_then(|v| v.as_i64());
        if status != Some(200) {
            let mapped = status_from_business_code(status);
            return Err(EngineError::classified(
                LARA_FREE_ID,
                classify_http_status(mapped),
                Some(mapped),
                None,
                "lara business status failed",
            ));
        }
        let Some(items) = value
            .get("content")
            .and_then(|v| v.get("translations"))
            .and_then(|v| v.as_array())
        else {
            return Err(EngineError::classified(
                LARA_FREE_ID,
                FailureCategory::Unavailable,
                Some(502),
                None,
                "lara response translations missing",
            ));
        };
        if items.is_empty() {
            return Err(EngineError::classified(
                LARA_FREE_ID,
                FailureCategory::Unavailable,
                Some(502),
                None,
                "lara response translations empty",
            ));
        }
        let mut joined = String::new();
        for item in items {
            let Some(part) = item
                .get("translation")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
            else {
                return Err(EngineError::classified(
                    LARA_FREE_ID,
                    FailureCategory::Unavailable,
                    Some(502),
                    None,
                    "lara translation segment invalid",
                ));
            };
            joined.push_str(part);
        }
        Ok(joined.trim().to_string())
    }
}

impl TranslationEngine for LaraFreeEngine {
    fn id(&self) -> &'static str {
        LARA_FREE_ID
    }

    fn label(&self) -> &'static str {
        "Lara Free"
    }

    fn default_weight(&self) -> f64 {
        2.0
    }

    fn min_interval(&self) -> Duration {
        Duration::from_millis(1_000)
    }

    fn supports_direction(&self, source: &LangCode, target: &LangCode) -> bool {
        let (Ok(from), Ok(to)) = (map_lara_lang(source, false), map_lara_lang(target, true)) else {
            return false;
        };
        from.is_empty() || from != to
    }

    fn translate_scalar<'a>(
        &'a self,
        text: &'a str,
        ctx: &'a EngineContext<'a>,
    ) -> BoxFuture<'a, Result<String, EngineError>> {
        Box::pin(async move {
            let from = map_lara_lang(ctx.source_lang, false)?;
            let to = map_lara_lang(ctx.target_lang, true)?;
            if !from.is_empty() && from == to {
                return Ok(text.to_string());
            }
            translate_chunked(
                LARA_FREE_ID,
                text,
                MAX_CHUNK_CODEPOINTS,
                ChunkUnit::Codepoints,
                ctx,
                |chunk| self.translate_chunk(chunk, &from, &to, ctx),
            )
            .await
        })
    }
}
