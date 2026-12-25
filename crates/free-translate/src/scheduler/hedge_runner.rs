use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap, HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use tokio::sync::{Notify, oneshot};
use tokio_util::sync::CancellationToken;

use crate::error::EngineError;
use crate::ports::{BoxFuture, SharedClock, SharedRng, SystemClock, SystemRng};
use crate::scheduler::routing_policy::{
    FreeRoutingPolicy, MAX_FAILURES, MAX_HEALTH_ENTRIES, ProviderPerf, WeightedCandidate,
    dynamic_weight, effective_weight, hedge_delay_ms, observe_performance, select_weighted,
};
use crate::types::{
    FailureCategory, HealthSnapshot, PersistedMetrics, PoolRoutingMode, ProviderId, TransportLease,
};

const INITIAL_HEDGE_CREDIT_TENTHS: u32 = 10;
const HEDGE_CREDIT_COST_TENTHS: u32 = 10;
const HEDGE_CREDIT_REFILL_TENTHS: u32 = 2;

#[derive(Debug, Clone)]
pub struct HedgeConfig {
    pub pool_concurrency: usize,
}

impl Default for HedgeConfig {
    fn default() -> Self {
        Self {
            pool_concurrency: 6,
        }
    }
}

#[derive(Debug, Clone)]
pub struct HedgeCandidate {
    pub id: &'static str,
    pub label: &'static str,
    pub base_weight: f64,
    pub max_concurrency: usize,
    pub min_interval: Duration,
}

#[derive(Clone)]
pub struct HedgeAttemptOptions {
    pub mode: PoolRoutingMode,
    pub attempt_timeout: Duration,
    pub deadline_at_ms: u64,
    pub cancel: CancellationToken,
    pub outer_lease: Option<TransportLease>,
}

#[derive(Debug, Clone)]
pub struct HedgeSuccess<T> {
    pub provider_id: &'static str,
    pub value: T,
    pub elapsed: Duration,
}

#[derive(Debug, Clone)]
pub struct HedgeFailureDetail {
    pub provider_id: &'static str,
    pub category: FailureCategory,
    pub status: Option<u16>,
    pub reason: &'static str,
}

#[derive(Debug, Clone)]
pub struct HedgeError {
    pub failures: Vec<HedgeFailureDetail>,
    pub earliest_retry_after: Option<Duration>,
    pub timed_out: bool,
    pub cancelled: bool,
    pub all_request_errors: bool,
}

#[derive(Debug, Clone)]
struct ProviderHealth {
    generation: u64,
    retry_at_ms: u64,
    failures: u32,
    category: FailureCategory,
    active: usize,
    probing: bool,
    next_attempt_at_ms: u64,
    last_used_ms: u64,
    perf: Option<ProviderPerf>,
}

impl Default for ProviderHealth {
    fn default() -> Self {
        Self {
            generation: 0,
            retry_at_ms: 0,
            failures: 0,
            category: FailureCategory::Unavailable,
            active: 0,
            probing: false,
            next_attempt_at_ms: 0,
            last_used_ms: 0,
            perf: None,
        }
    }
}

struct PoolState {
    active_permits: usize,
    max_permits: usize,
    next_waiter_id: u64,
    next_seq: u64,
    waiters: HashMap<u64, oneshot::Sender<PoolPermit>>,
    wait_heap: BinaryHeap<Reverse<(u64, u64, u64)>>,
}

struct HedgeInner {
    config: HedgeConfig,
    policy: FreeRoutingPolicy,
    clock: SharedClock,
    rng: SharedRng,
    pool: Mutex<PoolState>,
    health: Mutex<HashMap<String, ProviderHealth>>,
    availability_notify: Notify,
    hedge_credit_tenths: AtomicU32,
    hedge_active: AtomicBool,
}

struct PoolPermit {
    inner: Arc<HedgeInner>,
    released: bool,
}

impl PoolPermit {
    fn new(inner: Arc<HedgeInner>) -> Self {
        Self {
            inner,
            released: false,
        }
    }
}

