//! OpenAI-compatible LLM client (`/chat/completions`) supporting text, robust JSON parsing,
//! reasoning-model responses, and SSE streaming.

use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::json;
use tokio::sync::{Notify, mpsc};

use crate::config::{DEFAULT_OPENROUTER_BASE_URL, ensure_openrouter_floor_model};
use crate::error::{CoreError, Result};
use crate::gpu::{CachedGpuSampler, GpuSampler};
use crate::llm_log;

const DEFAULT_LLM_TIMEOUT_SECS: u64 = 240;
const FREE_FALLBACK_TIMEOUT_WITH_PRIMARY: Duration = Duration::from_secs(20);
const LOCAL_CONNECT_TIMEOUT_SECS: u64 = 5;
const MAX_TRANSPORT_ATTEMPTS: usize = 3;
const TRANSPORT_RETRY_BACKOFFS_MS: [u64; 2] = [800, 2000];

/// Identifies a local/external model slot in [`LocalModelHealthRegistry`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ModelSlotKind {
    Llm,
    Asr,
}

type HealthChangeCallback = Arc<dyn Fn() + Send + Sync>;

/// Thread-safe health state for a single local model endpoint.
#[derive(Clone)]
pub struct LocalHealthSlot {
    available: Arc<AtomicBool>,
    last_error: Arc<Mutex<Option<String>>>,
    notify: Arc<Notify>,
    on_change: Arc<Mutex<Option<HealthChangeCallback>>>,
}

impl std::fmt::Debug for LocalHealthSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalHealthSlot")
            .field("available", &self.available.load(Ordering::Acquire))
            .field("last_error", &self.last_error())
            .finish()
    }
}

impl LocalHealthSlot {
    pub fn new(notify: Arc<Notify>) -> Self {
        Self {
            available: Arc::new(AtomicBool::new(true)),
            last_error: Arc::new(Mutex::new(None)),
            notify,
            on_change: Arc::new(Mutex::new(None)),
        }
    }

    pub fn is_available(&self) -> bool {
        self.available.load(Ordering::Acquire)
    }

    pub fn last_error(&self) -> Option<String> {
        self.last_error
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    pub fn mark_unavailable(&self, err: impl Into<String>) {
        let msg = err.into();
        let cb = {
            let mut guard = self.last_error.lock().unwrap_or_else(|p| p.into_inner());
            *guard = Some(msg);
            self.available.store(false, Ordering::Release);
            self.on_change
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone()
        };
        self.notify.notify_one();
        if let Some(callback) = cb {
            callback();
        }
    }

    pub fn mark_available(&self) {
        let prev = self.available.swap(true, Ordering::AcqRel);
        {
            let mut guard = self.last_error.lock().unwrap_or_else(|p| p.into_inner());
            *guard = None;
        }
        if !prev {
            let cb = self
                .on_change
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone();
            if let Some(callback) = cb {
                callback();
            }
        }
    }

    pub fn set_on_change(&self, cb: Option<Arc<dyn Fn() + Send + Sync>>) {
        let mut guard = self.on_change.lock().unwrap_or_else(|p| p.into_inner());
        *guard = cb;
    }

    pub fn raw_parts(
        &self,
    ) -> (
        Arc<AtomicBool>,
        Arc<Mutex<Option<String>>>,
        Arc<Notify>,
    ) {
        (
            Arc::clone(&self.available),
            Arc::clone(&self.last_error),
            Arc::clone(&self.notify),
        )
    }
}

/// Shared health registry for both local model slots (`llm`, `asr`).
#[derive(Debug, Clone)]
pub struct LocalModelHealthRegistry {
    pub llm: LocalHealthSlot,
    pub asr: LocalHealthSlot,
    notify: Arc<Notify>,
}

impl Default for LocalModelHealthRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl LocalModelHealthRegistry {
    pub fn new() -> Self {
        let notify = Arc::new(Notify::new());
        Self {
            llm: LocalHealthSlot::new(Arc::clone(&notify)),
            asr: LocalHealthSlot::new(Arc::clone(&notify)),
            notify,
        }
    }

    pub fn slot(&self, kind: ModelSlotKind) -> &LocalHealthSlot {
        match kind {
            ModelSlotKind::Llm => &self.llm,
            ModelSlotKind::Asr => &self.asr,
        }
    }

    pub fn unhealthy_notify(&self) -> Arc<Notify> {
        Arc::clone(&self.notify)
    }

