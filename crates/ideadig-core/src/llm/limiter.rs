//! Global remote LLM concurrency limiter and priority-aware local GPU limiter.

use std::future::Future;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use tokio::sync::Notify;

use crate::gpu::{CachedGpuSampler, GpuSampler};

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

tokio::task_local! {
    pub(super) static HELD_LLM_PERMIT_SLOT: Arc<Mutex<Option<LlmConcurrencyPermit>>>;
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

    pub(super) fn limiter_id(&self) -> Option<usize> {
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

    pub(super) fn id(&self) -> usize {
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

    pub(super) fn id(&self) -> usize {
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
    pub(super) fn waiter_count(&self) -> usize {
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

