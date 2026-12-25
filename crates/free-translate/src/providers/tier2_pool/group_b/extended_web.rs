use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use parking_lot::Mutex;
use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::error::EngineError;
use crate::ports::transport::encode_form_pairs;
use crate::ports::{BoxFuture, HttpRequest, SharedClock, SharedTransport};
use crate::providers::tier2_pool::group_b::{
    MAX_CHUNK_CODEPOINTS, classify_non_2xx, detect_local_lang, execute_request, fetch_json,
    fetch_text_with_headers, non_empty_trimmed, translate_chunks, validate_lang,
};
use crate::providers::{BatchTranslationEngine, Tier2EngineDeps, TranslationEngine};
use crate::text::{contains_sentinel_marker, repair_tartu_trailing_underscore};
use crate::types::{EngineContext, FailureCategory, LangCode};

const IFLYREC_URL: &str = "https://www.iflyrec.com:443/TranslationService/v1/textTranslation";
const VIVALDI_URL: &str = "https://mimir.vivaldi.com:443/translate";
const GLOSBE_URL: &str = "https://translator-api.glosbe.com:443/translateByLang";
const LINDAT_BASE_URL: &str = "https://lindat.mff.cuni.cz:443/services/translation/api/v2/models";
const TARTUNLP_URL: &str = "https://api.tartunlp.ai:443/translation/v2";
const DUCKDUCKGO_INIT_URL: &str = "https://duckduckgo.com:443/?q=translate&ia=web";
const DUCKDUCKGO_TRANSLATE_URL: &str = "https://duckduckgo.com:443/translation.js";
const MIRAI_HOME_URL: &str = "https://miraitranslate.com:443/trial/";
const MIRAI_TRANSLATE_URL: &str = "https://trial.miraitranslate.com:443/trial/api/translate.php";
const DUCKDUCKGO_VQD_TTL_MS: u64 = 5 * 60_000;

const LINDAT_MODELS: &[&str] = &[
    "en-cs", "cs-en", "en-hi", "en-fr", "fr-en", "en-de", "de-en", "ru-en", "en-ru", "en-pl",
    "pl-en", "uk-cs", "cs-uk", "ru-cs", "cs-ru",
];
const LINDAT_TARGETS: &[&str] = &["cs", "en", "hi", "fr", "de", "ru", "pl", "uk"];
const TARTUNLP_LANGS: &[&str] = &["en", "et", "fi", "de", "lv", "lt", "ru", "uk"];
const MIRAI_PAIR_LANGS: &[&str] = &[
    "en", "zh", "ko", "fr", "de", "es", "it", "pt", "ru", "vi", "th", "id",
];

static FRTERM_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"__FRTERM_[a-f0-9]{12}_x*\d+__").ok());
static FRTERM_CI_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?i)__FRTERM_[a-f0-9]{12}_x*\d+__").ok());
static FRTERM_PREFIX_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?i)__FRTERM_").ok());
static DDG_VQD_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r#"(?i)vqd=["']?([0-9-]+)["']?"#).ok());
static MIRAI_COOKIE_RE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(r"(?:^|[,;]\s*)translate_session=([A-Za-z0-9%._~|+/=-]{1,4096})").ok()
});
static MIRAI_TRAN_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r#"(?i)tran["':\s=]+["']([A-Za-z0-9_-]{16,256})["']"#).ok());

pub fn build_engines(deps: &Tier2EngineDeps) -> Vec<Arc<dyn TranslationEngine>> {
    vec![
        Arc::new(IflyrecEngine {
            transport: Arc::clone(&deps.transport),
        }),
        Arc::new(VivaldiEngine {
            transport: Arc::clone(&deps.transport),
        }),
        Arc::new(GlosbeEngine {
            transport: Arc::clone(&deps.transport),
        }),
        Arc::new(LindatEngine {
            transport: Arc::clone(&deps.transport),
        }),
        Arc::new(TartuNlpEngine {
            transport: Arc::clone(&deps.transport),
        }),
        Arc::new(DuckDuckGoEngine {
            transport: Arc::clone(&deps.transport),
            clock: Arc::clone(&deps.clock),
            vqd_cache: Mutex::new(None),
        }),
        Arc::new(MiraiEngine {
            transport: Arc::clone(&deps.transport),
        }),
    ]
}

fn bad_request(provider: &'static str, reason: &'static str) -> EngineError {
    EngineError::classified(provider, FailureCategory::Request, Some(400), None, reason)
}

fn primary_lang(lang: &LangCode) -> &str {
    match lang {
        LangCode::ZhHans | LangCode::ZhHant => "zh",
        other => other.primary_tag(),
    }
}

fn has_invalid_native_batch_slot(texts: &[String]) -> bool {
    texts.iter().any(|t| {
        t.trim().is_empty()
            || t.chars().count() > MAX_CHUNK_CODEPOINTS
            || contains_sentinel_marker(t)
    })
}

