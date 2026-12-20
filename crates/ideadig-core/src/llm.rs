//! OpenAI-compatible LLM client (`/chat/completions`) supporting text, robust JSON parsing,
//! reasoning-model responses, and SSE streaming.

use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::json;
use tokio::sync::{Notify, mpsc};

use crate::config::{DEFAULT_LLM_MODEL, DEFAULT_OPENROUTER_BASE_URL};
use crate::error::{CoreError, Result};
use crate::llm_log;

const DEFAULT_LLM_TIMEOUT_SECS: u64 = 240;
const MAX_TRANSPORT_ATTEMPTS: usize = 3;
const TRANSPORT_RETRY_BACKOFFS_MS: [u64; 2] = [800, 2000];

/// Initial maximum concurrent LLM requests shared globally across all queues.
pub const DEFAULT_LLM_INITIAL_CONCURRENCY: usize = 8;
/// Concurrency reduction applied on error (`8 -> 6 -> 4 -> 2 -> 1`).
pub const LLM_CONCURRENCY_BACKOFF_STEP: usize = 2;
/// Floor concurrency when backing off on errors.
pub const MIN_LLM_CONCURRENCY: usize = 1;

static GLOBAL_LLM_CONCURRENCY_LIMITER: OnceLock<LlmConcurrencyLimiter> = OnceLock::new();

tokio::task_local! {
    static HELD_LLM_LIMITER_ID: usize;
}

/// Computes the next lower concurrency level on error (`8 -> 6 -> 4 -> 2 -> 1`, floored at 1).
pub fn step_down_llm_concurrency(current: usize) -> usize {
    current
        .saturating_sub(LLM_CONCURRENCY_BACKOFF_STEP)
        .max(MIN_LLM_CONCURRENCY)
}

/// Result of attempting adaptive concurrency backoff after an LLM request failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConcurrencyBackoff {
    /// Reduced the shared ceiling from `prev` to `next`.
    SteppedDown { prev: usize, next: usize },
    /// Another concurrent request/queue already lowered the shared ceiling below
    /// `prev` to `current`; callers should still retry under the lower ceiling.
    AlreadyLowered { prev: usize, current: usize },
    /// Already running at minimum concurrency (`1`); cannot step down further.
    AtMinimum,
}

#[derive(Debug)]
struct LimiterState {
    limit: usize,
    in_flight: usize,
}

/// Shared adaptive LLM concurrency limiter (`8 -> 6 -> 4 -> 2 -> 1`).
///
/// By default, all [`LlmClient`] instances share [`LlmConcurrencyLimiter::global`] so
/// independent queues (interest generation, daily sync, Wiki evolution, studio, etc.)
/// never compete with separate pools.
#[derive(Debug, Clone)]
pub struct LlmConcurrencyLimiter {
    state: Arc<Mutex<LimiterState>>,
    notify: Arc<Notify>,
}

/// Active concurrency slot held for one in-flight LLM task/request.
#[derive(Debug)]
pub struct LlmConcurrencyPermit {
    limiter: LlmConcurrencyLimiter,
    acquired_limit: usize,
}

impl LlmConcurrencyPermit {
    /// Returns the shared concurrency ceiling observed when this permit was acquired.
    pub fn acquired_limit(&self) -> usize {
        self.acquired_limit
    }
}

impl Drop for LlmConcurrencyPermit {
    fn drop(&mut self) {
        let has_capacity = {
            let mut guard = self
                .limiter
                .state
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            guard.in_flight = guard.in_flight.saturating_sub(1);
            guard.in_flight < guard.limit
        };
        if has_capacity {
            self.limiter.notify.notify_one();
        }
    }
}

impl LlmConcurrencyLimiter {
    /// Returns the process-global shared LLM concurrency limiter (initialized to `8`).
    pub fn global() -> Self {
        GLOBAL_LLM_CONCURRENCY_LIMITER
            .get_or_init(|| Self::new(DEFAULT_LLM_INITIAL_CONCURRENCY))
            .clone()
    }