    pub fn set_on_change(&self, cb: Option<Arc<dyn Fn() + Send + Sync>>) {
        self.llm.set_on_change(cb.clone());
        self.asr.set_on_change(cb);
    }
}

/// Initial maximum concurrent LLM requests shared globally across all queues.
pub const DEFAULT_LLM_INITIAL_CONCURRENCY: usize = 8;
/// Concurrency reduction applied on error (`8 -> 6 -> 4 -> 2 -> 1`).
pub const LLM_CONCURRENCY_BACKOFF_STEP: usize = 2;
/// Floor concurrency when backing off on errors.
pub const MIN_LLM_CONCURRENCY: usize = 1;

const LOCAL_GPU_THROTTLE_HIGH_PCT: u8 = 50;
const LOCAL_GPU_THROTTLE_LOW_PCT: u8 = 45;
const LOCAL_GPU_RECHECK_INTERVAL: Duration = Duration::from_secs(2);

/// Priority tier for on-Mac loopback LLM scheduling when GPU utilization exceeds 50%.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum LlmPriority {
    /// Interactive foreground requests (chat, studio, connectivity tests, manual actions).
    Foreground = 0,
    /// Daily RSS sync and recommendation pipeline.
    Rss = 1,
    /// External bookmark hydration/translation/matching.
    Bookmarks = 2,
    /// Multi-platform active search (`P03` / `P20` / `P19` / `P06`) and title backfill.
    ActiveSearch = 3,
    /// Background `WikiUpdater` evolution and 7-day incremental interest rebuild.
    WikiUpdater = 4,
}

static GLOBAL_LLM_CONCURRENCY_LIMITER: OnceLock<LlmConcurrencyLimiter> = OnceLock::new();
static GLOBAL_LOCAL_GPU_LIMITER: OnceLock<LocalGpuPriorityLimiter> = OnceLock::new();
static LAST_TOTAL_LLM_FAILURE: OnceLock<Mutex<Option<String>>> = OnceLock::new();
static LAST_DEGRADED_LLM_NOTICE: OnceLock<Mutex<Option<String>>> = OnceLock::new();

/// Deduplication key for the sanitized notification emitted when a configured primary LLM
/// fails and the shared `FreeLlmClient` takes over.
pub const DEGRADED_LLM_NOTICE_KEY: &str = "model_degraded_to_free";

tokio::task_local! {
    static HELD_LLM_PERMIT_SLOT: Arc<Mutex<Option<LlmConcurrencyPermit>>>;
    static TASK_LLM_PRIORITY: LlmPriority;
}

/// Runs `fut` with `priority` bound in task-local storage for local GPU scheduling.
pub async fn with_llm_priority<F: Future>(priority: LlmPriority, fut: F) -> F::Output {
    TASK_LLM_PRIORITY.scope(priority, fut).await
}

/// Returns the current task-local [`LlmPriority`], defaulting to [`LlmPriority::Foreground`].
pub fn current_llm_priority() -> LlmPriority {
    TASK_LLM_PRIORITY.try_with(|&p| p).unwrap_or(LlmPriority::Foreground)
}

/// Returns `true` when the current task already holds a permit from [`LocalGpuPriorityLimiter::global`].
pub fn has_held_local_gpu_permit() -> bool {
    let target_id = LocalGpuPriorityLimiter::global().id();
    HELD_LLM_PERMIT_SLOT
        .try_with(|slot| {
            slot.lock()
                .unwrap_or_else(|p| p.into_inner())
                .as_ref()
                .and_then(LlmConcurrencyPermit::limiter_id)
                == Some(target_id)
        })
        .unwrap_or(false)
}

fn last_total_llm_failure_slot() -> &'static Mutex<Option<String>> {
    LAST_TOTAL_LLM_FAILURE.get_or_init(|| Mutex::new(None))
}

/// Records the summary of a total LLM failure (after retries/fallback are exhausted).
pub fn record_total_llm_failure(summary: &str) {
    let trimmed = summary.trim();
    if trimmed.is_empty() {
        return;
    }
    let mut guard = last_total_llm_failure_slot()
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    *guard = Some(truncate_error(trimmed, 300));
}

/// Takes and clears the most recent total LLM failure summary, if any.
pub fn take_total_llm_failure() -> Option<String> {
    let mut guard = last_total_llm_failure_slot()
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    guard.take()
}

fn last_degraded_llm_notice_slot() -> &'static Mutex<Option<String>> {
    LAST_DEGRADED_LLM_NOTICE.get_or_init(|| Mutex::new(None))
}

/// Records a sanitized notice when a configured primary model fails and free LLM fallback succeeds.
pub fn record_degraded_llm_notice(summary: &str) {
    let trimmed = summary.trim();
    if trimmed.is_empty() {
        return;
    }
    let mut guard = last_degraded_llm_notice_slot()
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    *guard = Some(truncate_error(trimmed, 300));
}

/// Takes and clears the most recent degraded-to-free LLM notice, if any.
pub fn take_degraded_llm_notice() -> Option<String> {
    let mut guard = last_degraded_llm_notice_slot()
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    guard.take()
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
    next_seq: u64,
    waiters: Vec<PriorityWaiter>,
}

