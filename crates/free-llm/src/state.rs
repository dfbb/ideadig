use std::collections::{BTreeMap, VecDeque};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::Notify;

use crate::ports::{
    BoxFuture, DiscoveryLoadResult, DiscoveryStore, HealthLoadResult, HealthStore, RngSource,
};
use crate::types::{FailureCategory, PersistedDiscovery, PersistedHealth, PersistedMetrics};

pub const DAY_MS: u64 = 86_400_000;
pub const MAX_BACKOFF_MS: u64 = 7 * DAY_MS;
pub const MAX_FAILURES: u32 = 100;
pub const MAX_HEALTH_ENTRIES: usize = 128;
pub const HEALTH_LOAD_TIMEOUT: Duration = Duration::from_millis(1_000);
pub const HEALTH_SAVE_THROTTLE: Duration = Duration::from_millis(5_000);

/// Asymmetric EMA update: reliability 0.75/0.25, latency reflects slowdowns immediately
/// and recovers smoothly.
pub fn observe_performance(
    metrics: &mut PersistedMetrics,
    success: bool,
    raw_latency_ms: f64,
    now_ms: u64,
) {
    let obs = raw_latency_ms.clamp(1.0, 60_000.0);
    let prev_rel = metrics.reliability.unwrap_or(1.0);
    let rel = prev_rel * 0.75 + if success { 0.25 } else { 0.0 };
    let lat = if success {
        let prev_lat = metrics.latency_ms.unwrap_or(obs);
        obs.max(prev_lat * 0.75 + obs * 0.25)
    } else {
        metrics.latency_ms.unwrap_or(1_000.0)
    };
    metrics.reliability = Some(rel);
    metrics.latency_ms = Some(lat);
    metrics.observed_at_ms = now_ms;
    metrics.last_used_ms = now_ms;
}

/// Computes dynamic routing weight with 24h linear decay back to prior (`rel=1.0`, `lat=1000ms`).
pub fn dynamic_weight(metrics: &PersistedMetrics, base_weight: f64, now_ms: u64) -> f64 {
    let age =
        (now_ms.saturating_sub(metrics.observed_at_ms) as f64 / DAY_MS as f64).clamp(0.0, 1.0);
    let rel = metrics.reliability.unwrap_or(1.0);
    let lat = metrics.latency_ms.unwrap_or(1_000.0);
    let rel_decayed = rel + (1.0 - rel) * age;
    let lat_decayed = lat + (1_000.0 - lat) * age;
    (base_weight * rel_decayed.powi(2) * (1_000.0 / lat_decayed.max(1.0)).min(4.0)).max(0.05)
}

/// Computes five-category exponential backoff with `[1.0, 1.2]` upward jitter.
pub fn compute_backoff_ms(
    category: FailureCategory,
    failures: u32,
    retry_after: Option<Duration>,
    transient_base: Duration,
    rng: &dyn RngSource,
) -> u64 {
    if let Some(d) = retry_after
        && !d.is_zero()
    {
        return (d.as_millis() as u64).clamp(1_000, MAX_BACKOFF_MS);
    }
    let (base_ms, max_ms) = match category {
        FailureCategory::Request => return 0,
        FailureCategory::RateLimit => (300_000_u64, 21_600_000_u64),
        FailureCategory::Quota => (DAY_MS, DAY_MS),
        FailureCategory::Blocked => (21_600_000_u64, DAY_MS),
        FailureCategory::Unavailable => (
            (transient_base.as_millis() as u64).max(1_000),
            1_800_000_u64,
        ),
    };
    let exp = failures.saturating_sub(1).min(8);
    let raw = base_ms.saturating_mul(1_u64 << exp).min(max_ms);
    let jitter = 1.0 + rng.next_f64().clamp(0.0, 1.0) * 0.2;
    ((raw as f64 * jitter).round() as u64).min(MAX_BACKOFF_MS)
}