    /// Creates an isolated concurrency limiter (e.g. for unit tests or connectivity probes).
    pub fn new(initial: usize) -> Self {
        Self {
            state: Arc::new(Mutex::new(LimiterState {
                limit: initial.max(MIN_LLM_CONCURRENCY),
                in_flight: 0,
            })),
            notify: Arc::new(Notify::new()),
        }
    }

    fn id(&self) -> usize {
        Arc::as_ptr(&self.state) as usize
    }

    /// Returns true if `self` and `other` reference the exact same underlying limiter state.
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.state, &other.state)
    }

    /// Current shared concurrency ceiling (`8 -> 6 -> 4 -> 2 -> 1`).
    pub fn limit(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .limit
    }

    /// Current number of active permits across all queues sharing this limiter.
    pub fn in_flight(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .in_flight
    }

    /// Resets the concurrency ceiling (e.g. after switching LLM endpoint/model).
    pub fn reset(&self, limit: usize) {
        {
            let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
            guard.limit = limit.max(MIN_LLM_CONCURRENCY);
        }
        self.notify.notify_waiters();
    }

    /// Atomically reduces the ceiling by 2 (floored at 1) if still `>= observed_limit`,
    /// distinguishing `AlreadyLowered` (another queue already stepped down) from `AtMinimum`.
    pub fn backoff_from(&self, observed_limit: usize) -> ConcurrencyBackoff {
        let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if guard.limit < observed_limit {
            return ConcurrencyBackoff::AlreadyLowered {
                prev: observed_limit,
                current: guard.limit,
            };
        }
        if guard.limit <= MIN_LLM_CONCURRENCY {
            return ConcurrencyBackoff::AtMinimum;
        }
        let prev = guard.limit;
        let next = step_down_llm_concurrency(prev);
        guard.limit = next;
        ConcurrencyBackoff::SteppedDown { prev, next }
    }

    /// Atomically reduces the limit by 2 (down to 1) if the current limit is still
    /// `>= observed_limit`. Ensures multiple failures within the same wave of `N`
    /// only step down once (`N -> max(1, N - 2)`).
    pub fn step_down_from(&self, observed_limit: usize) -> Option<(usize, usize)> {
        match self.backoff_from(observed_limit) {
            ConcurrencyBackoff::SteppedDown { prev, next } => Some((prev, next)),
            ConcurrencyBackoff::AlreadyLowered { .. } | ConcurrencyBackoff::AtMinimum => None,
        }
    }

    /// Acquires a permit from this limiter in FIFO order. Cancel-safe for `tokio::select!`.
    pub async fn acquire(&self) -> LlmConcurrencyPermit {
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
                if guard.in_flight < guard.limit {
                    guard.in_flight += 1;
                    return LlmConcurrencyPermit {
                        limiter: self.clone(),
                        acquired_limit: guard.limit,
                    };
                }
            }
            notified.await;
        }
    }

    async fn acquire_if_unheld(&self) -> Option<LlmConcurrencyPermit> {
        let my_id = self.id();
        if HELD_LLM_LIMITER_ID
            .try_with(|&held_id| held_id == my_id)
            .unwrap_or(false)
        {
            return None;
        }
        Some(self.acquire().await)
    }

    /// Runs `fut` while marking `permit` as already held on this task so inner
    /// `LlmClient` requests reuse it without double-acquiring. Returns `(permit, output)`
    /// so callers can perform [`Self::backoff_from`] before releasing the slot.
    pub async fn run_with_permit<F, T>(
        permit: LlmConcurrencyPermit,
        fut: F,
    ) -> (LlmConcurrencyPermit, T)
    where
        F: std::future::Future<Output = T>,
    {
        let limiter_id = permit.limiter.id();
        let out = HELD_LLM_LIMITER_ID.scope(limiter_id, fut).await;
        (permit, out)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
}

