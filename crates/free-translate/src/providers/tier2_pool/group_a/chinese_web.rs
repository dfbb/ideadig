use std::collections::BTreeMap;
use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;
use serde_json::Value;

use crate::error::EngineError;
use crate::ports::transport::encode_form_pairs;
use crate::ports::{BoxFuture, HttpRequest, SharedClock, SharedRng, SharedTransport};
use crate::providers::tier2_pool::group_a::common::{
    build_query_url, ensure_ok, read_json, read_text, remaining_timeout, send_request,
    translate_chunked,
};
use crate::providers::{Tier2EngineDeps, TranslationEngine};
use crate::text::{
    ChunkUnit, aes_128_cbc_pkcs7_decrypt_base64url, aes_128_ecb_pkcs7_decrypt_base64,
    aes_128_ecb_pkcs7_encrypt_base64, detect_chinese_script, detect_language_high_confidence,
    has_non_latin_han_script, md5_bytes, md5_hex, verify_placeholder_multiset,
};
use crate::types::{EngineContext, FailureCategory, LangCode};

pub const YOUDAO_JSONAPI_URL: &str = "https://dict.youdao.com/jsonapi_s?doctype=json&jsonversion=4";
pub const YOUDAO_WEB_KEY_URL: &str = "https://dict.youdao.com/webtranslate/key";
pub const YOUDAO_WEB_URL: &str = "https://dict.youdao.com/webtranslate";
pub const YOUDAO_FREE_ID: &str = "youdaoFree";

pub const ICIBA_URL: &str = "https://ifanyi.iciba.com/index.php?c=trans&m=fyV2";
pub const ICIBA_FREE_ID: &str = "icibaFree";

const YOUDAO_WEB_KEY_SECRET: &str = "asdjnjfenknafdfsdfsd";
const YOUDAO_KEYFROM: &str = "webfanyi.webmain";
const YOUDAO_CLIENT: &str = "webmain";
const YOUDAO_SECRET: &str = "t2he2k4m2g6QKRigK0KAmSpXKgAezyWg";
const YOUDAO_JSONAPI_MAX_CODEPOINTS: usize = 500;
const MULTILANG_MAX_CODEPOINTS: usize = 1_000;

const ICIBA_CLIENT: &str = "6";
const ICIBA_AUTH_USER: &str = "key_web_new_fanyi";
const ICIBA_SIGN_PREFIX: &str = "6key_web_new_fanyi6dVjYLFyzfkFkk";
const ICIBA_SIGN_KEY: &[u8; 16] = b"L4fBtD5fLC9FQw22";
const ICIBA_RESPONSE_KEY: &[u8; 16] = b"aahc3TfyfCEmER33";

static FRTERM_QUERY_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"__FRTERM_[a-f0-9]{12}_x*\d+__").unwrap_or_else(|_| unreachable!())
});
static FRTERM_LOOSE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)__FRTERM_[a-f0-9]{12}_x*\d+__|FRTERM[ _]*[a-z0-9]{12}x*[ _]*\d+")
        .unwrap_or_else(|_| unreachable!())
});

enum YoudaoRoute {
    JsonApi {
        from: &'static str,
        to: &'static str,
    },
    WebTranslate {
        from: String,
        to: String,
    },
}

struct YoudaoWebKey {
    secret_key: String,
    aes_key: [u8; 16],
    aes_iv: [u8; 16],
    guest_id: String,
}

fn map_youdao_web_lang(lang: &LangCode) -> String {
    match lang {
        LangCode::Auto => "auto".to_string(),
        LangCode::ZhHans => "zh-CHS".to_string(),
        LangCode::ZhHant => "zh-CHT".to_string(),
        other => other.primary_tag().to_ascii_lowercase(),
    }
}

fn resolve_jsonapi_auto_lang(text: &str) -> Option<&'static str> {
    if let Some(script) = detect_chinese_script(text) {
        return match script {
            LangCode::ZhHans => Some("zh-CHS"),
            LangCode::ZhHant => None,
            _ => None,
        };
    }
    if let Some(detected) = detect_language_high_confidence(text)
        && !matches!(detected, LangCode::En | LangCode::ZhHans | LangCode::ZhHant)
    {
        return None;
    }
    if has_non_latin_han_script(text) {
        return None;
    }
    Some("en")
}

