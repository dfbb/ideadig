use crate::browser::leases::SESSION_LEASE_TTL_MS;
use crate::browser::protocol::generate_run_id;
use crate::config::SiteSlotPolicy;
use crate::error::WebCliError;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::Notify;

pub const SLOT_WAIT_DEFAULT_MS: u64 = 60_000;
pub const MAX_SITE_SLOTS: usize = 32;
pub const MAX_SLOT_DELAY_MS: u64 = 2_147_483_647;

pub fn slot_session_name(site: &str, slot: usize) -> String {
    format!("site:{site}#{slot}")
}

pub fn slot_pool_key(context_id: &str, site: &str) -> String {
    format!("{context_id}\u{241F}{site}")
}

/// Inverse of `slot_session_name`; returns `None` for any non-slot session.
pub fn parse_slot_session(session: &str) -> Option<(String, usize)> {
    let rest = session.strip_prefix("site:")?;
    let hash_pos = rest.rfind('#')?;
    let site = &rest[..hash_pos];
    let slot_str = &rest[hash_pos + 1..];
    if site.is_empty() || slot_str.is_empty() || !slot_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let slot = slot_str.parse::<usize>().ok()?;
    Some((site.to_string(), slot))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SlotStatusEntry {
    pub key: String,
    pub slot: usize,
    pub run_id: Option<String>,
    pub waiting: usize,
}

#[derive(Debug, Clone)]
pub struct SlotGrantInfo {
    pub session: String,
    pub slot_index: usize,
    pub waited_ms: u64,
}

#[derive(Debug, Clone)]
pub enum SlotAcquireError {
    Conflict(String),
    WaitTimeout(String),
}

impl SlotAcquireError {
    pub fn http_status(&self) -> u16 {
        match self {
            Self::Conflict(_) => 409,
            Self::WaitTimeout(_) => 503,
        }
    }

    pub fn error_code(&self) -> &'static str {
        match self {
            Self::Conflict(_) => "slot_conflict",
            Self::WaitTimeout(_) => "slot_wait_timeout",
        }
    }

    pub fn message(&self) -> &str {
        match self {
            Self::Conflict(m) | Self::WaitTimeout(m) => m,
        }
    }
}

/// RAII handle releasing an acquired slot on drop.
#[derive(Debug)]
pub struct SiteSlotGuard {
    scheduler: Arc<SiteSlotScheduler>,
    run_id: String,
    released: AtomicBool,
}

impl SiteSlotGuard {
    pub fn run_id(&self) -> &str {
        &self.run_id
    }

    pub fn release(&self) {
        if !self.released.swap(true, Ordering::AcqRel) {
            self.scheduler.release(&self.run_id);
        }
    }

    /// Disarms automatic release on drop so the slot stays reserved until TTL expires
    /// (used on `UnknownOutcome` or mid-flight cancellation).
    pub fn retain_until_ttl(&self) {
        self.released.store(true, Ordering::Release);
    }

    /// Refreshes liveness and notifies waiters after in-flight work settles.
    pub fn on_work_settled(&self) {
        self.scheduler.on_work_settled(&self.run_id);
    }
}

impl Drop for SiteSlotGuard {
    fn drop(&mut self) {
        self.release();
    }
}

/// Result of in-process `SiteSlotScheduler::acquire`.
#[derive(Debug)]
pub struct SiteSlotGrant {
    pub session: String,
    pub slot_index: usize,
    pub waited_ms: u64,
    pub guard: SiteSlotGuard,
}

#[derive(Debug, Clone)]
struct SlotHolder {
    run_id: String,
    last_seen_at: Instant,
}

#[derive(Debug)]
struct Pool {
    policy: SiteSlotPolicy,
    slots: Vec<Option<SlotHolder>>,
    queue: VecDeque<String>,
    next_grant_at: Option<Instant>,
}

#[derive(Debug)]
struct SchedulerInner {
    pools: HashMap<String, Pool>,
    run_keys: HashMap<String, String>,
    reacquired: HashSet<String>,
    ttl: Duration,
}

/// Per-`(context_id, site)` slot pool with concurrency limits and min/max jittered pacing.
/// Usable both directly before JS worker borrow (`acquire`) and via daemon-local `slot-acquire`
/// (`acquire_for_run`).
#[derive(Debug)]
pub struct SiteSlotScheduler {
    inner: Mutex<SchedulerInner>,
    notify: Notify,
}

