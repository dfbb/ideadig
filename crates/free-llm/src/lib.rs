//! In-process free LLM routing module with zero-registration providers.

pub mod discovery;
pub mod net;
pub mod ports;
pub mod providers;
pub mod sanitize;
pub mod state;
pub mod types;

pub use discovery::{
    DISCOVERED_BASE_WEIGHT_CAP, DISCOVERY_INDEX_URL, DISCOVERY_TTL_MS, DiscoveryCandidate,
    MAX_DISCOVERED_ENDPOINTS, SYNTHETIC_PROBE_MAX_TOKENS, SYNTHETIC_PROBE_PROMPT,
    discovered_base_weight, normalize_candidate_base_url, parse_discovered_models,
    parse_readme_candidates, select_top_discovered,
};
pub use net::{PublicIpOnlyResolver, PublicOnlyDns, ReqwestTransport, is_public_ip};
pub use ports::{
    BoxFuture, Clock, DiscoveryLoadResult, DiscoveryStore, HealthLoadResult, HealthStore,
    HttpError, HttpMethod, HttpRequest, HttpResponse, HttpTransport, InMemoryDiscoveryStore,
    InMemoryHealthStore, RngSource, SharedClock, SharedDiscoveryStore, SharedHealthStore,
    SharedRng, SharedTransport, SystemClock, SystemRng,
};
pub use state::{JsonFileDiscoveryStore, JsonFileHealthStore};
pub use types::{
    AgentRoute, AttemptTrace, CachedTempToken, ChatMessage, ChatRequest, ChatResponse, ChatRole,
    DiscoveredEndpoint, DiscoveryReport, FailureCategory, FreeLlmConfig, FreeLlmError,
    FreeLlmHealthSnapshot, FreeLlmStream, LlmTaskProfile, PersistedDiscovery, PersistedHealth,
    PersistedMetrics, ProviderHealthSnapshot, ProviderId,
};

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use futures_util::stream::{self, StreamExt};
use serde_json::json;
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;

use crate::discovery::{
    DISCOVERY_FAILURE_BACKOFF_MS, DISCOVERY_INDEX_TIMEOUT, DISCOVERY_MODELS_TIMEOUT,
    DISCOVERY_PROBE_TIMEOUT, parse_discovered_models as parse_disc_models,
    parse_readme_candidates as parse_disc_readme, select_top_discovered as keep_top_discovered,
};
use crate::providers::{
    AI_HORDE_MAX_TOKENS, BuiltinProviderSpec, FLOPMESH_KEY_SAFETY_MARGIN_MS,
    GREXLABS_MODELS_TTL_MS, ProviderTier, builtin_providers, is_flopmesh_same_origin,
    is_pollinations_free_limit, is_tool_protocol_rejection, model_key, parse_ai_horde_models,
    parse_flopmesh_token, parse_grexlabs_free_models, parse_retry_after, spec_supports_profile,
    static_provider_id,
};
use crate::sanitize::{ThinkStreamFilter, extract_chat_content, parse_sse_delta, strip_think_tags};
use crate::state::{
    IntervalRateLimiter, MAX_HEALTH_ENTRIES, RpmRateLimiter, dynamic_weight,
    largest_remainder_tenths, prune_lru, record_failure, record_success,
};

/// Builder for `FreeLlmClient` supporting injected adapters for deterministic testing.
#[derive(Default)]
pub struct FreeLlmClientBuilder {
    config: FreeLlmConfig,
    transport: Option<SharedTransport>,
    discovery_transport: Option<SharedTransport>,
    clock: Option<SharedClock>,
    rng: Option<SharedRng>,
    health_store: Option<SharedHealthStore>,
    discovery_store: Option<SharedDiscoveryStore>,
}

impl FreeLlmClientBuilder {
    pub fn config(mut self, config: FreeLlmConfig) -> Self {
        self.config = config;
        self
    }

    pub fn transport(mut self, transport: SharedTransport) -> Self {
        self.transport = Some(transport);
        self
    }

    /// Injects the isolated HTTP transport used for index fetches, probes, and discovered endpoints.
    pub fn discovery_transport(mut self, transport: SharedTransport) -> Self {
        self.discovery_transport = Some(transport);
        self
    }

    pub fn clock(mut self, clock: SharedClock) -> Self {
        self.clock = Some(clock);
        self
    }

    pub fn rng(mut self, rng: SharedRng) -> Self {
        self.rng = Some(rng);
        self
    }

    pub fn health_store(mut self, store: SharedHealthStore) -> Self {
        self.health_store = Some(store);
        self
    }

    pub fn discovery_store(mut self, store: SharedDiscoveryStore) -> Self {
        self.discovery_store = Some(store);
        self
    }

    pub fn build(self) -> Result<FreeLlmClient, FreeLlmError> {
        let transport = match self.transport {
            Some(t) => t,
            None => Arc::new(
                ReqwestTransport::new()
                    .map_err(|_| FreeLlmError::InvalidInput("failed to build transport"))?,
            ),
        };
        let discovery_transport = self
            .discovery_transport
            .unwrap_or_else(|| Arc::clone(&transport));
        let clock = self.clock.unwrap_or_else(|| Arc::new(SystemClock));
        let rng = self.rng.unwrap_or_else(|| Arc::new(SystemRng));
        let health_store = self
            .health_store
            .unwrap_or_else(|| match &self.config.cache_dir {
                Some(dir) => Arc::new(JsonFileHealthStore::new(dir.join("free-llm-health.json"))),
                None => Arc::new(InMemoryHealthStore),
            });
        let discovery_store =
            self.discovery_store
                .unwrap_or_else(|| match &self.config.cache_dir {
                    Some(dir) => Arc::new(JsonFileDiscoveryStore::new(
                        dir.join("free-llm-discovered.json"),
                    )),
                    None => Arc::new(InMemoryDiscoveryStore),
                });
        let max_conc = self.config.max_long_concurrency.max(1);
        let pollinations_interval = self.config.pollinations_min_interval;
        let flopmesh_rpm = self.config.flopmesh_rpm;

        Ok(FreeLlmClient {
            inner: Arc::new(ClientInner {
                config: RwLock::new(self.config),
                transport,
                discovery_transport,
                clock,
                rng,
                health_store,
                discovery_store,
                long_semaphore: RwLock::new(Arc::new(Semaphore::new(max_conc))),
                loaded: AtomicBool::new(false),
                persist_allowed: AtomicBool::new(false),
                load_lock: tokio::sync::Mutex::new(()),
                discovered_loaded: AtomicBool::new(false),
                discovered_persist_allowed: AtomicBool::new(false),
                discovered_load_lock: tokio::sync::Mutex::new(()),
                discovery_run_lock: tokio::sync::Mutex::new(()),
                discovery_started: AtomicBool::new(false),
                discovery_next_retry_ms: AtomicU64::new(0),
                discovery_wake: Arc::new(Notify::new()),
                discovery_cancel: CancellationToken::new(),
                state: Mutex::new(RuntimeState {
                    health: PersistedHealth::default(),
                    discovered: PersistedDiscovery::default(),
                    pollinations_limiter: IntervalRateLimiter::new(pollinations_interval),
                    flopmesh_limiter: RpmRateLimiter::new(flopmesh_rpm),
                    model_caches: HashMap::new(),
                }),
            }),
        })
    }
}

#[derive(Clone)]
struct RouteTarget {
    id: ProviderId,
    tier_rank: u8,
    is_discovered: bool,
    chat_url: String,
    models_url: Option<String>,
    key_url: Option<String>,
    default_models: Vec<String>,
    base_weight: f64,
    short_timeout: Duration,
    requires_temp_key: bool,
    ai_horde_mode: bool,
    pollinations_mode: bool,
}

impl RouteTarget {
    fn from_builtin(spec: &'static BuiltinProviderSpec) -> Self {
        let tier_rank = match spec.tier {
            ProviderTier::Mainstream => 0,
            ProviderTier::Fallback => 1,
        };
        Self {
            id: static_provider_id(spec.id),
            tier_rank,
            is_discovered: false,
            chat_url: spec.chat_url.to_string(),
            models_url: spec.models_url.map(ToOwned::to_owned),
            key_url: spec.key_url.map(ToOwned::to_owned),
            default_models: spec
                .default_models
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
            base_weight: spec.base_weight,
            short_timeout: spec.short_timeout,
            requires_temp_key: spec.requires_temp_key,
            ai_horde_mode: spec.ai_horde_mode,
            pollinations_mode: spec.pollinations_mode,
        }
    }

    fn from_discovered(ep: &DiscoveredEndpoint) -> Self {
        Self {
            id: ep.id.clone(),
            tier_rank: 2,
            is_discovered: true,
            chat_url: ep.chat_url.clone(),
            models_url: Some(ep.models_url.clone()),
            key_url: None,
            default_models: ep.models.clone(),
            base_weight: ep.base_weight.clamp(0.05, DISCOVERED_BASE_WEIGHT_CAP),
            short_timeout: DISCOVERY_PROBE_TIMEOUT,
            requires_temp_key: false,
            ai_horde_mode: false,
            pollinations_mode: false,
        }
    }
}