fn resolve_youdao_route(
    source: &LangCode,
    target: &LangCode,
    text: &str,
) -> Result<YoudaoRoute, EngineError> {
    if *target == LangCode::Auto {
        return Err(EngineError::classified(
            YOUDAO_FREE_ID,
            FailureCategory::Request,
            Some(400),
            None,
            "target language cannot be auto",
        ));
    }
    if *source == LangCode::En && *target == LangCode::ZhHans {
        return Ok(YoudaoRoute::JsonApi {
            from: "en",
            to: "zh-CHS",
        });
    }
    if *source == LangCode::ZhHans && *target == LangCode::En {
        return Ok(YoudaoRoute::JsonApi {
            from: "zh-CHS",
            to: "en",
        });
    }
    if *source == LangCode::Auto
        && matches!(target, LangCode::ZhHans | LangCode::En)
        && let Some(detected) = resolve_jsonapi_auto_lang(text)
    {
        let target_code = if *target == LangCode::En {
            "en"
        } else {
            "zh-CHS"
        };
        if detected == target_code {
            return Err(EngineError::classified(
                YOUDAO_FREE_ID,
                FailureCategory::Request,
                Some(400),
                None,
                "source and target languages match",
            ));
        }
        return Ok(YoudaoRoute::JsonApi {
            from: detected,
            to: target_code,
        });
    }
    let from = map_youdao_web_lang(source);
    let to = map_youdao_web_lang(target);
    if from != "auto" && from == to {
        return Err(EngineError::classified(
            YOUDAO_FREE_ID,
            FailureCategory::Request,
            Some(400),
            None,
            "source and target languages match",
        ));
    }
    Ok(YoudaoRoute::WebTranslate { from, to })
}

