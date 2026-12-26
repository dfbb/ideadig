use std::borrow::Cow;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use free_llm::{FreeLlmClient, ProviderId};
use parking_lot::RwLock;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

use crate::config::WaterfallConfig;
use crate::error::{EngineError, TranslateError};
use crate::orchestrator::deduper::{InFlightDeduper, sha256_request_key};
use crate::orchestrator::recovery::{RECOVERY_CONCURRENCY, apply_engine_repairs, validate_slot};
use crate::ports::{HealthLoadResult, SharedClock, SharedHealthStore, SharedRng, SharedTransport};
use crate::providers::tier1_deepl::{DeepLClient, Tier1Attempt};
use crate::providers::tier2_pool::{build_all_engines, candidate_for_engine};
use crate::providers::tier3_llm::{Tier3Error, Tier3LlmAdapter};
use crate::providers::{Tier2EngineDeps, TranslationEngine};
use crate::scheduler::hedge_runner::{
    HedgeAttemptOptions, HedgeCandidate, HedgeError, HedgeRunner,
};
use crate::scheduler::request_scheduler::{ScheduleKey, SchedulerConfig, SchedulerError};
use crate::scheduler::{
    FreeRoutingPolicy, FreeStrategyMemory, GoogleRequestGate, HedgeConfig, RequestScheduler,
    StrategyFailureKind, StrategyState,
};
use crate::types::{
    AttemptTrace, BatchMode, BatchSlotOutcome, EngineContext, FailureCategory, HealthSnapshot,
    PersistedHealth, PoolRoutingMode, TierKind, TranslateBatchRequest, TranslateRequest,
    TranslateResponse,
};

const TIER2_DEFAULT_ATTEMPT_MS: u64 = 5_000;
const TIER1_MAX_BUDGET_MS: u64 = 10_000;
const TIER2_MAX_BUDGET_MS: u64 = 20_000;
const TIER3_MAX_RESERVE_MS: u64 = 15_000;
const TIER3_MIN_RESERVE_MS: u64 = 500;

struct SlotDefect {
    exclude_provider: Option<&'static str>,
    last_provider: ProviderId,
    category: FailureCategory,
    status: Option<u16>,
    retry_after: Option<Duration>,
    reason: &'static str,
}

impl SlotDefect {
    fn from_validation(provider: &'static str, reason: &'static str) -> Self {
        Self {
            exclude_provider: Some(provider),
            last_provider: Cow::Borrowed(provider),
            category: FailureCategory::Request,
            status: None,
            retry_after: None,
            reason,
        }
    }

    fn empty(reason: &'static str) -> Self {
        Self {
            exclude_provider: None,
            last_provider: Cow::Borrowed("tier2_pool"),
            category: FailureCategory::Unavailable,
            status: None,
            retry_after: None,
            reason,
        }
    }

    fn to_translate_error(&self) -> TranslateError {
        TranslateError::SlotFailed {
            provider: self.last_provider.clone(),
            category: self.category,
            status: self.status,
            retry_after: self.retry_after,
            reason: self.reason,
        }
    }
}

#[derive(Default)]
struct TierSummaries {
    tier1: String,
    tier2: String,
    tier3: String,
    earliest_retry_after: Option<Duration>,
    has_non_request_error: bool,
    saw_error: bool,
}

impl TierSummaries {
    fn merge_retry(&mut self, candidate: Option<Duration>) {
        if let Some(d) = candidate {
            self.earliest_retry_after = Some(match self.earliest_retry_after {
                Some(cur) => cur.min(d),
                None => d,
            });
        }
    }
}

struct CoreState {
    config: RwLock<WaterfallConfig>,
    public_transport: SharedTransport,
    self_hosted_transport: SharedTransport,
    clock: SharedClock,
    rng: SharedRng,
    health_store: SharedHealthStore,
    google_gate: GoogleRequestGate,
    tier1: RwLock<Arc<DeepLClient>>,
    tier2_engines: RwLock<Vec<Arc<dyn TranslationEngine>>>,
    tier3: Tier3LlmAdapter,
    scheduler: RequestScheduler,
    hedge_runner: HedgeRunner,
    strategy_memory: FreeStrategyMemory,
    deduper: InFlightDeduper<BatchSlotOutcome>,
    loaded: AtomicBool,
    persist_allowed: AtomicBool,
    load_lock: tokio::sync::Mutex<()>,
}

impl CoreState {
    fn snapshot_config(&self) -> WaterfallConfig {
        self.config.read().clone()
    }

    fn build_tier1(&self, cfg: &WaterfallConfig) -> Arc<DeepLClient> {
        Arc::new(DeepLClient::new(
            cfg.tier1.clone(),
            Arc::clone(&self.public_transport),
            Arc::clone(&self.self_hosted_transport),
            Arc::clone(&self.clock),
            Arc::clone(&self.rng),
        ))
    }

    fn build_tier2(&self, cfg: &WaterfallConfig) -> Vec<Arc<dyn TranslationEngine>> {
        let deps = Tier2EngineDeps {
            transport: Arc::clone(&self.public_transport),
            clock: Arc::clone(&self.clock),
            rng: Arc::clone(&self.rng),
            google_gate: self.google_gate.clone(),
            mymemory_email: cfg.tier2.mymemory_email.clone(),
        };
        build_all_engines(&deps)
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
            HealthLoadResult::Loaded(persisted) => {
                self.hedge_runner
                    .load_persisted_metrics(persisted.providers);
                self.strategy_memory.load_snapshot(persisted.strategies);
                self.persist_allowed.store(true, Ordering::Release);
            }
            HealthLoadResult::Missing => {
                self.persist_allowed.store(true, Ordering::Release);
            }
            HealthLoadResult::TimedOutOrError => {
                // Keep persist_allowed = false so we never clobber an unreadable/slow health file.
                self.persist_allowed.store(false, Ordering::Release);
            }
        }
        self.loaded.store(true, Ordering::Release);
    }

    fn persist_snapshot(&self, immediate: bool) {
        if !self.persist_allowed.load(Ordering::Acquire) || !self.health_store.has_backing_path() {
            return;
        }
        let snapshot = PersistedHealth {
            providers: self.hedge_runner.export_persisted_metrics(),
            strategies: self.strategy_memory.snapshot(),
        };
        if immediate {
            self.health_store.save_immediate(snapshot);
        } else {
            self.health_store.save_throttled(snapshot);
        }
    }

    fn tier2_engines_snapshot(&self) -> Vec<Arc<dyn TranslationEngine>> {
        self.tier2_engines.read().clone()
    }
}