fn extract_frterm_tokens<'a>(
    text: &'a str,
    provider: &'static str,
) -> Result<Vec<&'a str>, EngineError> {
    let re = FRTERM_RE
        .as_ref()
        .ok_or_else(|| bad_request(provider, "frterm regex unavailable"))?;
    Ok(re.find_iter(text).map(|m| m.as_str()).collect())
}

fn verify_exact_frterm_multiset(
    expected: &[&str],
    actual_text: &str,
    provider: &'static str,
) -> Result<(), EngineError> {
    let re = FRTERM_RE
        .as_ref()
        .ok_or_else(|| bad_request(provider, "frterm regex unavailable"))?;
    let prefix_re = FRTERM_PREFIX_RE
        .as_ref()
        .ok_or_else(|| bad_request(provider, "frterm prefix regex unavailable"))?;

    let mut expected_counts: BTreeMap<&str, usize> = BTreeMap::new();
    for tok in expected {
        *expected_counts.entry(*tok).or_insert(0) += 1;
    }

    let mut actual_counts: BTreeMap<&str, usize> = BTreeMap::new();
    let mut matched = 0usize;
    for m in re.find_iter(actual_text) {
        if actual_text[m.end()..].starts_with('_') {
            return Err(bad_request(
                provider,
                "placeholder trailing underscore invalid",
            ));
        }
        matched += 1;
        *actual_counts.entry(m.as_str()).or_insert(0) += 1;
    }
    if prefix_re.find_iter(actual_text).count() != matched || expected_counts != actual_counts {
        return Err(bad_request(provider, "placeholder multiset mismatch"));
    }
    Ok(())
}

fn normalize_iflyrec_tokens(query: &str, translated: &str) -> Result<String, EngineError> {
    let expected = extract_frterm_tokens(query, "iflyrecFree")?;
    if expected.is_empty() {
        return Ok(translated.to_string());
    }
    let ci_re = FRTERM_CI_RE
        .as_ref()
        .ok_or_else(|| bad_request("iflyrecFree", "frterm regex unavailable"))?;
    let canonical: HashMap<String, &str> = expected
        .iter()
        .map(|tok| (tok.to_ascii_lowercase(), *tok))
        .collect();
    let mut unknown = false;
    let normalized = ci_re
        .replace_all(translated, |caps: &regex::Captures<'_>| {
            let matched = caps.get(0).map(|m| m.as_str()).unwrap_or_default();
            match canonical.get(&matched.to_ascii_lowercase()) {
                Some(tok) => (*tok).to_string(),
                None => {
                    unknown = true;
                    String::new()
                }
            }
        })
        .into_owned();
    if unknown {
        return Err(bad_request("iflyrecFree", "unknown placeholder token"));
    }
    verify_exact_frterm_multiset(&expected, &normalized, "iflyrecFree")?;
    Ok(normalized)
}

fn normalize_tartu_tokens(query: &str, translated: &str) -> Result<String, EngineError> {
    let expected = extract_frterm_tokens(query, "tartuNlpFree")?;
    if expected.is_empty() {
        return Ok(translated.to_string());
    }
    let owned: Vec<String> = expected.iter().map(|s| (*s).to_string()).collect();
    let repaired = repair_tartu_trailing_underscore(translated, &owned);
    verify_exact_frterm_multiset(&expected, &repaired, "tartuNlpFree")?;
    Ok(repaired)
}

// ---------- 6. iflyrecFree ----------

struct IflyrecEngine {
    transport: SharedTransport,
}

#[derive(Deserialize)]
struct IflyrecResponse {
    code: Option<Value>,
    biz: Option<Vec<IflyrecBizItem>>,
}

#[derive(Deserialize)]
struct IflyrecBizItem {
    #[serde(rename = "translateResult")]
    translate_result: Option<String>,
}

fn map_iflyrec_lang(lang: &LangCode, is_target: bool) -> Result<&'static str, EngineError> {
    if is_target && lang.is_traditional_chinese() {
        return Err(bad_request(
            "iflyrecFree",
            "traditional chinese target rejected",
        ));
    }
    match lang {
        LangCode::ZhHans | LangCode::ZhHant => Ok("1"),
        LangCode::En => Ok("2"),
        LangCode::Ja => Ok("3"),
        LangCode::Ko => Ok("4"),
        LangCode::Ru => Ok("5"),
        LangCode::Fr => Ok("6"),
        LangCode::Es => Ok("7"),
        LangCode::Vi => Ok("8"),
        LangCode::Yue => Ok("9"),
        LangCode::Ar => Ok("12"),
        LangCode::De => Ok("13"),
        LangCode::It => Ok("14"),
        other => match other.primary_tag() {
            "en" => Ok("2"),
            "ja" => Ok("3"),
            "ko" => Ok("4"),
            "ru" => Ok("5"),
            "fr" => Ok("6"),
            "es" => Ok("7"),
            "vi" => Ok("8"),
            "yue" => Ok("9"),
            "ar" => Ok("12"),
            "de" => Ok("13"),
            "it" => Ok("14"),
            _ => Err(bad_request("iflyrecFree", "unsupported language")),
        },
    }
}

