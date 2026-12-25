use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use tokio::sync::{Notify, oneshot};
use tokio_util::sync::CancellationToken;

use crate::ports::{SharedClock, SharedRng, SystemClock, SystemRng};
use crate::scheduler::routing_policy::MAX_COOLDOWN_MS;
use crate::types::Priority;

const ONE_SECOND_MS: u64 = 1_000;
const ONE_MINUTE_MS: u64 = 60_000;
const RATE_LIMIT_MIN_COOLDOWN_MS: u64 = 2_000;
const RATE_LIMIT_MAX_COOLDOWN_MS: u64 = 60_000;

#[derive(Debug, Clone)]
pub struct SchedulerConfig {
    pub global_max_concurrency: usize,
    pub global_rps: usize,
    pub global_rpm: usize,
    pub quota_recovery_window: Duration,
    pub interactive_streak_limit: usize,
}

impl Default for SchedulerConfig {
    fn default() -> Self {
        Self {
            global_max_concurrency: 10,
            global_rps: 10,
            global_rpm: 250,
            quota_recovery_window: Duration::from_millis(60_000),
            interactive_streak_limit: 4,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum BucketKey {
    Global,
    Service(String),
    /// Encoded as `service\0model`.
    Model(String),
}

impl BucketKey {
    pub fn service(service: &str) -> Self {
        Self::Service(service.to_string())
    }

    pub fn model(service: &str, model: &str) -> Self {
        Self::Model(format!("{service}\0{model}"))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BucketLimit {
    pub concurrency: usize,
    pub per_second: usize,
    pub per_minute: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduleKey {
    pub service: String,
    pub model: Option<String>,
    pub quota_scope: Option<String>,
}

impl ScheduleKey {
    pub fn new(service: impl Into<String>) -> Self {
        Self {
            service: service.into(),
            model: None,
            quota_scope: None,
        }
    }

    pub fn with_model(mut self, model: impl Into<String>) -> Self {
        self.model = Some(model.into());
        self
    }

    pub fn with_quota_scope(mut self, scope: impl Into<String>) -> Self {
        self.quota_scope = Some(scope.into());
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SchedulerError {
    #[error("scheduler request cancelled")]
    Cancelled,
    #[error("scheduler deadline exceeded")]
    DeadlineExceeded,
    #[error("quota scope in cooldown (status={status}, retry_after_ms={retry_after_ms})")]
    Cooldown { status: u16, retry_after_ms: u64 },
}

#[derive(Debug, Default)]
struct BucketState {
    active: usize,
    starts: VecDeque<u64>,
}

impl BucketState {
    fn prune(&mut self, now_ms: u64) {
        let cutoff = now_ms.saturating_sub(ONE_MINUTE_MS);
        while let Some(&front) = self.starts.front() {
            if front <= cutoff {
                self.starts.pop_front();
            } else {
                break;
            }
        }
    }

    fn wait_for(&mut self, now_ms: u64, limit: BucketLimit) -> Option<u64> {
        self.prune(now_ms);
        if limit.concurrency > 0 && self.active >= limit.concurrency {
            return None;
        }
        let mut wait_ms = 0u64;
        if limit.per_second > 0 {
            let sec_cutoff = now_ms.saturating_sub(ONE_SECOND_MS);
            let recent_count = self
                .starts
                .iter()
                .rev()
                .take_while(|&&t| t > sec_cutoff)
                .count();
            if recent_count >= limit.per_second {
                let idx = self.starts.len() - limit.per_second;
                if let Some(&pivot) = self.starts.get(idx) {
                    wait_ms =
                        wait_ms.max(pivot.saturating_add(ONE_SECOND_MS).saturating_sub(now_ms));
                }
            }
        }
        if limit.per_minute > 0 && self.starts.len() >= limit.per_minute {
            let idx = self.starts.len() - limit.per_minute;
            if let Some(&pivot) = self.starts.get(idx) {
                wait_ms = wait_ms.max(pivot.saturating_add(ONE_MINUTE_MS).saturating_sub(now_ms));
            }
        }
        Some(wait_ms)
    }
}

#[derive(Debug, Clone)]
struct CooldownState {
    until_ms: u64,
    failures: u32,
    status: u16,
    probe: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct DequeKey {
    keys: Vec<BucketKey>,
    quota_scope: Option<String>,
    priority_rank: u8,
}

struct PendingEntry {
    id: u64,
    order: u64,
    priority: Priority,
    keys: Vec<BucketKey>,
    primary_key: BucketKey,
    quota_scope: Option<String>,
    deadline_at_ms: u64,
    tx: Option<oneshot::Sender<Result<SchedulePermit, SchedulerError>>>,
}

struct SchedulerState {
    next_id: u64,
    next_order: u64,
    last_now_ms: u64,
    limits: HashMap<BucketKey, BucketLimit>,
    buckets: HashMap<BucketKey, BucketState>,
    cooldowns: HashMap<String, CooldownState>,
    pending: HashMap<u64, PendingEntry>,
    deques: HashMap<DequeKey, VecDeque<u64>>,
    deadline_heap: BinaryHeap<Reverse<(u64, u64, u64)>>,
    interactive_streak: HashMap<BucketKey, usize>,
    next_wake_ms: Option<u64>,
}

struct SchedulerInner {
    config: SchedulerConfig,
    clock: SharedClock,
    rng: SharedRng,
    state: Mutex<SchedulerState>,
    notify: Notify,
}

/// Active concurrency lease returned by `RequestScheduler::acquire`.
pub struct SchedulePermit {
    entry_id: u64,
    keys: Vec<BucketKey>,
    quota_scope: Option<String>,
    is_probe: bool,
    completed_ok: bool,
    recovery_failed: bool,
    inner: Arc<SchedulerInner>,
}

impl std::fmt::Debug for SchedulePermit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SchedulePermit")
            .field("entry_id", &self.entry_id)
            .field("is_probe", &self.is_probe)
            .finish()
    }
}

impl SchedulePermit {
    pub fn finish_ok(&mut self) {
        self.completed_ok = true;
    }

    pub fn finish_error(&mut self, status: Option<u16>, retry_after: Option<Duration>) {
        self.recovery_failed = true;
        if let (Some(scope), Some(code)) = (self.quota_scope.as_deref(), status)
            && (code == 429 || code == 503)
        {
            record_cooldown_inner(&self.inner, scope, code, retry_after);
        }
    }
}

impl Drop for SchedulePermit {
    fn drop(&mut self) {
        let deliveries = {
            let mut st = self.inner.state.lock();
            let now_ms = read_now_and_prune(&self.inner, &mut st);
            for key in &self.keys {
                if let Some(bucket) = st.buckets.get_mut(key) {
                    bucket.active = bucket.active.saturating_sub(1);
                    bucket.prune(now_ms);
                    if bucket.active == 0 && bucket.starts.is_empty() {
                        st.buckets.remove(key);
                    }
                }
            }
            if self.is_probe
                && let Some(scope) = self.quota_scope.as_deref()
                && let Some(cooldown) = st.cooldowns.get_mut(scope)
                && cooldown.probe == Some(self.entry_id)
            {
                if self.completed_ok && !self.recovery_failed {
                    st.cooldowns.remove(scope);
                } else {
                    cooldown.probe = None;
                }
            }
            drain_locked(&self.inner, &mut st, now_ms)
        };
        send_deliveries(deliveries);
        self.inner.notify.notify_waiters();
    }
}

/// Fair `4:1` interactive/batch request scheduler with multi-dimensional rate-limit buckets,
/// lazy-evicting deadline min-heap, and `quota_scope` 429/503 cooldown recovery windows.
#[derive(Clone)]
pub struct RequestScheduler {
    inner: Arc<SchedulerInner>,
}

impl Default for RequestScheduler {
    fn default() -> Self {
        Self::new(SchedulerConfig::default())
    }
}

impl std::fmt::Debug for RequestScheduler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RequestScheduler")
            .field("config", &self.inner.config)
            .finish()
    }
}

impl RequestScheduler {
    pub fn new(config: SchedulerConfig) -> Self {
        Self::with_clock_and_rng(config, Arc::new(SystemClock), Arc::new(SystemRng))
    }

    pub fn with_clock(config: SchedulerConfig, clock: SharedClock) -> Self {
        Self::with_clock_and_rng(config, clock, Arc::new(SystemRng))
    }

    pub fn with_clock_and_rng(config: SchedulerConfig, clock: SharedClock, rng: SharedRng) -> Self {
        let now_ms = clock.now_ms();
        Self {
            inner: Arc::new(SchedulerInner {
                config,
                clock,
                rng,
                state: Mutex::new(SchedulerState {
                    next_id: 1,
                    next_order: 1,
                    last_now_ms: now_ms,
                    limits: HashMap::new(),
                    buckets: HashMap::new(),
                    cooldowns: HashMap::new(),
                    pending: HashMap::new(),
                    deques: HashMap::new(),
                    deadline_heap: BinaryHeap::new(),
                    interactive_streak: HashMap::new(),
                    next_wake_ms: None,
                }),
                notify: Notify::new(),
            }),
        }
    }

    pub fn config(&self) -> &SchedulerConfig {
        &self.inner.config
    }

    pub fn set_bucket_limit(&self, key: BucketKey, limit: BucketLimit) {
        let deliveries = {
            let mut st = self.inner.state.lock();
            st.limits.insert(key, limit);
            let now_ms = read_now_and_prune(&self.inner, &mut st);
            drain_locked(&self.inner, &mut st, now_ms)
        };
        send_deliveries(deliveries);
        self.inner.notify.notify_waiters();
    }

    pub fn record_cooldown(&self, quota_scope: &str, status: u16, retry_after: Option<Duration>) {
        record_cooldown_inner(&self.inner, quota_scope, status, retry_after);
    }

    pub fn has_cooldown(&self, quota_scope: &str) -> bool {
        let mut st = self.inner.state.lock();
        let _ = read_now_and_prune(&self.inner, &mut st);
        st.cooldowns.contains_key(quota_scope)
    }

    pub fn reset_cooldowns(&self) {
        let deliveries = {
            let mut st = self.inner.state.lock();
            st.cooldowns.clear();
            let now_ms = read_now_and_prune(&self.inner, &mut st);
            drain_locked(&self.inner, &mut st, now_ms)
        };
        send_deliveries(deliveries);
        self.inner.notify.notify_waiters();
    }

    pub fn pending_count(&self) -> usize {
        self.inner.state.lock().pending.len()
    }

    /// Re-evaluates queued deadlines, cooldowns, and rate buckets against the current clock.
    pub fn poll(&self) {
        self.drain();
        self.inner.notify.notify_waiters();
    }

    pub async fn acquire(
        &self,
        key: ScheduleKey,
        priority: Priority,
        deadline_at_ms: u64,
        cancel: &CancellationToken,
    ) -> Result<SchedulePermit, SchedulerError> {
        if cancel.is_cancelled() {
            return Err(SchedulerError::Cancelled);
        }

        let (tx, mut rx) = oneshot::channel();
        let entry_id = {
            let mut st = self.inner.state.lock();
            let now_ms = read_now_and_prune(&self.inner, &mut st);
            if deadline_at_ms <= now_ms {
                return Err(SchedulerError::DeadlineExceeded);
            }
            if let Some(scope) = key.quota_scope.as_deref()
                && let Some(cooldown) = st.cooldowns.get(scope)
                && cooldown.until_ms > now_ms
                && deadline_at_ms <= cooldown.until_ms
            {
                return Err(SchedulerError::Cooldown {
                    status: cooldown.status,
                    retry_after_ms: cooldown.until_ms.saturating_sub(now_ms),
                });
            }

            let id = st.next_id;
            st.next_id = st.next_id.wrapping_add(1).max(1);
            let order = st.next_order;
            st.next_order = st.next_order.wrapping_add(1).max(1);
            let keys = keys_for(&key);
            let primary_key = keys[0].clone();
            let deque_key = DequeKey {
                keys: keys.clone(),
                quota_scope: key.quota_scope.clone(),
                priority_rank: match priority {
                    Priority::Interactive => 0,
                    Priority::Batch => 1,
                },
            };
            st.deques
                .entry(deque_key.clone())
                .or_default()
                .push_back(id);
            st.deadline_heap.push(Reverse((deadline_at_ms, order, id)));
            st.pending.insert(
                id,
                PendingEntry {
                    id,
                    order,
                    priority,
                    keys,
                    primary_key,
                    quota_scope: key.quota_scope,
                    deadline_at_ms,
                    tx: Some(tx),
                },
            );
            let deliveries = drain_locked(&self.inner, &mut st, now_ms);
            drop(st);
            send_deliveries(deliveries);
            self.inner.notify.notify_waiters();
            id
        };

        loop {
            let next_wait = self.inner.state.lock().next_wake_ms;
            let notified = self.inner.notify.notified();
            tokio::pin!(notified);
            match next_wait {
                Some(wait_ms) => {
                    tokio::select! {
                        res = &mut rx => {
                            return res.unwrap_or(Err(SchedulerError::Cancelled));
                        }
                        _ = cancel.cancelled() => {
                            self.cancel_pending(entry_id);
                            return Err(SchedulerError::Cancelled);
                        }
                        _ = &mut notified => {
                            self.drain();
                        }
                        _ = tokio::time::sleep(Duration::from_millis(wait_ms.max(1))) => {
                            self.drain();
                        }
                    }
                }
                None => {
                    tokio::select! {
                        res = &mut rx => {
                            return res.unwrap_or(Err(SchedulerError::Cancelled));
                        }
                        _ = cancel.cancelled() => {
                            self.cancel_pending(entry_id);
                            return Err(SchedulerError::Cancelled);
                        }
                        _ = &mut notified => {
                            self.drain();
                        }
                    }
                }
            }
        }
    }

    fn drain(&self) {
        let deliveries = {
            let mut st = self.inner.state.lock();
            let now_ms = read_now_and_prune(&self.inner, &mut st);
            drain_locked(&self.inner, &mut st, now_ms)
        };
        send_deliveries(deliveries);
    }

    fn cancel_pending(&self, entry_id: u64) {
        let deliveries = {
            let mut st = self.inner.state.lock();
            st.pending.remove(&entry_id);
            let now_ms = read_now_and_prune(&self.inner, &mut st);
            drain_locked(&self.inner, &mut st, now_ms)
        };
        send_deliveries(deliveries);
        self.inner.notify.notify_waiters();
    }
}

type Delivery = (
    oneshot::Sender<Result<SchedulePermit, SchedulerError>>,
    Result<SchedulePermit, SchedulerError>,
);

fn send_deliveries(deliveries: Vec<Delivery>) {
    for (tx, result) in deliveries {
        let _ = tx.send(result);
    }
}

fn keys_for(key: &ScheduleKey) -> Vec<BucketKey> {
    let mut keys = Vec::with_capacity(3);
    keys.push(BucketKey::Global);
    if !key.service.is_empty() {
        keys.push(BucketKey::service(&key.service));
        if let Some(model) = key.model.as_deref()
            && !model.is_empty()
        {
            keys.push(BucketKey::model(&key.service, model));
        }
    }
    keys
}

fn limit_for(config: &SchedulerConfig, st: &SchedulerState, key: &BucketKey) -> BucketLimit {
    if let Some(&limit) = st.limits.get(key) {
        return limit;
    }
    match key {
        BucketKey::Global => BucketLimit {
            concurrency: config.global_max_concurrency,
            per_second: config.global_rps,
            per_minute: config.global_rpm,
        },
        BucketKey::Service(_) | BucketKey::Model(_) => BucketLimit {
            concurrency: 0,
            per_second: 0,
            per_minute: 0,
        },
    }
}

fn read_now_and_prune(inner: &SchedulerInner, st: &mut SchedulerState) -> u64 {
    let now_ms = inner.clock.now_ms();
    if now_ms < st.last_now_ms {
        for bucket in st.buckets.values_mut() {
            bucket.starts.clear();
        }
        st.cooldowns.clear();
    }
    let recovery_ms = inner.config.quota_recovery_window.as_millis() as u64;
    st.cooldowns.retain(|_, cooldown| {
        cooldown.probe.is_some() || cooldown.until_ms.saturating_add(recovery_ms) > now_ms
    });
    st.last_now_ms = now_ms;
    now_ms
}

fn record_cooldown_inner(
    inner: &Arc<SchedulerInner>,
    quota_scope: &str,
    status: u16,
    retry_after: Option<Duration>,
) {
    let deliveries = {
        let mut st = inner.state.lock();
        let now_ms = read_now_and_prune(inner, &mut st);
        let prev = st.cooldowns.get(quota_scope).cloned();
        let failures = prev
            .as_ref()
            .map(|c| c.failures)
            .unwrap_or(0)
            .saturating_add(1)
            .min(100);
        let delay_ms = match retry_after {
            Some(ra) if ra.as_millis() > 0 => {
                ra.as_millis()
                    .min(u128::from(MAX_COOLDOWN_MS))
                    .max(u128::from(ONE_SECOND_MS)) as u64
            }
            _ if status == 429 => {
                let exp = failures.saturating_sub(1).min(5);
                let base = RATE_LIMIT_MIN_COOLDOWN_MS
                    .saturating_mul(1u64 << exp)
                    .min(RATE_LIMIT_MAX_COOLDOWN_MS);
                let jitter = if failures > 1 {
                    1.0 + inner.rng.next_f64().clamp(0.0, 1.0) * 0.25
                } else {
                    1.0
                };
                ((base as f64 * jitter).round() as u64).min(RATE_LIMIT_MAX_COOLDOWN_MS)
            }
            _ => return,
        };
        let until_ms = prev
            .map(|c| c.until_ms)
            .unwrap_or(0)
            .max(now_ms.saturating_add(delay_ms));
        st.cooldowns.insert(
            quota_scope.to_string(),
            CooldownState {
                until_ms,
                failures,
                status,
                probe: None,
            },
        );
        drain_locked(inner, &mut st, now_ms)
    };
    send_deliveries(deliveries);
    inner.notify.notify_waiters();
}

fn pop_live_deadline(st: &mut SchedulerState) -> Option<u64> {
    while let Some(&Reverse((deadline, _, id))) = st.deadline_heap.peek() {
        if st.pending.contains_key(&id) {
            return Some(deadline);
        }
        st.deadline_heap.pop();
    }
    None
}

fn compact_deque_head(st: &mut SchedulerState, key: &DequeKey) -> Option<u64> {
    let mut remove_deque = false;
    let head = if let Some(deque) = st.deques.get_mut(key) {
        while let Some(&front) = deque.front() {
            if st.pending.contains_key(&front) {
                break;
            }
            deque.pop_front();
        }
        let front = deque.front().copied();
        if front.is_none() {
            remove_deque = true;
        }
        front
    } else {
        None
    };
    if remove_deque {
        st.deques.remove(key);
    }
    head
}

fn insert_candidate_desc(
    candidates: &mut Vec<(u64, u64, Priority, BucketKey, DequeKey)>,
    item: (u64, u64, Priority, BucketKey, DequeKey),
) {
    let order = item.1;
    let mut idx = candidates.len();
    candidates.push(item);
    while idx > 0 && candidates[idx - 1].1 < order {
        candidates.swap(idx, idx - 1);
        idx -= 1;
    }
}

fn take_next_candidate(
    candidates: &mut Vec<(u64, u64, Priority, BucketKey, DequeKey)>,
    streaks: &HashMap<BucketKey, usize>,
    streak_limit: usize,
) -> (u64, u64, Priority, BucketKey, DequeKey) {
    let mut best_idx = candidates.len() - 1;
    if candidates.len() >= 2 {
        for i in (0..candidates.len() - 1).rev() {
            let cand_prio = candidates[i].2;
            let best_prio = candidates[best_idx].2;
            if cand_prio == best_prio {
                continue;
            }
            if candidates[i].3 != candidates[best_idx].3 {
                continue;
            }
            let streak = streaks.get(&candidates[i].3).copied().unwrap_or(0);
            let cand_wins = if streak >= streak_limit {
                cand_prio == Priority::Batch
            } else {
                cand_prio == Priority::Interactive
            };
            if cand_wins {
                best_idx = i;
            }
        }
    }
    candidates.remove(best_idx)
}

fn drain_locked(
    inner: &Arc<SchedulerInner>,
    st: &mut SchedulerState,
    now_ms: u64,
) -> Vec<Delivery> {
    let mut deliveries = Vec::new();

    // 1. Lazily reject expired entries from DeadlineMinHeap.
    while let Some(deadline) = pop_live_deadline(st) {
        if deadline > now_ms {
            break;
        }
        if let Some(Reverse((_, _, id))) = st.deadline_heap.pop()
            && let Some(mut entry) = st.pending.remove(&id)
            && let Some(tx) = entry.tx.take()
        {
            deliveries.push((tx, Err(SchedulerError::DeadlineExceeded)));
        }
    }

    // 2. Fast-fail entries whose deadline cannot outlast their quota_scope cooldown.
    let expired_by_cooldown: Vec<(u64, u16, u64)> = st
        .pending
        .values()
        .filter_map(|entry| {
            let scope = entry.quota_scope.as_deref()?;
            let cooldown = st.cooldowns.get(scope)?;
            if cooldown.until_ms > now_ms && entry.deadline_at_ms <= cooldown.until_ms {
                Some((
                    entry.id,
                    cooldown.status,
                    cooldown.until_ms.saturating_sub(now_ms),
                ))
            } else {
                None
            }
        })
        .collect();
    for (id, status, retry_after_ms) in expired_by_cooldown {
        if let Some(mut entry) = st.pending.remove(&id)
            && let Some(tx) = entry.tx.take()
        {
            deliveries.push((
                tx,
                Err(SchedulerError::Cooldown {
                    status,
                    retry_after_ms,
                }),
            ));
        }
    }

    // 3. Collect live head from each deque ordered descending by arrival order.
    let deque_keys: Vec<DequeKey> = st.deques.keys().cloned().collect();
    let mut candidates = Vec::with_capacity(deque_keys.len());
    for dq_key in deque_keys {
        if let Some(head_id) = compact_deque_head(st, &dq_key)
            && let Some(entry) = st.pending.get(&head_id)
        {
            insert_candidate_desc(
                &mut candidates,
                (
                    entry.id,
                    entry.order,
                    entry.priority,
                    entry.primary_key.clone(),
                    dq_key,
                ),
            );
        }
    }

    let mut earliest_wait: Option<u64> = None;
    let mut waiting_keys: HashSet<BucketKey> = HashSet::new();

    while !candidates.is_empty() {
        let (entry_id, _, priority, primary_key, dq_key) = take_next_candidate(
            &mut candidates,
            &st.interactive_streak,
            inner.config.interactive_streak_limit,
        );
        let Some(entry_keys) = st.pending.get(&entry_id).map(|e| e.keys.clone()) else {
            continue;
        };
        let entry_scope = st
            .pending
            .get(&entry_id)
            .and_then(|e| e.quota_scope.clone());

        // Check cooldown gate (do not block unrelated healthy scopes).
        let mut is_probe = false;
        if let Some(scope) = entry_scope.as_deref()
            && let Some(cooldown) = st.cooldowns.get(scope)
        {
            if cooldown.until_ms > now_ms {
                let rem = cooldown.until_ms.saturating_sub(now_ms);
                earliest_wait = Some(earliest_wait.map_or(rem, |w| w.min(rem)));
                continue;
            }
            if cooldown.probe.is_some() {
                continue;
            }
            is_probe = true;
        }

        let blocked_by_earlier = entry_keys.iter().any(|k| waiting_keys.contains(k));
        let mut wait_ms = 0u64;
        let mut blocked_by_concurrency = false;
        for key in &entry_keys {
            let limit = limit_for(&inner.config, st, key);
            let bucket = st.buckets.entry(key.clone()).or_default();
            match bucket.wait_for(now_ms, limit) {
                None => blocked_by_concurrency = true,
                Some(w) => wait_ms = wait_ms.max(w),
            }
        }

        if blocked_by_earlier || blocked_by_concurrency || wait_ms > 0 {
            if !blocked_by_earlier && !blocked_by_concurrency && wait_ms > 0 {
                earliest_wait = Some(earliest_wait.map_or(wait_ms, |w| w.min(wait_ms)));
            }
            for key in entry_keys {
                waiting_keys.insert(key);
            }
            continue;
        }

        let batch_waiting = priority == Priority::Interactive
            && candidates.iter().any(|(id, _, p, pk, _)| {
                *p == Priority::Batch && *pk == primary_key && st.pending.contains_key(id)
            });

        let Some(mut entry) = st.pending.remove(&entry_id) else {
            continue;
        };
        if batch_waiting {
            let s = st.interactive_streak.entry(primary_key).or_insert(0);
            *s = s.saturating_add(1);
        } else {
            st.interactive_streak.remove(&primary_key);
        }

        if is_probe
            && let Some(scope) = entry.quota_scope.as_deref()
            && let Some(cooldown) = st.cooldowns.get_mut(scope)
        {
            cooldown.probe = Some(entry.id);
        }

        for key in &entry.keys {
            let bucket = st.buckets.entry(key.clone()).or_default();
            bucket.active = bucket.active.saturating_add(1);
            bucket.starts.push_back(now_ms);
        }

        if let Some(tx) = entry.tx.take() {
            deliveries.push((
                tx,
                Ok(SchedulePermit {
                    entry_id: entry.id,
                    keys: entry.keys,
                    quota_scope: entry.quota_scope,
                    is_probe,
                    completed_ok: false,
                    recovery_failed: false,
                    inner: Arc::clone(inner),
                }),
            ));
        }

        if let Some(next_id) = compact_deque_head(st, &dq_key)
            && let Some(next_entry) = st.pending.get(&next_id)
        {
            insert_candidate_desc(
                &mut candidates,
                (
                    next_entry.id,
                    next_entry.order,
                    next_entry.priority,
                    next_entry.primary_key.clone(),
                    dq_key,
                ),
            );
        }
    }

    let deadline_wait = pop_live_deadline(st).map(|d| d.saturating_sub(now_ms));
    st.next_wake_ms = match (earliest_wait, deadline_wait) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    };

    deliveries
}
