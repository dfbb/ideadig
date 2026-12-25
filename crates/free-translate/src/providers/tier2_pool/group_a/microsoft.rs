use std::time::Duration;

use crate::error::EngineError;
use crate::ports::{BoxFuture, HttpRequest, SharedClock, SharedTransport};
use crate::providers::tier2_pool::group_a::common::{
    build_query_url, ensure_ok, read_json, remaining_timeout, send_request,
};
use crate::providers::{BatchTranslationEngine, Tier2EngineDeps, TranslationEngine};
use crate::text::{escape_html_entities, unescape_html_entities_once, verify_html_entity_multiset};
use crate::types::{EngineContext, FailureCategory, LangCode};

pub const MICROSOFT_TRANSLATE_URL: &str = "https://edge.microsoft.com/translate/translatetext";
pub const MICROSOFT_ID: &str = "microsoft";

pub struct MicrosoftEngine {
    transport: SharedTransport,
    clock: SharedClock,
}

impl MicrosoftEngine {
    pub fn new(deps: &Tier2EngineDeps) -> Self {
        Self {
            transport: deps.transport.clone(),
            clock: deps.clock.clone(),
        }
    }
}

fn map_microsoft_source(lang: &LangCode) -> &str {
    match lang {
        LangCode::Auto => "",
        LangCode::SrCyrl => "sr-Cyrl",
        other => other.canonical_tag(),
    }
}

fn map_microsoft_target(lang: &LangCode) -> Result<&str, EngineError> {
    match lang {
        LangCode::Auto => Err(EngineError::classified(
            MICROSOFT_ID,
            FailureCategory::Request,
            Some(400),
            None,
            "target language cannot be auto",
        )),
        LangCode::SrCyrl => Ok("sr-Cyrl"),
        other => Ok(other.canonical_tag()),
    }
}

impl TranslationEngine for MicrosoftEngine {
    fn id(&self) -> &'static str {
        MICROSOFT_ID
    }

    fn label(&self) -> &'static str {
        "Microsoft"
    }

    fn default_weight(&self) -> f64 {
        5.0
    }

    fn max_concurrency(&self) -> usize {
        2
    }

    fn min_interval(&self) -> Duration {
        Duration::from_millis(100)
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
            let single = [text.to_string()];
            let mut out = self.translate_native_batch(&single, None, ctx).await?;
            out.pop().ok_or_else(|| {
                EngineError::structural(MICROSOFT_ID, "microsoft missing single result")
            })
        })
    }

    fn as_batch(&self) -> Option<&dyn BatchTranslationEngine> {
        Some(self)
    }
}

impl BatchTranslationEngine for MicrosoftEngine {
    fn translate_native_batch<'a>(
        &'a self,
        texts: &'a [String],
        _image_label_slots: Option<&'a [usize]>,
        ctx: &'a EngineContext<'a>,
    ) -> BoxFuture<'a, Result<Vec<String>, EngineError>> {
        Box::pin(async move {
            if texts.is_empty() {
                return Ok(Vec::new());
            }
            if ctx.cancel.is_cancelled() {
                return Err(EngineError::Cancelled);
            }
            let from = map_microsoft_source(ctx.source_lang);
            let to = map_microsoft_target(ctx.target_lang)?;
            let url = build_query_url(
                MICROSOFT_TRANSLATE_URL,
                &[("from", from), ("to", to), ("isEnterpriseClient", "false")],
            );
            let escaped: Vec<String> = texts.iter().map(|t| escape_html_entities(t)).collect();
            let body = serde_json::to_vec(&escaped).map_err(|_| {
                EngineError::classified(
                    MICROSOFT_ID,
                    FailureCategory::Request,
                    Some(400),
                    None,
                    "failed to encode microsoft request",
                )
            })?;
            let timeout = remaining_timeout(self.clock.as_ref(), ctx, None)?;
            let req = HttpRequest::post_json(url, body, timeout);
            let resp = send_request(MICROSOFT_ID, &self.transport, req, ctx).await?;
            let resp = ensure_ok(MICROSOFT_ID, resp)?;
            let value = read_json(MICROSOFT_ID, resp, ctx).await?;

            let Some(items) = value.as_array() else {
                return Err(EngineError::structural(
                    MICROSOFT_ID,
                    "microsoft response was not an array",
                ));
            };
            if items.len() != texts.len() {
                return Err(EngineError::structural(
                    MICROSOFT_ID,
                    "microsoft batch length mismatch",
                ));
            }
            let mut results = Vec::with_capacity(texts.len());
            for (source, item) in texts.iter().zip(items.iter()) {
                let translations = item.get("translations").and_then(|v| v.as_array());
                let raw_text = match translations {
                    Some(arr) if arr.len() == 1 => arr[0].get("text").and_then(|v| v.as_str()),
                    _ => None,
                };
                let Some(raw_text) = raw_text else {
                    return Err(EngineError::structural(
                        MICROSOFT_ID,
                        "microsoft item translation missing",
                    ));
                };
                let decoded = unescape_html_entities_once(raw_text);
                if !verify_html_entity_multiset(source, &decoded) {
                    return Err(EngineError::structural(
                        MICROSOFT_ID,
                        "microsoft html entity multiset mismatch",
                    ));
                }
                results.push(decoded);
            }
            Ok(results)
        })
    }
}
