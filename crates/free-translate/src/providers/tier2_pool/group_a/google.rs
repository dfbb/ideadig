use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use futures_util::StreamExt;
use parking_lot::Mutex;
use regex::Regex;
use serde_json::{Value, json};

use crate::error::{EngineError, classify_http_status, parse_retry_after};
use crate::ports::transport::encode_form_pairs;
use crate::ports::{BoxFuture, HttpRequest, HttpResponse, SharedClock, SharedTransport};
use crate::providers::tier2_pool::group_a::common::{build_query_url, read_text, send_request};
use crate::providers::{BatchTranslationEngine, Tier2EngineDeps, TranslationEngine};
use crate::scheduler::GoogleRequestGate;
use crate::text::escape_html_entities;
use crate::types::{EngineContext, FailureCategory, LangCode};

pub const GOOGLE_TRANSLATE_HTML_URL: &str = "https://translate-pa.googleapis.com/v1/translateHtml";
pub const GOOGLE_TRANSLATE_LIST_URL: &str = "https://translate.googleapis.com/translate_a/t";
pub const GOOGLE_BATCH_COM_URL: &str =
    "https://translate.google.com/_/TranslateWebserverUi/data/batchexecute?rpcids=MkEWBc";
pub const GOOGLE_BATCH_CO_UK_URL: &str =
    "https://translate.google.co.uk/_/TranslateWebserverUi/data/batchexecute?rpcids=MkEWBc";
const GOOGLE_BROWSER_PUBLIC_AUT_B64_10: &str = "Vm0wd2QyVkZOVWRpUm1ScFVtMVNXVll3WkRSV2JGbDNXa1pPVmxKc2JETldiRkpIWVd4S2MxZHFRbFZXYkhCUVZtcEtTMU5IVmtkaVIwWlhWakZLU1ZadE1YcGxSbGw1Vkd0V1VtSlZXbGhXYlhoelRURmFjMVZyWkZSTmF6RTFWVEowVjFaWFNraGhSemxWVm14d00xcFdXbXRXTVhCRlZXeG9hVlpzY0VsV2EyTXhVakZWZVZOcmJGSmhlbXhYV1d4U1YxSkdXa2RYYlVaclVqRmFTVlZ0ZUZOVWJVWTJVbFJDVjJFeVRYaFZla1pyVTBaT2NscEhjRk5XUjNoWVYxZDRiMkl3TUhoWFdHaFlZbFZhY1ZSV2FFTlNiRnBZVFZoa1ZXSlZjRWRaTUZaelZqSktTRlJZYUZkaGExcDZWbXBHVDFkWFRrZFRiV3hUVFcxb1dWWXhaREJaVm14V1RVaG9XR0V4Y0ZsWmJHaFRWMFpTVjFkdVpFNVNia0pIVmpJeE1HRkdXbk5qU0d4WFRWWktTRlpxU2t0VFJsSlpZVVprVTFKV2NEWldiWEJIVkRKTmVHTkZaR2hTTW5oVVdXdG9RMWRXV1hoWk0yUk9WbXRXTkZaSGRHdFhSMHBJVld4c1dtRXhWWGhaTVZwVFZqRmtkRkp0ZUZkaVdGRjZWakowVTFFeVJrWk5XRTVZWW0xb1YxWnRlRXRXTVZaSFVsUnNVVlZVTURrPQ==";
static GOOGLE_BROWSER_PUBLIC_AUT: LazyLock<String> = LazyLock::new(|| {
    let mut bytes = GOOGLE_BROWSER_PUBLIC_AUT_B64_10.as_bytes().to_vec();
    for _ in 0..10 {
        bytes = BASE64_STANDARD
            .decode(&bytes)
            .unwrap_or_else(|_| unreachable!());
    }
    String::from_utf8(bytes).unwrap_or_else(|_| unreachable!())
});

pub fn google_browser_public_aut() -> &'static str {
    GOOGLE_BROWSER_PUBLIC_AUT.as_str()
}
pub const GOOGLE_ID: &str = "google";

const GOOGLE_RPC_ID: &str = "MkEWBc";
const ATTEMPT_TIMEOUT_MS: u64 = 2_000;
const IMAGE_ATTEMPT_TIMEOUT_MS: u64 = 4_000;
const ERROR_CHUNK_BYTES: usize = 8_192;
const ERROR_MARKER_OVERLAP: usize = 13;
const ENDPOINT_BLOCKED_COOLDOWN_MS: u64 = 300_000;
const ENDPOINT_BASE_COOLDOWN_MS: u64 = 30_000;
const EXPLORATION_INTERVAL: usize = 10;
const MAX_UI_LABEL_GROUP_SLOTS: usize = 8;
const MAX_INFERRED_UI_LABEL_LEN: usize = 44;
const MAX_INFERRED_COLON_LABEL_WORDS: usize = 4;