fn resolve_iflyrec_direction(
    source: &LangCode,
    target: &LangCode,
    sample: &str,
) -> Result<(&'static str, &'static str), EngineError> {
    validate_lang(source, false, "iflyrecFree")?;
    validate_lang(target, true, "iflyrecFree")?;
    let to = map_iflyrec_lang(target, true)?;
    let resolved_src = if matches!(source, LangCode::Auto) {
        detect_local_lang(sample, "iflyrecFree")?
    } else {
        source.clone()
    };
    let from = map_iflyrec_lang(&resolved_src, false)?;
    if from == to || (from != "1" && to != "1") {
        return Err(bad_request(
            "iflyrecFree",
            "only zh-Hans pivot directions supported",
        ));
    }
    Ok((from, to))
}

async fn call_iflyrec_batch_raw(
    transport: &SharedTransport,
    texts: &[String],
    from: &str,
    to: &str,
    ctx: &EngineContext<'_>,
) -> Result<Vec<String>, EngineError> {
    let contents: Vec<Value> = texts
        .iter()
        .map(|t| json!({ "text": t, "frontBlankLine": 0 }))
        .collect();
    let payload = json!({ "from": from, "to": to, "contents": contents });
    let body = serde_json::to_vec(&payload)
        .map_err(|_| bad_request("iflyrecFree", "failed to serialize request"))?;
    let req = HttpRequest::post_json(IFLYREC_URL, body, ctx.attempt_timeout);
    let parsed: IflyrecResponse = fetch_json(transport, req, ctx, "iflyrecFree").await?;
    let code_str = match parsed.code.as_ref() {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    };
    if code_str != "000000" {
        return if code_str == "200004" || code_str == "200044" {
            Err(bad_request("iflyrecFree", "iflyrec rejected request"))
        } else {
            Err(EngineError::classified(
                "iflyrecFree",
                FailureCategory::Unavailable,
                Some(502),
                None,
                "iflyrec error code",
            ))
        };
    }
    let items = parsed.biz.ok_or_else(|| {
        EngineError::classified(
            "iflyrecFree",
            FailureCategory::Unavailable,
            Some(502),
            None,
            "missing iflyrec biz payload",
        )
    })?;
    if items.len() != texts.len() {
        return Err(EngineError::classified(
            "iflyrecFree",
            FailureCategory::Unavailable,
            Some(502),
            None,
            "iflyrec batch length mismatch",
        ));
    }
    let mut out = Vec::with_capacity(items.len());
    for (i, item) in items.into_iter().enumerate() {
        let translated = non_empty_trimmed(item.translate_result.as_deref(), "iflyrecFree")?;
        let restored = normalize_iflyrec_tokens(&texts[i], &translated)?;
        out.push(restored);
    }
    Ok(out)
}

impl TranslationEngine for IflyrecEngine {
    fn id(&self) -> &'static str {
        "iflyrecFree"
    }

    fn label(&self) -> &'static str {
        "iFLYREC"
    }

    fn default_weight(&self) -> f64 {
        3.0
    }

    fn supports_direction(&self, source: &LangCode, target: &LangCode) -> bool {
        let Ok(to) = map_iflyrec_lang(target, true) else {
            return false;
        };
        if matches!(source, LangCode::Auto) {
            return true;
        }
        let Ok(from) = map_iflyrec_lang(source, false) else {
            return false;
        };
        from != to && (from == "1" || to == "1")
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
            let (from, to) = resolve_iflyrec_direction(ctx.source_lang, ctx.target_lang, text)?;
            let transport = Arc::clone(&self.transport);
            translate_chunks(self.id(), text, ctx, |chunk| {
                let transport = Arc::clone(&transport);
                async move {
                    let mut items =
                        call_iflyrec_batch_raw(&transport, &[chunk], from, to, ctx).await?;
                    items.pop().ok_or_else(|| {
                        EngineError::classified(
                            "iflyrecFree",
                            FailureCategory::Unavailable,
                            Some(502),
                            None,
                            "empty iflyrec response",
                        )
                    })
                }
            })
            .await
        })
    }

    fn as_batch(&self) -> Option<&dyn BatchTranslationEngine> {
        Some(self)
    }
}

impl BatchTranslationEngine for IflyrecEngine {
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
            if has_invalid_native_batch_slot(texts) {
                return Err(bad_request(
                    self.id(),
                    "batch slot invalid or contains sentinel",
                ));
            }
            let sample = texts.join("\n");
            let (from, to) = resolve_iflyrec_direction(ctx.source_lang, ctx.target_lang, &sample)?;
            call_iflyrec_batch_raw(&self.transport, texts, from, to, ctx).await
        })
    }
}

