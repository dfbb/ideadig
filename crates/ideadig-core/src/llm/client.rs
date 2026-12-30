//! OpenAI-compatible HTTP/SSE LLM client with local primary and `FreeLlmClient` fallback.

use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use ideadig_connectors::is_loopback_url;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::json;
use tokio::sync::mpsc;

use super::health::{
    LocalHealthSlot, record_degraded_llm_notice, record_total_llm_failure,
};
use super::limiter::{
    ConcurrencyBackoff, HELD_LLM_PERMIT_SLOT, LlmConcurrencyLimiter, LlmConcurrencyPermit,
    LocalGpuPriorityLimiter,
};
use super::sanitize::{strip_think_tags, try_deserialize_json_response};
use crate::config::{DEFAULT_OPENROUTER_BASE_URL, ensure_openrouter_floor_model};
use crate::error::{CoreError, Result};
use crate::llm_log;
use crate::local_ranker::truncate_chars;

const DEFAULT_LLM_TIMEOUT_SECS: u64 = 240;
const FREE_FALLBACK_TIMEOUT_WITH_PRIMARY: Duration = Duration::from_secs(20);
const LOCAL_CONNECT_TIMEOUT_SECS: u64 = 5;
const MAX_TRANSPORT_ATTEMPTS: usize = 3;
const TRANSPORT_RETRY_BACKOFFS_MS: [u64; 2] = [800, 2000];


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

#[derive(Debug)]
struct LocalLlmPrimary {
    http: reqwest::Client,
    base_url: String,
    api_key: String,
    model: String,
    health: LocalHealthSlot,
}

#[derive(Clone)]
pub struct LlmClient {
    http: reqwest::Client,
    timeout: Duration,
    base_url: String,
    api_key: String,
    model: String,
    local_primary: Option<Arc<LocalLlmPrimary>>,
    free_llm: Option<Arc<free_llm::FreeLlmClient>>,
    concurrency: LlmConcurrencyLimiter,
    local_gpu_concurrency: LocalGpuPriorityLimiter,
    explicit_remote_limiter: bool,
    report_total_failure: bool,
}