static GOOGLE_ENTITY_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)&(?:#x([0-9a-f]+)|#([0-9]+)|(amp|lt|gt|quot|apos|nbsp));")
        .unwrap_or_else(|_| unreachable!())
});
static OUTER_PRE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?is)^<pre(?:\s[^>]*)?>([\s\S]*)</pre>$").unwrap_or_else(|_| unreachable!())
});
static BATCH_PREFIX_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\)\]\}'(?:\r?\n)?").unwrap_or_else(|_| unreachable!()));
static NON_NEG_INT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:0|[1-9][0-9]*)$").unwrap_or_else(|_| unreachable!()));
static PLAIN_LABEL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\p{L}+(?:-\p{L}+)*(?: (?:\p{L}+(?:-\p{L}+)*|\d{1,4}))*[:：]?$")
        .unwrap_or_else(|_| unreachable!())
});
static BARE_UNIT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:mm|cm|km|um|nm|mg|kg|ml|ms|us|ns|px|pt|em|rem|dp|sp|hz|khz|mhz|ghz|db|kb|mb|gb|tb|fps|rpm)$")
        .unwrap_or_else(|_| unreachable!())
});
static TRAILING_QUOTES_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"["'”’»）)\]】」』]+$"#).unwrap_or_else(|_| unreachable!()));
static TRAILING_PUNCT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[.!?。！？؟۔…।॥,，、:：;；]+$").unwrap_or_else(|_| unreachable!())
});
static IMG_DOC_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^<(p|pre)>([\s\S]*)</(?:p|pre)>$").unwrap_or_else(|_| unreachable!())
});
static IMG_SPAN_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"<span data-fr-slot="(0|[1-9][0-9]*)">([^<>]*)</span>"#)
        .unwrap_or_else(|_| unreachable!())
});

#[derive(Clone, Copy)]
enum EndpointKind {
    Html,
    List,
    BatchCom,
    BatchCoUk,
}

impl EndpointKind {
    fn index(self) -> usize {
        match self {
            Self::Html => 0,
            Self::List => 1,
            Self::BatchCom => 2,
            Self::BatchCoUk => 3,
        }
    }

    fn url(self) -> &'static str {
        match self {
            Self::Html => GOOGLE_TRANSLATE_HTML_URL,
            Self::List => GOOGLE_TRANSLATE_LIST_URL,
            Self::BatchCom => GOOGLE_BATCH_COM_URL,
            Self::BatchCoUk => GOOGLE_BATCH_CO_UK_URL,
        }
    }

    fn base_weight(self) -> f64 {
        match self {
            Self::Html => 1.2,
            Self::List => 1.0,
            Self::BatchCom => 0.8,
            Self::BatchCoUk => 0.7,
        }
    }
}

const ALL_ENDPOINTS: [EndpointKind; 4] = [
    EndpointKind::Html,
    EndpointKind::List,
    EndpointKind::BatchCom,
    EndpointKind::BatchCoUk,
];

#[derive(Default)]
struct EndpointHealth {
    reliability: Option<f64>,
    observations: u64,
    retry_at_ms: u64,
    failures: u32,
    probing: bool,
    version: u64,
}

pub struct GoogleEngine {
    transport: SharedTransport,
    clock: SharedClock,
    gate: GoogleRequestGate,
    health: Arc<Mutex<[EndpointHealth; 4]>>,
    selection_seq: AtomicUsize,
}

impl GoogleEngine {
    pub fn new(deps: &Tier2EngineDeps) -> Self {
        Self {
            transport: deps.transport.clone(),
            clock: deps.clock.clone(),
            gate: deps.google_gate.clone(),
            health: Arc::new(Mutex::new([
                EndpointHealth::default(),
                EndpointHealth::default(),
                EndpointHealth::default(),
                EndpointHealth::default(),
            ])),
            selection_seq: AtomicUsize::new(0),
        }
    }

