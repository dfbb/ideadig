//! Tier 2 Group B engines (12 engines total):
//! - Public web (5): `so360Free`, `itranslateFree`, `translateComFree`, `ponsFree`,
//!   `wikimediaMintFree`.
//! - Extended web (7): `iflyrecFree`, `vivaldiFree`, `glosbeFree`, `lindatFree`,
//!   `tartuNlpFree`, `duckDuckGoFree`, `miraiFree`.

pub mod extended_web;
pub mod public_web;

use std::future::Future;
use std::sync::Arc;

use serde::de::DeserializeOwned;

use crate::error::{EngineError, classify_http_status, parse_retry_after};
use crate::ports::{HttpError, HttpRequest, HttpResponse, SharedTransport};
use crate::providers::{Tier2EngineDeps, TranslationEngine};
use crate::text::{
    ChunkError, ChunkOptions, ChunkUnit, detect_chinese_script, detect_language_high_confidence,
    split_free_text_chunks,
};
use crate::types::{EngineContext, FailureCategory, LangCode};

pub(crate) const MAX_CHUNK_CODEPOINTS: usize = 1_000;

pub fn build_engines(deps: &Tier2EngineDeps) -> Vec<Arc<dyn TranslationEngine>> {
    let mut engines = public_web::build_engines(deps);
    engines.extend(extended_web::build_engines(deps));
    engines
}

pub(crate) fn is_valid_lang_tag(tag: &str) -> bool {
    let mut parts = tag.split('-');
    let Some(primary) = parts.next() else {
        return false;
    };
    if !(2..=3).contains(&primary.len()) || !primary.bytes().all(|b| b.is_ascii_lowercase()) {
        return false;
    }
    for sub in parts {
        if !(2..=8).contains(&sub.len()) || !sub.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return false;
        }
    }
    true
}

pub(crate) fn validate_lang(
    lang: &LangCode,
    is_target: bool,
    provider: &'static str,
) -> Result<(), EngineError> {
    if matches!(lang, LangCode::Auto) {
        return if is_target {
            Err(EngineError::classified(
                provider,
                FailureCategory::Request,
                Some(400),
                None,
                "auto target language not supported",
            ))
        } else {
            Ok(())
        };
    }
    let lower = lang.canonical_tag().to_ascii_lowercase();
    if !is_valid_lang_tag(&lower) {
        return Err(EngineError::classified(
            provider,
            FailureCategory::Request,
            Some(400),
            None,
            "invalid language tag",
        ));
    }
    Ok(())
}

pub(crate) fn detect_local_lang(
    text: &str,
    provider: &'static str,
) -> Result<LangCode, EngineError> {
    detect_chinese_script(text)
        .or_else(|| detect_language_high_confidence(text))
        .ok_or_else(|| {
            EngineError::classified(
                provider,
                FailureCategory::Request,
                Some(400),
                None,
                "low confidence local language detection",
            )
        })
}

pub(crate) fn non_empty_trimmed(
    raw: Option<&str>,
    provider: &'static str,
) -> Result<String, EngineError> {
    let text = raw
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            EngineError::classified(
                provider,
                FailureCategory::Unavailable,
                Some(502),
                None,
                "empty translation response",
            )
        })?;
    Ok(text.to_string())
}

pub(crate) async fn execute_request(
    transport: &SharedTransport,
    req: HttpRequest,
    ctx: &EngineContext<'_>,
    provider: &'static str,
) -> Result<HttpResponse, EngineError> {
    if ctx.cancel.is_cancelled() {
        return Err(EngineError::Cancelled);
    }
    let timeout = ctx.attempt_timeout;
    let res = tokio::select! {
        _ = ctx.cancel.cancelled() => return Err(EngineError::Cancelled),
        r = tokio::time::timeout(timeout, transport.execute(req)) => r,
    };
    let resp = match res {
        Ok(Ok(r)) => r,
        Ok(Err(HttpError::Timeout)) => return Err(EngineError::AttemptTimeout(timeout)),
        Ok(Err(HttpError::BlockedAddress)) => {
            return Err(EngineError::classified(
                provider,
                FailureCategory::Blocked,
                Some(403),
                None,
                "blocked non-public destination",
            ));
        }
        Ok(Err(HttpError::InvalidUrl)) => {
            return Err(EngineError::classified(
                provider,
                FailureCategory::Request,
                Some(400),
                None,
                "invalid request url",
            ));
        }
        Ok(Err(HttpError::Transport(reason))) => {
            return Err(EngineError::classified(
                provider,
                FailureCategory::Unavailable,
                None,
                None,
                reason,
            ));
        }
        Err(_) => return Err(EngineError::AttemptTimeout(timeout)),
    };
    if ctx.cancel.is_cancelled() {
        drop(resp);
        return Err(EngineError::Cancelled);
    }
    Ok(resp)
}