struct CachedModelList {
    models: Vec<String>,
    fetched_at_ms: u64,
}

struct RuntimeState {
    health: PersistedHealth,
    discovered: PersistedDiscovery,
    pollinations_limiter: IntervalRateLimiter,
    flopmesh_limiter: RpmRateLimiter,
    model_caches: HashMap<String, CachedModelList>,
}

struct ClientInner {
    config: RwLock<FreeLlmConfig>,
    transport: SharedTransport,
    discovery_transport: SharedTransport,
    clock: SharedClock,
    rng: SharedRng,
    health_store: SharedHealthStore,
    discovery_store: SharedDiscoveryStore,
    long_semaphore: RwLock<Arc<Semaphore>>,
    loaded: AtomicBool,
    persist_allowed: AtomicBool,
    load_lock: tokio::sync::Mutex<()>,
    discovered_loaded: AtomicBool,
    discovered_persist_allowed: AtomicBool,
    discovered_load_lock: tokio::sync::Mutex<()>,
    discovery_run_lock: tokio::sync::Mutex<()>,
    discovery_started: AtomicBool,
    discovery_next_retry_ms: AtomicU64,
    discovery_wake: Arc<Notify>,
    discovery_cancel: CancellationToken,
    state: Mutex<RuntimeState>,
}

impl Drop for ClientInner {
    fn drop(&mut self) {
        self.discovery_cancel.cancel();
    }
}

impl ClientInner {
    fn snapshot_config(&self) -> FreeLlmConfig {
        self.config.read().map(|c| c.clone()).unwrap_or_default()
    }

    async fn ensure_loaded(&self) {
        if self.loaded.load(Ordering::Acquire) {
            return;
        }
        let _guard = self.load_lock.lock().await;
        if self.loaded.load(Ordering::Acquire) {
            return;
        }
        match self.health_store.load().await {
            HealthLoadResult::Loaded(loaded) => {
                if let Ok(mut st) = self.state.lock() {
                    st.health = loaded;
                }
                self.persist_allowed.store(true, Ordering::Release);
                self.loaded.store(true, Ordering::Release);
            }
            HealthLoadResult::Missing => {
                self.persist_allowed.store(true, Ordering::Release);
                self.loaded.store(true, Ordering::Release);
            }
            HealthLoadResult::TimedOutOrError => {
                // Do not lock empty state or overwrite existing file on timeout/read failure.
                self.persist_allowed.store(false, Ordering::Release);
            }
        }
    }

    async fn ensure_discovered_loaded(&self) {
        if self.discovered_loaded.load(Ordering::Acquire) {
            return;
        }
        let _guard = self.discovered_load_lock.lock().await;
        if self.discovered_loaded.load(Ordering::Acquire) {
            return;
        }
        match self.discovery_store.load().await {
            DiscoveryLoadResult::Loaded(loaded) => {
                if let Ok(mut st) = self.state.lock() {
                    st.discovered = loaded;
                }
                self.discovered_persist_allowed
                    .store(true, Ordering::Release);
                self.discovered_loaded.store(true, Ordering::Release);
            }
            DiscoveryLoadResult::Missing => {
                self.discovered_persist_allowed
                    .store(true, Ordering::Release);
                self.discovered_loaded.store(true, Ordering::Release);
            }
            DiscoveryLoadResult::TimedOutOrError => {
                // Keep non-overwriting state on timeout/corrupt file.
                self.discovered_persist_allowed
                    .store(false, Ordering::Release);
            }
        }
    }

    async fn persist_discovery(&self, snapshot: PersistedDiscovery) {
        if !self.discovered_persist_allowed.load(Ordering::Acquire) {
            return;
        }
        self.discovery_store.save_immediate(snapshot).await;
    }