/// Three-tier waterfall orchestrator wiring Tier 1 (DeepL/DeepLX), Tier 2 (21 engines
/// behind `RequestScheduler` + `HedgeRunner` + `FreeStrategyMemory`), Tier 3 (shared
/// `Arc<FreeLlmClient>`), `InFlightDeduper`, and `RecoveryPipeline`.
#[derive(Clone)]
pub struct WaterfallOrchestrator {
    inner: Arc<CoreState>,
}

impl WaterfallOrchestrator {
    pub fn new(
        config: WaterfallConfig,
        public_transport: SharedTransport,
        self_hosted_transport: SharedTransport,
        clock: SharedClock,
        rng: SharedRng,
        health_store: SharedHealthStore,
        free_llm: Option<Arc<FreeLlmClient>>,
    ) -> Self {
        let google_gate = GoogleRequestGate::new(Arc::clone(&clock));
        let policy =
            FreeRoutingPolicy::with_transient_cooldown_base(config.transient_cooldown_base);
        let hedge_runner = HedgeRunner::with_deps(
            HedgeConfig {
                pool_concurrency: config.tier2.pool_concurrency.max(1),
            },
            policy,
            Arc::clone(&clock),
            Arc::clone(&rng),
        );
        let scheduler = RequestScheduler::with_clock_and_rng(
            SchedulerConfig::default(),
            Arc::clone(&clock),
            Arc::clone(&rng),
        );
        let strategy_memory = FreeStrategyMemory::with_clock(Arc::clone(&clock));
        let tier1 = DeepLClient::new(
            config.tier1.clone(),
            Arc::clone(&public_transport),
            Arc::clone(&self_hosted_transport),
            Arc::clone(&clock),
            Arc::clone(&rng),
        );
        let deps = Tier2EngineDeps {
            transport: Arc::clone(&public_transport),
            clock: Arc::clone(&clock),
            rng: Arc::clone(&rng),
            google_gate: google_gate.clone(),
            mymemory_email: config.tier2.mymemory_email.clone(),
        };
        let tier2_engines = build_all_engines(&deps);
        let tier3 = Tier3LlmAdapter::new(free_llm, Arc::clone(&clock));

        Self {
            inner: Arc::new(CoreState {
                config: RwLock::new(config),
                public_transport,
                self_hosted_transport,
                clock,
                rng,
                health_store,
                google_gate,
                tier1: RwLock::new(Arc::new(tier1)),
                tier2_engines: RwLock::new(tier2_engines),
                tier3,
                scheduler,
                hedge_runner,
                strategy_memory,
                deduper: InFlightDeduper::new(),
                loaded: AtomicBool::new(false),
                persist_allowed: AtomicBool::new(false),
                load_lock: tokio::sync::Mutex::new(()),
            }),
        }
    }

    pub fn config(&self) -> WaterfallConfig {
        self.inner.snapshot_config()
    }

    /// Hot-updates runtime configuration in place without discarding EMA metrics,
    /// cooldowns, strategy memory, or active single-flight coalescing entries.
    pub fn reconfigure(&self, new_config: WaterfallConfig) {
        let (tier1_changed, mymemory_changed) = {
            let mut cfg = self.inner.config.write();
            let t1_diff = cfg.tier1 != new_config.tier1;
            let mm_diff = cfg.tier2.mymemory_email != new_config.tier2.mymemory_email;
            *cfg = new_config.clone();
            (t1_diff, mm_diff)
        };
        if tier1_changed {
            let new_t1 = self.inner.build_tier1(&new_config);
            *self.inner.tier1.write() = new_t1;
        }
        if mymemory_changed {
            let new_t2 = self.inner.build_tier2(&new_config);
            *self.inner.tier2_engines.write() = new_t2;
        }
    }

    /// Atomically rebinds health persistence to `<new_cache_dir>/free-translate-health.json`
    /// and reloads snapshot state so in-flight writers cannot touch the old directory.
    pub async fn rebind_cache_dir(&self, new_cache_dir: PathBuf) {
        let new_path = new_cache_dir.join("free-translate-health.json");
        self.inner.config.write().persist_path = Some(new_path.clone());
        self.inner.health_store.rebind_path(new_path);
        {
            let _guard = self.inner.load_lock.lock().await;
            self.inner.loaded.store(false, Ordering::Release);
            self.inner.persist_allowed.store(false, Ordering::Release);
        }
        self.inner.ensure_loaded().await;
    }

    /// Clears cooldowns across Tier 1, Tier 2 (`HedgeRunner` / `RequestScheduler` /
    /// `FreeStrategyMemory`), and Tier 3 (`compactBatch` circuit breaker).
    pub async fn reset_cooldowns(&self) {
        self.inner.ensure_loaded().await;
        let cfg = self.inner.snapshot_config();
        *self.inner.tier1.write() = self.inner.build_tier1(&cfg);
        self.inner.hedge_runner.reset_cooldowns();
        self.inner.scheduler.reset_cooldowns();
        self.inner.strategy_memory.reset(None);
        self.inner.tier3.reset_circuits();
        self.inner.persist_snapshot(true);
    }