impl SiteSlotScheduler {
    pub fn new(ttl_ms: u64) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(SchedulerInner {
                pools: HashMap::new(),
                run_keys: HashMap::new(),
                reacquired: HashSet::new(),
                ttl: Duration::from_millis(ttl_ms),
            }),
            notify: Notify::new(),
        })
    }

    pub fn with_default_ttl() -> Arc<Self> {
        Self::new(SESSION_LEASE_TTL_MS)
    }

    /// Acquire a site slot in-process (e.g. before borrowing a JS worker).
    /// Dropping the returned `SiteSlotGrant.guard` automatically releases the slot
    /// unless `guard.retain_until_ttl()` was called.
    pub async fn acquire(
        self: &Arc<Self>,
        context_id: &str,
        site: &str,
        policy: &SiteSlotPolicy,
        timeout: Duration,
    ) -> Result<SiteSlotGrant, WebCliError> {
        self.acquire_with_pending(context_id, site, policy, timeout, &|_| false)
            .await
    }

    /// Acquire a site slot in-process with a caller-supplied pending-work predicate.
    pub async fn acquire_with_pending(
        self: &Arc<Self>,
        context_id: &str,
        site: &str,
        policy: &SiteSlotPolicy,
        timeout: Duration,
        has_pending_work: &(dyn Fn(&str) -> bool + Send + Sync),
    ) -> Result<SiteSlotGrant, WebCliError> {
        let run_id = generate_run_id();
        let info = self
            .acquire_for_run(context_id, site, &run_id, policy, timeout, has_pending_work)
            .await
            .map_err(|err| WebCliError::SessionBusy {
                session: format!("site:{site}"),
                holder_command: None,
                hint: Some(err.message().to_string()),
            })?;

        Ok(SiteSlotGrant {
            session: info.session,
            slot_index: info.slot_index,
            waited_ms: info.waited_ms,
            guard: SiteSlotGuard {
                scheduler: Arc::clone(self),
                run_id,
                released: AtomicBool::new(false),
            },
        })
    }

    /// Acquire a site slot for a specific `run_id` (used by daemon-local `slot-acquire`).
    /// If the future is dropped before a grant is issued, the waiter is automatically dequeued.
    pub async fn acquire_for_run(
        self: &Arc<Self>,
        context_id: &str,
        site: &str,
        run_id: &str,
        policy: &SiteSlotPolicy,
        timeout: Duration,
        has_pending_work: &(dyn Fn(&str) -> bool + Send + Sync),
    ) -> Result<SlotGrantInfo, SlotAcquireError> {
        if !validate_policy(policy) {
            return Err(SlotAcquireError::Conflict(
                "Invalid slot policy.".to_string(),
            ));
        }
        if timeout.is_zero() || timeout.as_millis() > MAX_SLOT_DELAY_MS as u128 {
            return Err(SlotAcquireError::Conflict(
                "Invalid slot wait budget.".to_string(),
            ));
        }

        let key = slot_pool_key(context_id, site);
        let requested_at = Instant::now();
        let deadline = requested_at + timeout;

        {
            let mut guard = self.inner.lock().unwrap();
            guard.enqueue(&key, run_id, policy, requested_at, has_pending_work)?;
        }

        // Ensures client-gone / future cancellation dequeues the waiter cleanly.
        struct CancelOnDrop {
            scheduler: Arc<SiteSlotScheduler>,
            run_id: String,
            armed: bool,
        }
        impl Drop for CancelOnDrop {
            fn drop(&mut self) {
                if self.armed {
                    self.scheduler.cancel_waiting(&self.run_id);
                }
            }
        }
        let mut cancel_guard = CancelOnDrop {
            scheduler: Arc::clone(self),
            run_id: run_id.to_string(),
            armed: true,
        };

        loop {
            // Register notification interest BEFORE checking state to avoid missed wakeups.
            let notified = self.notify.notified();
            let now = Instant::now();

            let next_wake = {
                let mut guard = self.inner.lock().unwrap();
                if let Some(slot_idx) = guard.try_grant_for(&key, run_id, now, has_pending_work) {
                    cancel_guard.armed = false;
                    drop(guard);
                    self.notify.notify_waiters();
                    return Ok(SlotGrantInfo {
                        session: slot_session_name(site, slot_idx),
                        slot_index: slot_idx,
                        waited_ms: now.saturating_duration_since(requested_at).as_millis() as u64,
                    });
                }

                if now >= deadline {
                    guard.cancel_waiter(run_id);
                    cancel_guard.armed = false;
                    drop(guard);
                    self.notify.notify_waiters();
                    return Err(SlotAcquireError::WaitTimeout(format!(
                        "No {site} slot became free within {}s.",
                        timeout.as_secs().max(1)
                    )));
                }

                guard.next_wake_for(&key, now, deadline, has_pending_work)
            };

            let sleep_dur = next_wake.saturating_duration_since(Instant::now());
            tokio::select! {
                _ = notified => {}
                _ = tokio::time::sleep(sleep_dur) => {}
            }
        }
    }

    /// Refresh an active slot holder's liveness timestamp.
    pub fn touch(&self, run_id: &str) {
        let mut guard = self.inner.lock().unwrap();
        let now = Instant::now();
        guard.touch(run_id, now);
    }

    /// Release any slot held by `run_id` (or remove it from the wait queue) and wake waiters.
    pub fn release(&self, run_id: &str) {
        {
            let mut guard = self.inner.lock().unwrap();
            guard.release(run_id);
        }
        self.notify.notify_waiters();
    }

    /// Notify waiters that an in-flight command settled (may allow TTL-stale eviction).
    pub fn on_work_settled(&self, run_id: &str) {
        self.touch(run_id);
        self.notify.notify_waiters();
    }

    /// Gate a browser command against slot ownership (`site:<site>#<slot>`).
    pub fn admit_command(
        &self,
        context_id: &str,
        session: Option<&str>,
        run_id: Option<&str>,
        has_pending_work: &dyn Fn(&str) -> bool,
    ) -> Result<(), String> {
        let Some(session_str) = session else {
            return Ok(());
        };
        let Some((site, slot_idx)) = parse_slot_session(session_str) else {
            return Ok(());
        };
        let mut guard = self.inner.lock().unwrap();
        let now = Instant::now();
        let key = slot_pool_key(context_id, &site);
        let holder = guard.holder_at(&key, slot_idx, now, has_pending_work);
        match (run_id.filter(|s| !s.is_empty()), holder) {
            (None, None) => Ok(()),
            (Some(rid), Some(ref h)) if h == rid => {
                guard.touch(rid, now);
                Ok(())
            }
            _ => Err(format!(
                "Slot session \"{session_str}\" is not held by this run. Acquire a slot before sending commands."
            )),
        }
    }

    /// Snapshot of all active slot pools for `/status`.
    pub fn list(&self, has_pending_work: &dyn Fn(&str) -> bool) -> Vec<SlotStatusEntry> {
        let guard = self.inner.lock().unwrap();
        let now = Instant::now();
        let mut out = Vec::new();
        for (key, pool) in &guard.pools {
            for (slot, holder) in pool.slots.iter().enumerate().take(pool.policy.pool_size) {
                let run_id = if is_alive(holder.as_ref(), now, guard.ttl, has_pending_work) {
                    holder.as_ref().map(|h| h.run_id.clone())
                } else {
                    None
                };
                out.push(SlotStatusEntry {
                    key: key.clone(),
                    slot,
                    run_id,
                    waiting: pool.queue.len(),
                });
            }
        }
        out
    }

    fn cancel_waiting(&self, run_id: &str) {
        let mut guard = self.inner.lock().unwrap();
        guard.cancel_waiter(run_id);
        drop(guard);
        self.notify.notify_waiters();
    }
}