impl Drop for PoolPermit {
    fn drop(&mut self) {
        if self.released {
            return;
        }
        self.released = true;
        loop {
            let candidate = {
                let mut pool = self.inner.pool.lock();
                let mut next_sender = None;
                while let Some(Reverse((_, _, waiter_id))) = pool.wait_heap.pop() {
                    if let Some(tx) = pool.waiters.remove(&waiter_id) {
                        next_sender = Some(tx);
                        break;
                    }
                }
                if next_sender.is_none() {
                    pool.active_permits = pool.active_permits.saturating_sub(1);
                    return;
                }
                next_sender
            };

            if let Some(tx) = candidate {
                let permit = PoolPermit::new(Arc::clone(&self.inner));
                match tx.send(permit) {
                    Ok(()) => return,
                    Err(mut returned) => {
                        returned.released = true;
                    }
                }
            }
        }
    }
}

struct HedgeActiveGuard {
    inner: Arc<HedgeInner>,
}

impl Drop for HedgeActiveGuard {
    fn drop(&mut self) {
        self.inner.hedge_active.store(false, Ordering::Release);
    }
}

/// Held until both the spawned attempt task AND every cloned `TransportLease`
/// (e.g. underlying streaming response body) are dropped.
struct AttemptLeaseGuard {
    inner: Arc<HedgeInner>,
    provider_id: &'static str,
    probing: bool,
    permit: Option<PoolPermit>,
    hedge_guard: Mutex<Option<Arc<HedgeActiveGuard>>>,
    _outer_lease: Option<TransportLease>,
}

impl Drop for AttemptLeaseGuard {
    fn drop(&mut self) {
        {
            let mut health = self.inner.health.lock();
            if let Some(entry) = health.get_mut(self.provider_id) {
                entry.active = entry.active.saturating_sub(1);
                if self.probing {
                    entry.probing = false;
                }
            }
        }
        let _ = self.permit.take();
        self.inner.availability_notify.notify_waiters();
        let _ = self.hedge_guard.lock().take();
    }
}

struct SpawnedAttempt<T> {
    provider_id: &'static str,
    cancel: CancellationToken,
    lease_guard: Arc<AttemptLeaseGuard>,
    result_rx: oneshot::Receiver<Result<T, EngineError>>,
}

/// Pool-level hedging runner with deadline-ordered wait queue, atomic credit tenths,
/// delayed `TransportLease` release, and `generation`-guarded cooldown updates.
#[derive(Clone)]
pub struct HedgeRunner {
    inner: Arc<HedgeInner>,
}

impl Default for HedgeRunner {
    fn default() -> Self {
        Self::new(HedgeConfig::default())
    }
}

impl std::fmt::Debug for HedgeRunner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HedgeRunner")
            .field("config", &self.inner.config)
            .field(
                "hedge_credit_tenths",
                &self.inner.hedge_credit_tenths.load(Ordering::Acquire),
            )
            .field(
                "hedge_active",
                &self.inner.hedge_active.load(Ordering::Acquire),
            )
            .finish()
    }
}

impl HedgeRunner {
    pub fn new(config: HedgeConfig) -> Self {
        Self::with_deps(
            config,
            FreeRoutingPolicy::new(),
            Arc::new(SystemClock),
            Arc::new(SystemRng),
        )
    }

    pub fn with_deps(
        config: HedgeConfig,
        policy: FreeRoutingPolicy,
        clock: SharedClock,
        rng: SharedRng,
    ) -> Self {
        let max_permits = config.pool_concurrency.max(1);
        Self {
            inner: Arc::new(HedgeInner {
                config,
                policy,
                clock,
                rng,
                pool: Mutex::new(PoolState {
                    active_permits: 0,
                    max_permits,
                    next_waiter_id: 1,
                    next_seq: 1,
                    waiters: HashMap::new(),
                    wait_heap: BinaryHeap::new(),
                }),
                health: Mutex::new(HashMap::new()),
                availability_notify: Notify::new(),
                hedge_credit_tenths: AtomicU32::new(INITIAL_HEDGE_CREDIT_TENTHS),
                hedge_active: AtomicBool::new(false),
            }),
        }
    }

    pub fn config(&self) -> &HedgeConfig {
        &self.inner.config
    }

    pub fn hedge_credit_tenths(&self) -> u32 {
        self.inner.hedge_credit_tenths.load(Ordering::Acquire)
    }

    pub fn is_hedge_active(&self) -> bool {
        self.inner.hedge_active.load(Ordering::Acquire)
    }