    pub async fn reset_strategy_memory(&self, provider_id: Option<&str>) {
        self.inner.ensure_loaded().await;
        if let Some(pid) = provider_id {
            self.inner
                .strategy_memory
                .reset(Some(&format!("batch:{pid}")));
        } else {
            self.inner.strategy_memory.reset(None);
        }
        self.inner.persist_snapshot(true);
    }

    pub async fn health_snapshot(&self) -> HealthSnapshot {
        self.inner.ensure_loaded().await;
        let engines = self.inner.tier2_engines_snapshot();
        let providers: Vec<(ProviderId, f64)> = engines
            .iter()
            .map(|e| (Cow::Borrowed(e.id()), e.default_weight()))
            .collect();
        self.inner.hedge_runner.health_snapshot(&providers)
    }

    pub async fn translate(
        &self,
        req: TranslateRequest,
    ) -> Result<TranslateResponse<String>, TranslateError> {
        if req.text.trim().is_empty() {
            return Err(TranslateError::InvalidInput("text must not be empty"));
        }
        if req.cancel.as_ref().is_some_and(|c| c.is_cancelled()) {
            return Err(TranslateError::Cancelled);
        }
        let batch_req = TranslateBatchRequest {
            texts: vec![req.text],
            source_lang: req.source_lang,
            target_lang: req.target_lang,
            priority: req.priority,
            batch_mode: BatchMode::Standard,
            timeout: req.timeout,
            accept_unchanged: req.accept_unchanged,
            cancel: req.cancel,
        };
        let outcome = self
            .execute_batch_slots_internal(batch_req, &req.protected_tokens)
            .await?;
        let mut iter = outcome.slots.into_iter();
        let text = iter
            .next()
            .unwrap_or(Err(TranslateError::InvalidInput("missing slot output")))?;
        let tier_used = outcome.primary_tier_used.unwrap_or(TierKind::Tier2FreePool);
        let provider_id = outcome
            .primary_provider_id
            .unwrap_or(Cow::Borrowed("unknown"));
        Ok(TranslateResponse {
            data: text,
            tier_used,
            provider_id: provider_id.clone(),
            elapsed: outcome.elapsed,
            attempts: vec![AttemptTrace {
                tier: tier_used,
                provider_id,
                status: Some(200),
                category: None,
                elapsed: outcome.elapsed,
                reason: "ok",
            }],
        })
    }

    pub async fn translate_batch(
        &self,
        req: TranslateBatchRequest,
    ) -> Result<TranslateResponse<Vec<String>>, TranslateError> {
        if req.texts.is_empty() {
            return Err(TranslateError::InvalidInput("texts must not be empty"));
        }
        let outcome = self.translate_batch_slots(req).await?;
        let mut results = Vec::with_capacity(outcome.slots.len());
        for slot in outcome.slots {
            results.push(slot?);
        }
        let tier_used = outcome.primary_tier_used.unwrap_or(TierKind::Tier2FreePool);
        let provider_id = outcome
            .primary_provider_id
            .unwrap_or(Cow::Borrowed("unknown"));
        Ok(TranslateResponse {
            data: results,
            tier_used,
            provider_id,
            elapsed: outcome.elapsed,
            attempts: Vec::new(),
        })
    }

    pub async fn translate_batch_slots(
        &self,
        req: TranslateBatchRequest,
    ) -> Result<BatchSlotOutcome, TranslateError> {
        self.execute_batch_slots_internal(req, &[]).await
    }

    async fn execute_batch_slots_internal(
        &self,
        req: TranslateBatchRequest,
        protected_tokens: &[String],
    ) -> Result<BatchSlotOutcome, TranslateError> {
        if req.texts.is_empty() {
            return Err(TranslateError::InvalidInput("texts must not be empty"));
        }
        let caller_cancel = req.cancel.clone().unwrap_or_default();
        if caller_cancel.is_cancelled() {
            return Err(TranslateError::Cancelled);
        }

        self.inner.ensure_loaded().await;
        let cfg = self.inner.snapshot_config();
        let timeout = req.timeout.unwrap_or(cfg.total_timeout);
        let now_ms = self.inner.clock.now_ms();
        let deadline_at_ms = now_ms.saturating_add(timeout.as_millis() as u64);

        let key = sha256_request_key(
            &req.source_lang,
            &req.target_lang,
            &req.batch_mode,
            req.accept_unchanged,
            protected_tokens,
            &req.texts,
        );
        let inner = Arc::clone(&self.inner);
        let shared_timeout = timeout.max(cfg.total_timeout);
        self.inner
            .deduper
            .execute_or_join(
                key,
                caller_cancel,
                deadline_at_ms,
                &self.inner.clock,
                move |shared_cancel| async move {
                    run_waterfall(inner, req, shared_timeout, shared_cancel).await
                },
            )
            .await
    }
}

