use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use crate::error::EngineError;
use crate::ports::transport::encode_form_pairs;
use crate::ports::{BoxFuture, HttpRequest, SharedTransport};
use crate::providers::tier2_pool::group_b::{
    MAX_CHUNK_CODEPOINTS, detect_local_lang, fetch_json, is_valid_lang_tag, non_empty_trimmed,
    translate_chunks, validate_lang,
};
use crate::providers::{Tier2EngineDeps, TranslationEngine};
use crate::text::{
    detect_chinese_script, detect_language_high_confidence, has_non_latin_han_script,
};
use crate::types::{EngineContext, FailureCategory, LangCode};

const SO360_URL: &str = "https://fanyi.so.com:443/index/search";
const ITRANSLATE_URL: &str = "https://web-api.itranslateapp.com:443/v3/texts/translate";
const TRANSLATE_COM_DETECT_URL: &str =
    "https://www.translate.com:443/translator/ajax_lang_auto_detect";
const TRANSLATE_COM_URL: &str = "https://www.translate.com:443/translator/ajax_translate";
const PONS_URL: &str = "https://api.pons.com:443/text-translation-web/v4/translate?locale=en";
const WIKIMEDIA_MINT_URL: &str = "https://translate.wmcloud.org:443/api/translate";

pub fn build_engines(deps: &Tier2EngineDeps) -> Vec<Arc<dyn TranslationEngine>> {
    vec![
        Arc::new(So360Engine {
            transport: Arc::clone(&deps.transport),
        }),
        Arc::new(ITranslateEngine {
            transport: Arc::clone(&deps.transport),
        }),
        Arc::new(TranslateComEngine {
            transport: Arc::clone(&deps.transport),
        }),
        Arc::new(PonsEngine {
            transport: Arc::clone(&deps.transport),
        }),
        Arc::new(WikimediaMintEngine {
            transport: Arc::clone(&deps.transport),
        }),
    ]
}

fn bad_request(provider: &'static str, reason: &'static str) -> EngineError {
    EngineError::classified(provider, FailureCategory::Request, Some(400), None, reason)
}

// ---------- 1. so360Free ----------

struct So360Engine {
    transport: SharedTransport,
}

#[derive(Deserialize)]
struct So360Response {
    error: Option<i64>,
    data: Option<So360Data>,
}

#[derive(Deserialize)]
struct So360Data {
    fanyi: Option<String>,
}

fn resolve_so360_lang(lang: &LangCode, text: &str) -> Result<&'static str, EngineError> {
    match lang {
        LangCode::En => Ok("en"),
        LangCode::ZhHans => Ok("zh"),
        LangCode::Auto => match detect_chinese_script(text) {
            Some(LangCode::ZhHans) => Ok("zh"),
            Some(LangCode::ZhHant) => Err(bad_request("so360Free", "traditional chinese rejected")),
            _ => match detect_language_high_confidence(text) {
                Some(LangCode::ZhHans) => Ok("zh"),
                Some(LangCode::ZhHant) => {
                    Err(bad_request("so360Free", "traditional chinese rejected"))
                }
                Some(LangCode::En) => Ok("en"),
                Some(_) => Err(bad_request("so360Free", "unsupported detected language")),
                None if has_non_latin_han_script(text) => {
                    Err(bad_request("so360Free", "non-latin script rejected"))
                }
                None => Ok("en"),
            },
        },
        _ => Err(bad_request("so360Free", "only en<->zh-Hans supported")),
    }
}

impl TranslationEngine for So360Engine {
    fn id(&self) -> &'static str {
        "so360Free"
    }

    fn label(&self) -> &'static str {
        "360 Translate"
    }

    fn default_weight(&self) -> f64 {
        3.0
    }

    fn supports_direction(&self, source: &LangCode, target: &LangCode) -> bool {
        let target_ok = matches!(target, LangCode::En | LangCode::ZhHans);
        let source_ok = matches!(source, LangCode::Auto | LangCode::En | LangCode::ZhHans);
        target_ok && source_ok && source != target
    }

    fn translate_scalar<'a>(
        &'a self,
        text: &'a str,
        ctx: &'a EngineContext<'a>,
    ) -> BoxFuture<'a, Result<String, EngineError>> {
        Box::pin(async move {
            if text.trim().is_empty() {
                return Ok(text.to_string());
            }
            validate_lang(ctx.source_lang, false, self.id())?;
            validate_lang(ctx.target_lang, true, self.id())?;
            let from = resolve_so360_lang(ctx.source_lang, text)?;
            let to = resolve_so360_lang(ctx.target_lang, text)?;
            if from == to {
                return Err(bad_request(self.id(), "source and target language match"));
            }
            let eng = if from == "en" { "1" } else { "0" };
            let transport = Arc::clone(&self.transport);
            translate_chunks(self.id(), text, ctx, |chunk| {
                let transport = Arc::clone(&transport);
                async move {
                    let body = encode_form_pairs(&[
                        ("eng", eng),
                        ("validate", ""),
                        ("ignore_trans", "0"),
                        ("query", &chunk),
                    ]);
                    let req = HttpRequest::post_bytes(
                        SO360_URL,
                        "application/x-www-form-urlencoded",
                        body.into_bytes(),
                        ctx.attempt_timeout,
                    )
                    .with_header("pro", "fanyi");
                    let parsed: So360Response =
                        fetch_json(&transport, req, ctx, "so360Free").await?;
                    if parsed.error != Some(0) {
                        return Err(EngineError::classified(
                            "so360Free",
                            FailureCategory::Unavailable,
                            Some(502),
                            None,
                            "so360 error status",
                        ));
                    }
                    non_empty_trimmed(parsed.data.and_then(|d| d.fanyi).as_deref(), "so360Free")
                }
            })
            .await
        })
    }
}