impl ChatMessage {
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: "system".to_owned(),
            content: content.into(),
        }
    }

    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: "user".to_owned(),
            content: content.into(),
        }
    }

    pub fn assistant(content: impl Into<String>) -> Self {
        Self {
            role: "assistant".to_owned(),
            content: content.into(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct LlmClient {
    http: reqwest::Client,
    base_url: String,
    api_key: String,
    model: String,
    concurrency: LlmConcurrencyLimiter,
}

impl LlmClient {
    pub fn new(
        base_url: impl Into<String>,
        api_key: impl Into<String>,
        model: impl Into<String>,
    ) -> Result<Self> {
        Self::with_timeout(
            base_url,
            api_key,
            model,
            Duration::from_secs(DEFAULT_LLM_TIMEOUT_SECS),
        )
    }

    pub fn with_timeout(
        base_url: impl Into<String>,
        api_key: impl Into<String>,
        model: impl Into<String>,
        timeout: Duration,
    ) -> Result<Self> {
        let base_raw = base_url.into();
        let base = if base_raw.trim().is_empty() {
            DEFAULT_OPENROUTER_BASE_URL.to_owned()
        } else {
            base_raw.trim().trim_end_matches('/').to_owned()
        };
        let mut builder = reqwest::Client::builder()
            .timeout(timeout)
            .tcp_keepalive(Some(Duration::from_secs(30)))
            .pool_idle_timeout(Duration::from_secs(3));
        if is_loopback_url(&base) {
            builder = builder.no_proxy();
        }
        let http = builder.build()?;
        let model_raw = model.into();
        let model = if model_raw.trim().is_empty() {
            DEFAULT_LLM_MODEL.to_owned()
        } else {
            model_raw.trim().to_owned()
        };
        Ok(Self {
            http,
            base_url: base,
            api_key: api_key.into(),
            model,
            concurrency: LlmConcurrencyLimiter::global(),
        })
    }

    /// Returns the shared adaptive concurrency limiter used by this client.
    pub fn concurrency_limiter(&self) -> &LlmConcurrencyLimiter {
        &self.concurrency
    }

    /// Returns the current adaptive concurrency ceiling (`8 -> 6 -> 4 -> 2 -> 1`).
    pub fn current_concurrency(&self) -> usize {
        self.concurrency.limit()
    }

    /// Returns the current number of active in-flight LLM permits across all queues sharing this limiter.
    pub fn in_flight_concurrency(&self) -> usize {
        self.concurrency.in_flight()
    }

    /// Reduces the shared concurrency ceiling by 2 (floored at 1) if still `>= observed_limit`.
    pub fn step_down_concurrency_from(&self, observed_limit: usize) -> Option<(usize, usize)> {
        self.concurrency.step_down_from(observed_limit)
    }

    /// Attempts adaptive concurrency backoff from `observed_limit`, distinguishing
    /// `AlreadyLowered` (by another concurrent queue) from `AtMinimum`.
    pub fn backoff_concurrency_from(&self, observed_limit: usize) -> ConcurrencyBackoff {
        self.concurrency.backoff_from(observed_limit)
    }

    /// Acquires a permit from this client's shared concurrency limiter (cancel-safe).
    pub async fn acquire_concurrency_permit(&self) -> LlmConcurrencyPermit {
        self.concurrency.acquire().await
    }

    /// Runs `fut` using a pre-acquired permit so inner `LlmClient` calls reuse that slot.
    pub async fn run_with_permit<F, T>(
        permit: LlmConcurrencyPermit,
        fut: F,
    ) -> (LlmConcurrencyPermit, T)
    where
        F: std::future::Future<Output = T>,
    {
        LlmConcurrencyLimiter::run_with_permit(permit, fut).await
    }

    /// Replaces this client's limiter with a specific shared or isolated [`LlmConcurrencyLimiter`].
    pub fn with_concurrency_limiter(mut self, limiter: LlmConcurrencyLimiter) -> Self {
        self.concurrency = limiter;
        self
    }

    /// Overrides this client to use an isolated concurrency limiter starting at `initial` (clamped to `>= 1`).
    pub fn with_initial_concurrency(mut self, initial: usize) -> Self {
        self.concurrency = LlmConcurrencyLimiter::new(initial);
        self
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    fn endpoint(&self) -> String {
        if self.base_url.ends_with("/chat/completions") {
            self.base_url.clone()
        } else {
            format!("{}/chat/completions", self.base_url)
        }
    }

    pub async fn chat_text(&self, system: &str, user: &str) -> Result<String> {
        let messages = [ChatMessage::system(system), ChatMessage::user(user)];
        self.chat_messages(&messages).await
    }

    pub async fn chat_messages(&self, messages: &[ChatMessage]) -> Result<String> {
        let completion = self.chat_messages_raw(messages).await?;
        if completion.cleaned.trim().is_empty() {
            return Err(CoreError::Llm(completion.empty_content_error()));
        }
        Ok(completion.cleaned)
    }

    async fn chat_messages_raw(&self, messages: &[ChatMessage]) -> Result<RawChatCompletion> {
        let _permit = self.concurrency.acquire_if_unheld().await;
        let body = json!({
            "model": self.model,
            "messages": messages,
            "temperature": 0.2,
            "stream": false,
        });
        let body_json = serde_json::to_string(&body)?;
        let endpoint = self.endpoint();
        let req_id = llm_log::next_request_id();

        let mut last_err: Option<CoreError> = None;
        let (status, raw_text) = 'attempt: {
            for attempt in 0..MAX_TRANSPORT_ATTEMPTS {
                let attempt_num = attempt + 1;
                llm_log::log_request(
                    req_id,
                    "llm.chat",
                    attempt_num,
                    MAX_TRANSPORT_ATTEMPTS,
                    &endpoint,
                    &self.model,
                    &body_json,
                );
                let started = Instant::now();
                let mut req = self
                    .http
                    .post(&endpoint)
                    .header(reqwest::header::CONTENT_TYPE, "application/json")
                    .body(body_json.clone());
                if !self.api_key.trim().is_empty() {
                    req = req.bearer_auth(self.api_key.trim());
                }

                match req.send().await {
                    Ok(resp) => {
                        let status = resp.status();
                        match resp.text().await {
                            Ok(text) => {
                                llm_log::log_response(
                                    req_id,
                                    "llm.chat",
                                    attempt_num,
                                    status.as_u16(),
                                    started.elapsed().as_millis(),
                                    &text,
                                );
                                let retryable_status =
                                    matches!(status.as_u16(), 408 | 429 | 502 | 503 | 504);
                                if retryable_status
                                    && let Some(&wait_ms) = TRANSPORT_RETRY_BACKOFFS_MS.get(attempt)
                                {
                                    tracing::warn!(
                                        endpoint = %endpoint,
                                        status = status.as_u16(),
                                        attempt = attempt_num,
                                        wait_ms,
                                        "transient LLM HTTP status; retrying"
                                    );
                                    tokio::time::sleep(Duration::from_millis(wait_ms)).await;
                                    continue;
                                }
                                break 'attempt (status, text);
                            }
                            Err(err) => {
                                let core_err = CoreError::Http(err);
                                llm_log::log_error(
                                    req_id,
                                    "llm.chat",
                                    attempt_num,
                                    started.elapsed().as_millis(),
                                    &core_err.to_string(),
                                );
                                if let Some(&wait_ms) = TRANSPORT_RETRY_BACKOFFS_MS.get(attempt) {
                                    tracing::warn!(
                                        endpoint = %endpoint,
                                        attempt = attempt_num,
                                        wait_ms,
                                        error = %core_err,
                                        "transient LLM response body error; retrying"
                                    );
                                    tokio::time::sleep(Duration::from_millis(wait_ms)).await;
                                    last_err = Some(core_err);
                                    continue;
                                }
                                return Err(core_err);
                            }
                        }
                    }
                    Err(err) => {
                        let retryable = err.is_connect()
                            || err.is_timeout()
                            || err.is_request()
                            || err.is_body();
                        let core_err = CoreError::Http(err);
                        llm_log::log_error(
                            req_id,
                            "llm.chat",
                            attempt_num,
                            started.elapsed().as_millis(),
                            &core_err.to_string(),
                        );
                        if retryable
                            && let Some(&wait_ms) = TRANSPORT_RETRY_BACKOFFS_MS.get(attempt)
                        {
                            tracing::warn!(
                                endpoint = %endpoint,
                                attempt = attempt_num,
                                wait_ms,
                                error = %core_err,
                                "transient LLM transport error; retrying"
                            );
                            tokio::time::sleep(Duration::from_millis(wait_ms)).await;
                            last_err = Some(core_err);
                            continue;
                        }
                        return Err(core_err);
                    }
                }
            }
            return Err(last_err
                .unwrap_or_else(|| CoreError::Llm("LLM request failed after retries".to_owned())));
        };
        if !status.is_success() {
            return Err(CoreError::Llm(format!(
                "HTTP {}: {}",
                status.as_u16(),
                truncate_error(&raw_text, 400)
            )));
        }

        let parsed: ChatCompletionResponse = serde_json::from_str(&raw_text).map_err(|e| {
            CoreError::Llm(format!(
                "invalid chat completion JSON: {e}; body={}",
                truncate_error(&raw_text, 300)
            ))
        })?;

        let choice = parsed
            .choices
            .into_iter()
            .next()
            .ok_or_else(|| CoreError::Llm("chat completion returned zero choices".to_owned()))?;

        let has_reasoning = choice
            .message
            .reasoning_content
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
            || choice
                .message
                .reasoning
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty());
        let content = choice
            .message
            .content
            .map(|c| c.into_text())
            .unwrap_or_default();
        let cleaned = strip_think_tags(&content);
        Ok(RawChatCompletion {
            cleaned,
            finish_reason: choice.finish_reason,
            has_reasoning,
        })
    }

    /// Invokes `/chat/completions` and deserializes a JSON payload, transparently stripping
    /// `<think>...</think>` blocks, prose/reasoning noise, and markdown code fences.
    /// Retries once with a compact JSON-only repair prompt if the first response fails to parse
    /// or was truncated (`finish_reason == "length"`).
    pub async fn chat_json<T: DeserializeOwned>(&self, system: &str, user: &str) -> Result<T> {
        let initial_messages = [ChatMessage::system(system), ChatMessage::user(user)];
        let first = self.chat_messages_raw(&initial_messages).await?;

        let first_err = match try_deserialize_json_response::<T>(&first) {
            Ok(value) => return Ok(value),
            Err(err) => err,
        };

        let retry_messages = if first.finish_reason.as_deref() == Some("length")
            || first.cleaned.trim().is_empty()
        {
            vec![
                ChatMessage::system(system),
                ChatMessage::user(format!(
                    "{user}\n\n[输出格式约束] 上一次输出因推理过长被截断未能返回完整 JSON。请跳过冗长思考，直接输出唯一一个紧凑、严格符合 Schema 的纯 JSON 对象，不要包含任何解释或思考文字。"
                )),
            ]
        } else {
            vec![
                ChatMessage::system(system),
                ChatMessage::user(user),
                ChatMessage::assistant(truncate_error(&first.cleaned, 1200)),
                ChatMessage::user(format!(
                    "上一次响应无法解析为目标 JSON Schema（{}）。请直接输出唯一一个合法的纯 JSON 对象，不要包含思考过程、额外解释或 Markdown 代码围栏。",
                    truncate_error(&first_err, 240)
                )),
            ]
        };

        let second = self.chat_messages_raw(&retry_messages).await?;
        try_deserialize_json_response::<T>(&second).map_err(CoreError::Llm)
    }

    /// Streams assistant text chunks via SSE over a bounded Tokio channel.
    pub async fn chat_stream(
        &self,
        system: &str,
        user: &str,
    ) -> Result<mpsc::Receiver<Result<String>>> {
        let permit = self.concurrency.acquire().await;
        let messages = [ChatMessage::system(system), ChatMessage::user(user)];
        let body = json!({
            "model": self.model,
            "messages": messages,
            "temperature": 0.3,
            "stream": true,
        });
        let body_json = serde_json::to_string(&body)?;
        let endpoint = self.endpoint();
        let req_id = llm_log::next_request_id();
        llm_log::log_request(
            req_id,
            "llm.stream",
            1,
            1,
            &endpoint,
            &self.model,
            &body_json,
        );
        let started = Instant::now();

        let mut req = self
            .http
            .post(&endpoint)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body_json);
        if !self.api_key.trim().is_empty() {
            req = req.bearer_auth(self.api_key.trim());
        }

        let resp = match req.send().await {
            Ok(resp) => resp,
            Err(err) => {
                let core_err = CoreError::Http(err);
                llm_log::log_error(
                    req_id,
                    "llm.stream",
                    1,
                    started.elapsed().as_millis(),
                    &core_err.to_string(),
                );
                return Err(core_err);
            }
        };
        let status = resp.status();
        if !status.is_success() {
            let err_body = resp.text().await.unwrap_or_default();
            llm_log::log_response(
                req_id,
                "llm.stream",
                1,
                status.as_u16(),
                started.elapsed().as_millis(),
                &err_body,
            );
            return Err(CoreError::Llm(format!(
                "HTTP {}: {}",
                status.as_u16(),
                truncate_error(&err_body, 400)
            )));
        }
        llm_log::log_stream_headers(
            req_id,
            "llm.stream",
            status.as_u16(),
            started.elapsed().as_millis(),
        );

        let (tx, rx) = mpsc::channel(64);
        tokio::spawn(async move {
            let _permit = permit;
            let mut stream = resp.bytes_stream();
            let mut buf = String::new();
            let mut assembled = String::new();

            while let Some(chunk_res) = stream.next().await {
                match chunk_res {
                    Ok(bytes) => {
                        buf.push_str(&String::from_utf8_lossy(&bytes));
                        while let Some(newline_pos) = buf.find('\n') {
                            let line = buf[..newline_pos].trim().to_owned();
                            buf.drain(..=newline_pos);

                            if line.is_empty() || line.starts_with(':') {
                                continue;
                            }
                            let Some(data) = line.strip_prefix("data:") else {
                                continue;
                            };
                            let data = data.trim();
                            if data == "[DONE]" {
                                llm_log::log_stream_done(
                                    req_id,
                                    "llm.stream",
                                    started.elapsed().as_millis(),
                                    &assembled,
                                );
                                return;
                            }
                            if let Ok(chunk) = serde_json::from_str::<ChatStreamChunk>(data) {
                                for choice in chunk.choices {
                                    if let Some(delta_text) = choice.delta.content
                                        && !delta_text.is_empty()
                                    {
                                        if cfg!(debug_assertions) {
                                            assembled.push_str(&delta_text);
                                        }
                                        if tx.send(Ok(delta_text)).await.is_err() {
                                            llm_log::log_stream_done(
                                                req_id,
                                                "llm.stream",
                                                started.elapsed().as_millis(),
                                                &assembled,
                                            );
                                            return;
                                        }
                                    }
                                }
                            }
                        }
                    }
                    Err(e) => {
                        let core_err = CoreError::Http(e);
                        llm_log::log_error(
                            req_id,
                            "llm.stream",
                            1,
                            started.elapsed().as_millis(),
                            &core_err.to_string(),
                        );
                        let _ = tx.send(Err(core_err)).await;
                        return;
                    }
                }
            }
            llm_log::log_stream_done(
                req_id,
                "llm.stream",
                started.elapsed().as_millis(),
                &assembled,
            );
        });

        Ok(rx)
    }
}

#[derive(Debug)]
struct RawChatCompletion {
    cleaned: String,
    finish_reason: Option<String>,
    has_reasoning: bool,
}

impl RawChatCompletion {
    fn empty_content_error(&self) -> String {
        if self.finish_reason.as_deref() == Some("length") {
            "chat completion truncated before final output (finish_reason=length)".to_owned()
        } else if self.has_reasoning {
            "chat completion returned reasoning without final content".to_owned()
        } else {
            "chat completion returned empty content".to_owned()
        }
    }
}

#[derive(Debug, Deserialize)]
struct ChatCompletionResponse {
    choices: Vec<ChatChoice>,
}

#[derive(Debug, Deserialize)]
struct ChatChoice {
    message: ChatResponseMessage,
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ChatResponseMessage {
    content: Option<MessageContent>,
    #[serde(default)]
    reasoning_content: Option<String>,
    #[serde(default)]
    reasoning: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum MessageContent {
    Text(String),
    Parts(Vec<ContentPart>),
}

#[derive(Debug, Deserialize)]
struct ContentPart {
    #[serde(default)]
    text: Option<String>,
}

impl MessageContent {
    fn into_text(self) -> String {
        match self {
            Self::Text(s) => s,
            Self::Parts(parts) => parts
                .into_iter()
                .filter_map(|p| p.text)
                .collect::<Vec<_>>()
                .join(""),
        }
    }
}

#[derive(Debug, Deserialize)]
struct ChatStreamChunk {
    choices: Vec<ChatStreamChoice>,
}

#[derive(Debug, Deserialize)]
struct ChatStreamChoice {
    delta: ChatStreamDelta,
}

#[derive(Debug, Deserialize)]
struct ChatStreamDelta {
    #[serde(default)]
    content: Option<String>,
}

/// Strips `<think>...</think>` blocks emitted by reasoning models, including orphan
/// `...</think>` prefixes emitted by local servers that inject `<think>` in the prompt template.
pub fn strip_think_tags(raw: &str) -> String {
    let mut text = raw.to_owned();
    while let Some(start) = text.find("<think>") {
        if let Some(end_rel) = text[start..].find("</think>") {
            let end = start + end_rel + "</think>".len();
            text.replace_range(start..end, "");
        } else {
            text.truncate(start);
            break;
        }
    }
    while let Some(end_pos) = text.find("</think>") {
        let after = end_pos + "</think>".len();
        text.replace_range(..after, "");
    }
    text.trim().to_owned()
}

/// Extracts a clean JSON object or array string from raw LLM output (handling `<think>` tags,
/// markdown code fences, and leading/trailing prose containing non-JSON brackets or draft arrays).
pub fn extract_json_payload(raw: &str) -> Result<String> {
    let cleaned = strip_think_tags(raw);
    let trimmed = cleaned.trim();
    if let Some(best) = extract_json_candidates(trimmed).into_iter().next() {
        return Ok(best);
    }

    Err(CoreError::Llm(format!(
        "no valid JSON payload found in LLM response: {}",
        truncate_error(trimmed, 300)
    )))
}

fn try_deserialize_json_response<T: DeserializeOwned>(
    completion: &RawChatCompletion,
) -> std::result::Result<T, String> {
    let trimmed = completion.cleaned.trim();
    if trimmed.is_empty() {
        return Err(completion.empty_content_error());
    }

    let candidates = extract_json_candidates(trimmed);
    if candidates.is_empty() {
        let suffix = if completion.finish_reason.as_deref() == Some("length") {
            " (finish_reason=length)"
        } else {
            ""
        };
        return Err(format!(
            "no valid JSON payload found in LLM response{suffix}: {}",
            truncate_error(trimmed, 300)
        ));
    }

    let mut first_err: Option<String> = None;
    for candidate in &candidates {
        match serde_json::from_str::<T>(candidate) {
            Ok(parsed) => return Ok(parsed),
            Err(e) => {
                if first_err.is_none() {
                    first_err = Some(format!(
                        "failed to deserialize LLM JSON: {e}; payload={}",
                        truncate_error(candidate, 400)
                    ));
                }
            }
        }
    }

    Err(first_err.unwrap_or_else(|| {
        format!(
            "no valid JSON payload found in LLM response: {}",
            truncate_error(trimmed, 300)
        )
    }))
}

/// Collects valid JSON substrings ordered by likelihood of being the final structured answer:
/// 1) Entire trimmed string if already valid JSON.
/// 2) Markdown fenced code blocks (last to first).
/// 3) Balanced JSON objects `{...}` (last to first), skipping stray `[...]`/`{` noise in prose.
/// 4) Balanced JSON arrays `[...]` (last to first).
fn extract_json_candidates(trimmed: &str) -> Vec<String> {
    if trimmed.is_empty() {
        return Vec::new();
    }
    if serde_json::from_str::<serde_json::Value>(trimmed).is_ok() {
        return vec![trimmed.to_owned()];
    }

    let mut candidates: Vec<String> = Vec::new();

    // 1. All markdown fenced blocks (last to first, since final output follows any reasoning).
    let mut fenced = Vec::new();
    let mut fence_pos = 0usize;
    while let Some(rel_open) = trimmed[fence_pos..].find("```") {
        let open = fence_pos + rel_open + 3;
        let after_open = &trimmed[open..];
        let body_rel = after_open.find('\n').map(|i| i + 1).unwrap_or(0);
        let body_start = open + body_rel;
        let Some(rel_close) = trimmed[body_start..].find("```") else {
            break;
        };
        let candidate = trimmed[body_start..body_start + rel_close].trim();
        if !candidate.is_empty() && serde_json::from_str::<serde_json::Value>(candidate).is_ok() {
            fenced.push(candidate.to_owned());
        }
        fence_pos = body_start + rel_close + 3;
    }
    for item in fenced.into_iter().rev() {
        if !candidates.contains(&item) {
            candidates.push(item);
        }
    }

    // 2. Scan all balanced top-level `{...}` and `[...]` substrings without stopping at stray brackets.
    let bytes = trimmed.as_bytes();
    let mut objects = Vec::new();
    let mut arrays = Vec::new();
    let mut cursor = 0usize;
    while cursor < bytes.len() {
        let Some(rel) = bytes[cursor..]
            .iter()
            .position(|&b| b == b'{' || b == b'[')
        else {
            break;
        };
        let start = cursor + rel;
        if let Some(end) = find_balanced_end(bytes, start) {
            let slice = &trimmed[start..end];
            if serde_json::from_str::<serde_json::Value>(slice).is_ok() {
                if bytes[start] == b'{' {
                    objects.push(slice.to_owned());
                } else {
                    arrays.push(slice.to_owned());
                }
                cursor = end;
                continue;
            }
        }
        cursor = start + 1;
    }

    for item in objects.into_iter().rev() {
        if !candidates.contains(&item) {
            candidates.push(item);
        }
    }
    for item in arrays.into_iter().rev() {
        if !candidates.contains(&item) {
            candidates.push(item);
        }
    }

    candidates
}

fn find_balanced_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut stack: Vec<u8> = Vec::new();
    let mut in_string = false;
    let mut escaped = false;

    for (offset, &b) in bytes[start..].iter().enumerate() {
        if in_string {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
            continue;
        }

        match b {
            b'"' => in_string = true,
            b'{' => stack.push(b'}'),
            b'[' => stack.push(b']'),
            b'}' | b']' => {
                if stack.last() == Some(&b) {
                    stack.pop();
                    if stack.is_empty() {
                        return Some(start + offset + 1);
                    }
                } else {
                    return None;
                }
            }
            _ => {}
        }
    }
    None
}

pub(crate) fn is_loopback_url(raw: &str) -> bool {
    let Ok(parsed) = url::Url::parse(raw) else {
        return false;
    };
    match parsed.host() {
        Some(url::Host::Domain(host)) => host.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

fn truncate_error(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}
