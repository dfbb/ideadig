use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use crate::error::EngineError;
use crate::ports::SharedClock;
use crate::types::FailureCategory;

const DEFAULT_MAX_CONCURRENCY: usize = 2;
const DEFAULT_MIN_INTERVAL: Duration = Duration::from_millis(200);
const MAX_PAUSE_MS: u64 = 60_000;
const BASE_PAUSE_MS: u64 = 1_000;

struct GateState {
    in_flight: usize,
    max_concurrency: usize,
    min_interval: Duration,
    last_dispatch: Option<Instant>,
    version: u64,
    failures: u32,
    paused: bool,
    retry_at_ms: u64,
    probing: bool,
    next_ticket: u64,
    queue: VecDeque<u64>,
}

struct GateInner {
    clock: SharedClock,
    state: Mutex<GateState>,
    notify: Notify,
}

/// Global request gate for Google Translate endpoints:
/// FIFO queue, max 2 concurrent requests, 200ms start spacing, immediate freeze on HTTP 429,
/// single recovery probe, `lease.version` recheck before send, and fast-fail when
/// `deadline <= retry_at`.
#[derive(Clone)]
pub struct GoogleRequestGate {
    inner: Arc<GateInner>,
}

/// Active concurrency lease returned by `GoogleRequestGate::acquire`.
pub struct GoogleGateLease {
    pub version: u64,
    is_probe: bool,
    settled: bool,
    inner: Arc<GateInner>,
}

impl Drop for GoogleGateLease {
    fn drop(&mut self) {
        let mut st = self.inner.state.lock();
        st.in_flight = st.in_flight.saturating_sub(1);
        if self.is_probe && !self.settled {
            st.probing = false;
        }
        drop(st);
        self.inner.notify.notify_waiters();
    }
}

fn rate_limit_error(retry_after_ms: u64) -> EngineError {
    EngineError::classified(
        "google",
        FailureCategory::RateLimit,
        Some(429),
        Some(Duration::from_millis(retry_after_ms.max(1))),
        "google gate paused past deadline",
    )
}

impl GoogleRequestGate {
    pub fn new(clock: SharedClock) -> Self {
        Self::with_limits(clock, DEFAULT_MAX_CONCURRENCY, DEFAULT_MIN_INTERVAL)
    }

    pub fn with_limits(clock: SharedClock, max_concurrency: usize, min_interval: Duration) -> Self {
        Self {
            inner: Arc::new(GateInner {
                clock,
                state: Mutex::new(GateState {
                    in_flight: 0,
                    max_concurrency: max_concurrency.max(1),
                    min_interval,
                    last_dispatch: None,
                    version: 0,
                    failures: 0,
                    paused: false,
                    retry_at_ms: 0,
                    probing: false,
                    next_ticket: 0,
                    queue: VecDeque::new(),
                }),
                notify: Notify::new(),
            }),
        }
    }