    fn transport_for<'a>(&'a self, target: &RouteTarget) -> &'a SharedTransport {
        if target.is_discovered {
            &self.discovery_transport
        } else {
            &self.transport
        }
    }

    fn persist_snapshot(&self, snapshot: PersistedHealth, immediate: bool) {
        if !self.persist_allowed.load(Ordering::Acquire) {
            return;
        }
        if immediate {
            self.health_store.save_immediate(snapshot);
        } else {
            self.health_store.save_throttled(snapshot);
        }
    }

    fn record_provider_failure(
        &self,
        target: &RouteTarget,
        category: FailureCategory,
        retry_after: Option<Duration>,
        now_ms: u64,
    ) -> Duration {
        let transient_base = self.snapshot_config().transient_cooldown_base;
        let (backoff_ms, snapshot) = {
            let Ok(mut st) = self.state.lock() else {
                return Duration::ZERO;
            };
            let entry = st
                .health
                .providers
                .entry(target.id.to_string())
                .or_default();
            let ms = record_failure(
                entry,
                category,
                retry_after,
                transient_base,
                now_ms,
                self.rng.as_ref(),
            );
            prune_lru(&mut st.health.providers, MAX_HEALTH_ENTRIES);
            st.health.updated_at_ms = now_ms;
            (ms, st.health.clone())
        };
        if category != FailureCategory::Request {
            self.persist_snapshot(snapshot, true);
        }
        Duration::from_millis(backoff_ms)
    }

    fn record_model_failure(
        &self,
        target: &RouteTarget,
        model_id: &str,
        category: FailureCategory,
        retry_after: Option<Duration>,
        now_ms: u64,
    ) -> Duration {
        let transient_base = self.snapshot_config().transient_cooldown_base;
        let key = model_key(target.id.as_ref(), model_id);
        let (backoff_ms, snapshot) = {
            let Ok(mut st) = self.state.lock() else {
                return Duration::ZERO;
            };
            let entry = st.health.models.entry(key).or_default();
            let ms = record_failure(
                entry,
                category,
                retry_after,
                transient_base,
                now_ms,
                self.rng.as_ref(),
            );
            prune_lru(&mut st.health.models, MAX_HEALTH_ENTRIES);
            st.health.updated_at_ms = now_ms;
            (ms, st.health.clone())
        };
        if category != FailureCategory::Request {
            self.persist_snapshot(snapshot, true);
        }
        Duration::from_millis(backoff_ms)
    }

    fn record_attempt_success(
        &self,
        target: &RouteTarget,
        model_id: &str,
        provider_gen: u64,
        model_gen: u64,
        latency_ms: f64,
        now_ms: u64,
    ) {
        let key = model_key(target.id.as_ref(), model_id);
        let snapshot = {
            let Ok(mut st) = self.state.lock() else {
                return;
            };
            let p_entry = st
                .health
                .providers
                .entry(target.id.to_string())
                .or_default();
            record_success(p_entry, provider_gen, latency_ms, now_ms);
            let m_entry = st.health.models.entry(key).or_default();
            record_success(m_entry, model_gen, latency_ms, now_ms);
            prune_lru(&mut st.health.providers, MAX_HEALTH_ENTRIES);
            prune_lru(&mut st.health.models, MAX_HEALTH_ENTRIES);
            st.health.updated_at_ms = now_ms;
            st.health.clone()
        };
        self.persist_snapshot(snapshot, false);
    }

    fn ordered_targets(&self, profile: &LlmTaskProfile, now_ms: u64) -> Vec<RouteTarget> {
        let allow_discovered = match profile {
            LlmTaskProfile::LongGeneral {
                allow_unvetted_discovered,
                ..
            } => *allow_unvetted_discovered,
            LlmTaskProfile::BatchTranslation { .. } | LlmTaskProfile::ShortScalar { .. } => true,
        };
        let mut targets: Vec<RouteTarget> = builtin_providers()
            .iter()
            .filter(|s| spec_supports_profile(s, profile))
            .map(RouteTarget::from_builtin)
            .collect();
        let weights: HashMap<String, f64> = self
            .state
            .lock()
            .map(|st| {
                if allow_discovered {
                    for ep in &st.discovered.endpoints {
                        targets.push(RouteTarget::from_discovered(ep));
                    }
                }
                targets
                    .iter()
                    .map(|t| {
                        let w = st
                            .health
                            .providers
                            .get(t.id.as_ref())
                            .map(|m| dynamic_weight(m, t.base_weight, now_ms))
                            .unwrap_or(t.base_weight);
                        (t.id.to_string(), w)
                    })
                    .collect()
            })
            .unwrap_or_default();
        targets.sort_by(|a, b| {
            a.tier_rank.cmp(&b.tier_rank).then_with(|| {
                let wa = weights.get(a.id.as_ref()).copied().unwrap_or(a.base_weight);
                let wb = weights.get(b.id.as_ref()).copied().unwrap_or(b.base_weight);
                wb.total_cmp(&wa)
            })
        });
        targets
    }

    fn cached_models_if_fresh(
        &self,
        provider_id: &str,
        ttl_ms: u64,
        now_ms: u64,
    ) -> Option<Vec<String>> {
        let st = self.state.lock().ok()?;
        let cache = st.model_caches.get(provider_id)?;
        if now_ms.saturating_sub(cache.fetched_at_ms) < ttl_ms {
            Some(cache.models.clone())
        } else {
            None
        }
    }

    async fn resolve_models(
        &self,
        target: &RouteTarget,
        timeout: Duration,
        now_ms: u64,
    ) -> Result<Vec<String>, &'static str> {
        if target.ai_horde_mode {
            let ttl_ms = self.snapshot_config().ai_horde_models_ttl.as_millis() as u64;
            if let Some(cached) = self.cached_models_if_fresh(target.id.as_ref(), ttl_ms, now_ms) {
                return Ok(cached);
            }
            let Some(models_url) = target.models_url.as_deref() else {
                return Err("missing ai horde models url");
            };
            let resp = self
                .transport_for(target)
                .execute(HttpRequest::get(
                    models_url,
                    timeout.min(Duration::from_secs(10)),
                ))
                .await
                .map_err(|_| "ai horde models fetch failed")?;
            if !(200..=299).contains(&resp.status) {
                return Err("ai horde models http error");
            }
            let body = resp
                .collect_bytes()
                .await
                .map_err(|_| "ai horde models read failed")?;
            let models = parse_ai_horde_models(&body);
            if models.is_empty() {
                return Err("no eligible ai horde models");
            }
            if let Ok(mut st) = self.state.lock() {
                st.model_caches.insert(
                    target.id.to_string(),
                    CachedModelList {
                        models: models.clone(),
                        fetched_at_ms: now_ms,
                    },
                );
            }
            return Ok(models);
        }

        if target.id.as_ref() == "grexlabs" {
            if let Some(cached) =
                self.cached_models_if_fresh(target.id.as_ref(), GREXLABS_MODELS_TTL_MS, now_ms)
            {
                return Ok(cached);
            }
            if let Some(models_url) = target.models_url.as_deref()
                && let Ok(resp) = self
                    .transport_for(target)
                    .execute(HttpRequest::get(
                        models_url,
                        timeout.min(Duration::from_secs(5)),
                    ))
                    .await
                && (200..=299).contains(&resp.status)
                && let Ok(body) = resp.collect_bytes().await
            {
                let parsed = parse_grexlabs_free_models(&body);
                if !parsed.is_empty() {
                    if let Ok(mut st) = self.state.lock() {
                        st.model_caches.insert(
                            target.id.to_string(),
                            CachedModelList {
                                models: parsed.clone(),
                                fetched_at_ms: now_ms,
                            },
                        );
                    }
                    return Ok(parsed);
                }
            }
        }

        Ok(target.default_models.clone())
    }

    async fn fetch_flopmesh_token(
        &self,
        target: &RouteTarget,
        timeout: Duration,
        now_ms: u64,
    ) -> Result<String, &'static str> {
        let Some(key_url) = target.key_url.as_deref() else {
            return Err("missing temp key url");
        };
        if !is_flopmesh_same_origin(key_url) {
            return Err("cross-origin temp key url blocked");
        }
        let req = HttpRequest::post_json(
            key_url,
            b"{}".to_vec(),
            timeout.min(Duration::from_secs(10)),
        );
        let resp = self
            .transport_for(target)
            .execute(req)
            .await
            .map_err(|_| "temp key request failed")?;
        if !(200..=299).contains(&resp.status) {
            return Err("temp key http error");
        }
        let body = resp
            .collect_bytes()
            .await
            .map_err(|_| "temp key read failed")?;
        let (token, expires_at_ms) =
            parse_flopmesh_token(&body, now_ms).ok_or("invalid temp key response")?;
        let snapshot = {
            let Ok(mut st) = self.state.lock() else {
                return Ok(token);
            };
            st.health.flopmesh_token = Some(CachedTempToken {
                token: token.clone(),
                expires_at_ms,
            });
            st.health.updated_at_ms = now_ms;
            st.health.clone()
        };
        self.persist_snapshot(snapshot, true);
        Ok(token)
    }

    async fn ensure_flopmesh_token(
        &self,
        target: &RouteTarget,
        timeout: Duration,
        now_ms: u64,
        force_refresh: bool,
    ) -> Result<String, &'static str> {
        if !force_refresh {
            let cached = self.state.lock().ok().and_then(|st| {
                st.health.flopmesh_token.as_ref().and_then(|t| {
                    if now_ms.saturating_add(FLOPMESH_KEY_SAFETY_MARGIN_MS) < t.expires_at_ms {
                        Some(t.token.clone())
                    } else {
                        None
                    }
                })
            });
            if let Some(token) = cached {
                return Ok(token);
            }
        }
        self.fetch_flopmesh_token(target, timeout, now_ms).await
    }

    fn build_http_request(
        &self,
        target: &RouteTarget,
        model_id: &str,
        req: &ChatRequest,
        stream_mode: bool,
        timeout: Duration,
        bearer_token: Option<&str>,
    ) -> Result<HttpRequest, &'static str> {
        let mut payload = json!({
            "model": model_id,
            "messages": req.messages,
        });
        if stream_mode {
            payload["stream"] = json!(true);
        }
        if target.ai_horde_mode {
            payload["max_tokens"] = json!(AI_HORDE_MAX_TOKENS);
        } else if let Some(max_tokens) = req.max_tokens {
            payload["max_tokens"] = json!(max_tokens);
        }
        if let Some(temp) = req.temperature {
            payload["temperature"] = json!(temp);
        }
        if let Some(tools) = &req.tools {
            payload["tools"] = tools.clone();
        }
        let body = serde_json::to_vec(&payload).map_err(|_| "failed to encode chat request")?;
        let mut http_req = HttpRequest::post_json(target.chat_url.clone(), body, timeout);
        if let Some(token) = bearer_token {
            if target.is_discovered || !is_flopmesh_same_origin(&target.chat_url) {
                return Err("cross-origin bearer blocked");
            }
            http_req
                .headers
                .push(("authorization".to_string(), format!("Bearer {token}")));
        }
        Ok(http_req)
    }

    async fn acquire_long_permit(
        &self,
        req: &ChatRequest,
        deadline: tokio::time::Instant,
    ) -> Result<Option<OwnedSemaphorePermit>, FreeLlmError> {
        if !matches!(req.profile, LlmTaskProfile::LongGeneral { .. }) {
            return Ok(None);
        }
        let sem = self
            .long_semaphore
            .read()
            .map(|g| Arc::clone(&g))
            .map_err(|_| FreeLlmError::InvalidInput("semaphore lock poisoned"))?;
        let acquire = sem.acquire_owned();
        if let Some(cancel) = &req.cancel {
            tokio::select! {
                _ = cancel.cancelled() => Err(FreeLlmError::Cancelled),
                res = tokio::time::timeout_at(deadline, acquire) => match res {
                    Ok(Ok(permit)) => Ok(Some(permit)),
                    _ => Err(FreeLlmError::AllProvidersExhausted {
                        earliest_retry_after: None,
                        attempts: Vec::new(),
                    }),
                },
            }
        } else {
            match tokio::time::timeout_at(deadline, acquire).await {
                Ok(Ok(permit)) => Ok(Some(permit)),
                _ => Err(FreeLlmError::AllProvidersExhausted {
                    earliest_retry_after: None,
                    attempts: Vec::new(),
                }),
            }
        }
    }

    fn attempt_timeout(
        &self,
        target: &RouteTarget,
        profile: &LlmTaskProfile,
        remaining: Duration,
    ) -> Duration {
        let cap = self.snapshot_config().default_attempt_timeout_cap;
        match profile {
            LlmTaskProfile::LongGeneral { .. } => remaining.min(cap),
            LlmTaskProfile::BatchTranslation { .. } | LlmTaskProfile::ShortScalar { .. } => {
                remaining.min(target.short_timeout)
            }
        }
    }

    async fn probe_candidate(
        &self,
        cand: DiscoveryCandidate,
        now_ms: u64,
    ) -> Option<DiscoveredEndpoint> {
        let models_resp = self
            .discovery_transport
            .execute(HttpRequest::get(
                cand.models_url.clone(),
                DISCOVERY_MODELS_TIMEOUT,
            ))
            .await
            .ok()?;
        if !(200..=299).contains(&models_resp.status) {
            return None;
        }
        let models_body = models_resp.collect_bytes().await.ok()?;
        let models = parse_disc_models(&models_body);
        let first_model = models.first()?.clone();

        let payload = json!({
            "model": first_model,
            "messages": [{ "role": "user", "content": SYNTHETIC_PROBE_PROMPT }],
            "max_tokens": SYNTHETIC_PROBE_MAX_TOKENS,
        });
        let body = serde_json::to_vec(&payload).ok()?;
        let t0 = tokio::time::Instant::now();
        let probe_resp = self
            .discovery_transport
            .execute(HttpRequest::post_json(
                cand.chat_url.clone(),
                body,
                DISCOVERY_PROBE_TIMEOUT,
            ))
            .await
            .ok()?;
        if probe_resp.status != 200 {
            return None;
        }
        let probe_body = probe_resp.collect_bytes().await.ok()?;
        let latency_ms = t0.elapsed().as_secs_f64() * 1_000.0;
        let (cleaned, _) = extract_chat_content(&probe_body).ok()?;
        if cleaned.trim().is_empty() {
            return None;
        }

        Some(DiscoveredEndpoint {
            id: cand.id,
            base_url: cand.base_url,
            chat_url: cand.chat_url,
            models_url: cand.models_url,
            models,
            base_weight: discovered_base_weight(latency_ms),
            probe_latency_ms: latency_ms.max(0.0),
            discovered_at_ms: now_ms,
            supports_tools: false,
        })
    }

    async fn run_discovery(&self) -> Result<DiscoveryReport, FreeLlmError> {
        let _run_guard = self.discovery_run_lock.lock().await;
        self.ensure_discovered_loaded().await;

        let prev = self
            .state
            .lock()
            .map(|st| st.discovered.clone())
            .unwrap_or_default();
        let now_ms = self.clock.now_ms();

        let mut req = HttpRequest::get(DISCOVERY_INDEX_URL, DISCOVERY_INDEX_TIMEOUT);
        if let Some(etag) = prev.etag.as_deref().filter(|s| !s.trim().is_empty()) {
            req.headers
                .push(("if-none-match".to_string(), etag.to_string()));
        }

        let resp = self
            .discovery_transport
            .execute(req)
            .await
            .map_err(|_| FreeLlmError::DiscoveryFailed("index fetch failed"))?;

        if resp.status == 304 {
            let updated = PersistedDiscovery {
                etag: prev.etag.clone(),
                last_checked_ms: now_ms,
                endpoints: prev.endpoints,
            };
            let active_count = updated.endpoints.len();
            if let Ok(mut st) = self.state.lock() {
                st.discovered = updated.clone();
            }
            self.persist_discovery(updated).await;
            return Ok(DiscoveryReport {
                etag: prev.etag,
                not_modified: true,
                candidates_found: 0,
                probed_count: 0,
                active_count,
                checked_at_ms: now_ms,
            });
        }

        if !(200..=299).contains(&resp.status) {
            return Err(FreeLlmError::DiscoveryFailed("index unexpected status"));
        }

        let new_etag = resp
            .header("etag")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let body = resp
            .collect_bytes()
            .await
            .map_err(|_| FreeLlmError::DiscoveryFailed("index body read failed"))?;
        let markdown = String::from_utf8_lossy(&body);
        let candidates = parse_disc_readme(&markdown);
        let candidates_found = candidates.len();

        let mut active: Vec<DiscoveredEndpoint> = stream::iter(candidates)
            .map(|cand| self.probe_candidate(cand, now_ms))
            .buffer_unordered(4)
            .filter_map(|opt| async move { opt })
            .collect()
            .await;
        keep_top_discovered(&mut active);
        let active_count = active.len();

        let updated = PersistedDiscovery {
            etag: new_etag.clone(),
            last_checked_ms: now_ms,
            endpoints: active,
        };
        if let Ok(mut st) = self.state.lock() {
            st.discovered = updated.clone();
        }
        self.persist_discovery(updated).await;

        Ok(DiscoveryReport {
            etag: new_etag,
            not_modified: false,
            candidates_found,
            probed_count: candidates_found,
            active_count,
            checked_at_ms: now_ms,
        })
    }
}