// ---------- 2. itranslateFree ----------

struct ITranslateEngine {
    transport: SharedTransport,
}

#[derive(Deserialize)]
struct ITranslateResponse {
    target: Option<ITranslateTarget>,
}

#[derive(Deserialize)]
struct ITranslateTarget {
    text: Option<String>,
}

fn map_itranslate_lang(lang: &LangCode) -> String {
    match lang {
        LangCode::Auto => "auto".to_string(),
        LangCode::ZhHans => "zh-CN".to_string(),
        LangCode::ZhHant => "zh-TW".to_string(),
        _ => lang.canonical_tag().to_ascii_lowercase(),
    }
}

impl TranslationEngine for ITranslateEngine {
    fn id(&self) -> &'static str {
        "itranslateFree"
    }

    fn label(&self) -> &'static str {
        "iTranslate"
    }

    fn default_weight(&self) -> f64 {
        2.0
    }

    fn supports_direction(&self, source: &LangCode, target: &LangCode) -> bool {
        !matches!(target, LangCode::Auto) && (matches!(source, LangCode::Auto) || source != target)
    }

    fn translate_scalar<'a>(
        &'a self,
        text: &'a str,
        ctx: &'a EngineContext<'a>,
    ) -> BoxFuture<'a, Result<String, EngineError>> {
        Box::pin(async move {
            if text.trim().is_empty() {
                return Ok(text.to_string());
            }
            validate_lang(ctx.source_lang, false, self.id())?;
            validate_lang(ctx.target_lang, true, self.id())?;
            let from = map_itranslate_lang(ctx.source_lang);
            let to = map_itranslate_lang(ctx.target_lang);
            if from.eq_ignore_ascii_case(&to) {
                return Ok(text.to_string());
            }
            let transport = Arc::clone(&self.transport);
            translate_chunks(self.id(), text, ctx, |chunk| {
                let transport = Arc::clone(&transport);
                let from = from.clone();
                let to = to.clone();
                async move {
                    let payload = json!({
                        "source": { "dialect": from, "text": chunk },
                        "target": { "dialect": to },
                    });
                    let body = serde_json::to_vec(&payload).map_err(|_| {
                        bad_request("itranslateFree", "failed to serialize request")
                    })?;
                    let req = HttpRequest::post_json(ITRANSLATE_URL, body, ctx.attempt_timeout);
                    let parsed: ITranslateResponse =
                        fetch_json(&transport, req, ctx, "itranslateFree").await?;
                    non_empty_trimmed(
                        parsed.target.and_then(|t| t.text).as_deref(),
                        "itranslateFree",
                    )
                }
            })
            .await
        })
    }
}

// ---------- 3. translateComFree ----------

struct TranslateComEngine {
    transport: SharedTransport,
}

#[derive(Deserialize)]
struct TranslateComDetectResponse {
    result: Option<String>,
    language: Option<String>,
}

#[derive(Deserialize)]
struct TranslateComResponse {
    result: Option<String>,
    message: Option<String>,
    translated_text: Option<String>,
}

fn map_translate_com_lang(lang: &LangCode) -> String {
    match lang {
        LangCode::Auto => "auto".to_string(),
        LangCode::ZhHans => "zh".to_string(),
        LangCode::ZhHant => "zh-TW".to_string(),
        _ => lang.primary_tag().to_string(),
    }
}