    pub fn active_permits(&self) -> usize {
        self.inner.pool.lock().active_permits
    }

    /// Atomically consumes `10` tenths (`1.0`) of hedge credit if available.
    pub fn try_consume_hedge_credit(&self) -> bool {
        self.inner
            .hedge_credit_tenths
            .try_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                current.checked_sub(HEDGE_CREDIT_COST_TENTHS)
            })
            .is_ok()
    }

    /// Refills hedge credit by `+2` tenths (`+0.2`), capped at `10`.
    pub fn refill_hedge_credit(&self) {
        let _ = self.inner.hedge_credit_tenths.try_update(
            Ordering::AcqRel,
            Ordering::Acquire,
            |current| {
                Some(
                    current
                        .saturating_add(HEDGE_CREDIT_REFILL_TENTHS)
                        .min(INITIAL_HEDGE_CREDIT_TENTHS),
                )
            },
        );
    }

    pub fn reset_cooldowns(&self) {
        let mut health = self.inner.health.lock();
        for entry in health.values_mut() {
            entry.generation = entry.generation.wrapping_add(1);
            entry.retry_at_ms = 0;
            entry.failures = 0;
            entry.probing = false;
            entry.next_attempt_at_ms = 0;
        }
        drop(health);
        self.inner.availability_notify.notify_waiters();
    }

    pub fn export_persisted_metrics(&self) -> BTreeMap<String, PersistedMetrics> {
        let health = self.inner.health.lock();
        health
            .iter()
            .filter(|(_, entry)| {
                entry.failures > 0 || entry.perf.is_some() || entry.retry_at_ms > 0
            })
            .map(|(id, entry)| {
                (
                    id.clone(),
                    PersistedMetrics {
                        reliability: entry.perf.map(|p| p.reliability),
                        latency_ms: entry.perf.map(|p| p.latency_ms),
                        observed_at_ms: entry.perf.map(|p| p.observed_at_ms).unwrap_or(0),
                        last_used_ms: entry.last_used_ms,
                        failures: entry.failures,
                        generation: entry.generation,
                        retry_at_ms: entry.retry_at_ms,
                    },
                )
            })
            .collect()
    }

    pub fn load_persisted_metrics(&self, persisted: BTreeMap<String, PersistedMetrics>) {
        let mut health = self.inner.health.lock();
        for (id, item) in persisted {
            let perf = match (item.reliability, item.latency_ms) {
                (Some(reliability), Some(latency_ms)) => Some(ProviderPerf {
                    reliability,
                    latency_ms,
                    observed_at_ms: item.observed_at_ms,
                }),
                _ => None,
            };
            health.entry(id).or_insert_with(|| ProviderHealth {
                generation: item.generation,
                retry_at_ms: item.retry_at_ms,
                failures: item.failures.min(MAX_FAILURES),
                category: FailureCategory::Unavailable,
                active: 0,
                probing: false,
                next_attempt_at_ms: 0,
                last_used_ms: item.last_used_ms,
                perf,
            });
        }
        enforce_health_cap(&mut health);
    }

    pub fn health_snapshot(&self, providers: &[(ProviderId, f64)]) -> HealthSnapshot {
        let now_ms = self.inner.clock.now_ms();
        let persisted = self.export_persisted_metrics();
        let map: HashMap<String, PersistedMetrics> = persisted.into_iter().collect();
        self.inner.policy.weight_snapshot(providers, &map, now_ms)
    }

    pub async fn execute<T, F>(
        &self,
        candidates: &[HedgeCandidate],
        options: HedgeAttemptOptions,
        run: F,
    ) -> Result<HedgeSuccess<T>, HedgeError>
    where
        T: Send + 'static,
        F: Fn(
                &'static str,
                CancellationToken,
                TransportLease,
                Duration,
            ) -> BoxFuture<'static, Result<T, EngineError>>
            + Send
            + Sync
            + 'static,
    {
        let run = Arc::new(run);
        let started_wall = Instant::now();
        let mut attempted: HashSet<&'static str> = HashSet::new();
        let mut failures: Vec<HedgeFailureDetail> = Vec::new();
        let mut failure_categories: HashMap<&'static str, FailureCategory> = HashMap::new();
        let mut owned_permit: Option<PoolPermit> = None;
        let mut hedged_this_call = false;

        loop {
            if options.cancel.is_cancelled() {
                return Err(HedgeError {
                    failures,
                    earliest_retry_after: None,
                    timed_out: false,
                    cancelled: true,
                    all_request_errors: false,
                });
            }

            let now_ms = self.inner.clock.now_ms();
            if now_ms >= options.deadline_at_ms {
                return Err(build_error(
                    &self.inner,
                    candidates,
                    failures,
                    &failure_categories,
                    true,
                    false,
                    now_ms,
                ));
            }
            let remaining_ms = options.deadline_at_ms.saturating_sub(now_ms);

            let pending: Vec<&HedgeCandidate> = candidates
                .iter()
                .filter(|c| !attempted.contains(c.id))
                .collect();
            if pending.is_empty() {
                return Err(build_error(
                    &self.inner,
                    candidates,
                    failures,
                    &failure_categories,
                    false,
                    false,
                    now_ms,
                ));
            }

            let ready = self.ready_candidates(&pending, now_ms);
            if ready.is_empty() {
                let waiting_wait_ms = self.min_non_cooling_wait_ms(&pending, now_ms, remaining_ms);
                let Some(wait_ms) = waiting_wait_ms else {
                    return Err(build_error(
                        &self.inner,
                        candidates,
                        failures,
                        &failure_categories,
                        false,
                        false,
                        now_ms,
                    ));
                };
                // Never hold a pool permit while waiting on single-provider interval or concurrency.
                let _ = owned_permit.take();
                let notified = self.inner.availability_notify.notified();
                tokio::pin!(notified);
                tokio::select! {
                    _ = options.cancel.cancelled() => {
                        return Err(HedgeError {
                            failures,
                            earliest_retry_after: None,
                            timed_out: false,
                            cancelled: true,
                            all_request_errors: false,
                        });
                    }
                    _ = &mut notified => {}
                    _ = tokio::time::sleep(Duration::from_millis(wait_ms.max(1))) => {}
                }
                continue;
            }

            if owned_permit.is_none() {
                match self
                    .acquire_pool_permit(options.deadline_at_ms, &options.cancel)
                    .await
                {
                    Ok(permit) => {
                        owned_permit = Some(permit);
                        continue;
                    }
                    Err(is_cancelled) => {
                        return Err(build_error(
                            &self.inner,
                            candidates,
                            failures,
                            &failure_categories,
                            !is_cancelled,
                            is_cancelled,
                            self.inner.clock.now_ms(),
                        ));
                    }
                }
            }

            let Some(primary_cand) = self.choose(&ready, options.mode, now_ms) else {
                continue;
            };
            let Some(primary_permit) = owned_permit.take() else {
                continue;
            };

            let primary_perf = self.perf_of(primary_cand.id);
            let delay_ms = hedge_delay_ms(primary_perf);
            let attempt_ms = (options.attempt_timeout.as_millis() as u64).min(remaining_ms);
            let can_hedge = options.mode == PoolRoutingMode::Balanced
                && !hedged_this_call
                && !self.is_hedge_active()
                && self.hedge_credit_tenths() >= HEDGE_CREDIT_COST_TENTHS
                && pending.len() > 1
                && delay_ms < attempt_ms;

            attempted.insert(primary_cand.id);
            let mut primary = self.spawn_attempt(
                primary_cand,
                primary_permit,
                Duration::from_millis(attempt_ms),
                remaining_ms < options.attempt_timeout.as_millis() as u64,
                &options,
                Arc::clone(&run),
            );

            if !can_hedge {
                match (&mut primary.result_rx).await {
                    Ok(Ok(value)) => {
                        self.refill_hedge_credit();
                        return Ok(HedgeSuccess {
                            provider_id: primary.provider_id,
                            value,
                            elapsed: started_wall.elapsed(),
                        });
                    }
                    Ok(Err(err)) => {
                        if options.cancel.is_cancelled() {
                            return Err(HedgeError {
                                failures,
                                earliest_retry_after: None,
                                timed_out: false,
                                cancelled: true,
                                all_request_errors: false,
                            });
                        }
                        failure_categories.insert(primary.provider_id, err.category());
                        failures.push(HedgeFailureDetail {
                            provider_id: primary.provider_id,
                            category: err.category(),
                            status: err.status(),
                            reason: err.reason(),
                        });
                    }
                    Err(_) => {}
                }
                continue;
            }

            let primary_res = tokio::select! {
                res = &mut primary.result_rx => Some(res),
                _ = tokio::time::sleep(Duration::from_millis(delay_ms)) => None,
            };

            if let Some(res) = primary_res {
                match res {
                    Ok(Ok(value)) => {
                        self.refill_hedge_credit();
                        return Ok(HedgeSuccess {
                            provider_id: primary.provider_id,
                            value,
                            elapsed: started_wall.elapsed(),
                        });
                    }
                    Ok(Err(err)) => {
                        if options.cancel.is_cancelled() {
                            return Err(HedgeError {
                                failures,
                                earliest_retry_after: None,
                                timed_out: false,
                                cancelled: true,
                                all_request_errors: false,
                            });
                        }
                        failure_categories.insert(primary.provider_id, err.category());
                        failures.push(HedgeFailureDetail {
                            provider_id: primary.provider_id,
                            category: err.category(),
                            status: err.status(),
                            reason: err.reason(),
                        });
                    }
                    Err(_) => {}
                }
                continue;
            }

            // Hedge delay elapsed; verify alternative, free pool slot, active flag, and credit.
            let now_ms = self.inner.clock.now_ms();
            let pending_after: Vec<&HedgeCandidate> = candidates
                .iter()
                .filter(|c| !attempted.contains(c.id))
                .collect();
            let ready_after = self.ready_candidates(&pending_after, now_ms);
            let backup_cand = (!options.cancel.is_cancelled())
                .then(|| self.choose(&ready_after, options.mode, now_ms))
                .flatten();

            let maybe_backup = backup_cand.and_then(|cand| {
                let permit = self.try_acquire_hedge_permit()?;
                if self
                    .inner
                    .hedge_active
                    .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                    .is_err()
                {
                    drop(permit);
                    return None;
                }
                if !self.try_consume_hedge_credit() {
                    self.inner.hedge_active.store(false, Ordering::Release);
                    drop(permit);
                    return None;
                }
                Some((cand, permit))
            });

            let Some((alt_cand, alt_permit)) = maybe_backup else {
                // No spare capacity or credit; continue awaiting primary alone.
                match (&mut primary.result_rx).await {
                    Ok(Ok(value)) => {
                        self.refill_hedge_credit();
                        return Ok(HedgeSuccess {
                            provider_id: primary.provider_id,
                            value,
                            elapsed: started_wall.elapsed(),
                        });
                    }
                    Ok(Err(err)) => {
                        if options.cancel.is_cancelled() {
                            return Err(HedgeError {
                                failures,
                                earliest_retry_after: None,
                                timed_out: false,
                                cancelled: true,
                                all_request_errors: false,
                            });
                        }
                        failure_categories.insert(primary.provider_id, err.category());
                        failures.push(HedgeFailureDetail {
                            provider_id: primary.provider_id,
                            category: err.category(),
                            status: err.status(),
                            reason: err.reason(),
                        });
                    }
                    Err(_) => {}
                }
                continue;
            };

            hedged_this_call = true;
            attempted.insert(alt_cand.id);
            let rem_after = options.deadline_at_ms.saturating_sub(now_ms);
            let alt_attempt_ms = (options.attempt_timeout.as_millis() as u64).min(rem_after);
            let mut backup = self.spawn_attempt(
                alt_cand,
                alt_permit,
                Duration::from_millis(alt_attempt_ms),
                rem_after < options.attempt_timeout.as_millis() as u64,
                &options,
                Arc::clone(&run),
            );
            let hedge_guard = Arc::new(HedgeActiveGuard {
                inner: Arc::clone(&self.inner),
            });
            *primary.lease_guard.hedge_guard.lock() = Some(Arc::clone(&hedge_guard));
            *backup.lease_guard.hedge_guard.lock() = Some(hedge_guard);

            // Race primary and backup: winner cancels loser's token immediately while
            // both TransportLeases stay held until underlying streams finish dropping.
            let (first_is_primary, first_res) = tokio::select! {
                r = &mut primary.result_rx => (true, r),
                r = &mut backup.result_rx => (false, r),
            };

            if let Ok(Ok(value)) = first_res {
                let winner_id = if first_is_primary {
                    backup.cancel.cancel();
                    primary.provider_id
                } else {
                    primary.cancel.cancel();
                    backup.provider_id
                };
                self.refill_hedge_credit();
                return Ok(HedgeSuccess {
                    provider_id: winner_id,
                    value,
                    elapsed: started_wall.elapsed(),
                });
            }

            let (first_id, second_id, second_rx) = if first_is_primary {
                (
                    primary.provider_id,
                    backup.provider_id,
                    &mut backup.result_rx,
                )
            } else {
                (
                    backup.provider_id,
                    primary.provider_id,
                    &mut primary.result_rx,
                )
            };
            if let Ok(Err(err)) = first_res {
                failure_categories.insert(first_id, err.category());
                failures.push(HedgeFailureDetail {
                    provider_id: first_id,
                    category: err.category(),
                    status: err.status(),
                    reason: err.reason(),
                });
            }
            match second_rx.await {
                Ok(Ok(value)) => {
                    self.refill_hedge_credit();
                    return Ok(HedgeSuccess {
                        provider_id: second_id,
                        value,
                        elapsed: started_wall.elapsed(),
                    });
                }
                Ok(Err(err)) => {
                    failure_categories.insert(second_id, err.category());
                    failures.push(HedgeFailureDetail {
                        provider_id: second_id,
                        category: err.category(),
                        status: err.status(),
                        reason: err.reason(),
                    });
                }
                Err(_) => {}
            }
        }
    }

    fn spawn_attempt<T, F>(
        &self,
        candidate: &HedgeCandidate,
        permit: PoolPermit,
        attempt_timeout: Duration,
        capped_by_deadline: bool,
        options: &HedgeAttemptOptions,
        run: Arc<F>,
    ) -> SpawnedAttempt<T>
    where
        T: Send + 'static,
        F: Fn(
                &'static str,
                CancellationToken,
                TransportLease,
                Duration,
            ) -> BoxFuture<'static, Result<T, EngineError>>
            + Send
            + Sync
            + 'static,
    {
        let now_ms = self.inner.clock.now_ms();
        let (generation, probing) = {
            let mut health = self.inner.health.lock();
            let entry = health.entry(candidate.id.to_string()).or_default();
            let is_probe = entry.failures > 0;
            if is_probe {
                entry.probing = true;
            }
            entry.active = entry.active.saturating_add(1);
            entry.next_attempt_at_ms =
                now_ms.saturating_add(candidate.min_interval.as_millis() as u64);
            entry.last_used_ms = now_ms;
            let generation = entry.generation;
            enforce_health_cap(&mut health);
            (generation, is_probe)
        };

        let lease_guard = Arc::new(AttemptLeaseGuard {
            inner: Arc::clone(&self.inner),
            provider_id: candidate.id,
            probing,
            permit: Some(permit),
            hedge_guard: Mutex::new(None),
            _outer_lease: options.outer_lease.clone(),
        });
        let transport_lease = TransportLease::new(Arc::clone(&lease_guard));
        let branch_cancel = options.cancel.child_token();
        let branch_cancel_for_task = branch_cancel.clone();
        let inner = Arc::clone(&self.inner);
        let provider_id = candidate.id;
        let deadline_at_ms = options.deadline_at_ms;
        let (tx, rx) = oneshot::channel();
        let started_ms = now_ms;
        let task_guard = Arc::clone(&lease_guard);

        tokio::spawn(async move {
            let _keep_alive = task_guard;
            let outcome = run(
                provider_id,
                branch_cancel_for_task.clone(),
                transport_lease,
                attempt_timeout,
            )
            .await;
            let finished_ms = inner.clock.now_ms();
            let elapsed_ms = finished_ms.saturating_sub(started_ms) as f64;

            match &outcome {
                Ok(_) => {
                    if !branch_cancel_for_task.is_cancelled() {
                        let mut health = inner.health.lock();
                        let entry = health.entry(provider_id.to_string()).or_default();
                        // Generation guard: a stale success returns Ok to caller but MUST NOT
                        // clear a newer cooldown or failure count written while it was in flight.
                        if entry.generation == generation {
                            entry.generation = entry.generation.wrapping_add(1);
                            entry.retry_at_ms = 0;
                            entry.failures = 0;
                        }
                        entry.perf = Some(observe_performance(
                            entry.perf,
                            true,
                            elapsed_ms,
                            finished_ms,
                        ));
                        entry.last_used_ms = finished_ms;
                        enforce_health_cap(&mut health);
                    }
                }
                Err(err) => {
                    let is_global_timeout = matches!(err, EngineError::AttemptTimeout(_))
                        && capped_by_deadline
                        && finished_ms >= deadline_at_ms;
                    if !branch_cancel_for_task.is_cancelled()
                        && !matches!(err, EngineError::Cancelled)
                        && !is_global_timeout
                    {
                        let rng_val = inner.rng.next_f64();
                        let mut health = inner.health.lock();
                        let entry = health.entry(provider_id.to_string()).or_default();
                        let cooldown = inner.policy.failure_cooldown(
                            err.category(),
                            err.retry_after(),
                            entry.failures.saturating_add(1),
                            rng_val,
                        );
                        if entry.generation == generation && cooldown.duration_ms > 0 {
                            entry.perf = Some(observe_performance(
                                entry.perf,
                                false,
                                elapsed_ms,
                                finished_ms,
                            ));
                            entry.generation = entry.generation.wrapping_add(1);
                            entry.retry_at_ms = finished_ms.saturating_add(cooldown.duration_ms);
                            entry.failures = entry.failures.saturating_add(1).min(MAX_FAILURES);
                            entry.category = cooldown.category;
                            entry.last_used_ms = finished_ms;
                        }
                        enforce_health_cap(&mut health);
                    }
                }
            }

            let _ = tx.send(outcome);
        });

        SpawnedAttempt {
            provider_id,
            cancel: branch_cancel,
            lease_guard,
            result_rx: rx,
        }
    }

    fn ready_candidates<'a>(
        &self,
        pending: &[&'a HedgeCandidate],
        now_ms: u64,
    ) -> Vec<&'a HedgeCandidate> {
        let health = self.inner.health.lock();
        pending
            .iter()
            .copied()
            .filter(|candidate| {
                let Some(entry) = health.get(candidate.id) else {
                    return true;
                };
                let max_conc = candidate.max_concurrency.max(1);
                entry.retry_at_ms <= now_ms
                    && !entry.probing
                    && entry.active < max_conc
                    && entry.next_attempt_at_ms <= now_ms
            })
            .collect()
    }

    fn min_non_cooling_wait_ms(
        &self,
        pending: &[&HedgeCandidate],
        now_ms: u64,
        remaining_ms: u64,
    ) -> Option<u64> {
        let health = self.inner.health.lock();
        let mut min_wait: Option<u64> = None;
        for candidate in pending {
            let Some(entry) = health.get(candidate.id) else {
                return Some(0);
            };
            if entry.retry_at_ms > now_ms {
                continue;
            }
            let wait = if entry.next_attempt_at_ms > now_ms {
                entry.next_attempt_at_ms - now_ms
            } else {
                remaining_ms
            };
            min_wait = Some(min_wait.map_or(wait, |w| w.min(wait)));
        }
        min_wait
    }

    fn choose<'a>(
        &self,
        ready: &[&'a HedgeCandidate],
        mode: PoolRoutingMode,
        now_ms: u64,
    ) -> Option<&'a HedgeCandidate> {
        if ready.is_empty() {
            return None;
        }
        if mode == PoolRoutingMode::Sequential {
            return Some(ready[0]);
        }
        let health = self.inner.health.lock();
        let weighted: Vec<WeightedCandidate<'a>> = ready
            .iter()
            .map(|candidate| {
                let entry = health.get(candidate.id);
                let dyn_w =
                    dynamic_weight(candidate.base_weight, entry.and_then(|e| e.perf), now_ms);
                let active = entry.map(|e| e.active).unwrap_or(0);
                WeightedCandidate {
                    id: candidate.id,
                    weight: effective_weight(dyn_w, active),
                }
            })
            .collect();
        drop(health);

        let chosen_id = select_weighted(&weighted, self.inner.rng.next_f64())?;
        ready.iter().copied().find(|c| c.id == chosen_id)
    }

    fn perf_of(&self, provider_id: &str) -> Option<ProviderPerf> {
        self.inner
            .health
            .lock()
            .get(provider_id)
            .and_then(|e| e.perf)
    }

    fn try_acquire_hedge_permit(&self) -> Option<PoolPermit> {
        let mut pool = self.inner.pool.lock();
        prune_dead_waiters(&mut pool);
        if pool.active_permits < pool.max_permits && pool.waiters.is_empty() {
            pool.active_permits = pool.active_permits.saturating_add(1);
            Some(PoolPermit::new(Arc::clone(&self.inner)))
        } else {
            None
        }
    }

    async fn acquire_pool_permit(
        &self,
        deadline_at_ms: u64,
        cancel: &CancellationToken,
    ) -> Result<PoolPermit, bool> {
        let (waiter_id, mut rx) = {
            let mut pool = self.inner.pool.lock();
            prune_dead_waiters(&mut pool);
            if pool.active_permits < pool.max_permits && pool.waiters.is_empty() {
                pool.active_permits = pool.active_permits.saturating_add(1);
                return Ok(PoolPermit::new(Arc::clone(&self.inner)));
            }
            let id = pool.next_waiter_id;
            pool.next_waiter_id = pool.next_waiter_id.wrapping_add(1).max(1);
            let seq = pool.next_seq;
            pool.next_seq = pool.next_seq.wrapping_add(1).max(1);
            let (tx, rx) = oneshot::channel();
            pool.waiters.insert(id, tx);
            pool.wait_heap.push(Reverse((deadline_at_ms, seq, id)));
            (id, rx)
        };

        let now_ms = self.inner.clock.now_ms();
        let wait_ms = deadline_at_ms.saturating_sub(now_ms);
        tokio::select! {
            res = &mut rx => res.map_err(|_| true),
            _ = cancel.cancelled() => {
                self.inner.pool.lock().waiters.remove(&waiter_id);
                Err(true)
            }
            _ = tokio::time::sleep(Duration::from_millis(wait_ms.max(1))) => {
                self.inner.pool.lock().waiters.remove(&waiter_id);
                Err(false)
            }
        }
    }
}