// ---------- 7. vivaldiFree ----------

struct VivaldiEngine {
    transport: SharedTransport,
}

#[derive(Deserialize)]
struct VivaldiResponse {
    #[serde(rename = "translatedText")]
    translated_text: Option<Value>,
}

fn map_bcp47_lang(lang: &LangCode) -> Option<String> {
    match lang {
        LangCode::Auto => None,
        LangCode::ZhHans => Some("zh-Hans".to_string()),
        LangCode::ZhHant => Some("zh-Hant".to_string()),
        other => Some(other.primary_tag().to_string()),
    }
}

async fn call_vivaldi_raw(
    transport: &SharedTransport,
    q: Value,
    from: Option<&str>,
    to: &str,
    ctx: &EngineContext<'_>,
) -> Result<Option<Value>, EngineError> {
    let mut payload = serde_json::Map::new();
    payload.insert("q".to_string(), q);
    if let Some(src) = from {
        payload.insert("source".to_string(), json!(src));
    }
    payload.insert("target".to_string(), json!(to));
    let body = serde_json::to_vec(&payload)
        .map_err(|_| bad_request("vivaldiFree", "failed to serialize request"))?;
    let req = HttpRequest::post_json(VIVALDI_URL, body, ctx.attempt_timeout);
    let parsed: VivaldiResponse = fetch_json(transport, req, ctx, "vivaldiFree").await?;
    Ok(parsed.translated_text)
}

impl TranslationEngine for VivaldiEngine {
    fn id(&self) -> &'static str {
        "vivaldiFree"
    }

    fn label(&self) -> &'static str {
        "Vivaldi Mimir"
    }

    fn default_weight(&self) -> f64 {
        2.0
    }

    fn min_interval(&self) -> Duration {
        Duration::from_millis(1_000)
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
            let from = map_bcp47_lang(ctx.source_lang);
            let to = map_bcp47_lang(ctx.target_lang)
                .ok_or_else(|| bad_request(self.id(), "auto target language not supported"))?;
            if from.as_deref() == Some(to.as_str()) {
                return Ok(text.to_string());
            }
            let transport = Arc::clone(&self.transport);
            translate_chunks(self.id(), text, ctx, |chunk| {
                let transport = Arc::clone(&transport);
                let from = from.clone();
                let to = to.clone();
                async move {
                    let val = call_vivaldi_raw(&transport, json!(chunk), from.as_deref(), &to, ctx)
                        .await?;
                    non_empty_trimmed(val.as_ref().and_then(Value::as_str), "vivaldiFree")
                }
            })
            .await
        })
    }

    fn as_batch(&self) -> Option<&dyn BatchTranslationEngine> {
        Some(self)
    }
}

impl BatchTranslationEngine for VivaldiEngine {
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
            if has_invalid_native_batch_slot(texts) {
                return Err(bad_request(
                    self.id(),
                    "batch slot invalid or contains sentinel",
                ));
            }
            validate_lang(ctx.source_lang, false, self.id())?;
            validate_lang(ctx.target_lang, true, self.id())?;
            let from = map_bcp47_lang(ctx.source_lang);
            let to = map_bcp47_lang(ctx.target_lang)
                .ok_or_else(|| bad_request(self.id(), "auto target language not supported"))?;
            if from.as_deref() == Some(to.as_str()) {
                return Ok(texts.to_vec());
            }
            let val =
                call_vivaldi_raw(&self.transport, json!(texts), from.as_deref(), &to, ctx).await?;
            let arr = val.and_then(|v| v.as_array().cloned()).ok_or_else(|| {
                EngineError::classified(
                    "vivaldiFree",
                    FailureCategory::Unavailable,
                    Some(502),
                    None,
                    "vivaldi batch response not array",
                )
            })?;
            if arr.len() != texts.len() {
                return Err(EngineError::classified(
                    "vivaldiFree",
                    FailureCategory::Unavailable,
                    Some(502),
                    None,
                    "vivaldi batch length mismatch",
                ));
            }
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                out.push(non_empty_trimmed(item.as_str(), "vivaldiFree")?);
            }
            Ok(out)
        })
    }
}

// ---------- 8. glosbeFree ----------

struct GlosbeEngine {
    transport: SharedTransport,
}

#[derive(Deserialize)]
struct GlosbeResponse {
    translation: Option<String>,
}