impl std::fmt::Debug for LlmClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LlmClient")
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .field("has_local_primary", &self.local_primary.is_some())
            .field("has_free_llm", &self.free_llm.is_some())
            .field("explicit_remote_limiter", &self.explicit_remote_limiter)
            .field("report_total_failure", &self.report_total_failure)
            .finish()
    }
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
        let model = ensure_openrouter_floor_model(&base, &model_raw);
        Ok(Self {
            http,
            timeout,
            base_url: base,
            api_key: api_key.into(),
            model,
            local_primary: None,
            free_llm: None,
            concurrency: LlmConcurrencyLimiter::global(),
            local_gpu_concurrency: LocalGpuPriorityLimiter::global(),
            explicit_remote_limiter: false,
            report_total_failure: true,
        })
    }

    /// Disables recording failures from this client into the global `take_total_llm_failure`
    /// anomaly slot (used for 5-minute health probes and user draft connectivity tests).
    pub fn without_total_failure_reporting(mut self) -> Self {
        self.report_total_failure = false;
        self
    }

    /// Attaches a shared [`free_llm::FreeLlmClient`] as a one-way fallback after primary models.
    pub fn with_free_llm(mut self, free_llm: Arc<free_llm::FreeLlmClient>) -> Self {
        self.free_llm = Some(free_llm);
        self
    }

    /// Returns a clone with free LLM fallback stripped for direct primary-only calls.
    pub fn without_free_fallback(&self) -> Self {
        let mut cloned = self.clone();
        cloned.free_llm = None;
        cloned
    }

    /// Attaches an optional local primary endpoint. While `health.is_available()`, requests
    /// try the local endpoint once; any failure marks it unavailable and seamlessly falls back
    /// to the external endpoint.
    pub fn with_local_primary(
        mut self,
        local_base_url: impl Into<String>,
        local_api_key: impl Into<String>,
        local_model: impl Into<String>,
        health: LocalHealthSlot,
    ) -> Result<Self> {
        let base_raw = local_base_url.into();
        let base = base_raw.trim().trim_end_matches('/').to_owned();
        let model_raw = local_model.into();
        let model_trimmed = model_raw.trim();
        if base.is_empty() || model_trimmed.is_empty() {
            return Ok(self);
        }
        let mut builder = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(LOCAL_CONNECT_TIMEOUT_SECS))
            .timeout(self.timeout)
            .tcp_keepalive(Some(Duration::from_secs(30)))
            .pool_idle_timeout(Duration::from_secs(3));
        if is_loopback_url(&base) {
            builder = builder.no_proxy();
        }
        let http = builder.build()?;
        let model = ensure_openrouter_floor_model(&base, model_trimmed);
        self.local_primary = Some(Arc::new(LocalLlmPrimary {
            http,
            base_url: base,
            api_key: local_api_key.into(),
            model,
            health,
        }));
        Ok(self)
    }

    fn active_local(&self) -> Option<&LocalLlmPrimary> {
        self.local_primary
            .as_deref()
            .filter(|local| local.health.is_available())
    }

    fn has_usable_cloud_primary(&self) -> bool {
        !self.api_key.trim().is_empty() || is_loopback_url(&self.base_url)
    }

    fn has_usable_primary(&self) -> bool {
        self.active_local().is_some() || self.has_usable_cloud_primary()
    }

    fn has_configured_primary(&self) -> bool {
        self.local_primary.is_some() || self.has_usable_cloud_primary()
    }

    fn active_free_llm(&self) -> Option<&Arc<free_llm::FreeLlmClient>> {
        self.free_llm.as_ref().filter(|f| f.is_enabled())
    }

    fn free_fallback_timeout(&self) -> Duration {
        if self.has_configured_primary() {
            self.timeout.min(FREE_FALLBACK_TIMEOUT_WITH_PRIMARY)
        } else {
            self.timeout
        }
    }

    pub(super) fn uses_local_gpu_pool(&self) -> bool {
        if let Some(local) = self.active_local() {
            is_loopback_url(&local.base_url)
        } else {
            !self.explicit_remote_limiter && is_loopback_url(&self.base_url)
        }
    }

    /// Returns the shared adaptive remote concurrency limiter attached to this client.
    pub fn concurrency_limiter(&self) -> &LlmConcurrencyLimiter {
        &self.concurrency
    }

    /// Returns the current concurrency ceiling for the active pool (remote adaptive ceiling,
    /// or local GPU-throttled effective ceiling when routed to an on-Mac loopback URL).
    pub fn current_concurrency(&self) -> usize {
        if self.uses_local_gpu_pool() {
            self.local_gpu_concurrency.effective_limit()
        } else {
            self.concurrency.limit()
        }
    }

    /// Returns the current number of active in-flight LLM permits for the active pool.
    pub fn in_flight_concurrency(&self) -> usize {
        if self.uses_local_gpu_pool() {
            self.local_gpu_concurrency.in_flight()
        } else {
            self.concurrency.in_flight()
        }
    }

    /// Reduces the active pool's adaptive ceiling by 2 (floored at 1) if still `>= observed_limit`.
    /// Returns `None` when `!has_usable_primary()` so free-tier exhaustion never steps down global concurrency.
    pub fn step_down_concurrency_from(&self, observed_limit: usize) -> Option<(usize, usize)> {
        if !self.has_usable_primary() {
            return None;
        }
        if self.uses_local_gpu_pool() {
            self.local_gpu_concurrency.step_down_from(observed_limit)
        } else {
            self.concurrency.step_down_from(observed_limit)
        }
    }

    /// Attempts adaptive concurrency backoff from `observed_limit` on the active pool.
    /// Returns [`ConcurrencyBackoff::AtMinimum`] when `!has_usable_primary()` so callers terminate
    /// cleanly instead of requeueing indefinitely or reducing the global limiter ceiling.
    pub fn backoff_concurrency_from(&self, observed_limit: usize) -> ConcurrencyBackoff {
        if !self.has_usable_primary() {
            return ConcurrencyBackoff::AtMinimum;
        }
        if self.uses_local_gpu_pool() {
            self.local_gpu_concurrency.backoff_from(observed_limit)
        } else {
            self.concurrency.backoff_from(observed_limit)
        }
    }

    /// Acquires a permit from this client's active pool (cancel-safe).
    pub async fn acquire_concurrency_permit(&self) -> LlmConcurrencyPermit {
        if self.uses_local_gpu_pool() {
            self.local_gpu_concurrency.acquire().await
        } else {
            self.concurrency.acquire().await
        }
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

    /// Replaces this client's remote limiter with a specific shared or isolated [`LlmConcurrencyLimiter`].
    pub fn with_concurrency_limiter(mut self, limiter: LlmConcurrencyLimiter) -> Self {
        self.concurrency = limiter;
        self.explicit_remote_limiter = true;
        self
    }

    /// Replaces this client's on-Mac loopback GPU priority limiter.
    pub fn with_local_gpu_limiter(mut self, limiter: LocalGpuPriorityLimiter) -> Self {
        self.local_gpu_concurrency = limiter;
        self.explicit_remote_limiter = false;
        self
    }

    /// Overrides this client to use an isolated concurrency limiter starting at `initial` (clamped to `>= 1`).
    pub fn with_initial_concurrency(mut self, initial: usize) -> Self {
        self.concurrency = LlmConcurrencyLimiter::new(initial);
        self.explicit_remote_limiter = true;
        self
    }

    pub fn base_url(&self) -> &str {
        if let Some(local) = self.active_local() {
            &local.base_url
        } else {
            &self.base_url
        }
    }

    pub fn model(&self) -> &str {
        if let Some(local) = self.active_local() {
            &local.model
        } else {
            &self.model
        }
    }

    pub fn external_base_url(&self) -> &str {
        &self.base_url
    }

    pub fn external_model(&self) -> &str {
        &self.model
    }

    /// Returns `true` when either a currently healthy local primary endpoint, a loopback
    /// cloud base URL, a non-empty cloud API key, or an enabled free LLM fallback is attached.
    pub fn is_usable(&self) -> bool {
        self.has_usable_primary() || self.active_free_llm().is_some()
    }

    fn endpoint(&self) -> String {
        chat_endpoint(&self.base_url)
    }

    pub async fn chat_text(&self, system: &str, user: &str) -> Result<String> {
        let messages = [ChatMessage::system(system), ChatMessage::user(user)];
        self.chat_messages(&messages).await
    }

    pub async fn chat_messages(&self, messages: &[ChatMessage]) -> Result<String> {
        let completion = self.chat_messages_raw(messages, 0.2, false).await?;
        if completion.cleaned.trim().is_empty() {
            return Err(CoreError::Llm(completion.empty_content_error()));
        }
        Ok(completion.cleaned)
    }

    /// Ensures this task holds a permit for `want_local_gpu` (releasing any permit from the
    /// opposite pool FIRST before `.await` so a task never holds two pool permits simultaneously).
    pub(super) async fn ensure_pool_permit(
        &self,
        want_local_gpu: bool,
        owned_guard: &mut Option<LlmConcurrencyPermit>,
    ) {
        let target_id = if want_local_gpu {
            self.local_gpu_concurrency.id()
        } else {
            self.concurrency.id()
        };
        if let Ok(slot) = HELD_LLM_PERMIT_SLOT.try_with(Arc::clone) {
            {
                let mut guard = slot.lock().unwrap_or_else(|p| p.into_inner());
                if guard.as_ref().and_then(LlmConcurrencyPermit::limiter_id) == Some(target_id) {
                    return;
                }
                let prev = guard.take();
                drop(guard);
                drop(prev);
            }
            let next = if want_local_gpu {
                self.local_gpu_concurrency.acquire().await
            } else {
                self.concurrency.acquire().await
            };
            *slot.lock().unwrap_or_else(|p| p.into_inner()) = Some(next);
            return;
        }
        if owned_guard
            .as_ref()
            .and_then(LlmConcurrencyPermit::limiter_id)
            == Some(target_id)
        {
            return;
        }
        drop(owned_guard.take());
        *owned_guard = Some(if want_local_gpu {
            self.local_gpu_concurrency.acquire().await
        } else {
            self.concurrency.acquire().await
        });
    }

    fn detach_stream_permit(owned_guard: &mut Option<LlmConcurrencyPermit>) -> Option<LlmConcurrencyPermit> {
        if let Some(p) = owned_guard.take() {
            return Some(p);
        }
        HELD_LLM_PERMIT_SLOT
            .try_with(|slot| slot.lock().unwrap_or_else(|p| p.into_inner()).take())
            .ok()
            .flatten()
    }

    fn release_all_permits(owned_guard: &mut Option<LlmConcurrencyPermit>) {
        drop(Self::detach_stream_permit(owned_guard));
    }

    fn maybe_record_degraded_notice(&self, primary_summary: Option<&str>, provider_id: &str) {
        if !self.report_total_failure || !self.has_configured_primary() {
            return;
        }
        let reason = primary_summary.unwrap_or("primary_unavailable");
        tracing::warn!(
            fallback_provider = %provider_id,
            error_summary = %reason,
            "primary LLM failed; degraded to free LLM fallback"
        );
        record_degraded_llm_notice(&format!(
            "主模型暂不可用（{reason}），已临时切换至免费 LLM 服务（{provider_id}）。请检查主模型配置或额度。"
        ));
    }

    async fn try_free_fallback_chat<F>(
        &self,
        messages: &[ChatMessage],
        temperature: f64,
        needs_json: bool,
        tried_local: bool,
        build_local_messages: F,
        mut last_primary_summary: Option<String>,
        owned_permit: &mut Option<LlmConcurrencyPermit>,
    ) -> Result<RawChatCompletion>
    where
        F: FnOnce(&str) -> Option<Vec<ChatMessage>>,
    {
        Self::release_all_permits(owned_permit);
        let Some(free) = self.active_free_llm() else {
            let summary = match last_primary_summary.as_deref() {
                Some(p) => format!("primary={p}; free_llm_disabled"),
                None => "free_llm_disabled".to_owned(),
            };
            if self.report_total_failure && last_primary_summary.is_some() {
                record_total_llm_failure(&summary);
            }
            return Err(CoreError::Llm(summary));
        };
        let req = to_free_chat_request(
            messages,
            needs_json,
            temperature,
            self.free_fallback_timeout(),
        );
        match free.chat(req).await {
            Ok(resp) => {
                self.maybe_record_degraded_notice(
                    last_primary_summary.as_deref(),
                    resp.provider_id.as_ref(),
                );
                Ok(RawChatCompletion {
                    model: format!("free:{}:{}", resp.provider_id, resp.model_id),
                    cleaned: strip_think_tags(&resp.content),
                    finish_reason: None,
                    has_reasoning: false,
                })
            }
            Err(free_err) => {
                if let Some(local) = self.local_primary.as_deref() {
                    if !tried_local {
                        let local_uses_gpu = is_loopback_url(&local.base_url);
                        self.ensure_pool_permit(local_uses_gpu, owned_permit).await;
                        let custom_msgs = build_local_messages(&local.model);
                        let local_msgs = custom_msgs.as_deref().unwrap_or(messages);
                        match send_chat_once(
                            &local.http,
                            &local.base_url,
                            &local.api_key,
                            &local.model,
                            "llm.chat.local.recover",
                            local_msgs,
                            temperature,
                        )
                        .await
                        {
                            Ok(completion) if !completion.cleaned.trim().is_empty() => {
                                local.health.mark_available();
                                tracing::info!(
                                    local_base_url = %local.base_url,
                                    local_model = %local.model,
                                    "free LLM fallback failed; local primary recovered immediately"
                                );
                                return Ok(completion);
                            }
                            Ok(completion) => {
                                let err_summary = completion.empty_content_error_code();
                                local.health.mark_unavailable(err_summary);
                                if last_primary_summary.is_none() {
                                    last_primary_summary = Some(err_summary.to_owned());
                                }
                            }
                            Err(err) => {
                                let err_summary = summarize_llm_error_sanitized(&err);
                                local.health.mark_unavailable(&err_summary);
                                if last_primary_summary.is_none() {
                                    last_primary_summary = Some(err_summary);
                                }
                            }
                        }
                    } else {
                        // Both local primary and free fallback failed on this call: do not keep
                        // local primary locked out for the probe interval so the next retry (e.g.
                        // after concurrency backoff) immediately returns to the user's primary LLM.
                        local.health.mark_available();
                    }
                }
                let free_summary = summarize_free_llm_error(&free_err);
                let combined = match last_primary_summary.as_deref() {
                    Some(p) => format!("primary={p}; {free_summary}"),
                    None => free_summary,
                };
                if self.report_total_failure {
                    record_total_llm_failure(&combined);
                }
                Err(CoreError::Llm(combined))
            }
        }
    }

    /// Invokes chat completions with messages dynamically built for the active model ID.
    /// Execution order: healthy local primary -> configured/loopback cloud primary -> free LLM.
    pub async fn chat_messages_for_model<F>(&self, build_messages: F) -> Result<String>
    where
        F: Fn(&str) -> Vec<ChatMessage>,
    {
        let mut _permit = None;
        let mut last_primary_summary: Option<String> = None;
        let mut tried_local = false;

        if let Some(local) = self.active_local() {
            tried_local = true;
            let local_uses_gpu = is_loopback_url(&local.base_url);
            self.ensure_pool_permit(local_uses_gpu, &mut _permit).await;
            let local_messages = build_messages(&local.model);
            match send_chat_once(
                &local.http,
                &local.base_url,
                &local.api_key,
                &local.model,
                "llm.chat.local",
                &local_messages,
                0.2,
            )
            .await
            {
                Ok(completion) if !completion.cleaned.trim().is_empty() => {
                    return Ok(completion.cleaned);
                }
                Ok(completion) => {
                    let err_summary = completion.empty_content_error_code();
                    local.health.mark_unavailable(err_summary);
                    tracing::warn!(
                        local_base_url = %local.base_url,
                        local_model = %local.model,
                        fallback_model = %self.model,
                        error_summary = err_summary,
                        "local LLM returned empty content; falling back"
                    );
                    last_primary_summary = Some(err_summary.to_owned());
                }
                Err(err) => {
                    let err_summary = summarize_llm_error_sanitized(&err);
                    local.health.mark_unavailable(&err_summary);
                    tracing::warn!(
                        local_base_url = %local.base_url,
                        local_model = %local.model,
                        fallback_model = %self.model,
                        error_summary = %err_summary,
                        "local LLM request failed; falling back"
                    );
                    last_primary_summary = Some(err_summary);
                }
            }
        }

        if self.has_usable_cloud_primary() || self.free_llm.is_none() {
            let cloud_uses_local =
                !self.explicit_remote_limiter && is_loopback_url(&self.base_url);
            self.ensure_pool_permit(cloud_uses_local, &mut _permit).await;
            let external_messages = build_messages(&self.model);
            match self
                .send_external_chat_with_retries(&external_messages, 0.2)
                .await
            {
                Ok(completion) if !completion.cleaned.trim().is_empty() => {
                    return Ok(completion.cleaned);
                }
                Ok(completion) => {
                    let err_summary = completion.empty_content_error_code();
                    if self.active_free_llm().is_none() {
                        return Err(CoreError::Llm(completion.empty_content_error()));
                    }
                    last_primary_summary = Some(err_summary.to_owned());
                }
                Err(err) => {
                    if self.active_free_llm().is_none() {
                        return Err(err);
                    }
                    last_primary_summary = Some(summarize_llm_error_sanitized(&err));
                }
            }
        }

        let fallback_messages = build_messages(&self.model);
        let completion = self
            .try_free_fallback_chat(
                &fallback_messages,
                0.2,
                false,
                tried_local,
                |local_model| Some(build_messages(local_model)),
                last_primary_summary,
                &mut _permit,
            )
            .await?;
        if completion.cleaned.trim().is_empty() {
            return Err(CoreError::Llm(completion.empty_content_error()));
        }
        Ok(completion.cleaned)
    }

    async fn chat_messages_raw(
        &self,
        messages: &[ChatMessage],
        temperature: f64,
        needs_json: bool,
    ) -> Result<RawChatCompletion> {
        let mut _permit = None;
        let mut last_primary_summary: Option<String> = None;
        let mut tried_local = false;

        if let Some(local) = self.active_local() {
            tried_local = true;
            let local_uses_gpu = is_loopback_url(&local.base_url);
            self.ensure_pool_permit(local_uses_gpu, &mut _permit).await;
            match send_chat_once(
                &local.http,
                &local.base_url,
                &local.api_key,
                &local.model,
                "llm.chat.local",
                messages,
                temperature,
            )
            .await
            {
                Ok(completion) if !completion.cleaned.trim().is_empty() => {
                    return Ok(completion);
                }
                Ok(completion) => {
                    let err_summary = completion.empty_content_error_code();
                    local.health.mark_unavailable(err_summary);
                    tracing::warn!(
                        local_base_url = %local.base_url,
                        local_model = %local.model,
                        fallback_model = %self.model,
                        error_summary = err_summary,
                        "local LLM returned empty content; falling back"
                    );
                    last_primary_summary = Some(err_summary.to_owned());
                }
                Err(err) => {
                    let err_summary = summarize_llm_error_sanitized(&err);
                    local.health.mark_unavailable(&err_summary);
                    tracing::warn!(
                        local_base_url = %local.base_url,
                        local_model = %local.model,
                        fallback_model = %self.model,
                        error_summary = %err_summary,
                        "local LLM request failed; falling back"
                    );
                    last_primary_summary = Some(err_summary);
                }
            }
        }

        if self.has_usable_cloud_primary() || self.free_llm.is_none() {
            let cloud_uses_local =
                !self.explicit_remote_limiter && is_loopback_url(&self.base_url);
            self.ensure_pool_permit(cloud_uses_local, &mut _permit).await;
            match self
                .send_external_chat_with_retries(messages, temperature)
                .await
            {
                Ok(completion) if !completion.cleaned.trim().is_empty() => {
                    return Ok(completion);
                }
                Ok(completion) => {
                    if self.active_free_llm().is_none() {
                        return Ok(completion);
                    }
                    last_primary_summary = Some(completion.empty_content_error_code().to_owned());
                }
                Err(err) => {
                    if self.active_free_llm().is_none() {
                        return Err(err);
                    }
                    last_primary_summary = Some(summarize_llm_error_sanitized(&err));
                }
            }
        }

        self.try_free_fallback_chat(
            messages,
            temperature,
            needs_json,
            tried_local,
            |_| None,
            last_primary_summary,
            &mut _permit,
        )
        .await
    }

    async fn send_external_chat_with_retries(
        &self,
        messages: &[ChatMessage],
        temperature: f64,
    ) -> Result<RawChatCompletion> {
        let body = json!({
            "model": self.model,
            "messages": messages,
            "temperature": temperature,
            "stream": false,
        });
        let body_json = serde_json::to_string(&body)?;
        let endpoint = self.endpoint();
        let req_id = llm_log::next_request_id();

        let res: Result<RawChatCompletion> = async {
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
                                        && let Some(&wait_ms) =
                                            TRANSPORT_RETRY_BACKOFFS_MS.get(attempt)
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
                                    if let Some(&wait_ms) =
                                        TRANSPORT_RETRY_BACKOFFS_MS.get(attempt)
                                    {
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
                return Err(last_err.unwrap_or_else(|| {
                    CoreError::Llm("LLM request failed after retries".to_owned())
                }));
            };
            parse_chat_completion_response(status, &raw_text, &self.model)
        }
        .await;
        if self.report_total_failure
            && self.active_free_llm().is_none()
            && let Err(ref err) = res
        {
            record_total_llm_failure(&err.to_string());
        }
        res
    }

    /// Invokes `/chat/completions` and deserializes a JSON payload, transparently stripping
    /// `<think>...</think>` blocks, prose/reasoning noise, and markdown code fences.
    /// Retries once with a compact JSON-only repair prompt if the first response fails to parse
    /// or was truncated (`finish_reason == "length"`).
    pub async fn chat_json<T: DeserializeOwned>(&self, system: &str, user: &str) -> Result<T> {
        self.chat_json_with_trace(system, user)
            .await
            .map(|(v, _)| v)
    }

    /// Same as [`Self::chat_json`], returning the winning attempt's model name, cleaned raw
    /// output, and whether a repair retry was required.
    pub async fn chat_json_with_trace<T: DeserializeOwned>(
        &self,
        system: &str,
        user: &str,
    ) -> Result<(T, LlmJsonTrace)> {
        let initial_messages = [ChatMessage::system(system), ChatMessage::user(user)];
        let first = self.chat_messages_raw(&initial_messages, 0.2, true).await?;

        let first_err = match try_deserialize_json_response::<T>(&first) {
            Ok(value) => {
                let trace = LlmJsonTrace {
                    model: first.model,
                    raw_output: first.cleaned,
                    retried: false,
                };
                return Ok((value, trace));
            }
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
                ChatMessage::assistant(truncate_chars(&first.cleaned, 1200)),
                ChatMessage::user(format!(
                    "上一次响应无法解析为目标 JSON Schema（{}）。请直接输出唯一一个合法的纯 JSON 对象，不要包含思考过程、额外解释或 Markdown 代码围栏。",
                    truncate_chars(&first_err, 240)
                )),
            ]
        };

        let second = self.chat_messages_raw(&retry_messages, 0.0, true).await?;
        let value = try_deserialize_json_response::<T>(&second).map_err(CoreError::Llm)?;
        let trace = LlmJsonTrace {
            model: second.model,
            raw_output: second.cleaned,
            retried: true,
        };
        Ok((value, trace))
    }

    /// Streams assistant text chunks via SSE over a bounded Tokio channel.
    /// Waits for the first non-empty content delta from any configured primary before committing,
    /// seamlessly failing over to the next tier (down to `FreeLlmClient::chat_stream`) on pre-first-chunk errors.
    pub async fn chat_stream(
        &self,
        system: &str,
        user: &str,
    ) -> Result<mpsc::Receiver<Result<String>>> {
        let mut owned_permit = None;
        let messages = [ChatMessage::system(system), ChatMessage::user(user)];
        let mut last_primary_summary: Option<String> = None;
        let mut tried_local = false;

        if let Some(local) = self.active_local() {
            tried_local = true;
            let local_uses_gpu = is_loopback_url(&local.base_url);
            self.ensure_pool_permit(local_uses_gpu, &mut owned_permit)
                .await;
            match open_primed_stream_rx(
                &local.http,
                &local.base_url,
                &local.api_key,
                &local.model,
                "llm.stream.local",
                &messages,
                &mut owned_permit,
            )
            .await
            {
                Ok(rx) => return Ok(rx),
                Err(err) => {
                    let err_summary = summarize_llm_error_sanitized(&err);
                    local.health.mark_unavailable(&err_summary);
                    tracing::warn!(
                        local_base_url = %local.base_url,
                        local_model = %local.model,
                        fallback_model = %self.model,
                        error_summary = %err_summary,
                        "local LLM stream failed before first chunk; falling back"
                    );
                    last_primary_summary = Some(err_summary);
                }
            }
        }

        if self.has_usable_cloud_primary() || self.free_llm.is_none() {
            let cloud_uses_local =
                !self.explicit_remote_limiter && is_loopback_url(&self.base_url);
            self.ensure_pool_permit(cloud_uses_local, &mut owned_permit)
                .await;
            match open_primed_stream_rx(
                &self.http,
                &self.base_url,
                &self.api_key,
                &self.model,
                "llm.stream",
                &messages,
                &mut owned_permit,
            )
            .await
            {
                Ok(rx) => return Ok(rx),
                Err(err) => {
                    if self.active_free_llm().is_none() {
                        if self.report_total_failure {
                            record_total_llm_failure(&err.to_string());
                        }
                        return Err(err);
                    }
                    last_primary_summary = Some(summarize_llm_error_sanitized(&err));
                }
            }
        }

        Self::release_all_permits(&mut owned_permit);
        let Some(free) = self.active_free_llm() else {
            let summary = match last_primary_summary.as_deref() {
                Some(p) => format!("primary={p}; free_llm_disabled"),
                None => "free_llm_disabled".to_owned(),
            };
            if self.report_total_failure && last_primary_summary.is_some() {
                record_total_llm_failure(&summary);
            }
            return Err(CoreError::Llm(summary));
        };

        let req = to_free_chat_request(&messages, false, 0.3, self.free_fallback_timeout());
        let free_stream = match free.chat_stream(req).await {
            Ok(s) => s,
            Err(free_err) => {
                if let Some(local) = self.local_primary.as_deref() {
                    if !tried_local {
                        let local_uses_gpu = is_loopback_url(&local.base_url);
                        self.ensure_pool_permit(local_uses_gpu, &mut owned_permit)
                            .await;
                        match open_primed_stream_rx(
                            &local.http,
                            &local.base_url,
                            &local.api_key,
                            &local.model,
                            "llm.stream.local.recover",
                            &messages,
                            &mut owned_permit,
                        )
                        .await
                        {
                            Ok(rx) => {
                                local.health.mark_available();
                                tracing::info!(
                                    local_base_url = %local.base_url,
                                    local_model = %local.model,
                                    "free LLM stream fallback failed; local primary recovered immediately"
                                );
                                return Ok(rx);
                            }
                            Err(err) => {
                                let err_summary = summarize_llm_error_sanitized(&err);
                                local.health.mark_unavailable(&err_summary);
                                if last_primary_summary.is_none() {
                                    last_primary_summary = Some(err_summary);
                                }
                            }
                        }
                    } else {
                        local.health.mark_available();
                    }
                }
                let free_summary = summarize_free_llm_error(&free_err);
                let combined = match last_primary_summary.as_deref() {
                    Some(p) => format!("primary={p}; {free_summary}"),
                    None => free_summary,
                };
                if self.report_total_failure {
                    record_total_llm_failure(&combined);
                }
                return Err(CoreError::Llm(combined));
            }
        };

        self.maybe_record_degraded_notice(
            last_primary_summary.as_deref(),
            free_stream.provider_id.as_ref(),
        );
        let local_health_on_stream_err = self.local_primary.as_ref().map(|l| l.health.clone());
        let (tx, rx) = mpsc::channel(64);
        let mut chunks = free_stream.chunks;
        tokio::spawn(async move {
            while let Some(item) = chunks.next().await {
                match item {
                    Ok(text) => {
                        if text.is_empty() {
                            continue;
                        }
                        if tx.send(Ok(text)).await.is_err() {
                            return;
                        }
                    }
                    Err(err) => {
                        if let Some(health) = local_health_on_stream_err.as_ref() {
                            health.mark_available();
                        }
                        let summary = summarize_free_llm_error(&err);
                        let _ = tx.send(Err(CoreError::Llm(summary))).await;
                        return;
                    }
                }
            }
        });
        Ok(rx)
    }
}

