use std::time::Duration;

use serde_json::json;

use crate::error::{EngineError, classify_http_status};
use crate::ports::{BoxFuture, HttpRequest, SharedClock, SharedTransport};
use crate::providers::tier2_pool::group_a::common::{
    build_query_url, ensure_ok, read_json, remaining_timeout, send_request,
    status_from_business_code, translate_chunked,
};
use crate::providers::{Tier2EngineDeps, TranslationEngine};
use crate::text::ChunkUnit;
use crate::types::{EngineContext, FailureCategory, LangCode};

pub const VOLCENGINE_FREE_URL: &str = "https://translate.volcengine.com/crx/translate/v1/";
pub const VOLCENGINE_FREE_ID: &str = "volcengineFree";
pub const YANDEX_FREE_URL: &str = "https://translate.yandex.net/api/v1/tr.json/translate";
pub const YANDEX_FREE_ID: &str = "yandexFree";

const MAX_CHUNK_CODEPOINTS: usize = 1_000;

fn map_lang(
    provider: &'static str,
    lang: &LangCode,
    is_target: bool,
) -> Result<&'static str, EngineError> {
    if is_target && *lang == LangCode::Auto {
        return Err(EngineError::classified(
            provider,
            FailureCategory::Request,
            Some(400),
            None,
            "target language cannot be auto",
        ));
    }
    match lang {
        LangCode::ZhHans => Ok("zh"),
        LangCode::ZhHant => {
            if !is_target {
                Ok("zh")
            } else if provider == YANDEX_FREE_ID {
                Err(EngineError::classified(
                    provider,
                    FailureCategory::Request,
                    Some(400),
                    None,
                    "yandex does not support traditional chinese target",
                ))
            } else {
                Ok("zh-Hant")
            }
        }
        _ => Ok(""),
    }
}

fn lang_tag(
    provider: &'static str,
    lang: &LangCode,
    is_target: bool,
) -> Result<String, EngineError> {
    let mapped = map_lang(provider, lang, is_target)?;
    if !mapped.is_empty() {
        Ok(mapped.to_string())
    } else {
        Ok(lang.canonical_tag().to_string())
    }
}

pub struct VolcengineFreeEngine {
    transport: SharedTransport,
    clock: SharedClock,
}

impl VolcengineFreeEngine {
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
            "source_language": from,
            "target_language": to,
            "text": chunk,
        });
        let body = serde_json::to_vec(&payload).map_err(|_| {
            EngineError::classified(
                VOLCENGINE_FREE_ID,
                FailureCategory::Request,
                Some(400),
                None,
                "failed to encode volcengine request",
            )
        })?;
        let timeout = remaining_timeout(self.clock.as_ref(), ctx, None)?;
        let req = HttpRequest::post_json(VOLCENGINE_FREE_URL, body, timeout);
        let resp = send_request(VOLCENGINE_FREE_ID, &self.transport, req, ctx).await?;
        let resp = ensure_ok(VOLCENGINE_FREE_ID, resp)?;
        let value = read_json(VOLCENGINE_FREE_ID, resp, ctx).await?;
        let status_code = value
            .get("base_resp")
            .and_then(|v| v.get("status_code"))
            .and_then(|v| v.as_i64());
        if status_code != Some(0) {
            return Err(EngineError::classified(
                VOLCENGINE_FREE_ID,
                FailureCategory::Unavailable,
                Some(502),
                None,
                "volcengine business status failed",
            ));
        }
        let translated = value
            .get("translation")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                EngineError::classified(
                    VOLCENGINE_FREE_ID,
                    FailureCategory::Unavailable,
                    Some(502),
                    None,
                    "volcengine translation empty",
                )
            })?;
        Ok(translated.to_string())
    }
}