impl TranslationEngine for GlosbeEngine {
    fn id(&self) -> &'static str {
        "glosbeFree"
    }

    fn label(&self) -> &'static str {
        "Glosbe"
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
            if ctx.target_lang.is_traditional_chinese() {
                return Err(bad_request(
                    self.id(),
                    "traditional chinese target rejected",
                ));
            }
            let resolved_src = if matches!(ctx.source_lang, LangCode::Auto) {
                detect_local_lang(text, self.id())?
            } else {
                ctx.source_lang.clone()
            };
            let from = primary_lang(&resolved_src).to_string();
            let to = primary_lang(ctx.target_lang).to_string();
            if from == to {
                return Ok(text.to_string());
            }
            let query =
                encode_form_pairs(&[("sourceLang", from.as_str()), ("targetLang", to.as_str())]);
            let url = format!("{GLOSBE_URL}?{query}");
            let transport = Arc::clone(&self.transport);
            translate_chunks(self.id(), text, ctx, |chunk| {
                let transport = Arc::clone(&transport);
                let url = url.clone();
                async move {
                    let req = HttpRequest::post_bytes(
                        url,
                        "text/plain;charset=UTF-8",
                        chunk.into_bytes(),
                        ctx.attempt_timeout,
                    );
                    let parsed: GlosbeResponse =
                        fetch_json(&transport, req, ctx, "glosbeFree").await?;
                    non_empty_trimmed(parsed.translation.as_deref(), "glosbeFree")
                }
            })
            .await
        })
    }
}

// ---------- 9. lindatFree ----------

struct LindatEngine {
    transport: SharedTransport,
}

fn resolve_lindat_model(
    source: &LangCode,
    target: &LangCode,
    sample: &str,
) -> Result<String, EngineError> {
    validate_lang(source, false, "lindatFree")?;
    validate_lang(target, true, "lindatFree")?;
    let resolved_src = if matches!(source, LangCode::Auto) {
        detect_local_lang(sample, "lindatFree")?
    } else {
        source.clone()
    };
    let model = format!("{}-{}", primary_lang(&resolved_src), primary_lang(target));
    if !LINDAT_MODELS.contains(&model.as_str()) {
        return Err(bad_request("lindatFree", "unsupported lindat model pair"));
    }
    Ok(model)
}

impl TranslationEngine for LindatEngine {
    fn id(&self) -> &'static str {
        "lindatFree"
    }

    fn label(&self) -> &'static str {
        "LINDAT CUBBITT"
    }

    fn default_weight(&self) -> f64 {
        1.0
    }

    fn min_interval(&self) -> Duration {
        Duration::from_millis(1_000)
    }

    fn supports_direction(&self, source: &LangCode, target: &LangCode) -> bool {
        let to = primary_lang(target);
        if !LINDAT_TARGETS.contains(&to) {
            return false;
        }
        if matches!(source, LangCode::Auto) {
            return true;
        }
        let model = format!("{}-{to}", primary_lang(source));
        LINDAT_MODELS.contains(&model.as_str())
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
            let model = resolve_lindat_model(ctx.source_lang, ctx.target_lang, text)?;
            let url = format!("{LINDAT_BASE_URL}/{model}");
            let transport = Arc::clone(&self.transport);
            translate_chunks(self.id(), text, ctx, |chunk| {
                let transport = Arc::clone(&transport);
                let url = url.clone();
                async move {
                    let body = encode_form_pairs(&[("input_text", chunk.as_str())]);
                    let req = HttpRequest::post_bytes(
                        url,
                        "application/x-www-form-urlencoded",
                        body.into_bytes(),
                        ctx.attempt_timeout,
                    )
                    .with_header("accept", "application/json");
                    let parts: Vec<String> = fetch_json(&transport, req, ctx, "lindatFree").await?;
                    if parts.is_empty() {
                        return Err(EngineError::classified(
                            "lindatFree",
                            FailureCategory::Unavailable,
                            Some(502),
                            None,
                            "empty lindat response array",
                        ));
                    }
                    let joined = parts.join("");
                    non_empty_trimmed(Some(joined.as_str()), "lindatFree")
                }
            })
            .await
        })
    }
}

// ---------- 10. tartuNlpFree ----------

struct TartuNlpEngine {
    transport: SharedTransport,
}

#[derive(Deserialize)]
struct TartuNlpResponse {
    result: Option<String>,
}

fn resolve_tartu_direction(
    source: &LangCode,
    target: &LangCode,
    sample: &str,
) -> Result<(String, String), EngineError> {
    validate_lang(source, false, "tartuNlpFree")?;
    validate_lang(target, true, "tartuNlpFree")?;
    let resolved_src = if matches!(source, LangCode::Auto) {
        detect_local_lang(sample, "tartuNlpFree")?
    } else {
        source.clone()
    };
    let from = primary_lang(&resolved_src).to_string();
    let to = primary_lang(target).to_string();
    if from == to
        || !TARTUNLP_LANGS.contains(&from.as_str())
        || !TARTUNLP_LANGS.contains(&to.as_str())
    {
        return Err(bad_request(
            "tartuNlpFree",
            "unsupported tartuNlp language pair",
        ));
    }
    Ok((from, to))
}