async fn run_waterfall(
    inner: Arc<CoreState>,
    req: TranslateBatchRequest,
    budget: Duration,
    cancel: CancellationToken,
) -> Result<BatchSlotOutcome, TranslateError> {
    let started = Instant::now();
    let cfg = inner.snapshot_config();
    let start_ms = inner.clock.now_ms();
    let deadline_at_ms = start_ms.saturating_add(budget.as_millis() as u64);
    let slot_count = req.texts.len();

    let mut resolved: Vec<Option<(String, TierKind, ProviderId)>> = vec![None; slot_count];
    let mut defects: Vec<Option<SlotDefect>> = (0..slot_count).map(|_| None).collect();
    let mut summaries = TierSummaries::default();
    let mut immediate_persist = false;

    let tier2_active = cfg.tier2.enabled;
    let tier3_active = cfg.tier3.enabled && inner.tier3.is_available();

    // ---------- Tier 1: DeepL iOS Oneshot REST / self-hosted DeepLX ----------
    let remaining_t1 = deadline_at_ms.saturating_sub(inner.clock.now_ms());
    let tier1_budget_ms = if !tier2_active && !tier3_active {
        remaining_t1
    } else {
        (remaining_t1.saturating_mul(45) / 100).min(TIER1_MAX_BUDGET_MS)
    };
    let tier1_deadline = inner.clock.now_ms().saturating_add(tier1_budget_ms);
    let tier1_client = inner.tier1.read().clone();
    match tier1_client
        .translate_texts(
            &req.texts,
            &req.source_lang,
            &req.target_lang,
            &req.batch_mode,
            tier1_deadline,
        )
        .await
    {
        Tier1Attempt::Translated {
            texts, provider_id, ..
        } if texts.len() == slot_count => {
            for (idx, (src, raw)) in req.texts.iter().zip(texts).enumerate() {
                let repaired = apply_engine_repairs(provider_id, src, &raw);
                if let Some(reason) = validate_slot(
                    src,
                    &repaired,
                    &req.source_lang,
                    &req.target_lang,
                    req.accept_unchanged,
                ) {
                    defects[idx] = Some(SlotDefect::from_validation(provider_id, reason));
                } else {
                    resolved[idx] =
                        Some((repaired, TierKind::Tier1DeepL, Cow::Borrowed(provider_id)));
                }
            }
            summaries.tier1 = format!("{provider_id}:ok");
        }
        Tier1Attempt::Translated { .. } => {
            summaries.tier1 = "tier1:slot-count-mismatch".to_string();
            summaries.saw_error = true;
            summaries.has_non_request_error = true;
        }
        Tier1Attempt::Failed(err) => {
            summaries.tier1 = format!("{}:{}", err.reason(), err.status().unwrap_or(0));
            summaries.merge_retry(err.retry_after());
            summaries.saw_error = true;
            if err.category() != FailureCategory::Request {
                summaries.has_non_request_error = true;
                immediate_persist = true;
            }
        }
        Tier1Attempt::Skipped => {
            summaries.tier1 = "skipped".to_string();
        }
    }

    if cancel.is_cancelled() {
        return Err(TranslateError::Cancelled);
    }

    // ---------- Tier 2: 21 free web engines (pool concurrency 6 + recovery concurrency 8) ----------
    let needs_tier2 = resolved.iter().any(|s| s.is_none());
    if needs_tier2 {
        if !tier2_active {
            summaries.tier2 = "disabled".to_string();
        } else {
            let now_ms = inner.clock.now_ms();
            let remaining_t2 = deadline_at_ms.saturating_sub(now_ms);
            let tier3_reserve_ms = if tier3_active {
                let min_res = remaining_t2.min(TIER3_MIN_RESERVE_MS);
                (remaining_t2 / 3)
                    .clamp(min_res, TIER3_MAX_RESERVE_MS)
                    .min(remaining_t2)
            } else {
                0
            };
            let tier2_budget_ms = if tier3_active {
                remaining_t2
                    .saturating_sub(tier3_reserve_ms)
                    .min(TIER2_MAX_BUDGET_MS)
            } else {
                remaining_t2
            };
            let tier2_deadline = now_ms.saturating_add(tier2_budget_ms);
            run_tier2_stage(
                &inner,
                &cfg,
                &req,
                tier2_deadline,
                &cancel,
                &mut resolved,
                &mut defects,
                &mut summaries,
                &mut immediate_persist,
            )
            .await;
        }
    }

    if cancel.is_cancelled() {
        return Err(TranslateError::Cancelled);
    }

    // ---------- Tier 3: shared Arc<FreeLlmClient> (compactBatch + 5m sentinel circuit) ----------
    let needs_tier3 = resolved.iter().any(|s| s.is_none());
    if needs_tier3 {
        if !cfg.tier3.enabled {
            summaries.tier3 = "disabled".to_string();
        } else if !inner.tier3.is_available() {
            summaries.tier3 = "unavailable".to_string();
        } else {
            let remaining_t3 = deadline_at_ms.saturating_sub(inner.clock.now_ms());
            if remaining_t3 == 0 {
                summaries.tier3 = "budget-exhausted".to_string();
                summaries.saw_error = true;
                summaries.has_non_request_error = true;
            } else {
                run_tier3_stage(
                    &inner,
                    &req,
                    Duration::from_millis(remaining_t3),
                    &cancel,
                    &mut resolved,
                    &mut defects,
                    &mut summaries,
                )
                .await;
            }
        }
    }

    if cancel.is_cancelled() {
        return Err(TranslateError::Cancelled);
    }

    // Finalize outcome: never discard succeeded slots when a subset of slots failed.
    let mut succeeded = 0usize;
    let mut primary_tier_used: Option<TierKind> = None;
    let mut primary_provider_id: Option<ProviderId> = None;
    let mut slots = Vec::with_capacity(slot_count);

    for idx in 0..slot_count {
        if let Some((text, tier, provider)) = resolved[idx].take() {
            succeeded += 1;
            if primary_tier_used.is_none() {
                primary_tier_used = Some(tier);
                primary_provider_id = Some(provider);
            }
            slots.push(Ok(text));
        } else {
            let defect = defects[idx]
                .take()
                .unwrap_or_else(|| SlotDefect::empty("slot unresolved"));
            slots.push(Err(defect.to_translate_error()));
        }
    }

    if succeeded == 0 {
        if immediate_persist {
            inner.persist_snapshot(true);
        }
        if !summaries.saw_error && inner.clock.now_ms() >= deadline_at_ms {
            return Err(TranslateError::DeadlineExceeded {
                retry_after: summaries.earliest_retry_after,
            });
        }
        return Err(TranslateError::AllTiersExhausted {
            tier1: summaries.tier1,
            tier2: summaries.tier2,
            tier3: summaries.tier3,
            earliest_retry_after: summaries.earliest_retry_after,
            all_request_errors: summaries.saw_error && !summaries.has_non_request_error,
        });
    }

    inner.persist_snapshot(immediate_persist);
    Ok(BatchSlotOutcome {
        slots,
        primary_tier_used,
        primary_provider_id,
        elapsed: started.elapsed(),
    })
}