    fn prioritize(&self, image_context: bool, explore: bool) -> Vec<EndpointKind> {
        let now_ms = self.clock.now_ms();
        let st = self.health.lock();
        let mut ranked = ALL_ENDPOINTS.to_vec();
        ranked.sort_by(|a, b| {
            let ha = &st[a.index()];
            let hb = &st[b.index()];
            let unavail_a = ha.retry_at_ms > now_ms || ha.probing;
            let unavail_b = hb.retry_at_ms > now_ms || hb.probing;
            unavail_a.cmp(&unavail_b).then_with(|| {
                let score_a = a.base_weight() * ha.reliability.unwrap_or(1.0);
                let score_b = b.base_weight() * hb.reliability.unwrap_or(1.0);
                score_b
                    .partial_cmp(&score_a)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
        });
        if image_context {
            ranked.sort_by_key(|k| !matches!(k, EndpointKind::Html));
            return ranked;
        }
        if explore {
            let probe = ALL_ENDPOINTS
                .iter()
                .copied()
                .filter(|k| {
                    let h = &st[k.index()];
                    h.retry_at_ms <= now_ms && !h.probing
                })
                .min_by_key(|k| st[k.index()].observations);
            if let Some(p) = probe {
                ranked.retain(|k| k.index() != p.index());
                ranked.insert(0, p);
            }
        }
        ranked
    }

    async fn fetch_google_response(
        &self,
        mut req: HttpRequest,
        ctx: &EngineContext<'_>,
        attempt_timeout_ms: u64,
    ) -> Result<(String, EndpointErrorMarkers), EngineError> {
        let mut lease = self.gate.acquire(ctx.deadline_at_ms, &ctx.cancel).await?;
        while !self.gate.is_lease_current(&lease) {
            self.gate.record_failure(&lease);
            drop(lease);
            lease = self.gate.acquire(ctx.deadline_at_ms, &ctx.cancel).await?;
        }
        if ctx.cancel.is_cancelled() {
            self.gate.record_failure(&lease);
            return Err(EngineError::Cancelled);
        }
        let now_ms = self.clock.now_ms();
        if ctx.deadline_at_ms <= now_ms {
            self.gate.record_failure(&lease);
            return Err(EngineError::AttemptTimeout(Duration::ZERO));
        }
        let remaining = Duration::from_millis(ctx.deadline_at_ms - now_ms);
        let timeout = ctx
            .attempt_timeout
            .min(remaining)
            .min(Duration::from_millis(attempt_timeout_ms));
        if timeout.is_zero() {
            self.gate.record_failure(&lease);
            return Err(EngineError::AttemptTimeout(Duration::ZERO));
        }
        req.timeout = timeout;

        let resp = match send_request(GOOGLE_ID, &self.transport, req, ctx).await {
            Ok(r) => r,
            Err(err) => {
                self.gate.record_failure(&lease);
                return Err(err);
            }
        };

        // Freeze the global Google gate immediately on HTTP 429 BEFORE reading the response body.
        if resp.status == 429 {
            let retry_after = parse_retry_after(resp.header("retry-after"));
            self.gate.record_rate_limit(&lease, retry_after);
            drop(resp);
            return Err(EngineError::classified(
                GOOGLE_ID,
                FailureCategory::RateLimit,
                Some(429),
                retry_after,
                "google rate limited",
            ));
        }

        if !(200..300).contains(&resp.status) {
            let status = resp.status;
            let retry_after = parse_retry_after(resp.header("retry-after"));
            let markers = inspect_google_error_body(resp, ctx).await;
            self.gate.record_failure(&lease);
            let xsrf_rejected = status == 400 && markers.xsrf;
            let category = if xsrf_rejected {
                FailureCategory::Blocked
            } else {
                classify_http_status(status)
            };
            let reason = if xsrf_rejected {
                "google endpoint xsrf rejected"
            } else if markers.html {
                "google endpoint returned html error"
            } else {
                "google endpoint returned error status"
            };
            return Err(EngineError::classified(
                GOOGLE_ID,
                category,
                Some(status),
                retry_after,
                reason,
            ));
        }

        match read_text(GOOGLE_ID, resp, ctx).await {
            Ok(body) => {
                self.gate.record_success(&lease);
                Ok((body, EndpointErrorMarkers::default()))
            }
            Err(err) => {
                self.gate.record_failure(&lease);
                Err(err)
            }
        }
    }

    async fn call_html(
        &self,
        texts: &[String],
        from: &str,
        to: &str,
        image_label_slots: Option<&[usize]>,
        ctx: &EngineContext<'_>,
    ) -> Result<Vec<String>, EngineError> {
        let image_plan = image_label_slots.map(|slots| {
            let allowed = if slots.is_empty() { None } else { Some(slots) };
            create_google_image_context(texts, allowed)
        });
        let documents = match &image_plan {
            Some(plan) => plan.documents.clone(),
            None => texts
                .iter()
                .map(|t| format!("<pre>{}</pre>", escape_html_entities(t)))
                .collect(),
        };
        let payload = json!([[documents, from, to], "wt_lib"]);
        let body = serde_json::to_vec(&payload).map_err(|_| {
            EngineError::classified(
                GOOGLE_ID,
                FailureCategory::Request,
                Some(400),
                None,
                "failed to encode google html payload",
            )
        })?;
        let req = HttpRequest::post_bytes(
            GOOGLE_TRANSLATE_HTML_URL,
            "application/json+protobuf",
            body,
            ctx.attempt_timeout,
        )
        .with_header("x-goog-api-key", google_browser_public_aut());
        let timeout_ms = if image_plan.is_some() {
            IMAGE_ATTEMPT_TIMEOUT_MS
        } else {
            ATTEMPT_TIMEOUT_MS
        };
        let (raw, _) = self.fetch_google_response(req, ctx, timeout_ms).await?;

        let parsed: Value = serde_json::from_str(&raw).map_err(|_| {
            EngineError::structural(GOOGLE_ID, "google html response not valid json")
        })?;
        let Some(items) = parsed.get(0).and_then(|v| v.as_array()) else {
            return Err(EngineError::structural(
                GOOGLE_ID,
                "google html response missing documents",
            ));
        };
        let docs =
            require_google_strings(items.iter().map(|v| v.as_str()).collect(), documents.len())?;
        if let Some(plan) = &image_plan {
            match parse_google_image_context(&docs, texts, &plan.label_slots) {
                Ok(out) => return Ok(out),
                Err(_) => {
                    return Box::pin(self.call_html(texts, from, to, None, ctx)).await;
                }
            }
        }
        let mut out = Vec::with_capacity(texts.len());
        for doc in docs {
            let inner = match OUTER_PRE_RE.captures(&doc) {
                Some(caps) => caps.get(1).map(|m| m.as_str()).unwrap_or(""),
                None => doc.as_str(),
            };
            let decoded = decode_google_html(inner);
            if decoded.trim().is_empty() {
                return Err(EngineError::structural(
                    GOOGLE_ID,
                    "google html translation empty",
                ));
            }
            out.push(decoded);
        }
        Ok(out)
    }

    async fn call_list(
        &self,
        texts: &[String],
        from: &str,
        to: &str,
        attempt_timeout_ms: u64,
        ctx: &EngineContext<'_>,
    ) -> Result<Vec<String>, EngineError> {
        let url = build_query_url(
            GOOGLE_TRANSLATE_LIST_URL,
            &[("client", "gtx"), ("sl", from), ("tl", to), ("dt", "t")],
        );
        let pairs: Vec<(&str, &str)> = texts.iter().map(|t| ("q", t.as_str())).collect();
        let req = HttpRequest::post_form(url, encode_form_pairs(&pairs), ctx.attempt_timeout);
        let (raw, _) = self
            .fetch_google_response(req, ctx, attempt_timeout_ms)
            .await?;
        let parsed: Value = serde_json::from_str(&raw).map_err(|_| {
            EngineError::structural(GOOGLE_ID, "google list response not valid json")
        })?;
        let Some(items) = parsed.as_array() else {
            return Err(EngineError::structural(
                GOOGLE_ID,
                "google list response not array",
            ));
        };
        let extracted: Vec<Option<&str>> = items
            .iter()
            .map(|item| match item {
                Value::String(s) => Some(s.as_str()),
                Value::Array(arr) => arr.first().and_then(|v| v.as_str()),
                _ => None,
            })
            .collect();
        require_google_strings(extracted, texts.len())
    }

    async fn call_batch(
        &self,
        endpoint: &str,
        texts: &[String],
        from: &str,
        to: &str,
        attempt_timeout_ms: u64,
        ctx: &EngineContext<'_>,
    ) -> Result<Vec<String>, EngineError> {
        let rpcs: Vec<Value> = texts
            .iter()
            .enumerate()
            .map(|(idx, text)| {
                let inner = json!([[text, from, to, true], [null]]).to_string();
                json!([GOOGLE_RPC_ID, inner, Value::Null, idx.to_string()])
            })
            .collect();
        let f_req = serde_json::to_string(&json!([rpcs])).map_err(|_| {
            EngineError::classified(
                GOOGLE_ID,
                FailureCategory::Request,
                Some(400),
                None,
                "failed to encode google batch payload",
            )
        })?;
        let req = HttpRequest::post_form(
            endpoint,
            encode_form_pairs(&[("f.req", &f_req)]),
            ctx.attempt_timeout,
        );
        let (raw, _) = self
            .fetch_google_response(req, ctx, attempt_timeout_ms)
            .await?;
        parse_batchexecute_response(&raw, texts.len())
    }
}

#[derive(Default)]
struct EndpointErrorMarkers {
    html: bool,
    xsrf: bool,
}

fn contains_ci_ascii(haystack: &[u8], needle_lower: &[u8]) -> bool {
    haystack
        .windows(needle_lower.len())
        .any(|w| w.eq_ignore_ascii_case(needle_lower))
}

fn contains_html_marker(window: &[u8]) -> bool {
    if contains_ci_ascii(window, b"<!doctype html") {
        return true;
    }
    window.windows(6).any(|w| {
        w[..5].eq_ignore_ascii_case(b"<html") && (w[5].is_ascii_whitespace() || w[5] == b'>')
    })
}

async fn inspect_google_error_body(
    mut resp: HttpResponse,
    ctx: &EngineContext<'_>,
) -> EndpointErrorMarkers {
    let mut markers = EndpointErrorMarkers::default();
    let mut overlap: Vec<u8> = Vec::with_capacity(ERROR_MARKER_OVERLAP);
    let mut window: Vec<u8> = Vec::with_capacity(ERROR_CHUNK_BYTES + ERROR_MARKER_OVERLAP);

    while !(markers.html && markers.xsrf) {
        if ctx.cancel.is_cancelled() {
            break;
        }
        let next = tokio::select! {
            _ = ctx.cancel.cancelled() => break,
            chunk = resp.body.next() => chunk,
        };
        let Some(Ok(bytes)) = next else {
            break;
        };
        for slice in bytes.chunks(ERROR_CHUNK_BYTES) {
            if markers.html && markers.xsrf {
                break;
            }
            window.clear();
            window.extend_from_slice(&overlap);
            window.extend_from_slice(slice);
            if !markers.html && contains_html_marker(&window) {
                markers.html = true;
            }
            if !markers.xsrf && window.windows(6).any(|w| w == br#""xsrf""#) {
                markers.xsrf = true;
            }
            overlap.clear();
            let keep = window.len().min(ERROR_MARKER_OVERLAP);
            overlap.extend_from_slice(&window[window.len() - keep..]);
        }
    }
    markers
}

fn map_google_lang(lang: &LangCode) -> &str {
    match lang {
        LangCode::ZhHans => "zh-CN",
        LangCode::ZhHant => "zh-TW",
        LangCode::Nb => "no",
        LangCode::Fil => "tl",
        other => other.canonical_tag(),
    }
}

fn decode_google_html(text: &str) -> String {
    if !text.contains('&') {
        return text.to_string();
    }
    GOOGLE_ENTITY_RE
        .replace_all(text, |caps: &regex::Captures<'_>| {
            if let Some(hex_digits) = caps.get(1) {
                if let Ok(code) = u32::from_str_radix(hex_digits.as_str(), 16)
                    && let Some(ch) = decode_valid_scalar(code)
                {
                    return ch.to_string();
                }
                return caps.get(0).map(|m| m.as_str()).unwrap_or("").to_string();
            }
            if let Some(dec_digits) = caps.get(2) {
                if let Ok(code) = dec_digits.as_str().parse::<u32>()
                    && let Some(ch) = decode_valid_scalar(code)
                {
                    return ch.to_string();
                }
                return caps.get(0).map(|m| m.as_str()).unwrap_or("").to_string();
            }
            match caps
                .get(3)
                .map(|m| m.as_str().to_ascii_lowercase())
                .as_deref()
            {
                Some("amp") => "&".to_string(),
                Some("lt") => "<".to_string(),
                Some("gt") => ">".to_string(),
                Some("quot") => "\"".to_string(),
                Some("apos") => "'".to_string(),
                Some("nbsp") => "\u{00a0}".to_string(),
                _ => caps.get(0).map(|m| m.as_str()).unwrap_or("").to_string(),
            }
        })
        .into_owned()
}

fn decode_valid_scalar(code: u32) -> Option<char> {
    if code == 0 || code > 0x10_ffff || (0xd800..=0xdfff).contains(&code) {
        return None;
    }
    char::from_u32(code)
}

fn require_google_strings(
    values: Vec<Option<&str>>,
    expected_len: usize,
) -> Result<Vec<String>, EngineError> {
    if values.len() != expected_len {
        return Err(EngineError::structural(
            GOOGLE_ID,
            "google batch length mismatch",
        ));
    }
    let mut out = Vec::with_capacity(expected_len);
    for v in values {
        let Some(s) = v else {
            return Err(EngineError::structural(
                GOOGLE_ID,
                "google batch item missing text",
            ));
        };
        if s.trim().is_empty() {
            return Err(EngineError::structural(
                GOOGLE_ID,
                "google batch item empty text",
            ));
        }
        out.push(s.to_string());
    }
    Ok(out)
}

fn parse_batchexecute_response(raw: &str, expected_len: usize) -> Result<Vec<String>, EngineError> {
    let stripped = BATCH_PREFIX_RE.replace(raw, "");
    let mut slots: Vec<Option<String>> = vec![None; expected_len];
    let mut seen = 0usize;

    for line in stripped.split('\n') {
        let trimmed = line.trim();
        if !trimmed.starts_with('[') {
            continue;
        }
        let Ok(Value::Array(records)) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        for record in records {
            let Some(arr) = record.as_array() else {
                continue;
            };
            if arr.first().and_then(|v| v.as_str()) != Some("wrb.fr")
                || arr.get(1).and_then(|v| v.as_str()) != Some(GOOGLE_RPC_ID)
            {
                continue;
            }
            let Some(id_str) = arr.get(6).and_then(|v| v.as_str()) else {
                return Err(EngineError::structural(
                    GOOGLE_ID,
                    "google batchexecute missing slot id",
                ));
            };
            if !NON_NEG_INT_RE.is_match(id_str) {
                return Err(EngineError::structural(
                    GOOGLE_ID,
                    "google batchexecute invalid slot id",
                ));
            }
            let Ok(idx) = id_str.parse::<usize>() else {
                return Err(EngineError::structural(
                    GOOGLE_ID,
                    "google batchexecute slot id overflow",
                ));
            };
            if idx >= expected_len || slots[idx].is_some() {
                return Err(EngineError::structural(
                    GOOGLE_ID,
                    "google batchexecute slot out of bounds or duplicate",
                ));
            }
            let text = extract_rpc_record_text(arr).ok_or_else(|| {
                EngineError::structural(GOOGLE_ID, "google batchexecute malformed record")
            })?;
            slots[idx] = Some(text);
            seen += 1;
        }
    }

    if seen != expected_len {
        return Err(EngineError::structural(
            GOOGLE_ID,
            "google batchexecute incomplete slots",
        ));
    }
    slots
        .into_iter()
        .map(|s| {
            let text = s.ok_or_else(|| {
                EngineError::structural(GOOGLE_ID, "google batchexecute missing slot")
            })?;
            if text.trim().is_empty() {
                return Err(EngineError::structural(
                    GOOGLE_ID,
                    "google batchexecute empty translation",
                ));
            }
            Ok(text)
        })
        .collect()
}

fn extract_rpc_record_text(record: &[Value]) -> Option<String> {
    let payload_str = record.get(2)?.as_str()?;
    let payload: Value = serde_json::from_str(payload_str).ok()?;
    let segments = payload.get(1)?.get(0)?.get(0)?.get(5)?.as_array()?;
    let mut out = String::new();
    for seg in segments {
        let part = seg.get(0)?.as_str()?;
        out.push_str(part);
    }
    if out.is_empty() { None } else { Some(out) }
}

struct ImageContextPlan {
    documents: Vec<String>,
    label_slots: BTreeSet<usize>,
}

fn is_inferred_ui_label(text: &str) -> bool {
    if text.chars().count() > MAX_INFERRED_UI_LABEL_LEN
        || BARE_UNIT_RE.is_match(text)
        || !PLAIN_LABEL_RE.is_match(text)
    {
        return false;
    }
    if text.ends_with(':') || text.ends_with('：') {
        text.split(' ').count() <= MAX_INFERRED_COLON_LABEL_WORDS
    } else {
        true
    }
}

fn infer_label_slots(texts: &[String]) -> BTreeSet<usize> {
    let mut slots = BTreeSet::new();
    let mut i = 0;
    while i < texts.len() {
        if !is_inferred_ui_label(&texts[i]) {
            i += 1;
            continue;
        }
        let start = i;
        while i < texts.len() && is_inferred_ui_label(&texts[i]) {
            i += 1;
        }
        if i - start >= 2 {
            for idx in start..i {
                slots.insert(idx);
            }
        }
    }
    slots
}

fn boundary_kind(text: &str) -> i32 {
    let trimmed = text.trim_end();
    let without_quotes = TRAILING_QUOTES_RE.replace(trimmed, "");
    let Some(m) = TRAILING_PUNCT_RE.find(&without_quotes) else {
        return 0;
    };
    let end = m.as_str();
    if end.ends_with([',', '，', '、', ':', '：', ';', '；']) {
        return -1;
    }
    let mut bits = 0;
    if end.contains(['?', '？', '؟']) {
        bits += 1;
    }
    if end.contains(['!', '！']) {
        bits += 2;
    }
    if bits == 0 { 4 } else { bits }
}

fn render_slot(index: usize, text: &str) -> String {
    format!(
        "<span data-fr-slot=\"{index}\">{}</span>",
        escape_html_entities(text)
    )
}

fn create_google_image_context(
    texts: &[String],
    allowed_labels: Option<&[usize]>,
) -> ImageContextPlan {
    let allowed: BTreeSet<usize> = match allowed_labels {
        Some(list) => list.iter().copied().collect(),
        None => infer_label_slots(texts),
    };
    let mut documents = Vec::new();
    let mut label_slots = BTreeSet::new();
    let mut rows: Vec<String> = Vec::new();
    let mut row_chars = 0usize;

    let flush = |documents: &mut Vec<String>, rows: &mut Vec<String>, row_chars: &mut usize| {
        if !rows.is_empty() {
            documents.push(format!("<p>{}</p>", rows.join(" ")));
            rows.clear();
            *row_chars = 0;
        }
    };

    let is_eligible = |idx: usize| {
        idx < texts.len() && allowed.contains(&idx) && PLAIN_LABEL_RE.is_match(&texts[idx])
    };

    let mut i = 0;
    while i < texts.len() {
        let text = &texts[i];
        if is_eligible(i) {
            let mut group = vec![i];
            let mut group_chars = text.chars().count() + 1;
            while group.len() < MAX_UI_LABEL_GROUP_SLOTS && is_eligible(i + group.len()) {
                let next_idx = i + group.len();
                let next_len = texts[next_idx].chars().count() + 1;
                if group_chars + next_len > 1_200 {
                    break;
                }
                group.push(next_idx);
                group_chars += next_len;
            }
            let tail_idx = i + group.len();
            if group.len() == MAX_UI_LABEL_GROUP_SLOTS
                && is_eligible(tail_idx)
                && !is_eligible(tail_idx + 1)
                && let Some(&last) = group.last()
                && texts[last].chars().count() + texts[tail_idx].chars().count() + 2 <= 1_200
            {
                group.pop();
            }
            if group.len() >= 2 {
                flush(&mut documents, &mut rows, &mut row_chars);
                let rendered: Vec<String> = group
                    .iter()
                    .map(|&idx| {
                        let s = &texts[idx];
                        if s.ends_with(':') || s.ends_with('：') {
                            render_slot(idx, s)
                        } else {
                            render_slot(idx, &format!("{s}."))
                        }
                    })
                    .collect();
                documents.push(format!("<p>{}</p>", rendered.join(" ")));
                for idx in group {
                    label_slots.insert(idx);
                }
                i = tail_idx;
                continue;
            }
        }

        if allowed.contains(&(i + 1)) && i + 2 < texts.len() {
            let label = &texts[i + 1];
            let after = &texts[i + 2];
            let total_len =
                text.chars().count() + label.chars().count() + after.chars().count() + 1;
            if boundary_kind(text) > 0
                && boundary_kind(label) == 0
                && PLAIN_LABEL_RE.is_match(label)
                && boundary_kind(after) > 0
                && total_len <= 1_200
                && !text.contains(['\r', '\n'])
                && !label.contains(['\r', '\n'])
                && !after.contains(['\r', '\n'])
            {
                flush(&mut documents, &mut rows, &mut row_chars);
                documents.push(format!(
                    "<p>{} {} {}</p>",
                    render_slot(i, text),
                    render_slot(i + 1, &format!("{label}.")),
                    render_slot(i + 2, after),
                ));
                label_slots.insert(i + 1);
                i += 3;
                continue;
            }
        }

        let row = render_slot(i, text);
        if boundary_kind(text) <= 0 || text.contains(['\r', '\n']) {
            flush(&mut documents, &mut rows, &mut row_chars);
            documents.push(format!("<pre>{row}</pre>"));
        } else {
            if rows.len() == 4 || row_chars + text.chars().count() > 1_200 {
                flush(&mut documents, &mut rows, &mut row_chars);
            }
            row_chars += text.chars().count();
            rows.push(row);
        }
        i += 1;
    }
    flush(&mut documents, &mut rows, &mut row_chars);

    ImageContextPlan {
        documents,
        label_slots,
    }
}

fn parse_google_image_context(
    documents: &[String],
    texts: &[String],
    label_slots: &BTreeSet<usize>,
) -> Result<Vec<String>, EngineError> {
    let mut translated: BTreeMap<usize, String> = BTreeMap::new();
    let invalid = || EngineError::structural(GOOGLE_ID, "google image context slot mismatch");
    for doc in documents {
        let caps = IMG_DOC_RE.captures(doc).ok_or_else(invalid)?;
        let body = caps.get(2).map(|m| m.as_str()).unwrap_or("");
        let mut parse_err = false;
        let rest = IMG_SPAN_RE.replace_all(body, |m: &regex::Captures<'_>| {
            let idx = match m.get(1).and_then(|s| s.as_str().parse::<usize>().ok()) {
                Some(i) if i < texts.len() && !translated.contains_key(&i) => i,
                _ => {
                    parse_err = true;
                    return String::new();
                }
            };
            let encoded = m.get(2).map(|s| s.as_str()).unwrap_or("");
            let decoded = decode_google_html(encoded);
            let value = if label_slots.contains(&idx) {
                let t = decoded.trim_end();
                t.strip_suffix('。')
                    .or_else(|| t.strip_suffix('.'))
                    .unwrap_or(t)
                    .to_string()
            } else {
                decoded
            };
            if value.trim().is_empty() || boundary_kind(&texts[idx]) != boundary_kind(&value) {
                parse_err = true;
                return String::new();
            }
            translated.insert(idx, value);
            String::new()
        });
        if parse_err || !rest.trim().is_empty() {
            return Err(invalid());
        }
    }
    if translated.len() != texts.len() {
        return Err(invalid());
    }
    (0..texts.len())
        .map(|i| translated.remove(&i).ok_or_else(invalid))
        .collect()
}