fn dispatch_remote_waiters_locked(state: &mut LimiterState) -> Vec<Arc<Notify>> {
    let eff = state.limit.max(MIN_LLM_CONCURRENCY);
    let mut wake = Vec::new();
    while state.in_flight < eff {
        let next_idx = state
            .waiters
            .iter()
            .enumerate()
            .filter(|(_, w)| !w.granted)
            .min_by_key(|(_, w)| (w.priority, w.seq))
            .map(|(i, _)| i);
        let Some(idx) = next_idx else {
            break;
        };
        state.waiters[idx].granted = true;
        state.in_flight += 1;
        wake.push(Arc::clone(&state.waiters[idx].notify));
    }
    wake
}

struct RemoteWaiterGuard<'a> {
    limiter: &'a LlmConcurrencyLimiter,
    seq: u64,
    active: bool,
}

impl Drop for RemoteWaiterGuard<'_> {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        let wake = {
            let mut guard = self.limiter.state.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(pos) = guard.waiters.iter().position(|w| w.seq == self.seq) {
                let removed = guard.waiters.remove(pos);
                if removed.granted {
                    guard.in_flight = guard.in_flight.saturating_sub(1);
                    dispatch_remote_waiters_locked(&mut guard)
                } else {
                    Vec::new()
                }
            } else {
                Vec::new()
            }
        };
        notify_all(wake);
    }
}

/// Shared adaptive LLM concurrency limiter (`8 -> 6 -> 4 -> 2 -> 1`) with priority dispatch.
///
/// By default, all [`LlmClient`] instances share [`LlmConcurrencyLimiter::global`] so
/// independent queues (interest generation, daily sync, Wiki evolution, studio, etc.)
/// never compete with separate pools, while [`LlmPriority::Foreground`] interactive calls
/// always jump ahead of background traffic.
#[derive(Debug, Clone)]
pub struct LlmConcurrencyLimiter {
    state: Arc<Mutex<LimiterState>>,
}

#[derive(Debug)]
enum PermitInner {
    Remote(LlmConcurrencyLimiter),
    LocalGpu(LocalGpuPriorityLimiter),
}

impl PermitInner {
    fn id(&self) -> usize {
        match self {
            Self::Remote(l) => l.id(),
            Self::LocalGpu(l) => l.id(),
        }
    }
}

/// Active concurrency slot held for one in-flight LLM task/request.
#[derive(Debug)]
pub struct LlmConcurrencyPermit {
    inner: Option<PermitInner>,
    acquired_limit: usize,
}

impl LlmConcurrencyPermit {
    /// Returns the shared concurrency ceiling observed when this permit was acquired.
    pub fn acquired_limit(&self) -> usize {
        self.acquired_limit
    }

    fn limiter_id(&self) -> Option<usize> {
        self.inner.as_ref().map(PermitInner::id)
    }
}

impl Drop for LlmConcurrencyPermit {
    fn drop(&mut self) {
        let Some(inner) = self.inner.take() else {
            return;
        };
        match inner {
            PermitInner::Remote(limiter) => {
                let wake = {
                    let mut guard = limiter.state.lock().unwrap_or_else(|p| p.into_inner());
                    guard.in_flight = guard.in_flight.saturating_sub(1);
                    dispatch_remote_waiters_locked(&mut guard)
                };
                notify_all(wake);
            }
            PermitInner::LocalGpu(limiter) => {
                limiter.release_slot();
            }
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
                next_seq: 0,
                waiters: Vec::new(),
            })),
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
        let wake = {
            let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
            guard.limit = limit.max(MIN_LLM_CONCURRENCY);
            dispatch_remote_waiters_locked(&mut guard)
        };
        notify_all(wake);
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

    /// Acquires a permit ordered by `(current_llm_priority(), FIFO seq)`. Cancel-safe for `tokio::select!`.
    pub async fn acquire(&self) -> LlmConcurrencyPermit {
        let priority = current_llm_priority();
        let (immediate, queued, wake) = {
            let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
            let wake = dispatch_remote_waiters_locked(&mut guard);
            let eff = guard.limit.max(MIN_LLM_CONCURRENCY);
            let has_higher_or_equal_waiter = guard
                .waiters
                .iter()
                .any(|w| !w.granted && w.priority <= priority);
            if guard.in_flight < eff && !has_higher_or_equal_waiter {
                guard.in_flight += 1;
                (Some(eff), None, wake)
            } else {
                let seq = guard.next_seq;
                guard.next_seq = guard.next_seq.wrapping_add(1);
                let notify = Arc::new(Notify::new());
                guard.waiters.push(PriorityWaiter {
                    priority,
                    seq,
                    granted: false,
                    notify: Arc::clone(&notify),
                });
                (None, Some((seq, notify)), wake)
            }
        };
        notify_all(wake);
        if let Some(acquired_limit) = immediate {
            return LlmConcurrencyPermit {
                inner: Some(PermitInner::Remote(self.clone())),
                acquired_limit,
            };
        }

        let (seq, notify) = queued.expect("queued waiter must exist");
        let mut waiter_guard = RemoteWaiterGuard {
            limiter: self,
            seq,
            active: true,
        };
        loop {
            let notified = notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
                if let Some(pos) = guard.waiters.iter().position(|w| w.seq == seq)
                    && guard.waiters[pos].granted
                {
                    guard.waiters.remove(pos);
                    let acquired_limit = guard.limit.max(MIN_LLM_CONCURRENCY);
                    waiter_guard.active = false;
                    return LlmConcurrencyPermit {
                        inner: Some(PermitInner::Remote(self.clone())),
                        acquired_limit,
                    };
                }
            }
            notified.await;
        }
    }

    /// Runs `fut` while holding `permit` in task-local storage so inner `LlmClient` requests
    /// reuse it without double-acquiring, and can atomically release-before-reacquire if
    /// primary/fallback routing switches pools (preventing cross-pool cyclic wait deadlocks).
    pub async fn run_with_permit<F, T>(
        permit: LlmConcurrencyPermit,
        fut: F,
    ) -> (LlmConcurrencyPermit, T)
    where
        F: std::future::Future<Output = T>,
    {
        let fallback_limit = permit.acquired_limit;
        let slot = Arc::new(Mutex::new(Some(permit)));
        let out = HELD_LLM_PERMIT_SLOT.scope(Arc::clone(&slot), fut).await;
        let returned = slot
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
            .unwrap_or(LlmConcurrencyPermit {
                inner: None,
                acquired_limit: fallback_limit,
            });
        (returned, out)
    }
}