async fn detect_translate_com_language(
    transport: &SharedTransport,
    text: &str,
    ctx: &EngineContext<'_>,
) -> Result<String, EngineError> {
    let sample: String = text.chars().take(MAX_CHUNK_CODEPOINTS).collect();
    let body = encode_form_pairs(&[("text_to_translate", &sample)]);
    let req = HttpRequest::post_bytes(
        TRANSLATE_COM_DETECT_URL,
        "application/x-www-form-urlencoded",
        body.into_bytes(),
        ctx.attempt_timeout,
    )
    .with_header("x-requested-with", "XMLHttpRequest");
    let parsed: TranslateComDetectResponse =
        fetch_json(transport, req, ctx, "translateComFree").await?;
    let lang = parsed.language.unwrap_or_default();
    if parsed.result.as_deref() != Some("success") || !is_valid_lang_tag(&lang.to_ascii_lowercase())
    {
        return Err(EngineError::classified(
            "translateComFree",
            FailureCategory::Unavailable,
            Some(502),
            None,
            "translateComFree language detect failed",
        ));
    }
    Ok(lang)
}

impl TranslationEngine for TranslateComEngine {
    fn id(&self) -> &'static str {
        "translateComFree"
    }

    fn label(&self) -> &'static str {
        "Translate.com"
    }

    fn default_weight(&self) -> f64 {
        2.0
    }

    fn supports_direction(&self, source: &LangCode, target: &LangCode) -> bool {
        !matches!(target, LangCode::Auto) && (matches!(source, LangCode::Auto) || source != target)
    }

    fn translate_scalar<'a>(
        &'a self,
        text: &'a str,
        ctx: &'a EngineContext<'a>,
    ) -> BoxFuture<'a, Result<String, EngineError>> {
        Box::pin(async move {
            if text.trim().is_empty() {
                return Ok(text.to_string());
            }
            validate_lang(ctx.source_lang, false, self.id())?;
            validate_lang(ctx.target_lang, true, self.id())?;
            let to = map_translate_com_lang(ctx.target_lang);
            let mut from = map_translate_com_lang(ctx.source_lang);
            if from == "auto" {
                from = detect_translate_com_language(&self.transport, text, ctx).await?;
            }
            if from.eq_ignore_ascii_case(&to) {
                return Ok(text.to_string());
            }
            let transport = Arc::clone(&self.transport);
            translate_chunks(self.id(), text, ctx, |chunk| {
                let transport = Arc::clone(&transport);
                let from = from.clone();
                let to = to.clone();
                async move {
                    let body = encode_form_pairs(&[
                        ("text_to_translate", chunk.as_str()),
                        ("source_lang", from.as_str()),
                        ("translated_lang", to.as_str()),
                        ("use_cache_only", "false"),
                    ]);
                    let req = HttpRequest::post_bytes(
                        TRANSLATE_COM_URL,
                        "application/x-www-form-urlencoded",
                        body.into_bytes(),
                        ctx.attempt_timeout,
                    )
                    .with_header("x-requested-with", "XMLHttpRequest");
                    let parsed: TranslateComResponse =
                        fetch_json(&transport, req, ctx, "translateComFree").await?;
                    if parsed.result.as_deref() != Some("success") {
                        if parsed.message.as_deref() == Some("must_log_in") {
                            return Err(EngineError::classified(
                                "translateComFree",
                                FailureCategory::Blocked,
                                Some(403),
                                None,
                                "login required",
                            ));
                        }
                        return Err(EngineError::classified(
                            "translateComFree",
                            FailureCategory::Unavailable,
                            Some(502),
                            None,
                            "translateComFree returned non-success",
                        ));
                    }
                    non_empty_trimmed(parsed.translated_text.as_deref(), "translateComFree")
                }
            })
            .await
        })
    }
}

// ---------- 4. ponsFree ----------

struct PonsEngine {
    transport: SharedTransport,
}

#[derive(Deserialize)]
struct PonsResponse {
    text: Option<String>,
}

fn map_pons_lang(lang: &LangCode) -> Option<String> {
    match lang {
        LangCode::Auto => None,
        LangCode::ZhHans => Some("zh-cn".to_string()),
        LangCode::ZhHant => Some("zh-tw".to_string()),
        _ => Some(lang.primary_tag().to_string()),
    }
}