fn update_earliest(earliest: &mut Option<Duration>, retry_after: Duration) {
    if retry_after.is_zero() {
        return;
    }
    *earliest = Some(match *earliest {
        Some(prev) => prev.min(retry_after),
        None => retry_after,
    });
}

/// Deep module facade for the 7 built-in zero-registration free LLM providers.
#[derive(Clone)]
pub struct FreeLlmClient {
    inner: Arc<ClientInner>,
}

impl FreeLlmClient {
    pub fn new(config: FreeLlmConfig) -> Result<Self, FreeLlmError> {
        Self::builder().config(config).build()
    }

    pub fn builder() -> FreeLlmClientBuilder {
        FreeLlmClientBuilder::default()
    }

    pub async fn chat(&self, req: ChatRequest) -> Result<ChatResponse, FreeLlmError> {
        let cfg = self.inner.snapshot_config();
        if !cfg.enabled {
            return Err(FreeLlmError::Disabled);
        }
        if req.messages.is_empty() {
            return Err(FreeLlmError::InvalidInput("messages must not be empty"));
        }
        if req.cancel.as_ref().is_some_and(|c| c.is_cancelled()) {
            return Err(FreeLlmError::Cancelled);
        }

        self.inner.ensure_loaded().await;
        self.inner.ensure_discovered_loaded().await;
        let total_budget = req.timeout.unwrap_or(cfg.default_attempt_timeout_cap);
        let start_inst = tokio::time::Instant::now();
        let deadline = start_inst + total_budget;
        let _long_permit = self.inner.acquire_long_permit(&req, deadline).await?;

        let now_ms = self.inner.clock.now_ms();
        let targets = self.inner.ordered_targets(&req.profile, now_ms);
        let mut attempts = Vec::new();
        let mut earliest_retry: Option<Duration> = None;

        for target in targets {
            if req.cancel.as_ref().is_some_and(|c| c.is_cancelled()) {
                return Err(FreeLlmError::Cancelled);
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                break;
            }
            let cur_ms = self.inner.clock.now_ms();
            let (provider_retry_at, provider_gen) = self
                .inner
                .state
                .lock()
                .ok()
                .and_then(|st| {
                    st.health
                        .providers
                        .get(target.id.as_ref())
                        .map(|m| (m.retry_at_ms, m.generation))
                })
                .unwrap_or((0, 0));
            if provider_retry_at > cur_ms {
                update_earliest(
                    &mut earliest_retry,
                    Duration::from_millis(provider_retry_at - cur_ms),
                );
                continue;
            }

            if target.pollinations_mode {
                let allowed = self
                    .inner
                    .state
                    .lock()
                    .map(|mut st| st.pollinations_limiter.try_acquire(cur_ms))
                    .unwrap_or(false);
                if !allowed {
                    update_earliest(&mut earliest_retry, cfg.pollinations_min_interval);
                    continue;
                }
            }
            if target.requires_temp_key {
                let allowed = self
                    .inner
                    .state
                    .lock()
                    .map(|mut st| st.flopmesh_limiter.try_acquire(cur_ms))
                    .unwrap_or(false);
                if !allowed {
                    update_earliest(&mut earliest_retry, Duration::from_secs(60));
                    continue;
                }
            }

            let attempt_timeout = self.inner.attempt_timeout(&target, &req.profile, remaining);
            let models = match self
                .inner
                .resolve_models(&target, attempt_timeout, cur_ms)
                .await
            {
                Ok(m) => m,
                Err(reason) => {
                    let backoff = self.inner.record_provider_failure(
                        &target,
                        FailureCategory::Unavailable,
                        None,
                        cur_ms,
                    );
                    update_earliest(&mut earliest_retry, backoff);
                    attempts.push(AttemptTrace {
                        provider_id: target.id.clone(),
                        model_id: String::new(),
                        status: None,
                        category: Some(FailureCategory::Unavailable),
                        elapsed: Duration::ZERO,
                        reason,
                    });
                    continue;
                }
            };

            let mut bearer = if target.requires_temp_key {
                match self
                    .inner
                    .ensure_flopmesh_token(&target, attempt_timeout, cur_ms, false)
                    .await
                {
                    Ok(tok) => Some(tok),
                    Err(reason) => {
                        let backoff = self.inner.record_provider_failure(
                            &target,
                            FailureCategory::Unavailable,
                            None,
                            cur_ms,
                        );
                        update_earliest(&mut earliest_retry, backoff);
                        attempts.push(AttemptTrace {
                            provider_id: target.id.clone(),
                            model_id: String::new(),
                            status: None,
                            category: Some(FailureCategory::Unavailable),
                            elapsed: Duration::ZERO,
                            reason,
                        });
                        continue;
                    }
                }
            } else {
                None
            };

            let mut refreshed_token = false;
            for model_id in models {
                if req.cancel.as_ref().is_some_and(|c| c.is_cancelled()) {
                    return Err(FreeLlmError::Cancelled);
                }
                let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                if remaining.is_zero() {
                    break;
                }
                let m_ms = self.inner.clock.now_ms();
                let (m_retry_at, m_gen, m_supports_tools) = self
                    .inner
                    .state
                    .lock()
                    .ok()
                    .and_then(|st| {
                        st.health
                            .models
                            .get(&model_key(target.id.as_ref(), &model_id))
                            .map(|m| (m.retry_at_ms, m.generation, m.supports_tools))
                    })
                    .unwrap_or((0, 0, None));
                if m_retry_at > m_ms {
                    update_earliest(
                        &mut earliest_retry,
                        Duration::from_millis(m_retry_at - m_ms),
                    );
                    continue;
                }
                if req.tools.is_some() && m_supports_tools == Some(false) {
                    continue;
                }

                let attempt_timeout = self.inner.attempt_timeout(&target, &req.profile, remaining);
                loop {
                    let t0 = tokio::time::Instant::now();
                    let http_req = match self.inner.build_http_request(
                        &target,
                        &model_id,
                        &req,
                        false,
                        attempt_timeout,
                        bearer.as_deref(),
                    ) {
                        Ok(r) => r,
                        Err(reason) => {
                            let backoff = self.inner.record_provider_failure(
                                &target,
                                FailureCategory::Blocked,
                                None,
                                m_ms,
                            );
                            update_earliest(&mut earliest_retry, backoff);
                            attempts.push(AttemptTrace {
                                provider_id: target.id.clone(),
                                model_id: model_id.clone(),
                                status: None,
                                category: Some(FailureCategory::Blocked),
                                elapsed: t0.elapsed(),
                                reason,
                            });
                            break;
                        }
                    };

                    let resp = match self.inner.transport_for(&target).execute(http_req).await {
                        Ok(r) => r,
                        Err(err) => {
                            let reason = match err {
                                HttpError::BlockedAddress => "blocked non-public address",
                                HttpError::Timeout => "request timed out",
                                HttpError::InvalidUrl => "invalid provider url",
                                HttpError::Transport(r) => r,
                            };
                            let backoff = self.inner.record_provider_failure(
                                &target,
                                FailureCategory::Unavailable,
                                None,
                                self.inner.clock.now_ms(),
                            );
                            update_earliest(&mut earliest_retry, backoff);
                            attempts.push(AttemptTrace {
                                provider_id: target.id.clone(),
                                model_id: model_id.clone(),
                                status: None,
                                category: Some(FailureCategory::Unavailable),
                                elapsed: t0.elapsed(),
                                reason,
                            });
                            // Gateway-level failure: skip remaining models on this provider.
                            bearer = None;
                            break;
                        }
                    };

                    let status = resp.status;
                    let retry_after = parse_retry_after(resp.header("retry-after"));
                    let body = match resp.collect_bytes().await {
                        Ok(b) => b,
                        Err(_) => {
                            let backoff = self.inner.record_model_failure(
                                &target,
                                &model_id,
                                FailureCategory::Unavailable,
                                None,
                                self.inner.clock.now_ms(),
                            );
                            update_earliest(&mut earliest_retry, backoff);
                            attempts.push(AttemptTrace {
                                provider_id: target.id.clone(),
                                model_id: model_id.clone(),
                                status: Some(status),
                                category: Some(FailureCategory::Unavailable),
                                elapsed: t0.elapsed(),
                                reason: "body read failed",
                            });
                            break;
                        }
                    };

                    if (200..=299).contains(&status) {
                        match extract_chat_content(&body) {
                            Ok((content, resolved_model)) => {
                                let elapsed = t0.elapsed();
                                let done_ms = self.inner.clock.now_ms();
                                self.inner.record_attempt_success(
                                    &target,
                                    &model_id,
                                    provider_gen,
                                    m_gen,
                                    elapsed.as_millis() as f64,
                                    done_ms,
                                );
                                attempts.push(AttemptTrace {
                                    provider_id: target.id.clone(),
                                    model_id: model_id.clone(),
                                    status: Some(status),
                                    category: None,
                                    elapsed,
                                    reason: "ok",
                                });
                                return Ok(ChatResponse {
                                    content,
                                    provider_id: target.id.clone(),
                                    model_id,
                                    resolved_model,
                                    elapsed: start_inst.elapsed(),
                                    attempts,
                                });
                            }
                            Err(reason) => {
                                let backoff = self.inner.record_model_failure(
                                    &target,
                                    &model_id,
                                    FailureCategory::Unavailable,
                                    None,
                                    self.inner.clock.now_ms(),
                                );
                                update_earliest(&mut earliest_retry, backoff);
                                attempts.push(AttemptTrace {
                                    provider_id: target.id.clone(),
                                    model_id: model_id.clone(),
                                    status: Some(status),
                                    category: Some(FailureCategory::Unavailable),
                                    elapsed: t0.elapsed(),
                                    reason,
                                });
                                break;
                            }
                        }
                    }

                    // FLOPMesh single refresh on 401 before classifying as Blocked.
                    if status == 401 && target.requires_temp_key && !refreshed_token {
                        refreshed_token = true;
                        match self
                            .inner
                            .ensure_flopmesh_token(
                                &target,
                                attempt_timeout,
                                self.inner.clock.now_ms(),
                                true,
                            )
                            .await
                        {
                            Ok(new_tok) => {
                                bearer = Some(new_tok);
                                continue;
                            }
                            Err(_) => {
                                let backoff = self.inner.record_provider_failure(
                                    &target,
                                    FailureCategory::Blocked,
                                    None,
                                    self.inner.clock.now_ms(),
                                );
                                update_earliest(&mut earliest_retry, backoff);
                                attempts.push(AttemptTrace {
                                    provider_id: target.id.clone(),
                                    model_id: model_id.clone(),
                                    status: Some(401),
                                    category: Some(FailureCategory::Blocked),
                                    elapsed: t0.elapsed(),
                                    reason: "temp key refresh failed",
                                });
                                bearer = None;
                                break;
                            }
                        }
                    }

                    let fail_ms = self.inner.clock.now_ms();
                    let (category, gateway_level, reason, effective_retry_after) =
                        classify_http_failure(
                            &target,
                            status,
                            &body,
                            retry_after,
                            req.tools.is_some(),
                        );

                    if target.pollinations_mode && category == FailureCategory::RateLimit {
                        let sync_dur =
                            effective_retry_after.unwrap_or(cfg.pollinations_min_interval);
                        if let Ok(mut st) = self.inner.state.lock() {
                            st.pollinations_limiter
                                .sync_retry_at(fail_ms.saturating_add(sync_dur.as_millis() as u64));
                        }
                    }

                    if req.tools.is_some() && status == 400 && is_tool_protocol_rejection(&body) {
                        self.mark_model_no_tools(target.id.as_ref(), &model_id)
                            .await;
                    }

                    let backoff = if gateway_level {
                        self.inner.record_provider_failure(
                            &target,
                            category,
                            effective_retry_after,
                            fail_ms,
                        )
                    } else {
                        self.inner.record_model_failure(
                            &target,
                            &model_id,
                            category,
                            effective_retry_after,
                            fail_ms,
                        )
                    };
                    update_earliest(&mut earliest_retry, backoff);
                    attempts.push(AttemptTrace {
                        provider_id: target.id.clone(),
                        model_id: model_id.clone(),
                        status: Some(status),
                        category: Some(category),
                        elapsed: t0.elapsed(),
                        reason,
                    });
                    if gateway_level {
                        bearer = None;
                    }
                    break;
                }

                // Exit model loop early if a gateway-level failure cleared a temp-key provider
                // or cooled the provider.
                let cooled = self
                    .inner
                    .state
                    .lock()
                    .ok()
                    .and_then(|st| {
                        st.health
                            .providers
                            .get(target.id.as_ref())
                            .map(|m| m.retry_at_ms)
                    })
                    .unwrap_or(0)
                    > self.inner.clock.now_ms();
                if cooled {
                    break;
                }
            }
        }

        Err(FreeLlmError::AllProvidersExhausted {
            earliest_retry_after: earliest_retry,
            attempts,
        })
    }