fn is_word_or_underscore(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn normalize_youdao_protected_tokens(query: &str, translated: &str) -> Result<String, EngineError> {
    let mut canonical: BTreeMap<String, String> = BTreeMap::new();
    for m in FRTERM_QUERY_RE.find_iter(query) {
        let tok = m.as_str();
        let compact = tok.replace('_', "").to_ascii_lowercase();
        canonical.insert(compact, tok.to_string());
    }
    if canonical.is_empty() {
        return Ok(translated.to_string());
    }

    let bytes = translated.as_bytes();
    let mut out = String::with_capacity(translated.len());
    let mut cursor = 0usize;
    let mut unknown = false;
    for m in FRTERM_LOOSE_RE.find_iter(translated) {
        out.push_str(&translated[cursor..m.start()]);
        let marker = m.as_str();
        let left_ok = m.start() == 0 || !is_word_or_underscore(bytes[m.start() - 1]);
        let right_ok = m.end() == bytes.len() || !is_word_or_underscore(bytes[m.end()]);
        if marker.starts_with("__") {
            out.push_str(marker);
        } else if left_ok && right_ok {
            let compact: String = marker
                .chars()
                .filter(|c| *c != '_' && *c != ' ')
                .flat_map(|c| c.to_lowercase())
                .collect();
            match canonical.get(&compact) {
                Some(tok) => out.push_str(tok),
                None => {
                    unknown = true;
                    out.push_str(marker);
                }
            }
        } else {
            out.push_str(marker);
        }
        cursor = m.end();
    }
    out.push_str(&translated[cursor..]);

    if unknown || !verify_placeholder_multiset(query, &out) {
        return Err(EngineError::classified(
            YOUDAO_FREE_ID,
            FailureCategory::Request,
            Some(400),
            None,
            "youdao placeholder mismatch",
        ));
    }
    Ok(out)
}

fn synthetic_guest_id(rng: &dyn crate::ports::RngSource) -> String {
    let mut digits = String::with_capacity(10);
    for _ in 0..10 {
        let d = (rng.next_f64().clamp(0.0, 0.999_999) * 10.0) as u8;
        digits.push((b'0' + d.min(9)) as char);
    }
    format!("-{digits}@10.108.162.139")
}

pub struct YoudaoFreeEngine {
    transport: SharedTransport,
    clock: SharedClock,
    rng: SharedRng,
}

impl YoudaoFreeEngine {
    pub fn new(deps: &Tier2EngineDeps) -> Self {
        Self {
            transport: deps.transport.clone(),
            clock: deps.clock.clone(),
            rng: deps.rng.clone(),
        }
    }

    async fn call_jsonapi_chunk(
        &self,
        chunk: String,
        from: &str,
        to: &str,
        ctx: &EngineContext<'_>,
    ) -> Result<String, EngineError> {
        let offset = ((chunk.encode_utf16().count() + YOUDAO_KEYFROM.len()) % 10) as u64;
        let ts = self.clock.now_ms().saturating_add(offset).to_string();
        let q_digest = md5_hex(format!("{chunk}{YOUDAO_KEYFROM}").as_bytes());
        let sign =
            md5_hex(format!("{YOUDAO_CLIENT}{chunk}{ts}{YOUDAO_SECRET}{q_digest}").as_bytes());
        let url = build_query_url(
            YOUDAO_JSONAPI_URL,
            &[
                ("q", chunk.as_str()),
                ("from", from),
                ("to", to),
                ("t", ts.as_str()),
                ("client", YOUDAO_CLIENT),
                ("sign", sign.as_str()),
                ("keyfrom", YOUDAO_KEYFROM),
            ],
        );
        let timeout = remaining_timeout(self.clock.as_ref(), ctx, None)?;
        let req = HttpRequest::get(url, timeout);
        let resp = send_request(YOUDAO_FREE_ID, &self.transport, req, ctx).await?;
        let resp = ensure_ok(YOUDAO_FREE_ID, resp)?;
        let value = read_json(YOUDAO_FREE_ID, resp, ctx).await?;

        let response_dir = value
            .get("fanyi")
            .and_then(|v| v.get("type"))
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_ascii_lowercase())
            .unwrap_or_default();
        let expected_dir = format!("{from}2{to}").to_ascii_lowercase();
        if (response_dir == "en2zh-chs" || response_dir == "zh-chs2en")
            && response_dir != expected_dir
        {
            return Err(EngineError::classified(
                YOUDAO_FREE_ID,
                FailureCategory::Request,
                Some(400),
                None,
                "youdao response direction mismatch",
            ));
        }

        let translated = value
            .get("fanyi")
            .and_then(|v| v.get("tran"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| {
                EngineError::classified(
                    YOUDAO_FREE_ID,
                    FailureCategory::Unavailable,
                    Some(502),
                    None,
                    "youdao jsonapi translation empty",
                )
            })?;
        normalize_youdao_protected_tokens(&chunk, translated)
    }

    async fn fetch_web_key(&self, ctx: &EngineContext<'_>) -> Result<YoudaoWebKey, EngineError> {
        let ts = self.clock.now_ms().to_string();
        let sign = md5_hex(
            format!(
                "client=fanyideskweb&mysticTime={ts}&product=webfanyi&key={YOUDAO_WEB_KEY_SECRET}"
            )
            .as_bytes(),
        );
        let url = build_query_url(
            YOUDAO_WEB_KEY_URL,
            &[
                ("keyid", "webfanyi-key-getter"),
                ("client", "fanyideskweb"),
                ("product", "webfanyi"),
                ("appVersion", "1.0.0"),
                ("vendor", "web"),
                ("pointParam", "client,mysticTime,product"),
                ("mysticTime", ts.as_str()),
                ("keyfrom", "fanyi.web"),
                ("mid", "1"),
                ("screen", "1"),
                ("model", "1"),
                ("network", "wifi"),
                ("abtest", "0"),
                ("yduuid", "abcdefg"),
                ("sign", sign.as_str()),
            ],
        );
        let timeout = remaining_timeout(self.clock.as_ref(), ctx, None)?;
        let req = HttpRequest::get(url, timeout);
        let resp = send_request(YOUDAO_FREE_ID, &self.transport, req, ctx).await?;
        let resp = ensure_ok(YOUDAO_FREE_ID, resp)?;
        let value = read_json(YOUDAO_FREE_ID, resp, ctx).await?;
        let data = value.get("data");
        let secret_key = data
            .and_then(|v| v.get("secretKey"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty());
        let aes_key = data
            .and_then(|v| v.get("aesKey"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty());
        let aes_iv = data
            .and_then(|v| v.get("aesIv"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty());
        let (Some(secret_key), Some(aes_key), Some(aes_iv)) = (secret_key, aes_key, aes_iv) else {
            return Err(EngineError::classified(
                YOUDAO_FREE_ID,
                FailureCategory::Unavailable,
                Some(502),
                None,
                "youdao web key payload incomplete",
            ));
        };
        if value.get("code").and_then(|v| v.as_i64()) != Some(0) {
            return Err(EngineError::classified(
                YOUDAO_FREE_ID,
                FailureCategory::Unavailable,
                Some(502),
                None,
                "youdao web key status failed",
            ));
        }
        Ok(YoudaoWebKey {
            secret_key: secret_key.to_string(),
            aes_key: md5_bytes(aes_key.as_bytes()),
            aes_iv: md5_bytes(aes_iv.as_bytes()),
            guest_id: synthetic_guest_id(self.rng.as_ref()),
        })
    }

    async fn call_webtranslate_chunk(
        &self,
        chunk: String,
        from: &str,
        to: &str,
        key: &YoudaoWebKey,
        ctx: &EngineContext<'_>,
    ) -> Result<String, EngineError> {
        let ts = self.clock.now_ms().to_string();
        let sign = md5_hex(
            format!(
                "client=fanyideskweb&mysticTime={ts}&product=webfanyi&key={}",
                key.secret_key
            )
            .as_bytes(),
        );
        let form = encode_form_pairs(&[
            ("i", chunk.as_str()),
            ("from", from),
            ("to", to),
            ("domain", "0"),
            ("dictResult", "false"),
            ("keyid", "webfanyi"),
            ("sign", sign.as_str()),
            ("client", "fanyideskweb"),
            ("product", "webfanyi"),
            ("appVersion", "1.0.0"),
            ("vendor", "web"),
            ("pointParam", "client,mysticTime,product"),
            ("mysticTime", ts.as_str()),
            ("keyfrom", "fanyi.web"),
            ("mid", "1"),
            ("screen", "1"),
            ("model", "1"),
            ("network", "wifi"),
            ("abtest", "0"),
            ("yduuid", "abcdefg"),
        ]);
        let timeout = remaining_timeout(self.clock.as_ref(), ctx, None)?;
        let req = HttpRequest::post_bytes(
            YOUDAO_WEB_URL,
            "application/x-www-form-urlencoded",
            form.into_bytes(),
            timeout,
        )
        .with_header("cookie", format!("OUTFOX_SEARCH_USER_ID={}", key.guest_id))
        .with_header("origin", "https://fanyi.youdao.com")
        .with_header("referer", "https://fanyi.youdao.com/");
        let resp = send_request(YOUDAO_FREE_ID, &self.transport, req, ctx).await?;
        let resp = ensure_ok(YOUDAO_FREE_ID, resp)?;
        let ciphertext = read_text(YOUDAO_FREE_ID, resp, ctx).await?;
        let plaintext = aes_128_cbc_pkcs7_decrypt_base64url(&ciphertext, &key.aes_key, &key.aes_iv)
            .map_err(|_| {
                EngineError::classified(
                    YOUDAO_FREE_ID,
                    FailureCategory::Unavailable,
                    Some(502),
                    None,
                    "youdao webtranslate decrypt failed",
                )
            })?;
        let parsed: Value = serde_json::from_slice(&plaintext).map_err(|_| {
            EngineError::classified(
                YOUDAO_FREE_ID,
                FailureCategory::Unavailable,
                Some(502),
                None,
                "youdao webtranslate invalid json",
            )
        })?;
        match parsed.get("code").and_then(|v| v.as_i64()) {
            Some(0) => {}
            Some(50) => {
                return Err(EngineError::classified(
                    YOUDAO_FREE_ID,
                    FailureCategory::Blocked,
                    Some(403),
                    None,
                    "youdao webtranslate blocked",
                ));
            }
            _ => {
                return Err(EngineError::classified(
                    YOUDAO_FREE_ID,
                    FailureCategory::Unavailable,
                    Some(502),
                    None,
                    "youdao webtranslate business failure",
                ));
            }
        }
        let Some(rows) = parsed.get("translateResult").and_then(|v| v.as_array()) else {
            return Err(EngineError::classified(
                YOUDAO_FREE_ID,
                FailureCategory::Unavailable,
                Some(502),
                None,
                "youdao webtranslate result missing",
            ));
        };
        if rows.is_empty() {
            return Err(EngineError::classified(
                YOUDAO_FREE_ID,
                FailureCategory::Unavailable,
                Some(502),
                None,
                "youdao webtranslate result empty",
            ));
        }
        let mut paragraphs = Vec::with_capacity(rows.len());
        for row in rows {
            let Some(segs) = row.as_array() else {
                return Err(EngineError::classified(
                    YOUDAO_FREE_ID,
                    FailureCategory::Unavailable,
                    Some(502),
                    None,
                    "youdao webtranslate paragraph invalid",
                ));
            };
            let mut line = String::new();
            for seg in segs {
                let Some(tgt) = seg.get("tgt").and_then(|v| v.as_str()) else {
                    return Err(EngineError::classified(
                        YOUDAO_FREE_ID,
                        FailureCategory::Unavailable,
                        Some(502),
                        None,
                        "youdao webtranslate segment invalid",
                    ));
                };
                line.push_str(tgt);
            }
            paragraphs.push(line);
        }
        let joined = paragraphs.join("\n");
        let trimmed = joined.trim();
        if trimmed.is_empty() {
            return Err(EngineError::classified(
                YOUDAO_FREE_ID,
                FailureCategory::Unavailable,
                Some(502),
                None,
                "youdao webtranslate translation empty",
            ));
        }
        Ok(trimmed.to_string())
    }
}

impl TranslationEngine for YoudaoFreeEngine {
    fn id(&self) -> &'static str {
        YOUDAO_FREE_ID
    }

    fn label(&self) -> &'static str {
        "Youdao Free"
    }

    fn default_weight(&self) -> f64 {
        2.0
    }

    fn min_interval(&self) -> Duration {
        Duration::from_millis(300)
    }

    fn supports_direction(&self, source: &LangCode, target: &LangCode) -> bool {
        if *target == LangCode::Auto {
            return false;
        }
        let from = map_youdao_web_lang(source);
        let to = map_youdao_web_lang(target);
        from == "auto" || from != to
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
            match resolve_youdao_route(ctx.source_lang, ctx.target_lang, text)? {
                YoudaoRoute::JsonApi { from, to } => {
                    translate_chunked(
                        YOUDAO_FREE_ID,
                        text,
                        YOUDAO_JSONAPI_MAX_CODEPOINTS,
                        ChunkUnit::Codepoints,
                        ctx,
                        |chunk| self.call_jsonapi_chunk(chunk, from, to, ctx),
                    )
                    .await
                }
                YoudaoRoute::WebTranslate { from, to } => {
                    let key = self.fetch_web_key(ctx).await?;
                    translate_chunked(
                        YOUDAO_FREE_ID,
                        text,
                        MULTILANG_MAX_CODEPOINTS,
                        ChunkUnit::Codepoints,
                        ctx,
                        |chunk| self.call_webtranslate_chunk(chunk, &from, &to, &key, ctx),
                    )
                    .await
                }
            }
        })
    }
}