impl TranslationEngine for VolcengineFreeEngine {
    fn id(&self) -> &'static str {
        VOLCENGINE_FREE_ID
    }

    fn label(&self) -> &'static str {
        "Volcengine Free"
    }

    fn default_weight(&self) -> f64 {
        3.0
    }

    fn min_interval(&self) -> Duration {
        Duration::from_millis(300)
    }

    fn supports_direction(&self, source: &LangCode, target: &LangCode) -> bool {
        *target != LangCode::Auto && (*source == LangCode::Auto || source != target)
    }

    fn translate_scalar<'a>(
        &'a self,
        text: &'a str,
        ctx: &'a EngineContext<'a>,
    ) -> BoxFuture<'a, Result<String, EngineError>> {
        Box::pin(async move {
            let from = lang_tag(VOLCENGINE_FREE_ID, ctx.source_lang, false)?;
            let to = lang_tag(VOLCENGINE_FREE_ID, ctx.target_lang, true)?;
            translate_chunked(
                VOLCENGINE_FREE_ID,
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

pub struct YandexFreeEngine {
    transport: SharedTransport,
    clock: SharedClock,
}

impl YandexFreeEngine {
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
        let req_id = format!("{}-0-0", uuid::Uuid::new_v4().simple());
        let mut pairs = vec![
            ("id", req_id.as_str()),
            ("srv", "android"),
            ("target_lang", to),
            ("text", chunk.as_str()),
        ];
        if from != "auto" {
            pairs.push(("source_lang", from));
        }
        let url = build_query_url(YANDEX_FREE_URL, &pairs);
        let timeout = remaining_timeout(self.clock.as_ref(), ctx, None)?;
        let req = HttpRequest::post_json(url, Vec::new(), timeout);
        let resp = send_request(YANDEX_FREE_ID, &self.transport, req, ctx).await?;
        let resp = ensure_ok(YANDEX_FREE_ID, resp)?;
        let value = read_json(YANDEX_FREE_ID, resp, ctx).await?;
        let code = value.get("code").and_then(|v| v.as_i64());
        if code != Some(200) {
            let status = status_from_business_code(code);
            return Err(EngineError::classified(
                YANDEX_FREE_ID,
                classify_http_status(status),
                Some(status),
                None,
                "yandex business status failed",
            ));
        }
        let Some(items) = value.get("text").and_then(|v| v.as_array()) else {
            return Err(EngineError::classified(
                YANDEX_FREE_ID,
                FailureCategory::Unavailable,
                Some(502),
                None,
                "yandex response text missing",
            ));
        };
        if items.is_empty() {
            return Err(EngineError::classified(
                YANDEX_FREE_ID,
                FailureCategory::Unavailable,
                Some(502),
                None,
                "yandex response text empty",
            ));
        }
        let mut joined = String::new();
        for item in items {
            let Some(part) = item.as_str().filter(|s| !s.trim().is_empty()) else {
                return Err(EngineError::classified(
                    YANDEX_FREE_ID,
                    FailureCategory::Unavailable,
                    Some(502),
                    None,
                    "yandex response item invalid",
                ));
            };
            joined.push_str(part);
        }
        let trimmed = joined.trim();
        if trimmed.is_empty() {
            return Err(EngineError::classified(
                YANDEX_FREE_ID,
                FailureCategory::Unavailable,
                Some(502),
                None,
                "yandex translation empty",
            ));
        }
        Ok(trimmed.to_string())
    }
}

impl TranslationEngine for YandexFreeEngine {
    fn id(&self) -> &'static str {
        YANDEX_FREE_ID
    }

    fn label(&self) -> &'static str {
        "Yandex Free"
    }

    fn default_weight(&self) -> f64 {
        1.0
    }

    fn min_interval(&self) -> Duration {
        Duration::from_millis(300)
    }

    fn supports_direction(&self, source: &LangCode, target: &LangCode) -> bool {
        *target != LangCode::Auto
            && *target != LangCode::ZhHant
            && (*source == LangCode::Auto || source != target)
    }

    fn translate_scalar<'a>(
        &'a self,
        text: &'a str,
        ctx: &'a EngineContext<'a>,
    ) -> BoxFuture<'a, Result<String, EngineError>> {
        Box::pin(async move {
            let from = lang_tag(YANDEX_FREE_ID, ctx.source_lang, false)?;
            let to = lang_tag(YANDEX_FREE_ID, ctx.target_lang, true)?;
            translate_chunked(
                YANDEX_FREE_ID,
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