#[allow(clippy::too_many_arguments)]
async fn run_tier2_stage(
    inner: &Arc<CoreState>,
    cfg: &WaterfallConfig,
    req: &TranslateBatchRequest,
    tier2_deadline: u64,
    cancel: &CancellationToken,
    resolved: &mut [Option<(String, TierKind, ProviderId)>],
    defects: &mut [Option<SlotDefect>],
    summaries: &mut TierSummaries,
    immediate_persist: &mut bool,
) {
    let permit = match inner
        .scheduler
        .acquire(
            ScheduleKey::new("free-translate-tier2"),
            req.priority,
            tier2_deadline,
            cancel,
        )
        .await
    {
        Ok(p) => p,
        Err(SchedulerError::Cancelled) => {
            summaries.tier2 = "cancelled".to_string();
            return;
        }
        Err(SchedulerError::DeadlineExceeded) => {
            summaries.tier2 = "budget-exhausted".to_string();
            summaries.saw_error = true;
            summaries.has_non_request_error = true;
            return;
        }
        Err(SchedulerError::Cooldown {
            status,
            retry_after_ms,
        }) => {
            summaries.tier2 = format!("scheduler-cooldown:{status}");
            summaries.merge_retry(Some(Duration::from_millis(retry_after_ms)));
            summaries.saw_error = true;
            summaries.has_non_request_error = true;
            return;
        }
    };
    let mut permit = permit;

    let strict_privacy = matches!(req.batch_mode, BatchMode::StrictPrivacy);
    let engines = inner.tier2_engines_snapshot();
    let supporting: Vec<Arc<dyn TranslationEngine>> = engines
        .into_iter()
        .filter(|e| {
            (!strict_privacy || e.id() != "mymemory")
                && e.supports_direction(&req.source_lang, &req.target_lang)
        })
        .collect();
    if supporting.is_empty() {
        summaries.tier2 = "no-supported-engines".to_string();
        summaries.saw_error = true;
        return;
    }

    let engine_map: Arc<HashMap<&'static str, Arc<dyn TranslationEngine>>> =
        Arc::new(supporting.iter().map(|e| (e.id(), Arc::clone(e))).collect());
    let pending_indices: Vec<usize> = resolved
        .iter()
        .enumerate()
        .filter_map(|(i, s)| s.is_none().then_some(i))
        .collect();

    let mut stage_parts = Vec::new();
    let mut any_ok = false;
    let mut batch_request_excluded: Vec<&'static str> = Vec::new();

    // Step 2a: For multi-slot batches, try native-batch engines through HedgeRunner first.
    if pending_indices.len() > 1 {
        let mut batch_engines: Vec<Arc<dyn TranslationEngine>> = supporting
            .iter()
            .filter(|e| e.as_batch().is_some())
            .filter(|e| {
                let skey = format!("batch:{}", e.id());
                inner.strategy_memory.peek_state(&skey) != StrategyState::Disabled
            })
            .cloned()
            .collect();

        let image_label_slots = match &req.batch_mode {
            BatchMode::Image { label_slots } => label_slots.clone(),
            _ => None,
        };
        let routing_mode =
            if image_label_slots.is_some() && batch_engines.iter().any(|e| e.id() == "google") {
                batch_engines.sort_by_key(|e| if e.id() == "google" { 0 } else { 1 });
                PoolRoutingMode::Sequential
            } else {
                cfg.tier2.pool_routing_mode
            };

        if !batch_engines.is_empty() {
            let batch_candidates: Vec<HedgeCandidate> = batch_engines
                .iter()
                .map(|e| candidate_for_engine(e.as_ref()))
                .collect();
            let texts_arc: Arc<Vec<String>> = Arc::new(
                pending_indices
                    .iter()
                    .map(|&i| req.texts[i].clone())
                    .collect(),
            );
            let source_arc = Arc::new(req.source_lang.clone());
            let target_arc = Arc::new(req.target_lang.clone());
            let labels_arc = Arc::new(image_label_slots);
            let map_for_run = Arc::clone(&engine_map);
            let strategy_for_run = inner.strategy_memory.clone();
            let accept_unchanged = req.accept_unchanged;
            let attempt_ms = TIER2_DEFAULT_ATTEMPT_MS
                .min(tier2_deadline.saturating_sub(inner.clock.now_ms()).max(1));

            let batch_res = inner
                .hedge_runner
                .execute(
                    &batch_candidates,
                    HedgeAttemptOptions {
                        mode: routing_mode,
                        attempt_timeout: Duration::from_millis(attempt_ms),
                        deadline_at_ms: tier2_deadline,
                        cancel: cancel.clone(),
                        outer_lease: None,
                    },
                    move |provider_id, branch_cancel, lease, attempt_timeout| {
                        let map_for_run = Arc::clone(&map_for_run);
                        let texts_arc = Arc::clone(&texts_arc);
                        let source_arc = Arc::clone(&source_arc);
                        let target_arc = Arc::clone(&target_arc);
                        let labels_arc = Arc::clone(&labels_arc);
                        let strategy_for_run = strategy_for_run.clone();
                        Box::pin(async move {
                            let Some(engine) = map_for_run.get(provider_id) else {
                                return Err(EngineError::classified(
                                    provider_id,
                                    FailureCategory::Request,
                                    None,
                                    None,
                                    "engine missing",
                                ));
                            };
                            let Some(batch_engine) = engine.as_batch() else {
                                return Err(EngineError::classified(
                                    provider_id,
                                    FailureCategory::Request,
                                    None,
                                    None,
                                    "engine lacks native batch",
                                ));
                            };
                            let skey = format!("batch:{provider_id}");
                            let strategy_lease = strategy_for_run.acquire_strategy(&skey);
                            let used_state = strategy_lease.state();
                            let ctx = EngineContext {
                                source_lang: &source_arc,
                                target_lang: &target_arc,
                                attempt_timeout,
                                deadline_at_ms: tier2_deadline,
                                cancel: branch_cancel,
                                lease,
                                strict_lines: true,
                                split_lines: false,
                            };
                            let result = batch_engine
                                .translate_native_batch(&texts_arc, labels_arc.as_deref(), &ctx)
                                .await;
                            match result {
                                Ok(raw_slots) if raw_slots.len() == texts_arc.len() => {
                                    let repaired: Vec<String> = texts_arc
                                        .iter()
                                        .zip(raw_slots.iter())
                                        .map(|(src, dst)| {
                                            apply_engine_repairs(provider_id, src, dst)
                                        })
                                        .collect();
                                    let all_valid =
                                        texts_arc.iter().zip(repaired.iter()).all(|(src, dst)| {
                                            validate_slot(
                                                src,
                                                dst,
                                                &source_arc,
                                                &target_arc,
                                                accept_unchanged,
                                            )
                                            .is_none()
                                        });
                                    if all_valid {
                                        strategy_for_run.record_success(&skey, used_state);
                                    }
                                    Ok(repaired)
                                }
                                Ok(_) => {
                                    strategy_for_run
                                        .record_failure(&skey, StrategyFailureKind::Alignment);
                                    Err(EngineError::structural(
                                        provider_id,
                                        "native batch length mismatch",
                                    ))
                                }
                                Err(err) => {
                                    if matches!(err, EngineError::AttemptTimeout(_)) {
                                        strategy_for_run
                                            .record_failure(&skey, StrategyFailureKind::Timeout);
                                    } else if matches!(
                                        err,
                                        EngineError::Classified {
                                            native_batch_structural: true,
                                            ..
                                        }
                                    ) {
                                        strategy_for_run
                                            .record_failure(&skey, StrategyFailureKind::Alignment);
                                    }
                                    Err(err)
                                }
                            }
                        })
                    },
                )
                .await;

            match batch_res {
                Ok(success) => {
                    any_ok = true;
                    stage_parts.push(format!("{}:batch", success.provider_id));
                    for (local_idx, raw_dst) in success.value.into_iter().enumerate() {
                        let orig_idx = pending_indices[local_idx];
                        let src = &req.texts[orig_idx];
                        if let Some(reason) = validate_slot(
                            src,
                            &raw_dst,
                            &req.source_lang,
                            &req.target_lang,
                            req.accept_unchanged,
                        ) {
                            defects[orig_idx] =
                                Some(SlotDefect::from_validation(success.provider_id, reason));
                        } else {
                            resolved[orig_idx] = Some((
                                raw_dst,
                                TierKind::Tier2FreePool,
                                Cow::Borrowed(success.provider_id),
                            ));
                        }
                    }
                }
                Err(herr) => {
                    record_hedge_error(summaries, immediate_persist, &mut stage_parts, &herr);
                    for detail in &herr.failures {
                        if detail.category == FailureCategory::Request {
                            batch_request_excluded.push(detail.provider_id);
                        }
                    }
                }
            }
        }
    }

    // Step 2b: Single-slot path and bounded-concurrency (8) recovery/batch-split pass.
    let remaining_indices: Vec<usize> = resolved
        .iter()
        .enumerate()
        .filter_map(|(i, s)| s.is_none().then_some(i))
        .collect();

    if !remaining_indices.is_empty() && !cancel.is_cancelled() {
        let all_candidates: Arc<Vec<HedgeCandidate>> = Arc::new(
            supporting
                .iter()
                .map(|e| candidate_for_engine(e.as_ref()))
                .collect(),
        );
        let sem = Arc::new(Semaphore::new(RECOVERY_CONCURRENCY));
        let mut handles = Vec::with_capacity(remaining_indices.len());

        for orig_idx in remaining_indices {
            let sem = Arc::clone(&sem);
            let runner = inner.hedge_runner.clone();
            let clock = Arc::clone(&inner.clock);
            let engine_map = Arc::clone(&engine_map);
            let all_candidates = Arc::clone(&all_candidates);
            let src_text = req.texts[orig_idx].clone();
            let source_lang = req.source_lang.clone();
            let target_lang = req.target_lang.clone();
            let accept_unchanged = req.accept_unchanged;
            let routing_mode = cfg.tier2.pool_routing_mode;
            let exclude = defects[orig_idx].as_ref().and_then(|d| d.exclude_provider);
            let batch_excluded = batch_request_excluded.clone();
            let branch_cancel = cancel.child_token();

            handles.push(tokio::spawn(async move {
                let Ok(_slot_permit) = sem.acquire_owned().await else {
                    return (orig_idx, Err(None));
                };
                if branch_cancel.is_cancelled() {
                    return (orig_idx, Err(None));
                }
                let mut filtered: Vec<HedgeCandidate> = all_candidates
                    .iter()
                    .filter(|c| exclude != Some(c.id) && !batch_excluded.contains(&c.id))
                    .cloned()
                    .collect();
                if filtered.is_empty() {
                    // Only one supporting engine existed; keep defect if it already failed validation.
                    return (orig_idx, Err(None));
                }
                // Deterministic order only if Sequential mode; otherwise HedgeRunner uses EMA/balanced.
                if routing_mode == PoolRoutingMode::Sequential {
                    filtered.shrink_to_fit();
                }
                let attempt_ms = TIER2_DEFAULT_ATTEMPT_MS
                    .min(tier2_deadline.saturating_sub(clock.now_ms()).max(1));
                let res = runner
                    .execute(
                        &filtered,
                        HedgeAttemptOptions {
                            mode: routing_mode,
                            attempt_timeout: Duration::from_millis(attempt_ms),
                            deadline_at_ms: tier2_deadline,
                            cancel: branch_cancel,
                            outer_lease: None,
                        },
                        move |provider_id, attempt_cancel, lease, attempt_timeout| {
                            let engine_map = Arc::clone(&engine_map);
                            let src_text = src_text.clone();
                            let source_lang = source_lang.clone();
                            let target_lang = target_lang.clone();
                            Box::pin(async move {
                                let Some(engine) = engine_map.get(provider_id) else {
                                    return Err(EngineError::classified(
                                        provider_id,
                                        FailureCategory::Request,
                                        None,
                                        None,
                                        "engine missing",
                                    ));
                                };
                                let ctx = EngineContext {
                                    source_lang: &source_lang,
                                    target_lang: &target_lang,
                                    attempt_timeout,
                                    deadline_at_ms: tier2_deadline,
                                    cancel: attempt_cancel,
                                    lease,
                                    strict_lines: true,
                                    split_lines: false,
                                };
                                let raw = engine.translate_scalar(&src_text, &ctx).await?;
                                let repaired = apply_engine_repairs(provider_id, &src_text, &raw);
                                if let Some(reason) = validate_slot(
                                    &src_text,
                                    &repaired,
                                    &source_lang,
                                    &target_lang,
                                    accept_unchanged,
                                ) {
                                    return Err(EngineError::classified(
                                        provider_id,
                                        FailureCategory::Request,
                                        None,
                                        None,
                                        reason,
                                    ));
                                }
                                Ok(repaired)
                            })
                        },
                    )
                    .await;
                (orig_idx, res.map_err(Some))
            }));
        }

        for handle in handles {
            match handle.await {
                Ok((orig_idx, Ok(success))) => {
                    any_ok = true;
                    resolved[orig_idx] = Some((
                        success.value,
                        TierKind::Tier2FreePool,
                        Cow::Borrowed(success.provider_id),
                    ));
                    defects[orig_idx] = None;
                    stage_parts.push(format!("{}:ok", success.provider_id));
                }
                Ok((orig_idx, Err(Some(herr)))) => {
                    record_hedge_error(summaries, immediate_persist, &mut stage_parts, &herr);
                    if defects[orig_idx].is_none() {
                        defects[orig_idx] = Some(defect_from_hedge_error(&herr));
                    } else if let Some(last) = herr.failures.last() {
                        defects[orig_idx] = Some(SlotDefect {
                            exclude_provider: Some(last.provider_id),
                            last_provider: Cow::Borrowed(last.provider_id),
                            category: last.category,
                            status: last.status,
                            retry_after: herr.earliest_retry_after,
                            reason: last.reason,
                        });
                    }
                }
                Ok((_orig_idx, Err(None))) => {}
                Err(_) => {
                    summaries.saw_error = true;
                    summaries.has_non_request_error = true;
                }
            }
        }
    }

    if any_ok {
        permit.finish_ok();
    } else {
        permit.finish_error(None, summaries.earliest_retry_after);
    }

    summaries.tier2 = if stage_parts.is_empty() {
        "exhausted".to_string()
    } else {
        stage_parts
            .into_iter()
            .take(6)
            .collect::<Vec<_>>()
            .join(",")
    };
}

