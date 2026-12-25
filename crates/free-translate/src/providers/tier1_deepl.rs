use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use regex::Regex;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::config::{Tier1Config, Tier1Mode};
use crate::error::{EngineError, classify_http_status, parse_retry_after};
use crate::ports::{HttpRequest, SharedClock, SharedRng, SharedTransport};
use crate::text::{ChunkOptions, ChunkUnit, split_free_text_chunks};
use crate::types::{BatchMode, FailureCategory, LangCode};

pub const DEEPL_FREE_URL: &str = "https://oneshot-free.www.deepl.com:443/v1/translate";
pub const DEEPL_PRO_URL: &str = "https://oneshot-pro.www.deepl.com:443/v1/translate";
pub const DEEPL_WARM_URL: &str = "https://www.deepl.com:443/translator";
pub const MAX_DEEPL_UTF16_LEN: usize = 1_500;
const DAY_MS: u64 = 86_400_000;
const RATE_LIMIT_BASE_MS: u64 = 300_000;
const RATE_LIMIT_MAX_MS: u64 = 21_600_000;
const UNAVAILABLE_BASE_MS: u64 = 60_000;
const UNAVAILABLE_MAX_MS: u64 = 1_800_000;

static USER_COUNTRY_RE: OnceLock<Regex> = OnceLock::new();
static VERIFIED_BOT_RE: OnceLock<Regex> = OnceLock::new();

#[derive(Debug)]
pub enum Tier1Attempt {
    Translated {
        texts: Vec<String>,
        provider_id: &'static str,
        elapsed: Duration,
    },
    Skipped,
    Failed(EngineError),
}

/// Maps a canonical `LangCode` to DeepL Oneshot `target_lang` (33-language whitelist).
pub fn map_deepl_target_lang(lang: &LangCode) -> Option<&'static str> {
    let upper = lang.canonical_tag().to_ascii_uppercase();
    match upper.as_str() {
        "AR" => Some("ar"),
        "BG" => Some("bg"),
        "CS" => Some("cs"),
        "DA" => Some("da"),
        "DE" => Some("de"),
        "EL" => Some("el"),
        "EN" | "EN-US" => Some("en-US"),
        "EN-GB" => Some("en-GB"),
        "ES" => Some("es"),
        "ES-419" => Some("es-419"),
        "ET" => Some("et"),
        "FI" => Some("fi"),
        "FR" => Some("fr"),
        "HE" => Some("he"),
        "HU" => Some("hu"),
        "ID" => Some("id"),
        "IT" => Some("it"),
        "JA" => Some("ja"),
        "KO" => Some("ko"),
        "LT" => Some("lt"),
        "LV" => Some("lv"),
        "NB" | "NO" => Some("nb"),
        "NL" => Some("nl"),
        "PL" => Some("pl"),
        "PT" | "PT-BR" => Some("pt-BR"),
        "PT-PT" => Some("pt-PT"),
        "RO" => Some("ro"),
        "RU" => Some("ru"),
        "SK" => Some("sk"),
        "SL" => Some("sl"),
        "SV" => Some("sv"),
        "TR" => Some("tr"),
        "UK" => Some("uk"),
        "VI" => Some("vi"),
        "ZH" | "ZH-HANS" | "ZH-CN" => Some("zh-Hans"),
        "ZH-HANT" | "ZH-TW" | "ZH-HK" | "ZH-MO" => Some("zh-Hant"),
        _ => None,
    }
}

/// Maps a canonical `LangCode` to DeepL Oneshot `source_lang` (omits script variants on EN/PT/ZH).
pub fn map_deepl_source_lang(lang: &LangCode) -> Option<&'static str> {
    if matches!(lang, LangCode::Auto) {
        return None;
    }
    let target = map_deepl_target_lang(lang)?;
    match target {
        "en-US" | "en-GB" => Some("en"),
        "pt-BR" | "pt-PT" => Some("pt"),
        "zh-Hans" | "zh-Hant" => Some("zh"),
        "es-419" => Some("es"),
        other => Some(other),
    }
}