fn validate_policy(policy: &SiteSlotPolicy) -> bool {
    policy.pool_size >= 1
        && policy.pool_size <= MAX_SITE_SLOTS
        && policy.min_interval_ms <= MAX_SLOT_DELAY_MS
        && policy.max_interval_ms <= MAX_SLOT_DELAY_MS
        && policy.max_interval_ms >= policy.min_interval_ms
}

fn is_alive(
    holder: Option<&SlotHolder>,
    now: Instant,
    ttl: Duration,
    has_pending_work: &dyn Fn(&str) -> bool,
) -> bool {
    match holder {
        None => false,
        Some(h) => now.saturating_duration_since(h.last_seen_at) <= ttl || has_pending_work(&h.run_id),
    }
}

fn random_unit_f64() -> f64 {
    let mut buf = [0u8; 8];
    let _ = getrandom::fill(&mut buf);
    let val = u64::from_le_bytes(buf) >> 11;
    (val as f64) / ((1u64 << 53) as f64)
}

impl SchedulerInner {
    fn enqueue(
        &mut self,
        key: &str,
        run_id: &str,
        policy: &SiteSlotPolicy,
        now: Instant,
        has_pending_work: &dyn Fn(&str) -> bool,
    ) -> Result<(), SlotAcquireError> {
        if let Some(existing_key) = self.run_keys.get(run_id) {
            if existing_key != key {
                return Err(SlotAcquireError::Conflict(
                    "A run cannot acquire slots in different pools.".to_string(),
                ));
            }
        }

        let ttl = self.ttl;
        let pool = self.pools.entry(key.to_string()).or_insert_with(|| Pool {
            policy: policy.clone(),
            slots: vec![None; policy.pool_size],
            queue: VecDeque::new(),
            next_grant_at: None,
        });

        if pool.policy != *policy {
            let has_active = !pool.queue.is_empty()
                || pool
                    .slots
                    .iter()
                    .any(|h| is_alive(h.as_ref(), now, ttl, has_pending_work));
            if has_active {
                return Err(SlotAcquireError::Conflict(
                    "Slot policy cannot change while the pool has active runs or waiters."
                        .to_string(),
                ));
            }
            for holder in pool.slots.drain(..).flatten() {
                self.run_keys.remove(&holder.run_id);
            }
            pool.policy = policy.clone();
        }
        if pool.slots.len() < policy.pool_size {
            pool.slots.resize(policy.pool_size, None);
        }

        // Re-acquiring an already-held slot (transport retry)
        if let Some(holder) = pool
            .slots
            .iter_mut()
            .flatten()
            .find(|h| h.run_id == run_id)
        {
            holder.last_seen_at = now;
            self.reacquired.insert(run_id.to_string());
            return Ok(());
        }

        // Already queued in this pool
        if self.run_keys.get(run_id).map(String::as_str) == Some(key) {
            return Ok(());
        }

        self.run_keys.insert(run_id.to_string(), key.to_string());
        pool.queue.push_back(run_id.to_string());
        Ok(())
    }