enum SseLine {
    Ignore,
    Done,
    Text(String),
}

fn parse_sse_line(raw_line: &str) -> SseLine {
    let line = raw_line.trim();
    if line.is_empty() || line.starts_with(':') {
        return SseLine::Ignore;
    }
    let Some(data) = line.strip_prefix("data:") else {
        return SseLine::Ignore;
    };
    let data = data.trim();
    if data == "[DONE]" {
        return SseLine::Done;
    }
    let Ok(chunk) = serde_json::from_str::<ChatStreamChunk>(data) else {
        return SseLine::Ignore;
    };
    let mut out = String::new();
    for choice in chunk.choices {
        if let Some(delta_text) = choice.delta.content
            && !delta_text.is_empty()
        {
            out.push_str(&delta_text);
        }
    }
    if out.is_empty() {
        SseLine::Ignore
    } else {
        SseLine::Text(out)
    }
}

async fn open_primed_stream_rx(
    http: &reqwest::Client,
    base_url: &str,
    api_key: &str,
    model: &str,
    kind: &'static str,
    messages: &[ChatMessage],
    owned_permit: &mut Option<LlmConcurrencyPermit>,
) -> Result<mpsc::Receiver<Result<String>>> {
    let (resp, req_id, started, kind) =
        open_stream_request(http, base_url, api_key, model, kind, messages).await?;
    let mut stream = resp.bytes_stream();
    let mut buf = String::new();
    let mut first_chunk: Option<String> = None;
    let mut stream_done = false;

    'prime: while let Some(chunk_res) = stream.next().await {
        match chunk_res {
            Ok(bytes) => {
                buf.push_str(&String::from_utf8_lossy(&bytes));
                while let Some(newline_pos) = buf.find('\n') {
                    let line = buf[..newline_pos].to_owned();
                    buf.drain(..=newline_pos);
                    match parse_sse_line(&line) {
                        SseLine::Ignore => {}
                        SseLine::Done => {
                            stream_done = true;
                            break 'prime;
                        }
                        SseLine::Text(delta_text) => {
                            first_chunk = Some(delta_text);
                            break 'prime;
                        }
                    }
                }
            }
            Err(e) => {
                let core_err = CoreError::Http(e);
                llm_log::log_error(
                    req_id,
                    kind,
                    1,
                    started.elapsed().as_millis(),
                    &core_err.to_string(),
                );
                return Err(core_err);
            }
        }
    }

    if first_chunk.is_none() && !stream_done && !buf.is_empty() {
        if let SseLine::Text(delta_text) = parse_sse_line(&buf) {
            first_chunk = Some(delta_text);
        }
        buf.clear();
        stream_done = true;
    }

    let Some(first) = first_chunk else {
        llm_log::log_stream_done(req_id, kind, started.elapsed().as_millis(), "");
        return Err(CoreError::Llm(
            "chat completion returned empty content".to_owned(),
        ));
    };

    let permit = LlmClient::detach_stream_permit(owned_permit);
    let (tx, rx) = mpsc::channel(64);
    let mut assembled = String::new();
    if cfg!(debug_assertions) {
        assembled.push_str(&first);
    }
    let _ = tx.try_send(Ok(first));

    if stream_done {
        llm_log::log_stream_done(req_id, kind, started.elapsed().as_millis(), &assembled);
        return Ok(rx);
    }

    tokio::spawn(async move {
        let _permit = permit;
        loop {
            while let Some(newline_pos) = buf.find('\n') {
                let line = buf[..newline_pos].to_owned();
                buf.drain(..=newline_pos);
                match parse_sse_line(&line) {
                    SseLine::Ignore => {}
                    SseLine::Done => {
                        llm_log::log_stream_done(
                            req_id,
                            kind,
                            started.elapsed().as_millis(),
                            &assembled,
                        );
                        return;
                    }
                    SseLine::Text(delta_text) => {
                        if cfg!(debug_assertions) {
                            assembled.push_str(&delta_text);
                        }
                        if tx.send(Ok(delta_text)).await.is_err() {
                            llm_log::log_stream_done(
                                req_id,
                                kind,
                                started.elapsed().as_millis(),
                                &assembled,
                            );
                            return;
                        }
                    }
                }
            }

            match stream.next().await {
                Some(Ok(bytes)) => {
                    buf.push_str(&String::from_utf8_lossy(&bytes));
                }
                Some(Err(e)) => {
                    let core_err = CoreError::Http(e);
                    llm_log::log_error(
                        req_id,
                        kind,
                        1,
                        started.elapsed().as_millis(),
                        &core_err.to_string(),
                    );
                    let _ = tx.send(Err(core_err)).await;
                    return;
                }
                None => {
                    if !buf.is_empty()
                        && let SseLine::Text(delta_text) = parse_sse_line(&buf)
                    {
                        if cfg!(debug_assertions) {
                            assembled.push_str(&delta_text);
                        }
                        let _ = tx.send(Ok(delta_text)).await;
                    }
                    llm_log::log_stream_done(
                        req_id,
                        kind,
                        started.elapsed().as_millis(),
                        &assembled,
                    );
                    return;
                }
            }
        }
    });

    Ok(rx)
}