    pub async fn chat_stream(&self, req: ChatRequest) -> Result<FreeLlmStream, FreeLlmError> {
        let cfg = self.inner.snapshot_config();
        if !cfg.enabled {
            return Err(FreeLlmError::Disabled);
        }
        if req.messages.is_empty() {
            return Err(FreeLlmError::InvalidInput("messages must not be empty"));
        }
        if req.cancel.as_ref().is_some_and(|c| c.is_cancelled()) {
            return Err(FreeLlmError::Cancelled);
        }

        self.inner.ensure_loaded().await;
        self.inner.ensure_discovered_loaded().await;
        let total_budget = req.timeout.unwrap_or(cfg.default_attempt_timeout_cap);
        let start_inst = tokio::time::Instant::now();
        let deadline = start_inst + total_budget;
        let long_permit = self.inner.acquire_long_permit(&req, deadline).await?;

        let now_ms = self.inner.clock.now_ms();
        let targets = self.inner.ordered_targets(&req.profile, now_ms);
        let mut attempts = Vec::new();
        let mut earliest_retry: Option<Duration> = None;

        for target in targets {
            if target.ai_horde_mode || target.pollinations_mode {
                continue;
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                break;
            }
            let cur_ms = self.inner.clock.now_ms();
            let (provider_retry_at, provider_gen) = self
                .inner
                .state
                .lock()
                .ok()
                .and_then(|st| {
                    st.health
                        .providers
                        .get(target.id.as_ref())
                        .map(|m| (m.retry_at_ms, m.generation))
                })
                .unwrap_or((0, 0));
            if provider_retry_at > cur_ms {
                update_earliest(
                    &mut earliest_retry,
                    Duration::from_millis(provider_retry_at - cur_ms),
                );
                continue;
            }

            let attempt_timeout = self.inner.attempt_timeout(&target, &req.profile, remaining);
            let Ok(models) = self
                .inner
                .resolve_models(&target, attempt_timeout, cur_ms)
                .await
            else {
                continue;
            };
            let mut bearer = if target.requires_temp_key {
                let allowed = self
                    .inner
                    .state
                    .lock()
                    .map(|mut st| st.flopmesh_limiter.try_acquire(cur_ms))
                    .unwrap_or(false);
                if !allowed {
                    continue;
                }
                match self
                    .inner
                    .ensure_flopmesh_token(&target, attempt_timeout, cur_ms, false)
                    .await
                {
                    Ok(t) => Some(t),
                    Err(_) => continue,
                }
            } else {
                None
            };

            let mut refreshed = false;
            for model_id in models {
                let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                if remaining.is_zero() {
                    break;
                }
                let m_ms = self.inner.clock.now_ms();
                let (m_retry_at, m_gen) = self
                    .inner
                    .state
                    .lock()
                    .ok()
                    .and_then(|st| {
                        st.health
                            .models
                            .get(&model_key(target.id.as_ref(), &model_id))
                            .map(|m| (m.retry_at_ms, m.generation))
                    })
                    .unwrap_or((0, 0));
                if m_retry_at > m_ms {
                    update_earliest(
                        &mut earliest_retry,
                        Duration::from_millis(m_retry_at - m_ms),
                    );
                    continue;
                }

                let attempt_timeout = self.inner.attempt_timeout(&target, &req.profile, remaining);
                let t0 = tokio::time::Instant::now();
                let Ok(http_req) = self.inner.build_http_request(
                    &target,
                    &model_id,
                    &req,
                    true,
                    attempt_timeout,
                    bearer.as_deref(),
                ) else {
                    continue;
                };
                let mut resp = match self.inner.transport_for(&target).execute(http_req).await {
                    Ok(r) => r,
                    Err(_) => {
                        let backoff = self.inner.record_provider_failure(
                            &target,
                            FailureCategory::Unavailable,
                            None,
                            self.inner.clock.now_ms(),
                        );
                        update_earliest(&mut earliest_retry, backoff);
                        attempts.push(AttemptTrace {
                            provider_id: target.id.clone(),
                            model_id: model_id.clone(),
                            status: None,
                            category: Some(FailureCategory::Unavailable),
                            elapsed: t0.elapsed(),
                            reason: "stream transport failed",
                        });
                        break;
                    }
                };

                if resp.status == 401 && target.requires_temp_key && !refreshed {
                    refreshed = true;
                    if let Ok(new_tok) = self
                        .inner
                        .ensure_flopmesh_token(
                            &target,
                            attempt_timeout,
                            self.inner.clock.now_ms(),
                            true,
                        )
                        .await
                    {
                        bearer = Some(new_tok);
                        let Ok(retry_req) = self.inner.build_http_request(
                            &target,
                            &model_id,
                            &req,
                            true,
                            attempt_timeout,
                            bearer.as_deref(),
                        ) else {
                            break;
                        };
                        match self.inner.transport_for(&target).execute(retry_req).await {
                            Ok(r) => resp = r,
                            Err(_) => break,
                        }
                    }
                }

                let status = resp.status;
                if !(200..=299).contains(&status) {
                    let retry_after = parse_retry_after(resp.header("retry-after"));
                    let body = resp.collect_bytes().await.unwrap_or_default();
                    let (category, gateway_level, reason, eff_retry) = classify_http_failure(
                        &target,
                        status,
                        &body,
                        retry_after,
                        req.tools.is_some(),
                    );
                    let backoff = if gateway_level {
                        self.inner.record_provider_failure(
                            &target,
                            category,
                            eff_retry,
                            self.inner.clock.now_ms(),
                        )
                    } else {
                        self.inner.record_model_failure(
                            &target,
                            &model_id,
                            category,
                            eff_retry,
                            self.inner.clock.now_ms(),
                        )
                    };
                    update_earliest(&mut earliest_retry, backoff);
                    attempts.push(AttemptTrace {
                        provider_id: target.id.clone(),
                        model_id: model_id.clone(),
                        status: Some(status),
                        category: Some(category),
                        elapsed: t0.elapsed(),
                        reason,
                    });
                    if gateway_level {
                        break;
                    }
                    continue;
                }

                let is_sse = resp
                    .header("content-type")
                    .is_some_and(|ct| ct.to_ascii_lowercase().contains("text/event-stream"));
                if !is_sse {
                    // Non-streaming JSON single-chunk fallback before emitting anything.
                    let Ok(body) = resp.collect_bytes().await else {
                        continue;
                    };
                    let (content, _) = match extract_chat_content(&body) {
                        Ok(parsed) => parsed,
                        Err(reason) => {
                            let elapsed = t0.elapsed();
                            let backoff = self.inner.record_model_failure(
                                &target,
                                &model_id,
                                FailureCategory::Unavailable,
                                None,
                                self.inner.clock.now_ms(),
                            );
                            update_earliest(&mut earliest_retry, backoff);
                            attempts.push(AttemptTrace {
                                provider_id: target.id.clone(),
                                model_id: model_id.clone(),
                                status: Some(status),
                                category: Some(FailureCategory::Unavailable),
                                elapsed,
                                reason,
                            });
                            continue;
                        }
                    };
                    let elapsed = t0.elapsed();
                    self.inner.record_attempt_success(
                        &target,
                        &model_id,
                        provider_gen,
                        m_gen,
                        elapsed.as_millis() as f64,
                        self.inner.clock.now_ms(),
                    );
                    attempts.push(AttemptTrace {
                        provider_id: target.id.clone(),
                        model_id: model_id.clone(),
                        status: Some(status),
                        category: None,
                        elapsed,
                        reason: "ok_json_fallback",
                    });
                    let pid = target.id.clone();
                    let chunks = stream::once(async move {
                        let _keep = long_permit;
                        Ok(content)
                    })
                    .boxed();
                    return Ok(FreeLlmStream {
                        provider_id: pid,
                        model_id,
                        elapsed_to_first_chunk: elapsed,
                        attempts,
                        chunks,
                    });
                }

                // Wait for the first non-empty visible chunk before committing to this provider.
                let mut body_stream = resp.body;
                let mut line_buf = String::new();
                let mut filter = ThinkStreamFilter::default();
                let mut first_chunk: Option<String> = None;
                let mut pre_eof = false;
                let mut pre_error = false;
                while let Some(item) = body_stream.next().await {
                    let Ok(bytes) = item else {
                        pre_error = true;
                        break;
                    };
                    line_buf.push_str(&String::from_utf8_lossy(&bytes));
                    while let Some(nl) = line_buf.find('\n') {
                        let line = line_buf[..nl].to_string();
                        line_buf.drain(..=nl);
                        if let Some(delta) = parse_sse_delta(&line) {
                            let visible = filter.push(&delta);
                            if !visible.is_empty() {
                                first_chunk = Some(visible);
                                break;
                            }
                        }
                    }
                    if first_chunk.is_some() {
                        break;
                    }
                }
                if first_chunk.is_none() && !pre_error {
                    if let Some(delta) = parse_sse_delta(&line_buf) {
                        let visible = filter.push(&delta);
                        if !visible.is_empty() {
                            first_chunk = Some(visible);
                        }
                    }
                    if first_chunk.is_none() {
                        if let Ok(rem) = filter.finish()
                            && !rem.is_empty()
                        {
                            first_chunk = Some(rem);
                        }
                        pre_eof = true;
                    }
                }

                let Some(first) = first_chunk else {
                    let backoff = self.inner.record_model_failure(
                        &target,
                        &model_id,
                        FailureCategory::Unavailable,
                        None,
                        self.inner.clock.now_ms(),
                    );
                    update_earliest(&mut earliest_retry, backoff);
                    attempts.push(AttemptTrace {
                        provider_id: target.id.clone(),
                        model_id: model_id.clone(),
                        status: Some(status),
                        category: Some(FailureCategory::Unavailable),
                        elapsed: t0.elapsed(),
                        reason: "empty or invalid sse stream",
                    });
                    continue;
                };

                let elapsed = t0.elapsed();
                self.inner.record_attempt_success(
                    &target,
                    &model_id,
                    provider_gen,
                    m_gen,
                    elapsed.as_millis() as f64,
                    self.inner.clock.now_ms(),
                );
                let pid = target.id.clone();
                attempts.push(AttemptTrace {
                    provider_id: pid.clone(),
                    model_id: model_id.clone(),
                    status: Some(status),
                    category: None,
                    elapsed,
                    reason: "ok_stream",
                });

                let tail_pid = pid.clone();
                let tail_stream = stream::unfold(
                    (
                        body_stream,
                        line_buf,
                        filter,
                        pre_eof,
                        long_permit,
                        tail_pid,
                    ),
                    |(mut body_stream, mut line_buf, mut filter, finished, permit, pid)| async move {
                        if finished {
                            return None;
                        }
                        loop {
                            while let Some(nl) = line_buf.find('\n') {
                                let line = line_buf[..nl].to_string();
                                line_buf.drain(..=nl);
                                if let Some(delta) = parse_sse_delta(&line) {
                                    let visible = filter.push(&delta);
                                    if !visible.is_empty() {
                                        return Some((
                                            Ok(visible),
                                            (body_stream, line_buf, filter, false, permit, pid),
                                        ));
                                    }
                                }
                            }
                            match body_stream.next().await {
                                Some(Ok(bytes)) => {
                                    line_buf.push_str(&String::from_utf8_lossy(&bytes));
                                }
                                Some(Err(_)) => {
                                    return Some((
                                        Err(FreeLlmError::StreamInterrupted {
                                            provider_id: pid.clone(),
                                            reason: "body stream failed",
                                        }),
                                        (body_stream, line_buf, filter, true, permit, pid),
                                    ));
                                }
                                None => {
                                    let mut final_out = String::new();
                                    if let Some(delta) = parse_sse_delta(&line_buf) {
                                        final_out.push_str(&filter.push(&delta));
                                    }
                                    return match filter.finish() {
                                        Ok(rem) => {
                                            final_out.push_str(&rem);
                                            if final_out.is_empty() {
                                                None
                                            } else {
                                                let final_out = strip_think_tags(&final_out)
                                                    .unwrap_or(final_out);
                                                Some((
                                                    Ok(final_out),
                                                    (
                                                        body_stream,
                                                        String::new(),
                                                        filter,
                                                        true,
                                                        permit,
                                                        pid,
                                                    ),
                                                ))
                                            }
                                        }
                                        Err(reason) => Some((
                                            Err(FreeLlmError::StreamInterrupted {
                                                provider_id: pid.clone(),
                                                reason,
                                            }),
                                            (body_stream, String::new(), filter, true, permit, pid),
                                        )),
                                    };
                                }
                            }
                        }
                    },
                );

                let chunks = stream::once(async move { Ok(first) })
                    .chain(tail_stream)
                    .boxed();

                return Ok(FreeLlmStream {
                    provider_id: pid,
                    model_id,
                    elapsed_to_first_chunk: elapsed,
                    attempts,
                    chunks,
                });
            }
        }

        Err(FreeLlmError::AllProvidersExhausted {
            earliest_retry_after: earliest_retry,
            attempts,
        })
    }