/// Records a failure, increments `generation`, applies backoff if category cools down,
/// and returns the computed backoff in milliseconds.
pub fn record_failure(
    metrics: &mut PersistedMetrics,
    category: FailureCategory,
    retry_after: Option<Duration>,
    transient_base: Duration,
    now_ms: u64,
    rng: &dyn RngSource,
) -> u64 {
    observe_performance(metrics, false, 1_000.0, now_ms);
    if category == FailureCategory::Request {
        return 0;
    }
    metrics.failures = metrics.failures.saturating_add(1).min(MAX_FAILURES);
    metrics.generation = metrics.generation.wrapping_add(1);
    let backoff_ms =
        compute_backoff_ms(category, metrics.failures, retry_after, transient_base, rng);
    let retry_at = now_ms.saturating_add(backoff_ms);
    if retry_at > metrics.retry_at_ms {
        metrics.retry_at_ms = retry_at;
    }
    backoff_ms
}

/// Records a success. Only clears cooldown and `failures` when `captured_generation` matches.
pub fn record_success(
    metrics: &mut PersistedMetrics,
    captured_generation: u64,
    latency_ms: f64,
    now_ms: u64,
) {
    observe_performance(metrics, true, latency_ms, now_ms);
    if metrics.generation == captured_generation {
        metrics.failures = 0;
        metrics.retry_at_ms = 0;
    }
}

/// Largest-remainder rounding so weights sum to exactly `1000` (100.0%).
pub fn largest_remainder_tenths(weights: &[f64]) -> Vec<u16> {
    if weights.is_empty() {
        return Vec::new();
    }
    let total: f64 = weights
        .iter()
        .copied()
        .filter(|w| *w > 0.0 && w.is_finite())
        .sum();
    if total <= 0.0 {
        let mut out = vec![0_u16; weights.len()];
        let even = 1_000_usize / weights.len();
        let rem = 1_000_usize % weights.len();
        for (i, slot) in out.iter_mut().enumerate() {
            *slot = (even + usize::from(i < rem)) as u16;
        }
        return out;
    }

    let mut floors = Vec::with_capacity(weights.len());
    let mut remainders = Vec::with_capacity(weights.len());
    let mut floor_sum = 0_usize;
    for (idx, &w) in weights.iter().enumerate() {
        let exact = if w > 0.0 && w.is_finite() {
            (w / total) * 1_000.0
        } else {
            0.0
        };
        let f = exact.floor() as usize;
        floor_sum += f;
        floors.push(f);
        remainders.push((idx, exact - f as f64));
    }
    let mut deficit = 1_000_usize.saturating_sub(floor_sum);
    remainders.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    for (idx, _) in remainders {
        if deficit == 0 {
            break;
        }
        floors[idx] += 1;
        deficit -= 1;
    }
    floors.into_iter().map(|v| v as u16).collect()
}

/// Evicts oldest entries when health maps exceed `MAX_HEALTH_ENTRIES`.
pub fn prune_lru(map: &mut BTreeMap<String, PersistedMetrics>, max_entries: usize) {
    while map.len() > max_entries {
        let oldest = map
            .iter()
            .min_by_key(|(_, m)| m.last_used_ms)
            .map(|(k, _)| k.clone());
        match oldest {
            Some(key) => {
                map.remove(&key);
            }
            None => break,
        }
    }
}

/// Non-blocking single-interval limiter (used by Pollinations Classic: 1 req / 45s).
pub struct IntervalRateLimiter {
    min_interval_ms: u64,
    next_allowed_ms: u64,
}

impl IntervalRateLimiter {
    pub fn new(min_interval: Duration) -> Self {
        Self {
            min_interval_ms: min_interval.as_millis() as u64,
            next_allowed_ms: 0,
        }
    }

    pub fn set_min_interval(&mut self, min_interval: Duration) {
        self.min_interval_ms = min_interval.as_millis() as u64;
    }