impl TranslationEngine for GoogleEngine {
    fn id(&self) -> &'static str {
        GOOGLE_ID
    }

    fn label(&self) -> &'static str {
        "Google"
    }

    fn default_weight(&self) -> f64 {
        3.0
    }

    fn max_concurrency(&self) -> usize {
        1
    }

    fn min_interval(&self) -> Duration {
        Duration::from_millis(200)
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
            out.pop()
                .ok_or_else(|| EngineError::structural(GOOGLE_ID, "google missing single result"))
        })
    }

    fn as_batch(&self) -> Option<&dyn BatchTranslationEngine> {
        Some(self)
    }
}

impl BatchTranslationEngine for GoogleEngine {
    fn translate_native_batch<'a>(
        &'a self,
        texts: &'a [String],
        image_label_slots: Option<&'a [usize]>,
        ctx: &'a EngineContext<'a>,
    ) -> BoxFuture<'a, Result<Vec<String>, EngineError>> {
        Box::pin(async move {
            if texts.is_empty() {
                return Ok(Vec::new());
            }
            if ctx.cancel.is_cancelled() {
                return Err(EngineError::Cancelled);
            }
            if *ctx.target_lang == LangCode::Auto {
                return Err(EngineError::classified(
                    GOOGLE_ID,
                    FailureCategory::Request,
                    Some(400),
                    None,
                    "target language cannot be auto",
                ));
            }
            let from = map_google_lang(ctx.source_lang);
            let to = map_google_lang(ctx.target_lang);
            let seq = self.selection_seq.fetch_add(1, Ordering::Relaxed) + 1;
            let ranked = self.prioritize(
                image_label_slots.is_some(),
                seq.is_multiple_of(EXPLORATION_INTERVAL),
            );
            let attempt_timeout_ms = if image_label_slots.is_some() {
                IMAGE_ATTEMPT_TIMEOUT_MS
            } else {
                ATTEMPT_TIMEOUT_MS
            };

            let mut last_err: Option<EngineError> = None;
            let mut tried = 0usize;
            let mut all_structural = true;

            for endpoint in ranked {
                if ctx.cancel.is_cancelled() {
                    return Err(EngineError::Cancelled);
                }
                let now_ms = self.clock.now_ms();
                if now_ms >= ctx.deadline_at_ms {
                    break;
                }
                let (skip, version, recovering) = {
                    let mut st = self.health.lock();
                    let h = &mut st[endpoint.index()];
                    if h.retry_at_ms > now_ms || h.probing {
                        (true, h.version, false)
                    } else {
                        let rec = h.retry_at_ms > 0;
                        if rec {
                            h.probing = true;
                        }
                        (false, h.version, rec)
                    }
                };
                if skip {
                    continue;
                }
                tried += 1;

                let res = match endpoint {
                    EndpointKind::Html => {
                        self.call_html(texts, from, to, image_label_slots, ctx)
                            .await
                    }
                    EndpointKind::List => {
                        self.call_list(texts, from, to, attempt_timeout_ms, ctx)
                            .await
                    }
                    EndpointKind::BatchCom | EndpointKind::BatchCoUk => {
                        self.call_batch(endpoint.url(), texts, from, to, attempt_timeout_ms, ctx)
                            .await
                    }
                };

                match res {
                    Ok(translated) => {
                        let mut st = self.health.lock();
                        let h = &mut st[endpoint.index()];
                        if h.version == version {
                            let prev = h.reliability.unwrap_or(1.0);
                            h.reliability = Some(prev * 0.75 + 0.25);
                            h.observations = h.observations.saturating_add(1);
                            h.retry_at_ms = 0;
                            h.failures = 0;
                        }
                        if recovering {
                            h.probing = false;
                        }
                        return Ok(translated);
                    }
                    Err(err) => {
                        if matches!(err, EngineError::Cancelled) {
                            if recovering {
                                self.health.lock()[endpoint.index()].probing = false;
                            }
                            return Err(err);
                        }
                        if err.category() == FailureCategory::RateLimit && err.status() == Some(429)
                        {
                            if recovering {
                                self.health.lock()[endpoint.index()].probing = false;
                            }
                            return Err(err);
                        }
                        let is_structural = matches!(
                            err,
                            EngineError::Classified {
                                native_batch_structural: true,
                                ..
                            }
                        );
                        if !is_structural {
                            all_structural = false;
                        }
                        let status = err.status();
                        let xsrf = err.reason() == "google endpoint xsrf rejected";
                        let is_client_req = matches!(status, Some(400 | 413 | 415 | 422)) && !xsrf;
                        let skip_cooldown = (texts.len() > 1 && is_structural) || is_client_req;
                        let finish_ms = self.clock.now_ms();
                        {
                            let mut st = self.health.lock();
                            let h = &mut st[endpoint.index()];
                            if !skip_cooldown {
                                let fails = h.failures.saturating_add(1);
                                let blocked = xsrf || status == Some(403);
                                let cooldown_ms = if blocked {
                                    ENDPOINT_BLOCKED_COOLDOWN_MS
                                } else {
                                    let exp = fails.saturating_sub(1).min(4);
                                    ENDPOINT_BLOCKED_COOLDOWN_MS
                                        .min(ENDPOINT_BASE_COOLDOWN_MS.saturating_mul(1_u64 << exp))
                                };
                                let prev = h.reliability.unwrap_or(1.0);
                                h.reliability = Some(prev * 0.75);
                                h.observations = h.observations.saturating_add(1);
                                h.failures = fails;
                                h.retry_at_ms = finish_ms.saturating_add(cooldown_ms);
                                h.version = h.version.wrapping_add(1);
                            }
                            if recovering {
                                h.probing = false;
                            }
                        }
                        last_err = Some(err);
                    }
                }
            }

            if tried > 0 && all_structural {
                return Err(EngineError::structural(
                    GOOGLE_ID,
                    "all google endpoints returned structural error",
                ));
            }
            Err(last_err.unwrap_or_else(|| {
                EngineError::classified(
                    GOOGLE_ID,
                    FailureCategory::Unavailable,
                    None,
                    None,
                    "all google endpoints unavailable or cooling",
                )
            }))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::google_browser_public_aut;
    use sha2::{Digest, Sha256};

    #[test]
    fn decodes_10x_base64_google_browser_public_aut_exactly() {
        let aut = google_browser_public_aut();
        assert_eq!(aut.len(), 39);
        let digest = hex::encode(Sha256::digest(aut.as_bytes()));
        assert_eq!(
            digest,
            "807d71110d3f08944575f529b82646799d37c820263bb2bcac019375d1e9659d"
        );
    }
}