fn prune_dead_waiters(pool: &mut PoolState) {
    pool.waiters.retain(|_, tx| !tx.is_closed());
    while let Some(&Reverse((_, _, id))) = pool.wait_heap.peek() {
        if pool.waiters.contains_key(&id) {
            break;
        }
        pool.wait_heap.pop();
    }
}

fn enforce_health_cap(health: &mut HashMap<String, ProviderHealth>) {
    while health.len() > MAX_HEALTH_ENTRIES {
        let evict_key = health
            .iter()
            .filter(|(_, e)| e.active == 0 && !e.probing)
            .min_by_key(|(_, e)| e.last_used_ms)
            .map(|(k, _)| k.clone());
        match evict_key {
            Some(key) => {
                health.remove(&key);
            }
            None => break,
        }
    }
}

fn build_error(
    inner: &HedgeInner,
    candidates: &[HedgeCandidate],
    failures: Vec<HedgeFailureDetail>,
    categories: &HashMap<&'static str, FailureCategory>,
    timed_out: bool,
    cancelled: bool,
    now_ms: u64,
) -> HedgeError {
    let health = inner.health.lock();
    let mut earliest_ms: Option<u64> = None;
    for candidate in candidates {
        let Some(entry) = health.get(candidate.id) else {
            continue;
        };
        let cat = categories
            .get(candidate.id)
            .copied()
            .unwrap_or(entry.category);
        if !matches!(
            cat,
            FailureCategory::RateLimit | FailureCategory::Unavailable
        ) {
            continue;
        }
        let retry_wait = if entry.retry_at_ms > now_ms {
            entry.retry_at_ms - now_ms
        } else {
            1_000
        };
        let interval_wait = entry.next_attempt_at_ms.saturating_sub(now_ms);
        let delay = retry_wait.max(interval_wait).max(1);
        earliest_ms = Some(earliest_ms.map_or(delay, |m| m.min(delay)));
    }
    let all_request_errors = !failures.is_empty()
        && failures
            .iter()
            .all(|f| f.category == FailureCategory::Request);

    HedgeError {
        failures,
        earliest_retry_after: earliest_ms.map(Duration::from_millis),
        timed_out,
        cancelled,
        all_request_errors,
    }
}