fn to_free_chat_request(
    messages: &[ChatMessage],
    needs_json: bool,
    temperature: f64,
    timeout: Duration,
) -> free_llm::ChatRequest {
    let estimated_input_chars = messages.iter().map(|m| m.content.chars().count()).sum();
    let free_messages = messages
        .iter()
        .map(|m| {
            let role = match m.role.as_str() {
                "system" => free_llm::ChatRole::System,
                "assistant" => free_llm::ChatRole::Assistant,
                "tool" => free_llm::ChatRole::Tool,
                _ => free_llm::ChatRole::User,
            };
            free_llm::ChatMessage {
                role,
                content: m.content.clone(),
            }
        })
        .collect();
    free_llm::ChatRequest {
        messages: free_messages,
        profile: free_llm::LlmTaskProfile::LongGeneral {
            needs_json,
            estimated_input_chars,
            // Hardcoded privacy boundary: core general inference never hits unvetted discovered endpoints.
            allow_unvetted_discovered: false,
        },
        max_tokens: None,
        temperature: Some(temperature as f32),
        tools: None,
        timeout: Some(timeout),
        cancel: None,
    }
}

fn summarize_llm_error_sanitized(err: &CoreError) -> String {
    match err {
        CoreError::Llm(msg) => {
            if let Some(rest) = msg.strip_prefix("HTTP ") {
                let code: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
                if code.len() == 3 {
                    return format!("HTTP {code}");
                }
            }
            if msg.contains("invalid chat completion JSON") {
                "invalid_json_response".to_owned()
            } else if msg.contains("zero choices") {
                "empty_choices".to_owned()
            } else if msg.contains("truncated before final output") {
                "truncated_output".to_owned()
            } else if msg.contains("reasoning without final content") {
                "reasoning_only_empty_content".to_owned()
            } else if msg.contains("empty content") {
                "empty_content".to_owned()
            } else {
                "llm_error".to_owned()
            }
        }
        CoreError::Http(http_err) => {
            if let Some(status) = http_err.status() {
                format!("HTTP {}", status.as_u16())
            } else if http_err.is_timeout() {
                "http_timeout".to_owned()
            } else if http_err.is_connect() {
                "http_connect_error".to_owned()
            } else if http_err.is_body() {
                "http_body_error".to_owned()
            } else {
                "http_request_error".to_owned()
            }
        }
        CoreError::Json(_) => "json_error".to_owned(),
        _ => "internal_error".to_owned(),
    }
}