pub(crate) fn classify_non_2xx(resp: HttpResponse, provider: &'static str) -> EngineError {
    let status = resp.status;
    let retry_after = parse_retry_after(resp.header("retry-after"));
    drop(resp);
    EngineError::classified(
        provider,
        classify_http_status(status),
        Some(status),
        retry_after,
        "upstream http failure",
    )
}

pub(crate) async fn fetch_json<T: DeserializeOwned>(
    transport: &SharedTransport,
    req: HttpRequest,
    ctx: &EngineContext<'_>,
    provider: &'static str,
) -> Result<T, EngineError> {
    let resp = execute_request(transport, req, ctx, provider).await?;
    if !(200..300).contains(&resp.status) {
        return Err(classify_non_2xx(resp, provider));
    }
    let bytes = tokio::select! {
        _ = ctx.cancel.cancelled() => return Err(EngineError::Cancelled),
        r = tokio::time::timeout(ctx.attempt_timeout, resp.collect_bytes()) => r,
    }
    .map_err(|_| EngineError::AttemptTimeout(ctx.attempt_timeout))?
    .map_err(|_| {
        EngineError::classified(
            provider,
            FailureCategory::Unavailable,
            None,
            None,
            "failed reading response body",
        )
    })?;
    serde_json::from_slice(&bytes).map_err(|_| {
        EngineError::classified(
            provider,
            FailureCategory::Unavailable,
            Some(502),
            None,
            "invalid json response",
        )
    })
}

pub(crate) async fn fetch_text_with_headers(
    transport: &SharedTransport,
    req: HttpRequest,
    ctx: &EngineContext<'_>,
    provider: &'static str,
) -> Result<(String, Vec<(String, String)>), EngineError> {
    let resp = execute_request(transport, req, ctx, provider).await?;
    if !(200..300).contains(&resp.status) {
        return Err(classify_non_2xx(resp, provider));
    }
    let headers = resp.headers.clone();
    let bytes = tokio::select! {
        _ = ctx.cancel.cancelled() => return Err(EngineError::Cancelled),
        r = tokio::time::timeout(ctx.attempt_timeout, resp.collect_bytes()) => r,
    }
    .map_err(|_| EngineError::AttemptTimeout(ctx.attempt_timeout))?
    .map_err(|_| {
        EngineError::classified(
            provider,
            FailureCategory::Unavailable,
            None,
            None,
            "failed reading response body",
        )
    })?;
    let text = String::from_utf8(bytes).map_err(|_| {
        EngineError::classified(
            provider,
            FailureCategory::Unavailable,
            Some(502),
            None,
            "invalid utf8 response",
        )
    })?;
    Ok((text, headers))
}

fn split_edge_whitespace(s: &str) -> (&str, &str, &str) {
    let trimmed_start = s.trim_start();
    let lead = &s[..s.len() - trimmed_start.len()];
    let core = trimmed_start.trim_end();
    let trail = &trimmed_start[core.len()..];
    (lead, core, trail)
}

pub(crate) async fn translate_chunks<F, Fut>(
    provider: &'static str,
    text: &str,
    ctx: &EngineContext<'_>,
    mut translate_one: F,
) -> Result<String, EngineError>
where
    F: FnMut(String) -> Fut,
    Fut: Future<Output = Result<String, EngineError>>,
{
    if ctx.cancel.is_cancelled() {
        return Err(EngineError::Cancelled);
    }
    if text.trim().is_empty() {
        return Ok(text.to_string());
    }
    let chunks = split_free_text_chunks(
        text,
        ChunkOptions {
            max_len: MAX_CHUNK_CODEPOINTS,
            unit: ChunkUnit::Codepoints,
            split_lines: ctx.split_lines,
        },
    )
    .map_err(|err| match err {
        ChunkError::ZeroBudget => EngineError::classified(
            provider,
            FailureCategory::Request,
            Some(400),
            None,
            "zero chunk budget",
        ),
        ChunkError::AtomExceedsBudget => EngineError::classified(
            provider,
            FailureCategory::Request,
            Some(400),
            None,
            "atomic token exceeds chunk budget",
        ),
    })?;

    let mut out = String::with_capacity(text.len());
    for chunk in chunks {
        let (lead, core, trail) = split_edge_whitespace(&chunk);
        if core.is_empty() {
            out.push_str(&chunk);
            continue;
        }
        let translated = translate_one(core.to_string()).await?;
        out.push_str(lead);
        out.push_str(&translated);
        out.push_str(trail);
    }
    Ok(out)
}