async fn run_tier3_stage(
    inner: &Arc<CoreState>,
    req: &TranslateBatchRequest,
    budget: Duration,
    cancel: &CancellationToken,
    resolved: &mut [Option<(String, TierKind, ProviderId)>],
    defects: &mut [Option<SlotDefect>],
    summaries: &mut TierSummaries,
) {
    let pending: Vec<usize> = resolved
        .iter()
        .enumerate()
        .filter_map(|(i, s)| s.is_none().then_some(i))
        .collect();
    if pending.is_empty() {
        return;
    }

    let deadline = Instant::now() + budget;
    let texts: Vec<String> = pending.iter().map(|&i| req.texts[i].clone()).collect();
    let mut retry_indices: Vec<usize> = Vec::new();
    let mut stage_parts = Vec::new();

    let allow_unvetted = !matches!(req.batch_mode, BatchMode::StrictPrivacy);

    if texts.len() > 1 {
        match inner
            .tier3
            .translate_batch(
                &texts,
                &req.source_lang,
                &req.target_lang,
                budget,
                Some(cancel.clone()),
                allow_unvetted,
            )
            .await
        {
            Ok(batch) if batch.texts.len() == pending.len() => {
                stage_parts.push(format!("{}:batch", batch.provider_id));
                for (&orig_idx, raw_dst) in pending.iter().zip(batch.texts) {
                    let src = &req.texts[orig_idx];
                    let repaired = apply_engine_repairs(batch.provider_id.as_ref(), src, &raw_dst);
                    if let Some(reason) = validate_slot(
                        src,
                        &repaired,
                        &req.source_lang,
                        &req.target_lang,
                        req.accept_unchanged,
                    ) {
                        defects[orig_idx] = Some(SlotDefect {
                            exclude_provider: None,
                            last_provider: batch.provider_id.clone(),
                            category: FailureCategory::Request,
                            status: None,
                            retry_after: None,
                            reason,
                        });
                        retry_indices.push(orig_idx);
                    } else {
                        resolved[orig_idx] = Some((
                            repaired,
                            TierKind::Tier3KeylessLlm,
                            batch.provider_id.clone(),
                        ));
                        defects[orig_idx] = None;
                    }
                }
            }
            Ok(_) => {
                summaries.saw_error = true;
                retry_indices.extend(pending.iter().copied());
            }
            Err(err) if err.structural => {
                stage_parts.push(err.summary.clone());
                summaries.saw_error = true;
                retry_indices.extend(pending.iter().copied());
            }
            Err(err) => {
                record_tier3_error(summaries, &mut stage_parts, &err);
                for &orig_idx in &pending {
                    defects[orig_idx] = Some(defect_from_tier3_error(&err));
                }
            }
        }
    } else {
        retry_indices.extend(pending.iter().copied());
    }

    if !retry_indices.is_empty() && !cancel.is_cancelled() {
        let sem = Arc::new(Semaphore::new(RECOVERY_CONCURRENCY));
        let mut handles = Vec::with_capacity(retry_indices.len());
        for orig_idx in retry_indices {
            let sem = Arc::clone(&sem);
            let tier3 = inner.tier3.clone();
            let src = req.texts[orig_idx].clone();
            let source_lang = req.source_lang.clone();
            let target_lang = req.target_lang.clone();
            let accept_unchanged = req.accept_unchanged;
            let branch_cancel = cancel.child_token();

            handles.push(tokio::spawn(async move {
                let Ok(_permit) = sem.acquire_owned().await else {
                    return (orig_idx, None);
                };
                let rem = deadline.saturating_duration_since(Instant::now());
                if rem.is_zero() || branch_cancel.is_cancelled() {
                    return (orig_idx, None);
                }
                let res = tier3
                    .translate_scalar(
                        &src,
                        &source_lang,
                        &target_lang,
                        rem,
                        Some(branch_cancel),
                        allow_unvetted,
                    )
                    .await;
                let out = match res {
                    Ok(ok) => {
                        let repaired =
                            apply_engine_repairs(ok.provider_id.as_ref(), &src, &ok.text);
                        if let Some(reason) = validate_slot(
                            &src,
                            &repaired,
                            &source_lang,
                            &target_lang,
                            accept_unchanged,
                        ) {
                            Err(Tier3Error {
                                provider_id: ok.provider_id.clone(),
                                category: FailureCategory::Request,
                                status: None,
                                retry_after: None,
                                reason,
                                summary: format!("{}:{}", ok.provider_id, reason),
                                all_request_errors: true,
                                cancelled: false,
                                structural: false,
                            })
                        } else {
                            Ok((repaired, ok.provider_id))
                        }
                    }
                    Err(err) => Err(err),
                };
                (orig_idx, Some(out))
            }));
        }

        for handle in handles {
            match handle.await {
                Ok((orig_idx, Some(Ok((text, provider_id))))) => {
                    stage_parts.push(format!("{provider_id}:ok"));
                    resolved[orig_idx] = Some((text, TierKind::Tier3KeylessLlm, provider_id));
                    defects[orig_idx] = None;
                }
                Ok((orig_idx, Some(Err(err)))) => {
                    record_tier3_error(summaries, &mut stage_parts, &err);
                    defects[orig_idx] = Some(defect_from_tier3_error(&err));
                }
                Ok((_, None)) => {}
                Err(_) => {
                    summaries.saw_error = true;
                    summaries.has_non_request_error = true;
                }
            }
        }
    }

    summaries.tier3 = if stage_parts.is_empty() {
        "exhausted".to_string()
    } else {
        stage_parts
            .into_iter()
            .take(6)
            .collect::<Vec<_>>()
            .join(",")
    };
}