fn summarize_free_llm_error(err: &free_llm::FreeLlmError) -> String {
    match err {
        free_llm::FreeLlmError::Disabled => "free_llm_disabled".to_owned(),
        free_llm::FreeLlmError::Cancelled => "free_llm_cancelled".to_owned(),
        free_llm::FreeLlmError::InvalidInput(reason) => {
            format!("free_llm_invalid_input: {reason}")
        }
        free_llm::FreeLlmError::DiscoveryFailed(reason) => {
            format!("free_llm_discovery_failed: {reason}")
        }
        free_llm::FreeLlmError::AllProvidersExhausted {
            earliest_retry_after,
            attempts,
        } => {
            format!(
                "free_llm_exhausted (attempts={}, retry_after={earliest_retry_after:?})",
                attempts.len()
            )
        }
        free_llm::FreeLlmError::StreamInterrupted {
            provider_id,
            reason,
        } => format!("free_llm_stream_interrupted ({provider_id}: {reason})"),
    }
}

fn chat_endpoint(base_url: &str) -> String {
    if base_url.ends_with("/chat/completions") {
        base_url.to_owned()
    } else {
        format!("{base_url}/chat/completions")
    }
}

async fn send_chat_once(
    http: &reqwest::Client,
    base_url: &str,
    api_key: &str,
    model: &str,
    kind: &str,
    messages: &[ChatMessage],
    temperature: f64,
) -> Result<RawChatCompletion> {
    let body = json!({
        "model": model,
        "messages": messages,
        "temperature": temperature,
        "stream": false,
    });
    let body_json = serde_json::to_string(&body)?;
    let endpoint = chat_endpoint(base_url);
    let req_id = llm_log::next_request_id();
    llm_log::log_request(req_id, kind, 1, 1, &endpoint, model, &body_json);
    let started = Instant::now();
    let mut req = http
        .post(&endpoint)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body_json);
    if !api_key.trim().is_empty() {
        req = req.bearer_auth(api_key.trim());
    }
    let resp = match req.send().await {
        Ok(resp) => resp,
        Err(err) => {
            let core_err = CoreError::Http(err);
            llm_log::log_error(
                req_id,
                kind,
                1,
                started.elapsed().as_millis(),
                &core_err.to_string(),
            );
            return Err(core_err);
        }
    };
    let status = resp.status();
    let raw_text = match resp.text().await {
        Ok(text) => text,
        Err(err) => {
            let core_err = CoreError::Http(err);
            llm_log::log_error(
                req_id,
                kind,
                1,
                started.elapsed().as_millis(),
                &core_err.to_string(),
            );
            return Err(core_err);
        }
    };
    llm_log::log_response(
        req_id,
        kind,
        1,
        status.as_u16(),
        started.elapsed().as_millis(),
        &raw_text,
    );
    parse_chat_completion_response(status, &raw_text, model)
}