    pub async fn acquire(
        &self,
        deadline_at_ms: u64,
        cancel: &CancellationToken,
    ) -> Result<GoogleGateLease, EngineError> {
        let ticket = {
            let mut st = self.inner.state.lock();
            let now_ms = self.inner.clock.now_ms();
            if st.paused && deadline_at_ms <= st.retry_at_ms {
                return Err(rate_limit_error(st.retry_at_ms.saturating_sub(now_ms)));
            }
            let id = st.next_ticket;
            st.next_ticket = st.next_ticket.wrapping_add(1);
            st.queue.push_back(id);
            id
        };

        let remove_ticket = |gate: &GateInner, ticket_id: u64| {
            let mut st = gate.state.lock();
            if let Some(pos) = st.queue.iter().position(|&id| id == ticket_id) {
                st.queue.remove(pos);
            }
            drop(st);
            gate.notify.notify_waiters();
        };

        loop {
            if cancel.is_cancelled() {
                remove_ticket(&self.inner, ticket);
                return Err(EngineError::Cancelled);
            }

            let wait_dur = {
                let mut st = self.inner.state.lock();
                let now_ms = self.inner.clock.now_ms();
                if st.paused && deadline_at_ms <= st.retry_at_ms {
                    if let Some(pos) = st.queue.iter().position(|&id| id == ticket) {
                        st.queue.remove(pos);
                    }
                    let remaining = st.retry_at_ms.saturating_sub(now_ms);
                    drop(st);
                    self.inner.notify.notify_waiters();
                    return Err(rate_limit_error(remaining));
                }
                if now_ms >= deadline_at_ms {
                    if let Some(pos) = st.queue.iter().position(|&id| id == ticket) {
                        st.queue.remove(pos);
                    }
                    drop(st);
                    self.inner.notify.notify_waiters();
                    return Err(EngineError::AttemptTimeout(Duration::ZERO));
                }

                let is_head = st.queue.front().copied() == Some(ticket);
                if !is_head || st.in_flight >= st.max_concurrency {
                    None
                } else if st.paused {
                    if now_ms < st.retry_at_ms {
                        Some(Duration::from_millis(st.retry_at_ms - now_ms))
                    } else if st.probing {
                        None
                    } else {
                        let interval_wait = st
                            .last_dispatch
                            .map(|t| st.min_interval.saturating_sub(t.elapsed()))
                            .unwrap_or(Duration::ZERO);
                        if interval_wait.is_zero() {
                            st.queue.pop_front();
                            st.in_flight += 1;
                            st.probing = true;
                            st.last_dispatch = Some(Instant::now());
                            let version = st.version;
                            drop(st);
                            self.inner.notify.notify_waiters();
                            return Ok(GoogleGateLease {
                                version,
                                is_probe: true,
                                settled: false,
                                inner: Arc::clone(&self.inner),
                            });
                        }
                        Some(interval_wait)
                    }
                } else {
                    let interval_wait = st
                        .last_dispatch
                        .map(|t| st.min_interval.saturating_sub(t.elapsed()))
                        .unwrap_or(Duration::ZERO);
                    if interval_wait.is_zero() {
                        st.queue.pop_front();
                        st.in_flight += 1;
                        st.last_dispatch = Some(Instant::now());
                        let version = st.version;
                        drop(st);
                        self.inner.notify.notify_waiters();
                        return Ok(GoogleGateLease {
                            version,
                            is_probe: false,
                            settled: false,
                            inner: Arc::clone(&self.inner),
                        });
                    }
                    Some(interval_wait)
                }
            };

            let notified = self.inner.notify.notified();
            match wait_dur {
                Some(dur) => {
                    tokio::select! {
                        _ = cancel.cancelled() => {
                            remove_ticket(&self.inner, ticket);
                            return Err(EngineError::Cancelled);
                        }
                        _ = notified => {}
                        _ = tokio::time::sleep(dur) => {}
                    }
                }
                None => {
                    tokio::select! {
                        _ = cancel.cancelled() => {
                            remove_ticket(&self.inner, ticket);
                            return Err(EngineError::Cancelled);
                        }
                        _ = notified => {}
                    }
                }
            }
        }
    }

    /// Returns `true` if the lease version still matches the gate's current version.
    pub fn is_lease_current(&self, lease: &GoogleGateLease) -> bool {
        self.inner.state.lock().version == lease.version
    }

    /// Secondary check immediately before sending HTTP: rejects stale leases after a `429` bump.
    pub fn verify_before_send(&self, lease: &GoogleGateLease) -> Result<(), EngineError> {
        let st = self.inner.state.lock();
        if st.version != lease.version {
            let now_ms = self.inner.clock.now_ms();
            return Err(rate_limit_error(st.retry_at_ms.saturating_sub(now_ms)));
        }
        Ok(())
    }

    /// Immediately freezes the gate on HTTP 429, increments version, and wakes all queued waiters.
    pub fn record_rate_limit(&self, lease: &GoogleGateLease, retry_after: Option<Duration>) {
        let now_ms = self.inner.clock.now_ms();
        let mut st = self.inner.state.lock();
        st.failures = st.failures.saturating_add(1);
        let pause_ms = match retry_after {
            Some(d) if !d.is_zero() => (d.as_millis() as u64).clamp(1_000, 7 * 86_400_000),
            _ => BASE_PAUSE_MS
                .saturating_mul(1_u64 << st.failures.min(6))
                .min(MAX_PAUSE_MS),
        };
        st.version = st.version.wrapping_add(1);
        st.paused = true;
        st.probing = false;
        let retry_at = now_ms.saturating_add(pause_ms);
        if retry_at > st.retry_at_ms {
            st.retry_at_ms = retry_at;
        }
        let _ = lease.version;
        drop(st);
        self.inner.notify.notify_waiters();
    }

    /// Clears paused state when the matching lease (including a recovery probe) succeeds.
    pub fn record_success(&self, lease: &GoogleGateLease) {
        let mut st = self.inner.state.lock();
        if st.version == lease.version {
            st.paused = false;
            st.failures = 0;
            st.retry_at_ms = 0;
            if lease.is_probe {
                st.probing = false;
            }
        }
        drop(st);
        self.inner.notify.notify_waiters();
    }

    /// Ends a failed non-429 probe attempt so another request can retry after interval.
    pub fn record_failure(&self, lease: &GoogleGateLease) {
        let mut st = self.inner.state.lock();
        if lease.is_probe {
            st.probing = false;
        }
        drop(st);
        self.inner.notify.notify_waiters();
    }
}