/// Maps a `LangCode` to self-hosted DeepLX uppercase tags.
pub fn map_deeplx_lang(lang: &LangCode) -> String {
    match lang {
        LangCode::Auto => "AUTO".to_string(),
        LangCode::ZhHans => "ZH".to_string(),
        LangCode::ZhHant => "ZH-HANT".to_string(),
        LangCode::Fil => "TL".to_string(),
        _ => lang.canonical_tag().to_ascii_uppercase(),
    }
}

fn percent_encode_unreserved(input: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
    }
    out
}

/// Splits comma/newline-separated DeepLX endpoints and substitutes `{{token}}` / `{{apiKey}}`.
pub fn parse_deeplx_endpoints(urls: &[String], token: Option<&str>) -> Vec<String> {
    let encoded_tok = percent_encode_unreserved(token.unwrap_or("").trim());
    let mut out = Vec::new();
    for entry in urls {
        for part in entry.split([',', '\n']) {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                continue;
            }
            let replaced = trimmed
                .replace("{{token}}", &encoded_tok)
                .replace("{{apiKey}}", &encoded_tok);
            out.push(replaced);
        }
    }
    out
}

#[derive(Default)]
struct CooldownState {
    retry_at_ms: u64,
    failures: u32,
}

struct DeepLInner {
    config: Tier1Config,
    public_transport: SharedTransport,
    self_hosted_transport: SharedTransport,
    clock: SharedClock,
    rng: SharedRng,
    instance_id: String,
    session_id: String,
    warm_cookie: Mutex<Option<String>>,
    oneshot_cooldown: Mutex<CooldownState>,
    self_hosted_cooldown: Mutex<CooldownState>,
}

/// Tier 1 client supporting DeepL iOS Oneshot REST (Free / Pro / optional cookie warm)
/// and user-configured self-hosted DeepLX endpoints.
#[derive(Clone)]
pub struct DeepLClient {
    inner: Arc<DeepLInner>,
}

#[derive(Deserialize)]
struct DeepLOneshotResponse {
    translations: Vec<DeepLTranslationItem>,
}

#[derive(Deserialize)]
struct DeepLTranslationItem {
    text: String,
}

#[derive(Deserialize)]
struct DeepLXResponse {
    code: Option<u16>,
    data: Option<String>,
}

impl DeepLClient {
    pub fn new(
        config: Tier1Config,
        public_transport: SharedTransport,
        self_hosted_transport: SharedTransport,
        clock: SharedClock,
        rng: SharedRng,
    ) -> Self {
        Self {
            inner: Arc::new(DeepLInner {
                config,
                public_transport,
                self_hosted_transport,
                clock,
                rng,
                instance_id: uuid::Uuid::new_v4().to_string(),
                session_id: uuid::Uuid::new_v4().to_string(),
                warm_cookie: Mutex::new(None),
                oneshot_cooldown: Mutex::new(CooldownState::default()),
                self_hosted_cooldown: Mutex::new(CooldownState::default()),
            }),
        }
    }

    pub fn is_cooling(&self) -> bool {
        let now = self.inner.clock.now_ms();
        now < self.inner.oneshot_cooldown.lock().retry_at_ms
    }