    /// Returns healthy tool-capable routes strictly from the 4 built-in mainstream providers.
    pub async fn select_agent_routes(&self) -> Vec<AgentRoute> {
        self.inner.ensure_loaded().await;
        let now_ms = self.inner.clock.now_ms();
        let Ok(st) = self.inner.state.lock() else {
            return Vec::new();
        };
        let mut raw: Vec<(&'static BuiltinProviderSpec, String, f64)> = Vec::new();
        for spec in builtin_providers() {
            if spec.tier != ProviderTier::Mainstream {
                continue;
            }
            if st
                .health
                .providers
                .get(spec.id)
                .is_some_and(|m| m.retry_at_ms > now_ms)
            {
                continue;
            }
            let models: Vec<String> = st
                .model_caches
                .get(spec.id)
                .map(|c| c.models.clone())
                .unwrap_or_else(|| {
                    spec.default_models
                        .iter()
                        .map(|s| (*s).to_string())
                        .collect()
                });
            let base_w = st
                .health
                .providers
                .get(spec.id)
                .map(|m| dynamic_weight(m, spec.base_weight, now_ms))
                .unwrap_or(spec.base_weight);
            for model_id in models {
                let m_state = st.health.models.get(&model_key(spec.id, &model_id));
                if m_state.is_some_and(|m| m.retry_at_ms > now_ms) {
                    continue;
                }
                let supports = m_state
                    .and_then(|m| m.supports_tools)
                    .unwrap_or(spec.default_supports_tools);
                if supports {
                    let mw = m_state
                        .map(|m| dynamic_weight(m, base_w, now_ms))
                        .unwrap_or(base_w);
                    raw.push((spec, model_id, mw));
                }
            }
        }
        let weights: Vec<f64> = raw.iter().map(|(_, _, w)| *w).collect();
        let tenths = largest_remainder_tenths(&weights);
        raw.into_iter()
            .zip(tenths)
            .map(|((spec, model_id, _), weight_tenths_percent)| AgentRoute {
                provider_id: static_provider_id(spec.id),
                base_url: spec.base_url.to_string(),
                model_id,
                supports_tools: true,
                weight_tenths_percent,
            })
            .collect()
    }

    /// Marks a specific `(provider_id, model_id)` pair as incompatible with OpenAI tool calls.
    pub async fn mark_model_no_tools(&self, provider_id: &str, model_id: &str) {
        self.inner.ensure_loaded().await;
        let now_ms = self.inner.clock.now_ms();
        let key = model_key(provider_id, model_id);
        let snapshot = {
            let Ok(mut st) = self.inner.state.lock() else {
                return;
            };
            let entry = st.health.models.entry(key).or_default();
            entry.supports_tools = Some(false);
            entry.last_used_ms = now_ms;
            st.health.updated_at_ms = now_ms;
            st.health.clone()
        };
        self.inner.persist_snapshot(snapshot, true);
    }

    /// Triggers an immediate conditional discovery run (`If-None-Match` + synthetic probes).
    pub async fn discover_now(&self) -> Result<DiscoveryReport, FreeLlmError> {
        if !self.inner.snapshot_config().enabled {
            return Err(FreeLlmError::Disabled);
        }
        self.inner.run_discovery().await
    }

    /// Starts the idempotent background 24h TTL discovery loop (exits when all client clones drop).
    pub fn start_background_discovery(&self) {
        if self.inner.discovery_started.swap(true, Ordering::AcqRel) {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            self.inner.discovery_started.store(false, Ordering::Release);
            return;
        };
        let weak = Arc::downgrade(&self.inner);
        let wake = Arc::clone(&self.inner.discovery_wake);
        let cancel = self.inner.discovery_cancel.clone();
        handle.spawn(async move {
            loop {
                let wait_dur = {
                    let Some(inner) = weak.upgrade() else {
                        return;
                    };
                    inner.ensure_discovered_loaded().await;
                    let cfg = inner.snapshot_config();
                    if !cfg.enabled || !cfg.auto_discover {
                        None
                    } else {
                        let now_ms = inner.clock.now_ms();
                        let last_checked_ms = inner
                            .state
                            .lock()
                            .map(|st| st.discovered.last_checked_ms)
                            .unwrap_or(0);
                        let retry_at_ms = inner.discovery_next_retry_ms.load(Ordering::Acquire);
                        let is_stale = last_checked_ms == 0
                            || now_ms.saturating_sub(last_checked_ms) >= DISCOVERY_TTL_MS;
                        if is_stale && now_ms >= retry_at_ms {
                            match inner.run_discovery().await {
                                Ok(_) => {
                                    inner.discovery_next_retry_ms.store(0, Ordering::Release);
                                    Some(Duration::from_millis(DISCOVERY_TTL_MS))
                                }
                                Err(_) => {
                                    inner.discovery_next_retry_ms.store(
                                        now_ms.saturating_add(DISCOVERY_FAILURE_BACKOFF_MS),
                                        Ordering::Release,
                                    );
                                    Some(Duration::from_millis(DISCOVERY_FAILURE_BACKOFF_MS))
                                }
                            }
                        } else if is_stale {
                            Some(Duration::from_millis(retry_at_ms.saturating_sub(now_ms)))
                        } else {
                            let elapsed = now_ms.saturating_sub(last_checked_ms);
                            Some(Duration::from_millis(
                                DISCOVERY_TTL_MS.saturating_sub(elapsed),
                            ))
                        }
                    }
                };
                match wait_dur {
                    Some(dur) => {
                        tokio::select! {
                            _ = cancel.cancelled() => return,
                            _ = wake.notified() => {}
                            _ = tokio::time::sleep(dur.max(Duration::from_secs(1))) => {}
                        }
                    }
                    None => {
                        tokio::select! {
                            _ = cancel.cancelled() => return,
                            _ = wake.notified() => {}
                        }
                    }
                }
            }
        });
    }

    pub async fn health_snapshot(&self) -> FreeLlmHealthSnapshot {
        self.inner.ensure_loaded().await;
        self.inner.ensure_discovered_loaded().await;
        let now_ms = self.inner.clock.now_ms();
        let Ok(st) = self.inner.state.lock() else {
            return FreeLlmHealthSnapshot::default();
        };
        let specs = builtin_providers();
        let disc = &st.discovered.endpoints;
        let total = specs.len() + disc.len();
        let mut ready_indices = Vec::new();
        let mut ready_weights = Vec::new();
        let mut cooling_providers = 0_usize;
        let mut providers = Vec::with_capacity(total);

        for (idx, spec) in specs.iter().enumerate() {
            let pm = st.health.providers.get(spec.id);
            let failures = pm.map(|m| m.failures).unwrap_or(0);
            let retry_at_ms = pm.map(|m| m.retry_at_ms).unwrap_or(0);
            let cooling = retry_at_ms > now_ms;
            if cooling {
                cooling_providers += 1;
            } else {
                let w = pm
                    .map(|m| dynamic_weight(m, spec.base_weight, now_ms))
                    .unwrap_or(spec.base_weight);
                ready_indices.push(idx);
                ready_weights.push(w);
            }
            let prefix = format!("{}\0", spec.id);
            let cooling_models = st
                .health
                .models
                .iter()
                .filter(|(k, m)| k.starts_with(&prefix) && m.retry_at_ms > now_ms)
                .count();
            providers.push(ProviderHealthSnapshot {
                provider_id: static_provider_id(spec.id),
                weight_tenths_percent: 0,
                failures,
                retry_at_ms,
                cooling_models,
                supports_tools: spec.default_supports_tools,
                is_discovered: false,
            });
        }

        for (offset, ep) in disc.iter().enumerate() {
            let idx = specs.len() + offset;
            let pm = st.health.providers.get(ep.id.as_ref());
            let failures = pm.map(|m| m.failures).unwrap_or(0);
            let retry_at_ms = pm.map(|m| m.retry_at_ms).unwrap_or(0);
            let cooling = retry_at_ms > now_ms;
            if cooling {
                cooling_providers += 1;
            } else {
                let w = pm
                    .map(|m| dynamic_weight(m, ep.base_weight, now_ms))
                    .unwrap_or(ep.base_weight);
                ready_indices.push(idx);
                ready_weights.push(w);
            }
            let prefix = format!("{}\0", ep.id);
            let cooling_models = st
                .health
                .models
                .iter()
                .filter(|(k, m)| k.starts_with(&prefix) && m.retry_at_ms > now_ms)
                .count();
            providers.push(ProviderHealthSnapshot {
                provider_id: ep.id.clone(),
                weight_tenths_percent: 0,
                failures,
                retry_at_ms,
                cooling_models,
                supports_tools: ep.supports_tools,
                is_discovered: true,
            });
        }

        let tenths = largest_remainder_tenths(&ready_weights);
        for (idx, w) in ready_indices.into_iter().zip(tenths) {
            providers[idx].weight_tenths_percent = w;
        }
        let last_discovery_ms =
            (st.discovered.last_checked_ms > 0).then_some(st.discovered.last_checked_ms);
        FreeLlmHealthSnapshot {
            captured_at_ms: now_ms,
            available_providers: total.saturating_sub(cooling_providers),
            cooling_providers,
            discovered_count: disc.len(),
            last_discovery_ms,
            providers,
        }
    }

    /// Returns whether the free LLM pool is currently enabled (reflects live `reconfigure`).
    pub fn is_enabled(&self) -> bool {
        self.inner.config.read().map(|c| c.enabled).unwrap_or(false)
    }

    /// Hot-reloads runtime configuration in place without losing EMA metrics or cooldowns.
    pub fn reconfigure(&self, new_config: FreeLlmConfig) {
        let new_conc = new_config.max_long_concurrency.max(1);
        let new_poll_interval = new_config.pollinations_min_interval;
        let new_fm_rpm = new_config.flopmesh_rpm;
        let should_wake_discovery = new_config.enabled && new_config.auto_discover;
        let prev_conc = self
            .inner
            .config
            .read()
            .map(|c| c.max_long_concurrency.max(1))
            .unwrap_or(new_conc);
        if let Ok(mut cfg) = self.inner.config.write() {
            *cfg = new_config;
        }
        if new_conc != prev_conc
            && let Ok(mut sem) = self.inner.long_semaphore.write()
        {
            *sem = Arc::new(Semaphore::new(new_conc));
        }
        if let Ok(mut st) = self.inner.state.lock() {
            st.pollinations_limiter.set_min_interval(new_poll_interval);
            st.flopmesh_limiter.set_max_rpm(new_fm_rpm);
        }
        if should_wake_discovery {
            self.inner.discovery_wake.notify_one();
        }
    }

    /// Atomically rebinds both health and discovered persistence files and reloads from the new directory.
    pub async fn rebind_cache_dir(&self, new_cache_dir: PathBuf) {
        let new_health_path = new_cache_dir.join("free-llm-health.json");
        let new_disc_path = new_cache_dir.join("free-llm-discovered.json");
        if let Ok(mut cfg) = self.inner.config.write() {
            cfg.cache_dir = Some(new_cache_dir);
        }
        self.inner.health_store.rebind_path(new_health_path);
        self.inner.discovery_store.rebind_path(new_disc_path);
        {
            let _guard = self.inner.load_lock.lock().await;
            self.inner.loaded.store(false, Ordering::Release);
            self.inner.persist_allowed.store(false, Ordering::Release);
            if let Ok(mut st) = self.inner.state.lock() {
                st.health = PersistedHealth::default();
            }
        }
        {
            let _guard = self.inner.discovered_load_lock.lock().await;
            self.inner.discovered_loaded.store(false, Ordering::Release);
            self.inner
                .discovered_persist_allowed
                .store(false, Ordering::Release);
            self.inner
                .discovery_next_retry_ms
                .store(0, Ordering::Release);
            if let Ok(mut st) = self.inner.state.lock() {
                st.discovered = PersistedDiscovery::default();
            }
        }
        self.inner.ensure_loaded().await;
        self.inner.ensure_discovered_loaded().await;
        self.inner.discovery_wake.notify_one();
    }

    /// Clears all provider and model cooldowns while retaining EMA history and temp tokens.
    pub async fn reset_cooldowns(&self) {
        self.inner.ensure_loaded().await;
        let now_ms = self.inner.clock.now_ms();
        let snapshot = {
            let Ok(mut st) = self.inner.state.lock() else {
                return;
            };
            for m in st.health.providers.values_mut() {
                m.failures = 0;
                m.retry_at_ms = 0;
            }
            for m in st.health.models.values_mut() {
                m.failures = 0;
                m.retry_at_ms = 0;
            }
            st.pollinations_limiter.sync_retry_at(0);
            st.pollinations_limiter =
                IntervalRateLimiter::new(self.inner.snapshot_config().pollinations_min_interval);
            st.health.updated_at_ms = now_ms;
            st.health.clone()
        };
        self.inner.persist_snapshot(snapshot, true);
    }
}

/// Returns `(category, gateway_level, static_reason, effective_retry_after)`.
fn classify_http_failure(
    target: &RouteTarget,
    status: u16,
    body: &[u8],
    retry_after: Option<Duration>,
    has_tools: bool,
) -> (FailureCategory, bool, &'static str, Option<Duration>) {
    match status {
        402 if target.pollinations_mode && is_pollinations_free_limit(body) => (
            FailureCategory::RateLimit,
            true,
            "pollinations free limit",
            retry_after.or(Some(Duration::from_secs(45))),
        ),
        402 | 456 => (FailureCategory::Quota, true, "quota exceeded", retry_after),
        429 => (
            FailureCategory::RateLimit,
            target.pollinations_mode,
            "rate limited",
            retry_after,
        ),
        401 | 403 | 404 | 410 => (
            FailureCategory::Blocked,
            true,
            "provider blocked",
            retry_after,
        ),
        400 if has_tools && is_tool_protocol_rejection(body) => (
            FailureCategory::Request,
            false,
            "tool protocol rejected",
            None,
        ),
        503 if target.requires_temp_key => (
            FailureCategory::Unavailable,
            true,
            "service unavailable",
            retry_after,
        ),
        408 | 500..=599 => (
            FailureCategory::Unavailable,
            false,
            "upstream unavailable",
            retry_after,
        ),
        400..=499 => (FailureCategory::Request, false, "request rejected", None),
        _ => (
            FailureCategory::Unavailable,
            false,
            "unexpected http status",
            retry_after,
        ),
    }
}