impl TranslationEngine for TartuNlpEngine {
    fn id(&self) -> &'static str {
        "tartuNlpFree"
    }

    fn label(&self) -> &'static str {
        "TartuNLP"
    }

    fn default_weight(&self) -> f64 {
        1.0
    }

    fn min_interval(&self) -> Duration {
        Duration::from_millis(1_000)
    }

    fn supports_direction(&self, source: &LangCode, target: &LangCode) -> bool {
        let to = primary_lang(target);
        if !TARTUNLP_LANGS.contains(&to) {
            return false;
        }
        if matches!(source, LangCode::Auto) {
            return true;
        }
        let from = primary_lang(source);
        from != to && TARTUNLP_LANGS.contains(&from)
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
            let (from, to) = resolve_tartu_direction(ctx.source_lang, ctx.target_lang, text)?;
            let transport = Arc::clone(&self.transport);
            translate_chunks(self.id(), text, ctx, |chunk| {
                let transport = Arc::clone(&transport);
                let from = from.clone();
                let to = to.clone();
                async move {
                    let payload = json!({
                        "text": chunk,
                        "src": from,
                        "tgt": to,
                        "application": "fluentread",
                    });
                    let body = serde_json::to_vec(&payload)
                        .map_err(|_| bad_request("tartuNlpFree", "failed to serialize request"))?;
                    let req = HttpRequest::post_json(TARTUNLP_URL, body, ctx.attempt_timeout);
                    let parsed: TartuNlpResponse =
                        fetch_json(&transport, req, ctx, "tartuNlpFree").await?;
                    let translated = non_empty_trimmed(parsed.result.as_deref(), "tartuNlpFree")?;
                    normalize_tartu_tokens(&chunk, &translated)
                }
            })
            .await
        })
    }
}

// ---------- 11. duckDuckGoFree ----------

struct CachedVqd {
    value: String,
    expires_at_ms: u64,
}

struct DuckDuckGoEngine {
    transport: SharedTransport,
    clock: SharedClock,
    vqd_cache: Mutex<Option<CachedVqd>>,
}

#[derive(Deserialize)]
struct DuckDuckGoResponse {
    translated: Option<String>,
}

impl DuckDuckGoEngine {
    async fn get_vqd(
        &self,
        force_refresh: bool,
        ctx: &EngineContext<'_>,
    ) -> Result<String, EngineError> {
        let now_ms = self.clock.now_ms();
        if !force_refresh
            && let Some(cached) = self.vqd_cache.lock().as_ref()
            && cached.expires_at_ms > now_ms
        {
            return Ok(cached.value.clone());
        }
        let req = HttpRequest::get(DUCKDUCKGO_INIT_URL, ctx.attempt_timeout);
        let (html, _) =
            fetch_text_with_headers(&self.transport, req, ctx, "duckDuckGoFree").await?;
        let re = DDG_VQD_RE.as_ref().ok_or_else(|| {
            EngineError::classified(
                "duckDuckGoFree",
                FailureCategory::Unavailable,
                Some(502),
                None,
                "vqd regex unavailable",
            )
        })?;
        let vqd = re
            .captures(&html)
            .and_then(|c| c.get(1))
            .map(|m| m.as_str().to_string())
            .ok_or_else(|| {
                EngineError::classified(
                    "duckDuckGoFree",
                    FailureCategory::Unavailable,
                    Some(502),
                    None,
                    "missing duckduckgo vqd token",
                )
            })?;
        *self.vqd_cache.lock() = Some(CachedVqd {
            value: vqd.clone(),
            expires_at_ms: self.clock.now_ms().saturating_add(DUCKDUCKGO_VQD_TTL_MS),
        });
        Ok(vqd)
    }