    fn record_cooldown(
        &self,
        slot: &Mutex<CooldownState>,
        category: FailureCategory,
        retry_after: Option<Duration>,
    ) {
        if category == FailureCategory::Request {
            return;
        }
        let now = self.inner.clock.now_ms();
        let mut st = slot.lock();
        st.failures = st.failures.saturating_add(1).min(100);
        let backoff_ms = match retry_after {
            Some(d) if !d.is_zero() => (d.as_millis() as u64).clamp(1_000, 7 * DAY_MS),
            _ => {
                let (base, cap) = match category {
                    FailureCategory::RateLimit => (RATE_LIMIT_BASE_MS, RATE_LIMIT_MAX_MS),
                    FailureCategory::Quota => (DAY_MS, DAY_MS),
                    FailureCategory::Blocked => (21_600_000, DAY_MS),
                    FailureCategory::Unavailable => (UNAVAILABLE_BASE_MS, UNAVAILABLE_MAX_MS),
                    FailureCategory::Request => return,
                };
                let exp = st.failures.saturating_sub(1).min(8);
                let raw = base.saturating_mul(1_u64 << exp).min(cap);
                let jitter = 1.0 + self.inner.rng.next_f64().clamp(0.0, 1.0) * 0.2;
                (raw as f64 * jitter).round() as u64
            }
        };
        let retry_at = now.saturating_add(backoff_ms);
        if retry_at > st.retry_at_ms {
            st.retry_at_ms = retry_at;
        }
    }

    fn clear_cooldown(slot: &Mutex<CooldownState>) {
        let mut st = slot.lock();
        st.failures = 0;
        st.retry_at_ms = 0;
    }