    pub fn try_acquire(&mut self, now_ms: u64) -> bool {
        if now_ms < self.next_allowed_ms {
            return false;
        }
        self.next_allowed_ms = now_ms.saturating_add(self.min_interval_ms);
        true
    }

    pub fn sync_retry_at(&mut self, retry_at_ms: u64) {
        if retry_at_ms > self.next_allowed_ms {
            self.next_allowed_ms = retry_at_ms;
        }
    }
}

/// Non-blocking sliding-window RPM limiter (used by FLOPMesh: 30 RPM).
pub struct RpmRateLimiter {
    max_rpm: usize,
    hits: VecDeque<u64>,
}

impl RpmRateLimiter {
    pub fn new(max_rpm: usize) -> Self {
        Self {
            max_rpm,
            hits: VecDeque::new(),
        }
    }

    pub fn set_max_rpm(&mut self, max_rpm: usize) {
        self.max_rpm = max_rpm;
    }

    pub fn try_acquire(&mut self, now_ms: u64) -> bool {
        if self.max_rpm == 0 {
            return false;
        }
        while let Some(&front) = self.hits.front() {
            if now_ms.saturating_sub(front) >= 60_000 {
                self.hits.pop_front();
            } else {
                break;
            }
        }
        if self.hits.len() >= self.max_rpm {
            return false;
        }
        self.hits.push_back(now_ms);
        true
    }
}

struct PendingWrite {
    snapshot: PersistedHealth,
    epoch: u64,
    immediate: bool,
}

struct StoreInner {
    target: Mutex<(PathBuf, u64)>,
    pending: Mutex<Option<PendingWrite>>,
    last_write_at: Mutex<Option<Instant>>,
    write_lock: tokio::sync::Mutex<()>,
    writer_running: AtomicBool,
    notify: Notify,
    done_notify: Notify,
    tmp_seq: AtomicU64,
    load_timeout: Duration,
    save_throttle: Duration,
}

/// Atomic JSON health store with `1s` read timeout protection, `5s` success throttling,
/// and epoch-guarded in-place `rebind_path`.
pub struct JsonFileHealthStore {
    inner: Arc<StoreInner>,
}

impl JsonFileHealthStore {
    pub fn new(path: PathBuf) -> Self {
        Self::with_timings(path, HEALTH_LOAD_TIMEOUT, HEALTH_SAVE_THROTTLE)
    }

    pub(crate) fn with_timings(
        path: PathBuf,
        load_timeout: Duration,
        save_throttle: Duration,
    ) -> Self {
        Self {
            inner: Arc::new(StoreInner {
                target: Mutex::new((path, 0)),
                pending: Mutex::new(None),
                last_write_at: Mutex::new(None),
                write_lock: tokio::sync::Mutex::new(()),
                writer_running: AtomicBool::new(false),
                notify: Notify::new(),
                done_notify: Notify::new(),
                tmp_seq: AtomicU64::new(0),
                load_timeout,
                save_throttle,
            }),
        }
    }

    fn enqueue(&self, snapshot: PersistedHealth, immediate: bool) {
        let epoch = self.inner.target.lock().map(|g| g.1).unwrap_or(0);
        if let Ok(mut guard) = self.inner.pending.lock() {
            let merge_immediate = immediate
                || guard
                    .as_ref()
                    .is_some_and(|p| p.immediate && p.epoch == epoch);
            *guard = Some(PendingWrite {
                snapshot,
                epoch,
                immediate: merge_immediate,
            });
        }
        self.inner.notify.notify_one();
        if !self.inner.writer_running.swap(true, Ordering::AcqRel) {
            let inner = Arc::clone(&self.inner);
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    run_writer_loop(inner).await;
                });
            } else {
                self.inner.writer_running.store(false, Ordering::Release);
            }
        }
    }

    pub async fn flush(&self) {
        loop {
            let idle = !self.inner.writer_running.load(Ordering::Acquire)
                && self
                    .inner
                    .pending
                    .lock()
                    .map(|g| g.is_none())
                    .unwrap_or(true);
            if idle {
                return;
            }
            self.inner.done_notify.notified().await;
        }
    }
}

