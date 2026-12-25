use std::time::Duration;

use crate::error::{EngineError, classify_http_status, parse_retry_after};
use crate::ports::{Clock, HttpError, HttpRequest, HttpResponse, SharedTransport};
use crate::text::{ChunkError, ChunkOptions, ChunkUnit, split_free_text_chunks};
use crate::types::EngineContext;
use serde_json::Value;

pub(crate) fn build_query_url(base: &str, pairs: &[(&str, &str)]) -> String {
    let mut ser = form_urlencoded::Serializer::new(String::new());
    for (k, v) in pairs {
        ser.append_pair(k, v);
    }
    let query = ser.finish();
    if query.is_empty() {
        base.to_string()
    } else if base.contains('?') {
        format!("{base}&{query}")
    } else {
        format!("{base}?{query}")
    }
}

pub(crate) fn remaining_timeout(
    clock: &dyn Clock,
    ctx: &EngineContext<'_>,
    cap: Option<Duration>,
) -> Result<Duration, EngineError> {
    let now_ms = clock.now_ms();
    if ctx.deadline_at_ms <= now_ms {
        return Err(EngineError::AttemptTimeout(Duration::ZERO));
    }
    let remaining = Duration::from_millis(ctx.deadline_at_ms - now_ms);
    let mut timeout = ctx.attempt_timeout.min(remaining);
    if let Some(limit) = cap {
        timeout = timeout.min(limit);
    }
    if timeout.is_zero() {
        return Err(EngineError::AttemptTimeout(Duration::ZERO));
    }
    Ok(timeout)
}

pub(crate) fn map_http_error(
    provider: &'static str,
    err: HttpError,
    timeout: Duration,
) -> EngineError {
    match err {
        HttpError::Timeout => EngineError::AttemptTimeout(timeout),
        HttpError::BlockedAddress => EngineError::classified(
            provider,
            crate::types::FailureCategory::Blocked,
            None,
            None,
            "blocked non-public address",
        ),
        HttpError::InvalidUrl => EngineError::classified(
            provider,
            crate::types::FailureCategory::Request,
            Some(400),
            None,
            "invalid request url",
        ),
        HttpError::Transport(_) => EngineError::classified(
            provider,
            crate::types::FailureCategory::Unavailable,
            None,
            None,
            "transport request failed",
        ),
    }
}

pub(crate) async fn send_request(
    provider: &'static str,
    transport: &SharedTransport,
    req: HttpRequest,
    ctx: &EngineContext<'_>,
) -> Result<HttpResponse, EngineError> {
    if ctx.cancel.is_cancelled() {
        return Err(EngineError::Cancelled);
    }
    let timeout = req.timeout;
    let fut = transport.execute(req);
    let result = tokio::select! {
        _ = ctx.cancel.cancelled() => return Err(EngineError::Cancelled),
        res = fut => res,
    };
    if ctx.cancel.is_cancelled() {
        return Err(EngineError::Cancelled);
    }
    result.map_err(|err| map_http_error(provider, err, timeout))
}

pub(crate) fn status_error_from_response(
    provider: &'static str,
    resp: &HttpResponse,
    reason: &'static str,
) -> EngineError {
    let status = resp.status;
    let retry_after = parse_retry_after(resp.header("retry-after"));
    EngineError::classified(
        provider,
        classify_http_status(status),
        Some(status),
        retry_after,
        reason,
    )
}

pub(crate) fn ensure_ok(
    provider: &'static str,
    resp: HttpResponse,
) -> Result<HttpResponse, EngineError> {
    if (200..300).contains(&resp.status) {
        Ok(resp)
    } else {
        Err(status_error_from_response(
            provider,
            &resp,
            "upstream returned non-success status",
        ))
    }
}

pub(crate) async fn read_bytes(
    provider: &'static str,
    resp: HttpResponse,
    ctx: &EngineContext<'_>,
) -> Result<Vec<u8>, EngineError> {
    if ctx.cancel.is_cancelled() {
        return Err(EngineError::Cancelled);
    }
    let bytes = tokio::select! {
        _ = ctx.cancel.cancelled() => return Err(EngineError::Cancelled),
        res = resp.collect_bytes() => res.map_err(|_| {
            EngineError::classified(
                provider,
                crate::types::FailureCategory::Unavailable,
                None,
                None,
                "failed to read response body",
            )
        })?,
    };
    if ctx.cancel.is_cancelled() {
        return Err(EngineError::Cancelled);
    }
    Ok(bytes)
}

pub(crate) async fn read_text(
    provider: &'static str,
    resp: HttpResponse,
    ctx: &EngineContext<'_>,
) -> Result<String, EngineError> {
    let bytes = read_bytes(provider, resp, ctx).await?;
    String::from_utf8(bytes).map_err(|_| {
        EngineError::classified(
            provider,
            crate::types::FailureCategory::Unavailable,
            None,
            None,
            "response body was not valid utf-8",
        )
    })
}

pub(crate) async fn read_json(
    provider: &'static str,
    resp: HttpResponse,
    ctx: &EngineContext<'_>,
) -> Result<Value, EngineError> {
    let bytes = read_bytes(provider, resp, ctx).await?;
    serde_json::from_slice(&bytes).map_err(|_| {
        EngineError::classified(
            provider,
            crate::types::FailureCategory::Unavailable,
            None,
            None,
            "response body was not valid json",
        )
    })
}

pub(crate) fn status_from_business_code(code: Option<i64>) -> u16 {
    match code {
        Some(n) if (400..=599).contains(&n) => n as u16,
        _ => 502,
    }
}

pub(crate) async fn translate_chunked<F, Fut>(
    provider: &'static str,
    text: &str,
    max_len: usize,
    unit: ChunkUnit,
    ctx: &EngineContext<'_>,
    mut translate_one: F,
) -> Result<String, EngineError>
where
    F: FnMut(String) -> Fut,
    Fut: std::future::Future<Output = Result<String, EngineError>>,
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
            max_len,
            unit,
            split_lines: ctx.split_lines,
        },
    )
    .map_err(|err| {
        let reason = match err {
            ChunkError::ZeroBudget => "chunk budget must be positive",
            ChunkError::AtomExceedsBudget => "atomic segment exceeds engine limit",
        };
        EngineError::classified(
            provider,
            crate::types::FailureCategory::Request,
            Some(400),
            None,
            reason,
        )
    })?;

    let mut out = String::with_capacity(text.len());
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
        let translated = translate_one(trimmed.to_string()).await?;
        out.push_str(prefix);
        out.push_str(&translated);
        out.push_str(suffix);
    }
    Ok(out)
}