    fn has_pro_session(&self) -> Option<&str> {
        self.inner
            .config
            .dl_session
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    fn self_hosted_urls(&self) -> Vec<String> {
        parse_deeplx_endpoints(
            &self.inner.config.self_hosted_deeplx_urls,
            self.inner.config.self_hosted_token.as_deref(),
        )
    }

    fn attempt_timeout(&self, deadline_at_ms: u64) -> Option<Duration> {
        let now = self.inner.clock.now_ms();
        let rem_ms = deadline_at_ms.saturating_sub(now);
        if rem_ms == 0 {
            return None;
        }
        Some(Duration::from_millis(rem_ms).min(self.inner.config.attempt_timeout))
    }

    async fn ensure_warm_cookie(&self, timeout: Duration) -> Option<String> {
        if self.inner.config.skip_warm {
            return None;
        }
        if let Some(cached) = self.inner.warm_cookie.lock().clone() {
            return Some(cached);
        }
        let resp = self
            .inner
            .public_transport
            .execute(HttpRequest::get(DEEPL_WARM_URL, timeout))
            .await
            .ok()?;
        let cookies = resp.set_cookies();
        let uc_re = USER_COUNTRY_RE
            .get_or_init(|| Regex::new(r"userCountry=[^;]+").unwrap_or_else(|_| unreachable!()));
        let vb_re = VERIFIED_BOT_RE
            .get_or_init(|| Regex::new(r"verifiedBot=[^;]+").unwrap_or_else(|_| unreachable!()));
        let mut found = Vec::new();
        for header in cookies {
            if let Some(m) = uc_re.find(header) {
                found.push(m.as_str().to_string());
            }
            if let Some(m) = vb_re.find(header) {
                found.push(m.as_str().to_string());
            }
        }
        drop(resp);
        if found.is_empty() {
            return None;
        }
        let joined = found.join("; ");
        *self.inner.warm_cookie.lock() = Some(joined.clone());
        Some(joined)
    }

    async fn call_oneshot_chunk(
        &self,
        chunks: &[String],
        source_lang: Option<&'static str>,
        target_lang: &'static str,
        deadline_at_ms: u64,
    ) -> Result<Vec<String>, EngineError> {
        let Some(timeout) = self.attempt_timeout(deadline_at_ms) else {
            return Err(EngineError::AttemptTimeout(Duration::ZERO));
        };
        let pro_session = self.has_pro_session();
        let url = if pro_session.is_some() {
            DEEPL_PRO_URL
        } else {
            DEEPL_FREE_URL
        };
        let auth_header = match pro_session {
            Some(tok) => format!("Bearer {tok}"),
            None => "None".to_string(),
        };
        let cookie = self.ensure_warm_cookie(timeout).await;

        let mut payload = Map::new();
        payload.insert("text".to_string(), json!(chunks));
        payload.insert("target_lang".to_string(), json!(target_lang));
        if let Some(src) = source_lang {
            payload.insert("source_lang".to_string(), json!(src));
        }
        payload.insert("usage_type".to_string(), json!("translate"));
        payload.insert(
            "app_information".to_string(),
            json!({
                "os": "iOS",
                "os_version": "26.0",
                "app_version": "26.42",
                "app_build": "5443737",
                "instance_id": self.inner.instance_id,
            }),
        );
        let body = serde_json::to_vec(&Value::Object(payload)).map_err(|_| {
            EngineError::classified(
                "deepl",
                FailureCategory::Request,
                None,
                None,
                "serialize failed",
            )
        })?;

        let mut req = HttpRequest::post_json(url, body, timeout)
            .with_header("accept", "*/*")
            .with_header("accept-encoding", "gzip, deflate, br")
            .with_header("accept-language", "en-US,en;q=0.9")
            .with_header("authorization", auth_header)
            .with_header(
                "user-agent",
                "DeepL/26.42 CFNetwork/3826.600.41 Darwin/25.0.0",
            )
            .with_header("x-app-os-version", "26.0")
            .with_header("x-app-instance-id", self.inner.instance_id.clone())
            .with_header("x-app-session-id", self.inner.session_id.clone());
        if let Some(cookie_val) = cookie {
            req = req.with_header("cookie", cookie_val);
        }

        let resp = self
            .inner
            .public_transport
            .execute(req)
            .await
            .map_err(|_| {
                EngineError::classified(
                    "deepl",
                    FailureCategory::Unavailable,
                    None,
                    None,
                    "transport error",
                )
            })?;

        let status = resp.status;
        if status == 429 {
            let retry_after = parse_retry_after(resp.header("retry-after"));
            drop(resp);
            return Err(EngineError::classified(
                "deepl",
                FailureCategory::RateLimit,
                Some(429),
                retry_after,
                "deepl rate limited",
            ));
        }
        if !(200..300).contains(&status) {
            let retry_after = parse_retry_after(resp.header("retry-after"));
            drop(resp);
            return Err(EngineError::classified(
                "deepl",
                classify_http_status(status),
                Some(status),
                retry_after,
                "deepl http error",
            ));
        }
        let bytes = resp.collect_bytes().await.map_err(|_| {
            EngineError::classified(
                "deepl",
                FailureCategory::Unavailable,
                Some(status),
                None,
                "body read failed",
            )
        })?;
        let parsed: DeepLOneshotResponse = serde_json::from_slice(&bytes).map_err(|_| {
            EngineError::classified(
                "deepl",
                FailureCategory::Unavailable,
                Some(status),
                None,
                "invalid json",
            )
        })?;
        if parsed.translations.len() != chunks.len() {
            return Err(EngineError::classified(
                "deepl",
                FailureCategory::Request,
                Some(status),
                None,
                "translation slot mismatch",
            ));
        }
        let mut results = Vec::with_capacity(parsed.translations.len());
        for item in parsed.translations {
            if item.text.trim().is_empty() {
                return Err(EngineError::classified(
                    "deepl",
                    FailureCategory::Request,
                    Some(status),
                    None,
                    "empty translation item",
                ));
            }
            results.push(item.text);
        }
        Ok(results)
    }

    async fn call_self_hosted_deeplx(
        &self,
        urls: &[String],
        texts: &[String],
        source_lang: &LangCode,
        target_lang: &LangCode,
        deadline_at_ms: u64,
    ) -> Result<Vec<String>, EngineError> {
        let src = map_deeplx_lang(source_lang);
        let tgt = map_deeplx_lang(target_lang);
        let auth_token = self
            .inner
            .config
            .self_hosted_token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let mut last_err = None;
        for url in urls {
            let mut results = Vec::with_capacity(texts.len());
            let mut url_failed = false;
            for text in texts {
                let Some(timeout) = self.attempt_timeout(deadline_at_ms) else {
                    return Err(EngineError::AttemptTimeout(Duration::ZERO));
                };
                let body = serde_json::to_vec(&json!({
                    "text": text,
                    "source_lang": src,
                    "target_lang": tgt,
                }))
                .map_err(|_| {
                    EngineError::classified(
                        "deeplx_self_hosted",
                        FailureCategory::Request,
                        None,
                        None,
                        "serialize failed",
                    )
                })?;
                let mut req = HttpRequest::post_json(url.clone(), body, timeout);
                if let Some(tok) = auth_token {
                    req = req.with_header("authorization", format!("Bearer {tok}"));
                }
                let resp = match self.inner.self_hosted_transport.execute(req).await {
                    Ok(r) => r,
                    Err(_) => {
                        last_err = Some(EngineError::classified(
                            "deeplx_self_hosted",
                            FailureCategory::Unavailable,
                            None,
                            None,
                            "deeplx transport error",
                        ));
                        url_failed = true;
                        break;
                    }
                };
                let status = resp.status;
                if !(200..300).contains(&status) {
                    let retry_after = parse_retry_after(resp.header("retry-after"));
                    drop(resp);
                    last_err = Some(EngineError::classified(
                        "deeplx_self_hosted",
                        classify_http_status(status),
                        Some(status),
                        retry_after,
                        "deeplx http error",
                    ));
                    url_failed = true;
                    break;
                }
                let bytes = match resp.collect_bytes().await {
                    Ok(b) => b,
                    Err(_) => {
                        last_err = Some(EngineError::classified(
                            "deeplx_self_hosted",
                            FailureCategory::Unavailable,
                            Some(status),
                            None,
                            "deeplx body read failed",
                        ));
                        url_failed = true;
                        break;
                    }
                };
                let parsed: DeepLXResponse = match serde_json::from_slice(&bytes) {
                    Ok(p) => p,
                    Err(_) => {
                        last_err = Some(EngineError::classified(
                            "deeplx_self_hosted",
                            FailureCategory::Unavailable,
                            Some(status),
                            None,
                            "deeplx invalid json",
                        ));
                        url_failed = true;
                        break;
                    }
                };
                let code_ok = parsed.code.is_none() || parsed.code == Some(200);
                let Some(data) = parsed.data.filter(|d| !d.trim().is_empty()) else {
                    last_err = Some(EngineError::classified(
                        "deeplx_self_hosted",
                        FailureCategory::Request,
                        Some(status),
                        None,
                        "deeplx empty data",
                    ));
                    url_failed = true;
                    break;
                };
                if !code_ok {
                    last_err = Some(EngineError::classified(
                        "deeplx_self_hosted",
                        classify_http_status(parsed.code.unwrap_or(500)),
                        parsed.code,
                        None,
                        "deeplx non-200 code",
                    ));
                    url_failed = true;
                    break;
                }
                results.push(data);
            }
            if !url_failed && results.len() == texts.len() {
                Self::clear_cooldown(&self.inner.self_hosted_cooldown);
                return Ok(results);
            }
        }
        let err = last_err.unwrap_or_else(|| {
            EngineError::classified(
                "deeplx_self_hosted",
                FailureCategory::Unavailable,
                None,
                None,
                "deeplx exhausted",
            )
        });
        self.record_cooldown(
            &self.inner.self_hosted_cooldown,
            err.category(),
            err.retry_after(),
        );
        Err(err)
    }

    /// Runs Tier 1 translation obeying zero-pollution skip rules and full-text fallback to
    /// self-hosted DeepLX when any Oneshot chunk fails.
    pub async fn translate_texts(
        &self,
        texts: &[String],
        source_lang: &LangCode,
        target_lang: &LangCode,
        batch_mode: &BatchMode,
        deadline_at_ms: u64,
    ) -> Tier1Attempt {
        if self.inner.config.mode == Tier1Mode::Disabled {
            return Tier1Attempt::Skipped;
        }
        if matches!(
            batch_mode,
            BatchMode::Image {
                label_slots: Some(_)
            }
        ) {
            return Tier1Attempt::Skipped;
        }
        let pro_session = self.has_pro_session();
        let self_hosted_urls = self.self_hosted_urls();
        let allow_oneshot = self.inner.config.mode == Tier1Mode::Enabled || pro_session.is_some();
        if !allow_oneshot && self_hosted_urls.is_empty() {
            return Tier1Attempt::Skipped;
        }

        let started = Instant::now();
        let now = self.inner.clock.now_ms();
        let mut last_err: Option<EngineError> = None;

        // 1. Try DeepL iOS Oneshot REST if enabled and supported.
        let oneshot_cooling = now < self.inner.oneshot_cooldown.lock().retry_at_ms;
        if allow_oneshot && !oneshot_cooling {
            let target_mapped = map_deepl_target_lang(target_lang);
            let source_mapped = if matches!(source_lang, LangCode::Auto) {
                Some(None)
            } else {
                map_deepl_source_lang(source_lang).map(Some)
            };
            if let (Some(tgt), Some(src)) = (target_mapped, source_mapped) {
                let mut translated_all = Vec::with_capacity(texts.len());
                let mut failed = false;
                for item in texts {
                    let chunks = match split_free_text_chunks(
                        item,
                        ChunkOptions {
                            max_len: MAX_DEEPL_UTF16_LEN,
                            unit: ChunkUnit::Utf16,
                            split_lines: false,
                        },
                    ) {
                        Ok(c) if !c.is_empty() => c,
                        _ => {
                            last_err = Some(EngineError::classified(
                                "deepl",
                                FailureCategory::Request,
                                None,
                                None,
                                "chunk budget exceeded",
                            ));
                            failed = true;
                            break;
                        }
                    };
                    let mut joined = String::new();
                    for chunk in chunks {
                        match self
                            .call_oneshot_chunk(&[chunk], src, tgt, deadline_at_ms)
                            .await
                        {
                            Ok(mut out) if out.len() == 1 => {
                                joined.push_str(&out.pop().unwrap_or_default());
                            }
                            Ok(_) => {
                                last_err = Some(EngineError::classified(
                                    "deepl",
                                    FailureCategory::Request,
                                    None,
                                    None,
                                    "slot count mismatch",
                                ));
                                failed = true;
                                break;
                            }
                            Err(err) => {
                                self.record_cooldown(
                                    &self.inner.oneshot_cooldown,
                                    err.category(),
                                    err.retry_after(),
                                );
                                last_err = Some(err);
                                failed = true;
                                break;
                            }
                        }
                    }
                    if failed {
                        // Discard partial chunks immediately.
                        break;
                    }
                    translated_all.push(joined);
                }
                if !failed && translated_all.len() == texts.len() {
                    Self::clear_cooldown(&self.inner.oneshot_cooldown);
                    return Tier1Attempt::Translated {
                        texts: translated_all,
                        provider_id: if pro_session.is_some() {
                            "deepl_pro"
                        } else {
                            "deepl_oneshot"
                        },
                        elapsed: started.elapsed(),
                    };
                }
            }
        }

        // 2. Fall back with FULL UNSPLIT original texts to self-hosted DeepLX if configured.
        let self_hosted_cooling = now < self.inner.self_hosted_cooldown.lock().retry_at_ms;
        if !self_hosted_urls.is_empty() && !self_hosted_cooling {
            match self
                .call_self_hosted_deeplx(
                    &self_hosted_urls,
                    texts,
                    source_lang,
                    target_lang,
                    deadline_at_ms,
                )
                .await
            {
                Ok(out) => {
                    return Tier1Attempt::Translated {
                        texts: out,
                        provider_id: "deeplx_self_hosted",
                        elapsed: started.elapsed(),
                    };
                }
                Err(err) => {
                    last_err = Some(err);
                }
            }
        }

        match last_err {
            Some(err) => Tier1Attempt::Failed(err),
            None => Tier1Attempt::Skipped,
        }
    }
}