fn record_hedge_error(
    summaries: &mut TierSummaries,
    immediate_persist: &mut bool,
    stage_parts: &mut Vec<String>,
    herr: &HedgeError,
) {
    summaries.saw_error = true;
    summaries.merge_retry(herr.earliest_retry_after);
    if !herr.all_request_errors || herr.timed_out {
        summaries.has_non_request_error = true;
    }
    if herr
        .failures
        .iter()
        .any(|f| f.category != FailureCategory::Request)
    {
        *immediate_persist = true;
    }
    for detail in herr.failures.iter().take(4) {
        stage_parts.push(format!(
            "{}:{}",
            detail.provider_id,
            detail.status.unwrap_or(0)
        ));
    }
    if herr.failures.is_empty() {
        if herr.timed_out {
            stage_parts.push("timeout".to_string());
        } else {
            stage_parts.push("all-cooling".to_string());
        }
    }
}

fn defect_from_hedge_error(herr: &HedgeError) -> SlotDefect {
    if let Some(last) = herr.failures.last() {
        SlotDefect {
            exclude_provider: Some(last.provider_id),
            last_provider: Cow::Borrowed(last.provider_id),
            category: last.category,
            status: last.status,
            retry_after: herr.earliest_retry_after,
            reason: last.reason,
        }
    } else if herr.timed_out {
        SlotDefect {
            exclude_provider: None,
            last_provider: Cow::Borrowed("tier2_pool"),
            category: FailureCategory::Unavailable,
            status: None,
            retry_after: herr.earliest_retry_after,
            reason: "tier2 timed out",
        }
    } else {
        SlotDefect {
            exclude_provider: None,
            last_provider: Cow::Borrowed("tier2_pool"),
            category: FailureCategory::Unavailable,
            status: None,
            retry_after: herr.earliest_retry_after,
            reason: "tier2 providers cooling",
        }
    }
}

fn record_tier3_error(
    summaries: &mut TierSummaries,
    stage_parts: &mut Vec<String>,
    err: &Tier3Error,
) {
    summaries.saw_error = true;
    summaries.merge_retry(err.retry_after);
    if !err.all_request_errors {
        summaries.has_non_request_error = true;
    }
    stage_parts.push(err.summary.clone());
}

fn defect_from_tier3_error(err: &Tier3Error) -> SlotDefect {
    SlotDefect {
        exclude_provider: None,
        last_provider: err.provider_id.clone(),
        category: err.category,
        status: err.status,
        retry_after: err.retry_after,
        reason: err.reason,
    }
}