    async fn translate_chunk(
        &self,
        chunk: &str,
        from: Option<&str>,
        to: &str,
        ctx: &EngineContext<'_>,
    ) -> Result<String, EngineError> {
        for attempt in 0..2u8 {
            let vqd = self.get_vqd(attempt > 0, ctx).await?;
            let mut pairs = vec![("vqd", vqd.as_str()), ("query", "translate"), ("to", to)];
            if let Some(src) = from {
                pairs.push(("from", src));
            }
            let query = encode_form_pairs(&pairs);
            let url = format!("{DUCKDUCKGO_TRANSLATE_URL}?{query}");
            let req = HttpRequest::post_bytes(
                url,
                "text/plain",
                chunk.as_bytes().to_vec(),
                ctx.attempt_timeout,
            );
            let resp = execute_request(&self.transport, req, ctx, "duckDuckGoFree").await?;
            if !(200..300).contains(&resp.status) {
                if attempt == 0 && (resp.status == 400 || resp.status == 403) {
                    drop(resp);
                    *self.vqd_cache.lock() = None;
                    continue;
                }
                return Err(classify_non_2xx(resp, "duckDuckGoFree"));
            }
            let bytes = tokio::select! {
                _ = ctx.cancel.cancelled() => return Err(EngineError::Cancelled),
                r = tokio::time::timeout(ctx.attempt_timeout, resp.collect_bytes()) => r,
            }
            .map_err(|_| EngineError::AttemptTimeout(ctx.attempt_timeout))?
            .map_err(|_| {
                EngineError::classified(
                    "duckDuckGoFree",
                    FailureCategory::Unavailable,
                    None,
                    None,
                    "failed reading response body",
                )
            })?;
            let parsed: DuckDuckGoResponse = serde_json::from_slice(&bytes).map_err(|_| {
                EngineError::classified(
                    "duckDuckGoFree",
                    FailureCategory::Unavailable,
                    Some(502),
                    None,
                    "invalid json response",
                )
            })?;
            return non_empty_trimmed(parsed.translated.as_deref(), "duckDuckGoFree");
        }
        Err(EngineError::classified(
            "duckDuckGoFree",
            FailureCategory::Unavailable,
            Some(502),
            None,
            "duckduckgo retry exhausted",
        ))
    }
}

impl TranslationEngine for DuckDuckGoEngine {
    fn id(&self) -> &'static str {
        "duckDuckGoFree"
    }

    fn label(&self) -> &'static str {
        "DuckDuckGo"
    }

    fn default_weight(&self) -> f64 {
        1.0
    }

    fn min_interval(&self) -> Duration {
        Duration::from_millis(1_000)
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
            let from = map_bcp47_lang(ctx.source_lang);
            let to = map_bcp47_lang(ctx.target_lang)
                .ok_or_else(|| bad_request(self.id(), "auto target language not supported"))?;
            if from.as_deref() == Some(to.as_str()) {
                return Ok(text.to_string());
            }
            translate_chunks(self.id(), text, ctx, |chunk| {
                let from = from.clone();
                let to = to.clone();
                async move {
                    self.translate_chunk(&chunk, from.as_deref(), &to, ctx)
                        .await
                }
            })
            .await
        })
    }
}

// ---------- 12. miraiFree ----------

struct MiraiEngine {
    transport: SharedTransport,
}

struct MiraiGuestSession {
    tran: String,
    cookie: String,
    refreshed: bool,
}

#[derive(Deserialize)]
struct MiraiResponse {
    status: Option<String>,
    error_msg: Option<String>,
    outputs: Option<Vec<MiraiOutputGroup>>,
}

#[derive(Deserialize)]
struct MiraiOutputGroup {
    output: Option<Vec<MiraiOutputItem>>,
}

#[derive(Deserialize)]
struct MiraiOutputItem {
    translation: Option<String>,
}

fn resolve_mirai_direction(
    source: &LangCode,
    target: &LangCode,
    sample: &str,
) -> Result<(String, String), EngineError> {
    validate_lang(source, false, "miraiFree")?;
    validate_lang(target, true, "miraiFree")?;
    if target.is_traditional_chinese() {
        return Err(bad_request(
            "miraiFree",
            "traditional chinese target rejected",
        ));
    }
    let resolved_src = if matches!(source, LangCode::Auto) {
        detect_local_lang(sample, "miraiFree")?
    } else {
        source.clone()
    };
    let from = primary_lang(&resolved_src).to_string();
    let to = primary_lang(target).to_string();
    let valid = from != to
        && ((from == "ja" && MIRAI_PAIR_LANGS.contains(&to.as_str()))
            || (to == "ja" && MIRAI_PAIR_LANGS.contains(&from.as_str())));
    if !valid {
        return Err(bad_request(
            "miraiFree",
            "only japanese pivot directions supported",
        ));
    }
    Ok((from, to))
}

async fn bootstrap_mirai_guest(
    transport: &SharedTransport,
    ctx: &EngineContext<'_>,
) -> Result<(String, String), EngineError> {
    let req = HttpRequest::get(MIRAI_HOME_URL, ctx.attempt_timeout);
    let (html, headers) = fetch_text_with_headers(transport, req, ctx, "miraiFree").await?;
    let cookie_re = MIRAI_COOKIE_RE.as_ref().ok_or_else(|| {
        EngineError::classified(
            "miraiFree",
            FailureCategory::Unavailable,
            Some(502),
            None,
            "cookie regex unavailable",
        )
    })?;
    let tran_re = MIRAI_TRAN_RE.as_ref().ok_or_else(|| {
        EngineError::classified(
            "miraiFree",
            FailureCategory::Unavailable,
            Some(502),
            None,
            "tran regex unavailable",
        )
    })?;
    let cookie = headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("set-cookie"))
        .find_map(|(_, v)| {
            cookie_re
                .captures(v)
                .and_then(|c| c.get(1))
                .map(|m| m.as_str().to_string())
        })
        .ok_or_else(|| {
            EngineError::classified(
                "miraiFree",
                FailureCategory::Unavailable,
                Some(502),
                None,
                "missing mirai translate_session cookie",
            )
        })?;
    let tran = tran_re
        .captures(&html)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
        .ok_or_else(|| {
            EngineError::classified(
                "miraiFree",
                FailureCategory::Unavailable,
                Some(502),
                None,
                "missing mirai tran token",
            )
        })?;
    Ok((tran, cookie))
}