impl TranslationEngine for PonsEngine {
    fn id(&self) -> &'static str {
        "ponsFree"
    }

    fn label(&self) -> &'static str {
        "PONS"
    }

    fn default_weight(&self) -> f64 {
        2.0
    }

    fn supports_direction(&self, source: &LangCode, target: &LangCode) -> bool {
        !matches!(target, LangCode::Auto) && (matches!(source, LangCode::Auto) || source != target)
    }

    fn translate_scalar<'a>(
        &'a self,
        text: &'a str,
        ctx: &'a EngineContext<'a>,
    ) -> BoxFuture<'a, Result<String, EngineError>> {
        Box::pin(async move {
            if text.trim().is_empty() {
                return Ok(text.to_string());
            }
            validate_lang(ctx.source_lang, false, self.id())?;
            validate_lang(ctx.target_lang, true, self.id())?;
            let from = map_pons_lang(ctx.source_lang);
            let to = map_pons_lang(ctx.target_lang)
                .ok_or_else(|| bad_request(self.id(), "auto target language not supported"))?;
            if let Some(ref f) = from
                && f.eq_ignore_ascii_case(&to)
            {
                return Ok(text.to_string());
            }
            let transport = Arc::clone(&self.transport);
            translate_chunks(self.id(), text, ctx, |chunk| {
                let transport = Arc::clone(&transport);
                let from = from.clone();
                let to = to.clone();
                async move {
                    let mut payload = serde_json::Map::new();
                    payload.insert(
                        "impressionId".to_string(),
                        json!(Uuid::new_v4().to_string()),
                    );
                    if let Some(src) = from {
                        payload.insert("sourceLanguage".to_string(), json!(src));
                    }
                    payload.insert("targetLanguage".to_string(), json!(to));
                    payload.insert("text".to_string(), json!(chunk));
                    let body = serde_json::to_vec(&payload)
                        .map_err(|_| bad_request("ponsFree", "failed to serialize request"))?;
                    let req = HttpRequest::post_json(PONS_URL, body, ctx.attempt_timeout);
                    let parsed: PonsResponse = fetch_json(&transport, req, ctx, "ponsFree").await?;
                    non_empty_trimmed(parsed.text.as_deref(), "ponsFree")
                }
            })
            .await
        })
    }
}

// ---------- 5. wikimediaMintFree ----------

struct WikimediaMintEngine {
    transport: SharedTransport,
}

#[derive(Deserialize)]
struct WikimediaMintResponse {
    translation: Option<String>,
}

fn map_wikimedia_lang(
    lang: &LangCode,
    is_target: bool,
    sample_text: &str,
) -> Result<String, EngineError> {
    if is_target && lang.is_traditional_chinese() {
        return Err(bad_request(
            "wikimediaMintFree",
            "traditional chinese target rejected",
        ));
    }
    let resolved = if matches!(lang, LangCode::Auto) {
        detect_local_lang(sample_text, "wikimediaMintFree")?
    } else {
        lang.clone()
    };
    Ok(match resolved {
        LangCode::ZhHans | LangCode::ZhHant => "zh".to_string(),
        other => other.primary_tag().to_string(),
    })
}

impl TranslationEngine for WikimediaMintEngine {
    fn id(&self) -> &'static str {
        "wikimediaMintFree"
    }

    fn label(&self) -> &'static str {
        "Wikimedia MinT"
    }

    fn default_weight(&self) -> f64 {
        2.0
    }

    fn min_interval(&self) -> Duration {
        Duration::from_millis(1_000)
    }

    fn supports_direction(&self, source: &LangCode, target: &LangCode) -> bool {
        !matches!(target, LangCode::Auto)
            && !target.is_traditional_chinese()
            && (matches!(source, LangCode::Auto) || source != target)
    }

    fn translate_scalar<'a>(
        &'a self,
        text: &'a str,
        ctx: &'a EngineContext<'a>,
    ) -> BoxFuture<'a, Result<String, EngineError>> {
        Box::pin(async move {
            if text.trim().is_empty() {
                return Ok(text.to_string());
            }
            validate_lang(ctx.source_lang, false, self.id())?;
            validate_lang(ctx.target_lang, true, self.id())?;
            let from = map_wikimedia_lang(ctx.source_lang, false, text)?;
            let to = map_wikimedia_lang(ctx.target_lang, true, text)?;
            if from.eq_ignore_ascii_case(&to) {
                return Ok(text.to_string());
            }
            let transport = Arc::clone(&self.transport);
            translate_chunks(self.id(), text, ctx, |chunk| {
                let transport = Arc::clone(&transport);
                let from = from.clone();
                let to = to.clone();
                async move {
                    let payload = json!({
                        "content": chunk,
                        "source_language": from,
                        "target_language": to,
                        "format": "text",
                    });
                    let body = serde_json::to_vec(&payload).map_err(|_| {
                        bad_request("wikimediaMintFree", "failed to serialize request")
                    })?;
                    let req = HttpRequest::post_json(WIKIMEDIA_MINT_URL, body, ctx.attempt_timeout);
                    let parsed: WikimediaMintResponse =
                        fetch_json(&transport, req, ctx, "wikimediaMintFree").await?;
                    non_empty_trimmed(parsed.translation.as_deref(), "wikimediaMintFree")
                }
            })
            .await
        })
    }
}