    fn try_grant_for(
        &mut self,
        key: &str,
        run_id: &str,
        now: Instant,
        has_pending_work: &dyn Fn(&str) -> bool,
    ) -> Option<usize> {
        let ttl = self.ttl;
        let pool = self.pools.get_mut(key)?;

        // Check re-acquire path
        if self.reacquired.remove(run_id) {
            if let Some(idx) = pool
                .slots
                .iter()
                .position(|h| h.as_ref().map(|x| x.run_id.as_str()) == Some(run_id))
            {
                return Some(idx);
            }
        }

        // Strict FIFO: only the front waiter can take a slot
        if pool.queue.front().map(String::as_str) != Some(run_id) {
            return None;
        }

        // Enforce jittered pacing interval
        if let Some(next_at) = pool.next_grant_at {
            if now < next_at {
                return None;
            }
        }

        // Find a free or TTL-expired slot
        let slot_idx = pool
            .slots
            .iter()
            .take(pool.policy.pool_size)
            .position(|h| !is_alive(h.as_ref(), now, ttl, has_pending_work))?;

        if let Some(evicted) = pool.slots[slot_idx].take() {
            self.run_keys.remove(&evicted.run_id);
        }

        pool.queue.pop_front();
        pool.slots[slot_idx] = Some(SlotHolder {
            run_id: run_id.to_string(),
            last_seen_at: now,
        });

        let min_ms = pool.policy.min_interval_ms;
        let spread = pool.policy.max_interval_ms.saturating_sub(min_ms);
        let jitter = (random_unit_f64() * spread as f64).round() as u64;
        let interval = min_ms.saturating_add(jitter);
        pool.next_grant_at = if interval > 0 {
            Some(now + Duration::from_millis(interval))
        } else {
            None
        };

        Some(slot_idx)
    }

    fn next_wake_for(
        &self,
        key: &str,
        now: Instant,
        deadline: Instant,
        has_pending_work: &dyn Fn(&str) -> bool,
    ) -> Instant {
        let mut wake = deadline;
        if let Some(pool) = self.pools.get(key) {
            if let Some(next_at) = pool.next_grant_at {
                if next_at > now && next_at < wake {
                    wake = next_at;
                }
            }
            for holder in pool.slots.iter().flatten() {
                if !has_pending_work(&holder.run_id) {
                    let expires = holder.last_seen_at + self.ttl + Duration::from_millis(1);
                    if expires > now && expires < wake {
                        wake = expires;
                    }
                }
            }
        }
        wake
    }