fn resolve_iciba_direction(
    source: &LangCode,
    target: &LangCode,
) -> Result<(String, String), EngineError> {
    if *target == LangCode::Auto {
        return Err(EngineError::classified(
            ICIBA_FREE_ID,
            FailureCategory::Request,
            Some(400),
            None,
            "target language cannot be auto",
        ));
    }
    if *target == LangCode::ZhHant {
        return Err(EngineError::classified(
            ICIBA_FREE_ID,
            FailureCategory::Request,
            Some(400),
            None,
            "iciba does not support traditional chinese target",
        ));
    }
    let from = match source {
        LangCode::Auto => "auto".to_string(),
        LangCode::ZhHans | LangCode::ZhHant => "zh".to_string(),
        other => other.primary_tag().to_ascii_lowercase(),
    };
    let to = match target {
        LangCode::ZhHans => "zh".to_string(),
        other => other.primary_tag().to_ascii_lowercase(),
    };
    if from != "auto" && from == to {
        return Err(EngineError::classified(
            ICIBA_FREE_ID,
            FailureCategory::Request,
            Some(400),
            None,
            "source and target languages match",
        ));
    }
    Ok((from, to))
}

pub struct IcibaFreeEngine {
    transport: SharedTransport,
    clock: SharedClock,
}