async fn write_atomic(path: &Path, bytes: &[u8], seq: u64) -> Result<(), std::io::Error> {
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let tmp_name = format!(
        ".{}.tmp.{}.{}",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("health"),
        std::process::id(),
        seq
    );
    let tmp_path = path.with_file_name(tmp_name);
    tokio::fs::write(&tmp_path, bytes).await?;
    if let Err(err) = tokio::fs::rename(&tmp_path, path).await {
        let _ = tokio::fs::remove_file(&tmp_path).await;
        return Err(err);
    }
    Ok(())
}

async fn run_writer_loop(inner: Arc<StoreInner>) {
    loop {
        let wait_dur = {
            let pending_guard = match inner.pending.lock() {
                Ok(g) => g,
                Err(_) => {
                    inner.writer_running.store(false, Ordering::Release);
                    inner.done_notify.notify_waiters();
                    return;
                }
            };
            let Some(ref pending) = *pending_guard else {
                inner.writer_running.store(false, Ordering::Release);
                inner.done_notify.notify_waiters();
                return;
            };
            if pending.immediate {
                Duration::ZERO
            } else {
                let elapsed = inner
                    .last_write_at
                    .lock()
                    .ok()
                    .and_then(|g| *g)
                    .map(|t| t.elapsed());
                match elapsed {
                    Some(e) if e < inner.save_throttle => inner.save_throttle - e,
                    _ => Duration::ZERO,
                }
            }
        };

        if !wait_dur.is_zero() {
            tokio::select! {
                _ = tokio::time::sleep(wait_dur) => {}
                _ = inner.notify.notified() => {
                    continue;
                }
            }
        }

        let _write_guard = inner.write_lock.lock().await;
        let next = inner.pending.lock().ok().and_then(|mut g| g.take());
        let Some(item) = next else {
            continue;
        };
        let target_snapshot = inner.target.lock().ok().map(|g| (g.0.clone(), g.1));
        let Some((path, current_epoch)) = target_snapshot else {
            continue;
        };
        // Never write stale state to an old directory after `rebind_path`.
        if item.epoch != current_epoch {
            continue;
        }
        if let Ok(bytes) = serde_json::to_vec_pretty(&item.snapshot) {
            let seq = inner.tmp_seq.fetch_add(1, Ordering::Relaxed);
            if let Err(err) = write_atomic(&path, &bytes, seq).await {
                tracing::warn!(error = %err.kind(), "failed to persist free-llm health snapshot");
            } else if let Ok(mut last) = inner.last_write_at.lock() {
                *last = Some(Instant::now());
            }
        }
    }
}

impl HealthStore for JsonFileHealthStore {
    fn load<'a>(&'a self) -> BoxFuture<'a, HealthLoadResult> {
        let path = self.inner.target.lock().ok().map(|g| g.0.clone());
        let timeout = self.inner.load_timeout;
        Box::pin(async move {
            let Some(path) = path else {
                return HealthLoadResult::TimedOutOrError;
            };
            let read_res = tokio::time::timeout(timeout, tokio::fs::read(&path)).await;
            match read_res {
                Err(_) => {
                    tracing::warn!("free-llm health load timed out; keeping non-overwriting state");
                    HealthLoadResult::TimedOutOrError
                }
                Ok(Err(err)) if err.kind() == ErrorKind::NotFound => HealthLoadResult::Missing,
                Ok(Err(_)) => HealthLoadResult::TimedOutOrError,
                Ok(Ok(bytes)) => match serde_json::from_slice::<PersistedHealth>(&bytes) {
                    Ok(parsed) => HealthLoadResult::Loaded(parsed),
                    Err(_) => HealthLoadResult::TimedOutOrError,
                },
            }
        })
    }

    fn save_immediate(&self, snapshot: PersistedHealth) {
        self.enqueue(snapshot, true);
    }

    fn save_throttled(&self, snapshot: PersistedHealth) {
        self.enqueue(snapshot, false);
    }

    fn rebind_path(&self, new_path: PathBuf) {
        if let Ok(mut target) = self.inner.target.lock() {
            target.0 = new_path;
            target.1 = target.1.wrapping_add(1);
        }
        if let Ok(mut pending) = self.inner.pending.lock() {
            *pending = None;
        }
        if let Ok(mut last) = self.inner.last_write_at.lock() {
            *last = None;
        }
        self.inner.notify.notify_one();
    }

    fn has_backing_path(&self) -> bool {
        true
    }
}