    fn touch(&mut self, run_id: &str, now: Instant) {
        if let Some(key) = self.run_keys.get(run_id).cloned() {
            if let Some(pool) = self.pools.get_mut(&key) {
                if let Some(holder) = pool
                    .slots
                    .iter_mut()
                    .flatten()
                    .find(|h| h.run_id == run_id)
                {
                    holder.last_seen_at = now;
                }
            }
        }
    }

    fn cancel_waiter(&mut self, run_id: &str) {
        if let Some(key) = self.run_keys.get(run_id).cloned() {
            if let Some(pool) = self.pools.get_mut(&key) {
                if let Some(pos) = pool.queue.iter().position(|r| r == run_id) {
                    pool.queue.remove(pos);
                    self.run_keys.remove(run_id);
                }
            }
        }
    }

    fn release(&mut self, run_id: &str) {
        self.reacquired.remove(run_id);
        let Some(key) = self.run_keys.get(run_id).cloned() else {
            return;
        };
        if let Some(pool) = self.pools.get_mut(&key) {
            if let Some(pos) = pool
                .slots
                .iter()
                .position(|h| h.as_ref().map(|x| x.run_id.as_str()) == Some(run_id))
            {
                pool.slots[pos] = None;
                self.run_keys.remove(run_id);
                return;
            }
        }
        self.cancel_waiter(run_id);
    }

    fn holder_at(
        &self,
        key: &str,
        slot: usize,
        now: Instant,
        has_pending_work: &dyn Fn(&str) -> bool,
    ) -> Option<String> {
        let pool = self.pools.get(key)?;
        let holder = pool.slots.get(slot)?.as_ref()?;
        if is_alive(Some(holder), now, self.ttl, has_pending_work) {
            Some(holder.run_id.clone())
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn pool_size_one_serializes_and_paces_acquisitions() {
        let scheduler = SiteSlotScheduler::with_default_ttl();
        let policy = SiteSlotPolicy {
            pool_size: 1,
            min_interval_ms: 80,
            max_interval_ms: 100,
        };

        let t0 = Instant::now();
        let g1 = scheduler
            .acquire("default", "xiaohongshu", &policy, Duration::from_secs(2))
            .await
            .unwrap();
        assert_eq!(g1.session, "site:xiaohongshu#0");
        assert_eq!(g1.slot_index, 0);

        let sched2 = Arc::clone(&scheduler);
        let policy2 = policy.clone();
        let waiter = tokio::spawn(async move {
            let g2 = sched2
                .acquire("default", "xiaohongshu", &policy2, Duration::from_secs(2))
                .await
                .unwrap();
            let acquired_at = Instant::now();
            (g2.session, g2.slot_index, acquired_at)
        });

        // Hold slot for 30ms before releasing; pacing interval (80ms) must still gate g2.
        tokio::time::sleep(Duration::from_millis(30)).await;
        drop(g1);

        let (session, idx, acquired_at) = waiter.await.unwrap();
        assert_eq!(session, "site:xiaohongshu#0");
        assert_eq!(idx, 0);
        let elapsed = acquired_at.saturating_duration_since(t0);
        assert!(
            elapsed >= Duration::from_millis(75),
            "expected >= 75ms pacing interval, got {:?}",
            elapsed
        );
    }

    #[tokio::test]
    async fn wait_timeout_fails_and_frees_queue() {
        let scheduler = SiteSlotScheduler::with_default_ttl();
        let policy = SiteSlotPolicy {
            pool_size: 1,
            min_interval_ms: 0,
            max_interval_ms: 0,
        };

        let _g1 = scheduler
            .acquire("default", "zhihu", &policy, Duration::from_secs(1))
            .await
            .unwrap();

        let err = scheduler
            .acquire("default", "zhihu", &policy, Duration::from_millis(60))
            .await
            .unwrap_err();
        assert!(matches!(err, WebCliError::SessionBusy { .. }));

        // Queue must be empty after timeout
        let list = scheduler.list(&|_| false);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].waiting, 0);
    }
}