impl IcibaFreeEngine {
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
        let digest = md5_hex(format!("{ICIBA_SIGN_PREFIX}{chunk}").as_bytes());
        let first16 = digest.as_bytes().get(..16).ok_or_else(|| {
            EngineError::classified(
                ICIBA_FREE_ID,
                FailureCategory::Unavailable,
                Some(502),
                None,
                "iciba md5 digest invalid",
            )
        })?;
        let sign = aes_128_ecb_pkcs7_encrypt_base64(first16, ICIBA_SIGN_KEY).map_err(|_| {
            EngineError::classified(
                ICIBA_FREE_ID,
                FailureCategory::Unavailable,
                Some(502),
                None,
                "iciba sign encryption failed",
            )
        })?;
        let form = encode_form_pairs(&[
            ("from", from),
            ("to", to),
            ("q", chunk.as_str()),
            ("client", ICIBA_CLIENT),
            ("auth_user", ICIBA_AUTH_USER),
            ("sign", sign.as_str()),
        ]);
        let timeout = remaining_timeout(self.clock.as_ref(), ctx, None)?;
        let req = HttpRequest::post_bytes(
            ICIBA_URL,
            "application/x-www-form-urlencoded",
            form.into_bytes(),
            timeout,
        );
        let resp = send_request(ICIBA_FREE_ID, &self.transport, req, ctx).await?;
        let resp = ensure_ok(ICIBA_FREE_ID, resp)?;
        let envelope = read_json(ICIBA_FREE_ID, resp, ctx).await?;
        let content = envelope
            .get("content")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                EngineError::classified(
                    ICIBA_FREE_ID,
                    FailureCategory::Unavailable,
                    Some(502),
                    None,
                    "iciba response content missing",
                )
            })?;
        let plaintext =
            aes_128_ecb_pkcs7_decrypt_base64(content, ICIBA_RESPONSE_KEY).map_err(|_| {
                EngineError::classified(
                    ICIBA_FREE_ID,
                    FailureCategory::Unavailable,
                    Some(502),
                    None,
                    "iciba response decrypt failed",
                )
            })?;
        let parsed: Value = serde_json::from_slice(&plaintext).map_err(|_| {
            EngineError::classified(
                ICIBA_FREE_ID,
                FailureCategory::Unavailable,
                Some(502),
                None,
                "iciba response invalid json",
            )
        })?;
        let err_no = parsed.get("err_no").and_then(|v| v.as_i64());
        if err_no != Some(0) {
            let (category, status) = match err_no {
                Some(429) => (FailureCategory::RateLimit, Some(429)),
                Some(403) => (FailureCategory::Blocked, Some(403)),
                Some(402) => (FailureCategory::Quota, Some(402)),
                Some(code) if (0..=65_535).contains(&code) => {
                    (FailureCategory::Request, Some(code as u16))
                }
                _ => (FailureCategory::Request, None),
            };
            return Err(EngineError::classified(
                ICIBA_FREE_ID,
                category,
                status,
                None,
                "iciba business error",
            ));
        }
        let out = parsed
            .get("out")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| {
                EngineError::classified(
                    ICIBA_FREE_ID,
                    FailureCategory::Unavailable,
                    Some(502),
                    None,
                    "iciba translation empty",
                )
            })?;
        Ok(out.to_string())
    }
}

impl TranslationEngine for IcibaFreeEngine {
    fn id(&self) -> &'static str {
        ICIBA_FREE_ID
    }

    fn label(&self) -> &'static str {
        "iCiba Free"
    }

    fn default_weight(&self) -> f64 {
        2.0
    }

    fn min_interval(&self) -> Duration {
        Duration::from_millis(300)
    }

    fn supports_direction(&self, source: &LangCode, target: &LangCode) -> bool {
        resolve_iciba_direction(source, target).is_ok()
    }

    fn translate_scalar<'a>(
        &'a self,
        text: &'a str,
        ctx: &'a EngineContext<'a>,
    ) -> BoxFuture<'a, Result<String, EngineError>> {
        Box::pin(async move {
            let (from, to) = resolve_iciba_direction(ctx.source_lang, ctx.target_lang)?;
            translate_chunked(
                ICIBA_FREE_ID,
                text,
                MULTILANG_MAX_CODEPOINTS,
                ChunkUnit::Codepoints,
                ctx,
                |chunk| self.translate_chunk(chunk, &from, &to, ctx),
            )
            .await
        })
    }
}