/// Atomic JSON discovery store (`free-llm-discovered.json`) with `1s` load timeout protection
/// and epoch-guarded `rebind_path`.
pub struct JsonFileDiscoveryStore {
    target: Mutex<(PathBuf, u64)>,
    write_lock: Arc<tokio::sync::Mutex<()>>,
    tmp_seq: AtomicU64,
    load_timeout: Duration,
}

impl JsonFileDiscoveryStore {
    pub fn new(path: PathBuf) -> Self {
        Self::with_timeout(path, HEALTH_LOAD_TIMEOUT)
    }

    pub(crate) fn with_timeout(path: PathBuf, load_timeout: Duration) -> Self {
        Self {
            target: Mutex::new((path, 0)),
            write_lock: Arc::new(tokio::sync::Mutex::new(())),
            tmp_seq: AtomicU64::new(0),
            load_timeout,
        }
    }
}

impl DiscoveryStore for JsonFileDiscoveryStore {
    fn load<'a>(&'a self) -> BoxFuture<'a, DiscoveryLoadResult> {
        let path = self.target.lock().ok().map(|g| g.0.clone());
        let timeout = self.load_timeout;
        Box::pin(async move {
            let Some(path) = path else {
                return DiscoveryLoadResult::TimedOutOrError;
            };
            let read_res = tokio::time::timeout(timeout, tokio::fs::read(&path)).await;
            match read_res {
                Err(_) => {
                    tracing::warn!(
                        "free-llm discovery load timed out; keeping non-overwriting state"
                    );
                    DiscoveryLoadResult::TimedOutOrError
                }
                Ok(Err(err)) if err.kind() == ErrorKind::NotFound => DiscoveryLoadResult::Missing,
                Ok(Err(_)) => DiscoveryLoadResult::TimedOutOrError,
                Ok(Ok(bytes)) => match serde_json::from_slice::<PersistedDiscovery>(&bytes) {
                    Ok(parsed) => DiscoveryLoadResult::Loaded(parsed),
                    Err(_) => DiscoveryLoadResult::TimedOutOrError,
                },
            }
        })
    }

    fn save_immediate<'a>(&'a self, snapshot: PersistedDiscovery) -> BoxFuture<'a, ()> {
        let captured = self.target.lock().ok().map(|g| (g.0.clone(), g.1));
        let write_lock = Arc::clone(&self.write_lock);
        let seq = self.tmp_seq.fetch_add(1, Ordering::Relaxed);
        Box::pin(async move {
            let Some((path, epoch)) = captured else {
                return;
            };
            let _guard = write_lock.lock().await;
            let current_epoch = self.target.lock().ok().map(|g| g.1);
            if current_epoch != Some(epoch) {
                return;
            }
            if let Ok(bytes) = serde_json::to_vec_pretty(&snapshot)
                && let Err(err) = write_atomic(&path, &bytes, seq).await
            {
                tracing::warn!(
                    error = %err.kind(),
                    "failed to persist free-llm discovered endpoints"
                );
            }
        })
    }

    fn rebind_path(&self, new_path: PathBuf) {
        if let Ok(mut target) = self.target.lock() {
            target.0 = new_path;
            target.1 = target.1.wrapping_add(1);
        }
    }

    fn has_backing_path(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FixedRng(f64);
    impl RngSource for FixedRng {
        fn next_f64(&self) -> f64 {
            self.0
        }
    }

    #[test]
    fn ema_asymmetric_latency_and_24h_linear_decay() {
        let mut m = PersistedMetrics::default();
        observe_performance(&mut m, true, 1000.0, 0);
        assert_eq!(m.reliability, Some(1.0));
        assert_eq!(m.latency_ms, Some(1000.0));

        // Spike slows immediately.
        observe_performance(&mut m, true, 4000.0, 100);
        assert_eq!(m.latency_ms, Some(4000.0));

        // Faster response recovers smoothly: 4000*0.75 + 1000*0.25 = 3250.
        observe_performance(&mut m, true, 1000.0, 200);
        assert_eq!(m.latency_ms, Some(3250.0));

        // Failure lowers reliability: 1.0*0.75 + 0 = 0.75.
        observe_performance(&mut m, false, 1000.0, 300);
        assert_eq!(m.reliability, Some(0.75));

        // After 24h, decays back to prior (reliability=1.0, latency=1000ms) => base_weight.
        let w = dynamic_weight(&m, 5.0, 300 + 86_400_000);
        assert!((w - 5.0).abs() < 1e-6, "expected 5.0, got {w}");
    }

    #[test]
    fn backoff_table_jitter_and_generation_isolation() {
        let rng = FixedRng(0.5); // jitter = 1.1
        let base = Duration::from_secs(60);
        assert_eq!(
            compute_backoff_ms(FailureCategory::Request, 1, None, base, &rng),
            0
        );
        assert_eq!(
            compute_backoff_ms(FailureCategory::RateLimit, 1, None, base, &rng),
            330_000
        );
        assert_eq!(
            compute_backoff_ms(FailureCategory::Quota, 1, None, base, &rng),
            95_040_000
        );
        assert_eq!(
            compute_backoff_ms(FailureCategory::Blocked, 1, None, base, &rng),
            23_760_000
        );
        assert_eq!(
            compute_backoff_ms(FailureCategory::Unavailable, 1, None, base, &rng),
            66_000
        );
        assert_eq!(
            compute_backoff_ms(
                FailureCategory::RateLimit,
                1,
                Some(Duration::from_secs(45)),
                base,
                &rng
            ),
            45_000
        );

        let mut m = PersistedMetrics::default();
        let old_gen = m.generation;
        record_failure(&mut m, FailureCategory::RateLimit, None, base, 1_000, &rng);
        assert!(m.generation > old_gen);
        let saved_retry = m.retry_at_ms;
        let saved_failures = m.failures;
        // Stale success from old generation MUST NOT clear cooldown or failures.
        record_success(&mut m, old_gen, 500.0, 2_000);
        assert_eq!(m.retry_at_ms, saved_retry);
        assert_eq!(m.failures, saved_failures);
        // Matching generation clears cooldown.
        let cur_gen = m.generation;
        record_success(&mut m, cur_gen, 500.0, 2_500);
        assert_eq!(m.retry_at_ms, 0);
        assert_eq!(m.failures, 0);
    }

    #[test]
    fn largest_remainder_sums_to_1000() {
        let res = largest_remainder_tenths(&[1.0, 1.0, 1.0]);
        assert_eq!(res, vec![334, 333, 333]);
        assert_eq!(res.iter().sum::<u16>(), 1000);
    }

    #[test]
    fn rate_limiters_enforce_interval_and_rpm() {
        let mut interval = IntervalRateLimiter::new(Duration::from_millis(45_000));
        assert!(interval.try_acquire(1_000));
        assert!(!interval.try_acquire(45_999));
        assert!(interval.try_acquire(46_000));
        interval.sync_retry_at(100_000);
        assert!(!interval.try_acquire(99_999));
        assert!(interval.try_acquire(100_000));

        let mut rpm = RpmRateLimiter::new(2);
        assert!(rpm.try_acquire(0));
        assert!(rpm.try_acquire(10_000));
        assert!(!rpm.try_acquire(20_000));
        assert!(rpm.try_acquire(60_000));
    }

    #[tokio::test]
    async fn health_store_throttles_persists_and_rebinds_cleanly() {
        let dir_a = tempfile::tempdir().unwrap();
        let dir_b = tempfile::tempdir().unwrap();
        let path_a = dir_a.path().join("free-llm-health.json");
        let path_b = dir_b.path().join("free-llm-health.json");

        let store = JsonFileHealthStore::with_timings(
            path_a.clone(),
            HEALTH_LOAD_TIMEOUT,
            Duration::from_millis(80),
        );
        let snap = PersistedHealth {
            updated_at_ms: 123,
            ..PersistedHealth::default()
        };
        store.save_immediate(snap);
        store.flush().await;
        assert!(path_a.exists());

        // Throttled consecutive writes coalesce to the latest value.
        let s1 = PersistedHealth {
            updated_at_ms: 200,
            ..PersistedHealth::default()
        };
        let s2 = PersistedHealth {
            updated_at_ms: 201,
            ..PersistedHealth::default()
        };
        store.save_throttled(s1);
        store.save_throttled(s2);
        store.flush().await;
        let loaded_a: PersistedHealth =
            serde_json::from_slice(&std::fs::read(&path_a).unwrap()).unwrap();
        assert_eq!(loaded_a.updated_at_ms, 201);

        // Rebind before writing new state; old directory must not receive new snapshot.
        store.rebind_path(path_b.clone());
        let snap_b = PersistedHealth {
            updated_at_ms: 456,
            ..PersistedHealth::default()
        };
        store.save_immediate(snap_b);
        store.flush().await;

        let loaded_a_after: PersistedHealth =
            serde_json::from_slice(&std::fs::read(&path_a).unwrap()).unwrap();
        let loaded_b: PersistedHealth =
            serde_json::from_slice(&std::fs::read(&path_b).unwrap()).unwrap();
        assert_eq!(loaded_a_after.updated_at_ms, 201);
        assert_eq!(loaded_b.updated_at_ms, 456);

        // Corrupt file returns TimedOutOrError, never Missing.
        std::fs::write(&path_b, b"{not json").unwrap();
        assert_eq!(store.load().await, HealthLoadResult::TimedOutOrError);
    }

    #[tokio::test]
    async fn discovery_store_persists_atomically_rebinds_and_flags_corrupt() {
        let dir_a = tempfile::tempdir().unwrap();
        let dir_b = tempfile::tempdir().unwrap();
        let path_a = dir_a.path().join("free-llm-discovered.json");
        let path_b = dir_b.path().join("free-llm-discovered.json");

        let store = JsonFileDiscoveryStore::new(path_a.clone());
        assert_eq!(store.load().await, DiscoveryLoadResult::Missing);

        let snap_a = PersistedDiscovery {
            etag: Some("\"v1\"".to_string()),
            last_checked_ms: 10_000,
            endpoints: Vec::new(),
        };
        store.save_immediate(snap_a.clone()).await;
        assert_eq!(
            store.load().await,
            DiscoveryLoadResult::Loaded(snap_a.clone())
        );

        store.rebind_path(path_b.clone());
        let snap_b = PersistedDiscovery {
            etag: Some("\"v2\"".to_string()),
            last_checked_ms: 20_000,
            endpoints: Vec::new(),
        };
        store.save_immediate(snap_b.clone()).await;
        assert_eq!(store.load().await, DiscoveryLoadResult::Loaded(snap_b));
        let raw_a: PersistedDiscovery =
            serde_json::from_slice(&std::fs::read(&path_a).unwrap()).unwrap();
        assert_eq!(raw_a, snap_a);

        std::fs::write(&path_b, b"{broken").unwrap();
        assert_eq!(store.load().await, DiscoveryLoadResult::TimedOutOrError);
    }
}