#[derive(Debug)]
struct PriorityWaiter {
    priority: LlmPriority,
    seq: u64,
    granted: bool,
    notify: Arc<Notify>,
}

#[derive(Debug)]
struct LocalGpuLimiterState {
    limit: usize,
    in_flight: usize,
    gpu_throttled: bool,
    next_seq: u64,
    waiters: Vec<PriorityWaiter>,
    recheck_task_running: bool,
}

fn effective_limit_locked(state: &LocalGpuLimiterState) -> usize {
    if state.gpu_throttled {
        MIN_LLM_CONCURRENCY
    } else {
        state.limit.max(MIN_LLM_CONCURRENCY)
    }
}

fn apply_gpu_sample_locked(state: &mut LocalGpuLimiterState, gpu_pct: Option<u8>) {
    match gpu_pct {
        Some(v) if v > LOCAL_GPU_THROTTLE_HIGH_PCT => state.gpu_throttled = true,
        Some(v) if v <= LOCAL_GPU_THROTTLE_LOW_PCT => state.gpu_throttled = false,
        None => state.gpu_throttled = false,
        Some(_) => {} // 46..=50 hysteresis band: keep previous state.
    }
}

fn dispatch_waiters_locked(state: &mut LocalGpuLimiterState) -> Vec<Arc<Notify>> {
    let eff = effective_limit_locked(state);
    let mut wake = Vec::new();
    while state.in_flight < eff {
        let next_idx = state
            .waiters
            .iter()
            .enumerate()
            .filter(|(_, w)| !w.granted)
            .min_by_key(|(_, w)| (w.priority, w.seq))
            .map(|(i, _)| i);
        let Some(idx) = next_idx else {
            break;
        };
        state.waiters[idx].granted = true;
        state.in_flight += 1;
        wake.push(Arc::clone(&state.waiters[idx].notify));
    }
    wake
}

fn notify_all(wake: Vec<Arc<Notify>>) {
    for n in wake {
        n.notify_one();
    }
}

struct PriorityWaiterGuard<'a> {
    limiter: &'a LocalGpuPriorityLimiter,
    seq: u64,
    active: bool,
}

impl Drop for PriorityWaiterGuard<'_> {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        let wake = {
            let mut guard = self.limiter.state.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(pos) = guard.waiters.iter().position(|w| w.seq == self.seq) {
                let removed = guard.waiters.remove(pos);
                if removed.granted {
                    guard.in_flight = guard.in_flight.saturating_sub(1);
                    dispatch_waiters_locked(&mut guard)
                } else {
                    Vec::new()
                }
            } else {
                Vec::new()
            }
        };
        notify_all(wake);
    }
}

/// On-Mac loopback LLM concurrency limiter with IOKit GPU `> 50%` serialization,
/// `<= 45%` hysteresis recovery, and 5-tier cancel-safe priority dispatch.
#[derive(Debug, Clone)]
pub struct LocalGpuPriorityLimiter {
    state: Arc<Mutex<LocalGpuLimiterState>>,
    sampler: CachedGpuSampler,
}

impl LocalGpuPriorityLimiter {
    /// Returns the process-global shared local GPU priority limiter.
    pub fn global() -> Self {
        GLOBAL_LOCAL_GPU_LIMITER
            .get_or_init(|| Self::new(DEFAULT_LLM_INITIAL_CONCURRENCY))
            .clone()
    }