async fn translate_mirai_chunk(
    transport: &SharedTransport,
    chunk: &str,
    from: &str,
    to: &str,
    session: &mut MiraiGuestSession,
    ctx: &EngineContext<'_>,
) -> Result<String, EngineError> {
    loop {
        let payload = json!({
            "input": chunk,
            "source": from,
            "target": to,
            "profile": "inmt",
            "filter_profile": "nmt",
            "use_glex": false,
            "tran": session.tran,
            "adaptPhrase": [],
        });
        let body = serde_json::to_vec(&payload)
            .map_err(|_| bad_request("miraiFree", "failed to serialize request"))?;
        let req = HttpRequest::post_json(MIRAI_TRANSLATE_URL, body, ctx.attempt_timeout)
            .with_header("cookie", format!("translate_session={}", session.cookie))
            .with_header("origin", "https://miraitranslate.com")
            .with_header("referer", "https://miraitranslate.com/trial/");
        let parsed: MiraiResponse = fetch_json(transport, req, ctx, "miraiFree").await?;
        if parsed.status.as_deref() == Some("limit") {
            return Err(EngineError::classified(
                "miraiFree",
                FailureCategory::RateLimit,
                Some(429),
                None,
                "mirai rate limit",
            ));
        }
        if parsed.status.as_deref() == Some("failed")
            && parsed.error_msg.as_deref() == Some("unauthorized_access")
        {
            if !session.refreshed {
                let (tran, cookie) = bootstrap_mirai_guest(transport, ctx).await?;
                session.tran = tran;
                session.cookie = cookie;
                session.refreshed = true;
                continue;
            }
            return Err(EngineError::classified(
                "miraiFree",
                FailureCategory::Blocked,
                Some(403),
                None,
                "mirai guest session rejected",
            ));
        }
        if parsed.status.as_deref() != Some("success") {
            return Err(EngineError::classified(
                "miraiFree",
                FailureCategory::Unavailable,
                Some(502),
                None,
                "mirai returned non-success",
            ));
        }
        let translated = parsed
            .outputs
            .and_then(|mut g| g.drain(..).next())
            .and_then(|g| g.output)
            .and_then(|mut o| o.drain(..).next())
            .and_then(|o| o.translation);
        return non_empty_trimmed(translated.as_deref(), "miraiFree");
    }
}

impl TranslationEngine for MiraiEngine {
    fn id(&self) -> &'static str {
        "miraiFree"
    }

    fn label(&self) -> &'static str {
        "Mirai Translate"
    }

    fn default_weight(&self) -> f64 {
        1.0
    }

    fn min_interval(&self) -> Duration {
        Duration::from_millis(1_000)
    }

    fn supports_direction(&self, source: &LangCode, target: &LangCode) -> bool {
        if target.is_traditional_chinese() {
            return false;
        }
        let to = primary_lang(target);
        if to != "ja" && !MIRAI_PAIR_LANGS.contains(&to) {
            return false;
        }
        if matches!(source, LangCode::Auto) {
            return true;
        }
        let from = primary_lang(source);
        from != to
            && ((from == "ja" && MIRAI_PAIR_LANGS.contains(&to))
                || (to == "ja" && MIRAI_PAIR_LANGS.contains(&from)))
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
            let (from, to) = resolve_mirai_direction(ctx.source_lang, ctx.target_lang, text)?;
            let (tran, cookie) = bootstrap_mirai_guest(&self.transport, ctx).await?;
            let session = Mutex::new(MiraiGuestSession {
                tran,
                cookie,
                refreshed: false,
            });
            let transport = Arc::clone(&self.transport);
            translate_chunks(self.id(), text, ctx, |chunk| {
                let transport = Arc::clone(&transport);
                let from = from.clone();
                let to = to.clone();
                let session_ref = &session;
                async move {
                    let mut owned = {
                        let mut guard = session_ref.lock();
                        MiraiGuestSession {
                            tran: std::mem::take(&mut guard.tran),
                            cookie: std::mem::take(&mut guard.cookie),
                            refreshed: guard.refreshed,
                        }
                    };
                    let res =
                        translate_mirai_chunk(&transport, &chunk, &from, &to, &mut owned, ctx)
                            .await;
                    *session_ref.lock() = owned;
                    res
                }
            })
            .await
        })
    }
}