fn parse_chat_completion_response(
    status: reqwest::StatusCode,
    raw_text: &str,
    model: &str,
) -> Result<RawChatCompletion> {
    if !status.is_success() {
        return Err(CoreError::Llm(format!(
            "HTTP {}: {}",
            status.as_u16(),
            truncate_chars(raw_text, 400)
        )));
    }
    let parsed: ChatCompletionResponse = serde_json::from_str(raw_text).map_err(|e| {
        CoreError::Llm(format!(
            "invalid chat completion JSON: {e}; body={}",
            truncate_chars(raw_text, 300)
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
        model: model.to_owned(),
        cleaned,
        finish_reason: choice.finish_reason,
        has_reasoning,
    })
}

async fn open_stream_request(
    http: &reqwest::Client,
    base_url: &str,
    api_key: &str,
    model: &str,
    kind: &'static str,
    messages: &[ChatMessage],
) -> Result<(reqwest::Response, u64, Instant, &'static str)> {
    let body = json!({
        "model": model,
        "messages": messages,
        "temperature": 0.3,
        "stream": true,
    });
    let body_json = serde_json::to_string(&body)?;
    let endpoint = chat_endpoint(base_url);
    let req_id = llm_log::next_request_id();
    llm_log::log_request(req_id, kind, 1, 1, &endpoint, model, &body_json);
    let started = Instant::now();

    let mut req = http
        .post(&endpoint)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body_json);
    if !api_key.trim().is_empty() {
        req = req.bearer_auth(api_key.trim());
    }

    let resp = match req.send().await {
        Ok(resp) => resp,
        Err(err) => {
            let core_err = CoreError::Http(err);
            llm_log::log_error(
                req_id,
                kind,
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
            kind,
            1,
            status.as_u16(),
            started.elapsed().as_millis(),
            &err_body,
        );
        return Err(CoreError::Llm(format!(
            "HTTP {}: {}",
            status.as_u16(),
            truncate_chars(&err_body, 400)
        )));
    }
    llm_log::log_stream_headers(
        req_id,
        kind,
        status.as_u16(),
        started.elapsed().as_millis(),
    );
    Ok((resp, req_id, started, kind))
}

/// Trace metadata captured from the winning attempt of [`LlmClient::chat_json_with_trace`].
#[derive(Debug, Clone)]
pub struct LlmJsonTrace {
    pub model: String,
    pub raw_output: String,
    pub retried: bool,
}

#[derive(Debug)]
pub(super) struct RawChatCompletion {
    pub model: String,
    pub(super) cleaned: String,
    pub(super) finish_reason: Option<String>,
    has_reasoning: bool,
}

impl RawChatCompletion {
    fn empty_content_error_code(&self) -> &'static str {
        if self.finish_reason.as_deref() == Some("length") {
            "truncated_output"
        } else if self.has_reasoning {
            "reasoning_only_empty_content"
        } else {
            "empty_content"
        }
    }

    pub(super) fn empty_content_error(&self) -> String {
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