    /// Creates an isolated limiter backed by the system IOKit GPU sampler (2s cache TTL).
    pub fn new(initial: usize) -> Self {
        Self::with_cached_sampler(initial, CachedGpuSampler::system())
    }

    /// Creates an isolated limiter backed by a custom [`GpuSampler`] (uncached for deterministic tests).
    pub fn with_sampler(initial: usize, sampler: GpuSampler) -> Self {
        Self::with_cached_sampler(initial, CachedGpuSampler::from_sampler(Duration::ZERO, sampler))
    }

    fn with_cached_sampler(initial: usize, sampler: CachedGpuSampler) -> Self {
        Self {
            state: Arc::new(Mutex::new(LocalGpuLimiterState {
                limit: initial.max(MIN_LLM_CONCURRENCY),
                in_flight: 0,
                gpu_throttled: false,
                next_seq: 0,
                waiters: Vec::new(),
                recheck_task_running: false,
            })),
            sampler,
        }
    }

    fn id(&self) -> usize {
        Arc::as_ptr(&self.state) as usize
    }

    /// Returns true if `self` and `other` share the same underlying limiter state.
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.state, &other.state)
    }

    fn refresh_gpu_state(&self) -> (usize, bool) {
        let gpu_pct = self.sampler.sample();
        let (eff, throttled, wake) = {
            let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
            apply_gpu_sample_locked(&mut guard, gpu_pct);
            let wake = dispatch_waiters_locked(&mut guard);
            (effective_limit_locked(&guard), guard.gpu_throttled, wake)
        };
        notify_all(wake);
        (eff, throttled)
    }

    fn release_slot(&self) {
        let gpu_pct = self.sampler.sample();
        let wake = {
            let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
            guard.in_flight = guard.in_flight.saturating_sub(1);
            apply_gpu_sample_locked(&mut guard, gpu_pct);
            dispatch_waiters_locked(&mut guard)
        };
        notify_all(wake);
    }

    fn maybe_spawn_recheck_task(&self) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
            guard.recheck_task_running = false;
            return;
        };
        let state_weak = Arc::downgrade(&self.state);
        let sampler = self.sampler.clone();
        handle.spawn(async move {
            loop {
                tokio::time::sleep(LOCAL_GPU_RECHECK_INTERVAL).await;
                let Some(state_arc) = state_weak.upgrade() else {
                    break;
                };
                let gpu_pct = sampler.sample();
                let (keep_running, wake) = {
                    let mut guard = state_arc.lock().unwrap_or_else(|p| p.into_inner());
                    apply_gpu_sample_locked(&mut guard, gpu_pct);
                    let wake = dispatch_waiters_locked(&mut guard);
                    let keep = guard.gpu_throttled && !guard.waiters.is_empty();
                    if !keep {
                        guard.recheck_task_running = false;
                    }
                    (keep, wake)
                };
                notify_all(wake);
                if !keep_running {
                    break;
                }
            }
        });
    }

    /// Adaptive concurrency ceiling before GPU throttling (`8 -> 6 -> 4 -> 2 -> 1`).
    pub fn limit(&self) -> usize {
        self.state.lock().unwrap_or_else(|p| p.into_inner()).limit
    }

    /// Effective concurrency ceiling after sampling GPU utilization (`1` when throttled).
    pub fn effective_limit(&self) -> usize {
        self.refresh_gpu_state().0
    }

    /// Current number of active in-flight permits held against this limiter.
    pub fn in_flight(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .in_flight
    }

    /// Returns whether GPU throttling is currently active after applying hysteresis.
    pub fn is_gpu_throttled(&self) -> bool {
        self.refresh_gpu_state().1
    }

    #[cfg(test)]
    fn waiter_count(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .waiters
            .iter()
            .filter(|w| !w.granted)
            .count()
    }

    /// Resets the adaptive concurrency ceiling (e.g. after switching local model/endpoint).
    pub fn reset(&self, limit: usize) {
        let gpu_pct = self.sampler.sample();
        let wake = {
            let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
            guard.limit = limit.max(MIN_LLM_CONCURRENCY);
            apply_gpu_sample_locked(&mut guard, gpu_pct);
            dispatch_waiters_locked(&mut guard)
        };
        notify_all(wake);
    }

    /// Atomically reduces the adaptive ceiling by 2 (floored at 1) if still `>= observed_limit`.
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

    /// Atomically reduces the adaptive ceiling by 2 (down to 1) if still `>= observed_limit`.
    pub fn step_down_from(&self, observed_limit: usize) -> Option<(usize, usize)> {
        match self.backoff_from(observed_limit) {
            ConcurrencyBackoff::SteppedDown { prev, next } => Some((prev, next)),
            ConcurrencyBackoff::AlreadyLowered { .. } | ConcurrencyBackoff::AtMinimum => None,
        }
    }

    /// Acquires a permit ordered by `(current_llm_priority(), FIFO seq)`. Cancel-safe.
    pub async fn acquire(&self) -> LlmConcurrencyPermit {
        let priority = current_llm_priority();
        let gpu_pct = self.sampler.sample();
        let (immediate, queued, spawn_recheck, wake) = {
            let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
            apply_gpu_sample_locked(&mut guard, gpu_pct);
            let wake = dispatch_waiters_locked(&mut guard);
            let eff = effective_limit_locked(&guard);
            let has_higher_or_equal_waiter = guard
                .waiters
                .iter()
                .any(|w| !w.granted && w.priority <= priority);
            if guard.in_flight < eff && !has_higher_or_equal_waiter {
                guard.in_flight += 1;
                (Some(eff), None, false, wake)
            } else {
                let seq = guard.next_seq;
                guard.next_seq = guard.next_seq.wrapping_add(1);
                let notify = Arc::new(Notify::new());
                guard.waiters.push(PriorityWaiter {
                    priority,
                    seq,
                    granted: false,
                    notify: Arc::clone(&notify),
                });
                let spawn_recheck = guard.gpu_throttled && !guard.recheck_task_running;
                if spawn_recheck {
                    guard.recheck_task_running = true;
                }
                (None, Some((seq, notify)), spawn_recheck, wake)
            }
        };
        notify_all(wake);
        if spawn_recheck {
            self.maybe_spawn_recheck_task();
        }
        if let Some(acquired_limit) = immediate {
            return LlmConcurrencyPermit {
                inner: Some(PermitInner::LocalGpu(self.clone())),
                acquired_limit,
            };
        }

        let (seq, notify) = queued.expect("queued waiter must exist");
        let mut waiter_guard = PriorityWaiterGuard {
            limiter: self,
            seq,
            active: true,
        };
        loop {
            let notified = notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let mut guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
                if let Some(pos) = guard.waiters.iter().position(|w| w.seq == seq)
                    && guard.waiters[pos].granted
                {
                    guard.waiters.remove(pos);
                    let acquired_limit = effective_limit_locked(&guard);
                    waiter_guard.active = false;
                    return LlmConcurrencyPermit {
                        inner: Some(PermitInner::LocalGpu(self.clone())),
                        acquired_limit,
                    };
                }
            }
            notified.await;
        }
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

    fn uses_local_gpu_pool(&self) -> bool {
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
    async fn ensure_pool_permit(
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
                ChatMessage::assistant(truncate_error(&first.cleaned, 1200)),
                ChatMessage::user(format!(
                    "上一次响应无法解析为目标 JSON Schema（{}）。请直接输出唯一一个合法的纯 JSON 对象，不要包含思考过程、额外解释或 Markdown 代码围栏。",
                    truncate_error(&first_err, 240)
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
            truncate_error(raw_text, 400)
        )));
    }
    let parsed: ChatCompletionResponse = serde_json::from_str(raw_text).map_err(|e| {
        CoreError::Llm(format!(
            "invalid chat completion JSON: {e}; body={}",
            truncate_error(raw_text, 300)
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
            truncate_error(&err_body, 400)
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
struct RawChatCompletion {
    pub model: String,
    cleaned: String,
    finish_reason: Option<String>,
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

/// Strips `<think>...</think>`, `<thought>...</thought>`, and `<seed:think>...</seed:think>`
/// blocks (case-insensitive) emitted by reasoning models, including unclosed trailing blocks
/// and orphan closing prefixes emitted by servers that inject the opening tag in prompts.
pub fn strip_think_tags(raw: &str) -> String {
    const PAIRS: [(&str, &str); 3] = [
        ("<think>", "</think>"),
        ("<thought>", "</thought>"),
        ("<seed:think>", "</seed:think>"),
    ];

    let mut text = raw.to_owned();
    loop {
        let earliest = PAIRS
            .iter()
            .filter_map(|&(open, close)| find_ascii_ci(&text, open).map(|pos| (pos, close)))
            .min_by_key(|&(pos, _)| pos);
        let Some((start, close)) = earliest else {
            break;
        };
        if let Some(end_rel) = find_ascii_ci(&text[start..], close) {
            let end = start + end_rel + close.len();
            text.replace_range(start..end, "");
        } else {
            text.truncate(start);
            break;
        }
    }
    loop {
        let earliest_close = PAIRS
            .iter()
            .filter_map(|&(_, close)| find_ascii_ci(&text, close).map(|pos| (pos, close.len())))
            .min_by_key(|&(pos, _)| pos);
        let Some((end_pos, close_len)) = earliest_close else {
            break;
        };
        text.replace_range(..end_pos + close_len, "");
    }
    text.trim().to_owned()
}

fn find_ascii_ci(haystack: &str, needle_lower: &str) -> Option<usize> {
    let h = haystack.as_bytes();
    let n = needle_lower.as_bytes();
    if n.is_empty() || n.len() > h.len() {
        return None;
    }
    h.windows(n.len()).position(|w| w.eq_ignore_ascii_case(n))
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

pub fn is_loopback_url(raw: &str) -> bool {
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

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicU8;

    use tokio::task::JoinSet;

    use super::*;

    fn mock_gpu_sampler(pct: Arc<AtomicU8>) -> GpuSampler {
        Arc::new(move || Some(pct.load(Ordering::SeqCst)))
    }

    #[tokio::test]
    async fn test_gpu_priority_limiter_hysteresis_and_5_tier_order() {
        let gpu_pct = Arc::new(AtomicU8::new(40));
        let limiter = LocalGpuPriorityLimiter::with_sampler(8, mock_gpu_sampler(gpu_pct.clone()));

        assert_eq!(limiter.effective_limit(), 8);
        assert!(!limiter.is_gpu_throttled());

        gpu_pct.store(62, Ordering::SeqCst);
        assert_eq!(limiter.effective_limit(), 1);
        assert!(limiter.is_gpu_throttled());

        // Inside 46..=50 hysteresis band: remains throttled.
        gpu_pct.store(48, Ordering::SeqCst);
        assert_eq!(limiter.effective_limit(), 1);
        assert!(limiter.is_gpu_throttled());

        // Hold the sole slot while throttled, enqueue 5 waiters in reverse priority order.
        let holder = limiter.acquire().await;
        let order = Arc::new(Mutex::new(Vec::new()));
        let mut set = JoinSet::new();
        for prio in [
            LlmPriority::WikiUpdater,
            LlmPriority::ActiveSearch,
            LlmPriority::Bookmarks,
            LlmPriority::Rss,
            LlmPriority::Foreground,
        ] {
            let lim = limiter.clone();
            let ord = Arc::clone(&order);
            set.spawn(with_llm_priority(prio, async move {
                let captured = current_llm_priority();
                let _permit = lim.acquire().await;
                ord.lock().unwrap_or_else(|p| p.into_inner()).push(captured);
            }));
        }

        while limiter.waiter_count() < 5 {
            tokio::task::yield_now().await;
        }
        drop(holder);

        while set.join_next().await.is_some() {}
        let acquired = order.lock().unwrap_or_else(|p| p.into_inner()).clone();
        assert_eq!(
            acquired,
            vec![
                LlmPriority::Foreground,
                LlmPriority::Rss,
                LlmPriority::Bookmarks,
                LlmPriority::ActiveSearch,
                LlmPriority::WikiUpdater,
            ]
        );

        // Dropping to <= 45% recovers adaptive limit 8.
        gpu_pct.store(45, Ordering::SeqCst);
        assert_eq!(limiter.effective_limit(), 8);
        assert!(!limiter.is_gpu_throttled());
    }

    #[tokio::test]
    async fn test_gpu_priority_limiter_cancel_waiter_hands_off_cleanly() {
        let gpu_pct = Arc::new(AtomicU8::new(75));
        let limiter = LocalGpuPriorityLimiter::with_sampler(8, mock_gpu_sampler(gpu_pct));
        let holder = limiter.acquire().await;

        let lim_fg = limiter.clone();
        let fg_handle = tokio::spawn(with_llm_priority(LlmPriority::Foreground, async move {
            let _permit = lim_fg.acquire().await;
        }));
        let lim_rss = limiter.clone();
        let rss_handle = tokio::spawn(with_llm_priority(LlmPriority::Rss, async move {
            let _permit = lim_rss.acquire().await;
        }));

        while limiter.waiter_count() < 2 {
            tokio::task::yield_now().await;
        }
        fg_handle.abort();
        let _ = fg_handle.await;
        while limiter.waiter_count() != 1 {
            tokio::task::yield_now().await;
        }

        drop(holder);
        tokio::time::timeout(Duration::from_secs(2), rss_handle)
            .await
            .expect("Rss waiter must wake immediately after Foreground cancellation")
            .expect("Rss task must succeed");
        assert_eq!(limiter.in_flight(), 0);
    }

    #[tokio::test]
    async fn test_remote_colab_in_local_slot_not_throttled_by_mac_gpu() {
        let gpu_pct = Arc::new(AtomicU8::new(95));
        let throttled_local =
            LocalGpuPriorityLimiter::with_sampler(8, mock_gpu_sampler(gpu_pct));
        assert_eq!(throttled_local.effective_limit(), 1);

        let remote_pool = LlmConcurrencyLimiter::new(8);
        let health = LocalHealthSlot::new(Arc::new(Notify::new()));
        let colab_client = LlmClient::new("https://openrouter.ai/api/v1", "k", "ext-model")
            .expect("colab client")
            .with_local_primary("https://my-colab.ngrok-free.app/v1", "lk", "local-m", health)
            .expect("with local colab")
            .with_local_gpu_limiter(throttled_local.clone())
            .with_concurrency_limiter(remote_pool.clone());

        assert!(!is_loopback_url("https://my-colab.ngrok-free.app/v1"));
        assert!(!colab_client.uses_local_gpu_pool());
        assert_eq!(colab_client.current_concurrency(), 8);

        let mut permits = Vec::new();
        for _ in 0..8 {
            permits.push(
                tokio::time::timeout(
                    Duration::from_millis(200),
                    colab_client.acquire_concurrency_permit(),
                )
                .await
                .expect("remote Colab endpoint must acquire 8 concurrent permits even at 95% Mac GPU"),
            );
        }
        assert_eq!(remote_pool.in_flight(), 8);
        assert_eq!(throttled_local.in_flight(), 0);
        drop(permits);

        let loopback_client = LlmClient::new("http://127.0.0.1:11434/v1", "", "local-m")
            .expect("loopback client")
            .with_local_gpu_limiter(throttled_local);
        assert!(loopback_client.uses_local_gpu_pool());
        assert_eq!(loopback_client.current_concurrency(), 1);
    }

    #[tokio::test]
    async fn test_total_llm_failure_flag_recorded_when_retries_exhausted() {
        let _ = take_total_llm_failure();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        let port = listener.local_addr().expect("local addr").port();
        drop(listener);

        let client = LlmClient::with_timeout(
            format!("http://127.0.0.1:{port}/v1"),
            "k",
            "m",
            Duration::from_secs(2),
        )
        .expect("llm client");
        let err = client
            .chat_text("sys", "hi")
            .await
            .expect_err("unreachable endpoint must fail");
        assert!(!err.to_string().is_empty());
        assert!(
            take_total_llm_failure().is_some(),
            "take_total_llm_failure must return Some after retries exhausted"
        );
        assert!(
            take_total_llm_failure().is_none(),
            "take_total_llm_failure must clear slot after first take"
        );

        let silent_client = client.without_total_failure_reporting();
        let _ = silent_client.chat_text("sys", "hi").await;
        assert!(
            take_total_llm_failure().is_none(),
            "probe/connectivity client must not pollute global total_llm_failure slot"
        );
    }

    #[tokio::test]
    async fn test_run_with_permit_releases_old_pool_before_switching_pools() {
        let gpu_pct = Arc::new(AtomicU8::new(95));
        let local_pool = LocalGpuPriorityLimiter::with_sampler(1, mock_gpu_sampler(gpu_pct));
        let remote_pool = LlmConcurrencyLimiter::new(1);
        let health = LocalHealthSlot::new(Arc::new(Notify::new()));
        health.mark_unavailable("down");

        let client = LlmClient::new("https://openrouter.ai/api/v1", "k", "ext-m")
            .expect("client")
            .with_concurrency_limiter(remote_pool.clone())
            .with_local_gpu_limiter(local_pool.clone())
            .with_local_primary("http://127.0.0.1:11434/v1", "", "loc-m", health.clone())
            .expect("local primary");
        // Note: with_local_gpu_limiter resets explicit_remote_limiter = false while keeping remote_pool.

        // Task B pre-acquires Remote while local is unavailable, then health flips to available.
        let remote_permit = client.acquire_concurrency_permit().await;
        assert_eq!(remote_pool.in_flight(), 1);
        assert_eq!(local_pool.in_flight(), 0);
        health.mark_available();

        let (swapped_permit, ()) = LlmClient::run_with_permit(remote_permit, async {
            let mut owned = None;
            client.ensure_pool_permit(true, &mut owned).await;
            assert_eq!(
                remote_pool.in_flight(),
                0,
                "remote permit must be released BEFORE holding local GPU permit"
            );
            assert_eq!(local_pool.in_flight(), 1);
        })
        .await;
        assert_eq!(local_pool.in_flight(), 1);
        drop(swapped_permit);
        assert_eq!(local_pool.in_flight(), 0);
    }

    #[tokio::test]
    async fn test_remote_concurrency_limiter_dispatches_foreground_ahead_of_background() {
        let limiter = LlmConcurrencyLimiter::new(1);
        let holder = limiter.acquire().await;
        let order = Arc::new(Mutex::new(Vec::<&'static str>::new()));

        let l_bg = limiter.clone();
        let o_bg = Arc::clone(&order);
        let bg_task = tokio::spawn(with_llm_priority(LlmPriority::WikiUpdater, async move {
            let _p = l_bg.acquire().await;
            o_bg.lock().unwrap().push("bg");
        }));

        tokio::time::sleep(Duration::from_millis(20)).await;

        let l_fg = limiter.clone();
        let o_fg = Arc::clone(&order);
        let fg_task = tokio::spawn(with_llm_priority(LlmPriority::Foreground, async move {
            let _p = l_fg.acquire().await;
            o_fg.lock().unwrap().push("fg");
        }));

        tokio::time::sleep(Duration::from_millis(20)).await;
        drop(holder);

        fg_task.await.expect("fg join");
        bg_task.await.expect("bg join");
        assert_eq!(*order.lock().unwrap(), vec!["fg", "bg"]);
    }
}
