use std::collections::BTreeMap;
use std::sync::Arc;

use parking_lot::Mutex;

use crate::ports::{SharedClock, SystemClock};
use crate::types::{PersistedStrategyEntry, PersistedStrategyState};

pub type StrategyState = PersistedStrategyState;

pub const TIMEOUT_TTLS_MS: [u64; 4] = [30 * 60_000, 2 * 3_600_000, 6 * 3_600_000, 24 * 3_600_000];
pub const ALIGNMENT_TTLS_MS: [u64; 3] = [6 * 3_600_000, 12 * 3_600_000, 24 * 3_600_000];
pub const MAX_STRATEGY_TTL_MS: u64 = 24 * 3_600_000;
pub const MAX_STRATEGY_AGE_MS: u64 = 7 * 86_400_000;
pub const REDUCED_ESCALATION_FAILURES: u32 = 3;
pub const MAX_STRATEGY_ENTRIES: usize = 64;
const MAX_STRATEGY_FAILURES: u32 = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StrategyFailureKind {
    Timeout,
    Alignment,
    Protocol,
}

#[derive(Debug, Clone)]
struct StrategyEntry {
    state: StrategyState,
    failures: u32,
    retry_at_ms: u64,
    updated_at_ms: u64,
    probing: bool,
}

struct MemoryInner {
    clock: SharedClock,
    /// Ordered oldest -> newest to enforce bounded LRU eviction without extra deps.
    entries: Mutex<Vec<(String, StrategyEntry)>>,
}

/// RAII lease returned by `FreeStrategyMemory::acquire_strategy`.
/// Dropping a probing lease releases the single-probe lock automatically.
pub struct StrategyLease {
    key: String,
    state: StrategyState,
    probing: bool,
    released: bool,
    inner: Arc<MemoryInner>,
}

impl StrategyLease {
    pub fn state(&self) -> StrategyState {
        self.state.clone()
    }

    pub fn is_probing(&self) -> bool {
        self.probing
    }

    /// Computes effective `(max_items, max_codepoints)` for this strategy state.
    pub fn batch_limits(&self, base_items: usize, base_codepoints: usize) -> (usize, usize) {
        match self.state {
            StrategyState::Normal | StrategyState::Probing => (base_items, base_codepoints),
            StrategyState::Reduced => ((base_items / 2).max(1), (base_codepoints / 2).max(1)),
            StrategyState::Disabled => (0, 0),
        }
    }

    pub fn release(&mut self) {
        if self.released {
            return;
        }
        self.released = true;
        if self.probing {
            let mut entries = self.inner.entries.lock();
            if let Some((_, entry)) = entries.iter_mut().find(|(k, _)| k == &self.key) {
                entry.probing = false;
            }
        }
    }
}

impl Drop for StrategyLease {
    fn drop(&mut self) {
        self.release();
    }
}

/// Tracks per-provider batch/image packing degradation (`Normal -> Reduced -> Disabled -> Probing -> Normal`).
#[derive(Clone)]
pub struct FreeStrategyMemory {
    inner: Arc<MemoryInner>,
}

impl Default for FreeStrategyMemory {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for FreeStrategyMemory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let len = self.inner.entries.lock().len();
        f.debug_struct("FreeStrategyMemory")
            .field("entries", &len)
            .finish()
    }
}

impl FreeStrategyMemory {
    pub fn new() -> Self {
        Self::with_clock(Arc::new(SystemClock))
    }

    pub fn with_clock(clock: SharedClock) -> Self {
        Self {
            inner: Arc::new(MemoryInner {
                clock,
                entries: Mutex::new(Vec::new()),
            }),
        }
    }

    pub fn peek_state(&self, key: &str) -> StrategyState {
        let now_ms = self.inner.clock.now_ms();
        let mut entries = self.inner.entries.lock();
        prune_stale(&mut entries, now_ms);
        let Some((_, entry)) = entries.iter().find(|(k, _)| k == key) else {
            return StrategyState::Normal;
        };
        if now_ms >= entry.retry_at_ms {
            if entry.probing {
                entry.state.clone()
            } else {
                StrategyState::Probing
            }
        } else {
            entry.state.clone()
        }
    }

    /// Acquires the current packing strategy. When a degraded entry's TTL expires,
    /// admits exactly one caller into `Probing`; concurrent callers stay degraded.
    pub fn acquire_strategy(&self, key: &str) -> StrategyLease {
        let now_ms = self.inner.clock.now_ms();
        let mut entries = self.inner.entries.lock();
        prune_stale(&mut entries, now_ms);

        let (state, probing) = match entries.iter_mut().find(|(k, _)| k == key) {
            None => (StrategyState::Normal, false),
            Some((_, entry)) => {
                if now_ms < entry.retry_at_ms || entry.probing {
                    (entry.state.clone(), false)
                } else {
                    entry.probing = true;
                    (StrategyState::Probing, true)
                }
            }
        };

        StrategyLease {
            key: key.to_string(),
            state,
            probing,
            released: false,
            inner: Arc::clone(&self.inner),
        }
    }

    pub fn record_failure(&self, key: &str, kind: StrategyFailureKind) {
        let now_ms = self.inner.clock.now_ms();
        let mut entries = self.inner.entries.lock();
        prune_stale(&mut entries, now_ms);

        let prev = entries
            .iter()
            .position(|(k, _)| k == key)
            .map(|idx| entries.remove(idx).1);

        let failures = prev
            .as_ref()
            .map(|e| e.failures)
            .unwrap_or(0)
            .saturating_add(1)
            .min(MAX_STRATEGY_FAILURES);

        let (state, ttl_ms) = match kind {
            StrategyFailureKind::Alignment | StrategyFailureKind::Protocol => {
                let idx = failures
                    .saturating_sub(1)
                    .min(ALIGNMENT_TTLS_MS.len() as u32 - 1) as usize;
                (StrategyState::Disabled, ALIGNMENT_TTLS_MS[idx])
            }
            StrategyFailureKind::Timeout => {
                let was_disabled = prev
                    .as_ref()
                    .is_some_and(|e| e.state == StrategyState::Disabled);
                if was_disabled || failures >= REDUCED_ESCALATION_FAILURES {
                    let esc_idx = failures
                        .saturating_sub(REDUCED_ESCALATION_FAILURES)
                        .min(ALIGNMENT_TTLS_MS.len() as u32 - 1)
                        as usize;
                    (StrategyState::Disabled, ALIGNMENT_TTLS_MS[esc_idx])
                } else {
                    let idx = failures
                        .saturating_sub(1)
                        .min(TIMEOUT_TTLS_MS.len() as u32 - 1)
                        as usize;
                    (StrategyState::Reduced, TIMEOUT_TTLS_MS[idx])
                }
            }
        };

        entries.push((
            key.to_string(),
            StrategyEntry {
                state,
                failures,
                retry_at_ms: now_ms.saturating_add(ttl_ms.min(MAX_STRATEGY_TTL_MS)),
                updated_at_ms: now_ms,
                probing: false,
            },
        ));
        enforce_cap(&mut entries);
    }

    /// Clears degradation only when the successful attempt used full packing (`Normal` or `Probing`).
    pub fn record_success(&self, key: &str, used_state: StrategyState) {
        if !matches!(used_state, StrategyState::Normal | StrategyState::Probing) {
            return;
        }
        let mut entries = self.inner.entries.lock();
        entries.retain(|(k, _)| k != key);
    }

    pub fn snapshot(&self) -> BTreeMap<String, PersistedStrategyEntry> {
        let now_ms = self.inner.clock.now_ms();
        let mut entries = self.inner.entries.lock();
        prune_stale(&mut entries, now_ms);
        enforce_cap(&mut entries);
        entries
            .iter()
            .map(|(k, e)| {
                (
                    k.clone(),
                    PersistedStrategyEntry {
                        state: e.state.clone(),
                        failures: e.failures,
                        retry_at_ms: e.retry_at_ms,
                        updated_at_ms: e.updated_at_ms,
                    },
                )
            })
            .collect()
    }

    pub fn load_snapshot(&self, persisted: BTreeMap<String, PersistedStrategyEntry>) {
        let now_ms = self.inner.clock.now_ms();
        let mut entries = self.inner.entries.lock();
        prune_stale(&mut entries, now_ms);

        for (key, item) in persisted {
            if !matches!(item.state, StrategyState::Reduced | StrategyState::Disabled) {
                continue;
            }
            if item.failures == 0 || item.failures > MAX_STRATEGY_FAILURES {
                continue;
            }
            if now_ms.saturating_sub(item.updated_at_ms) > MAX_STRATEGY_AGE_MS {
                continue;
            }
            if entries.iter().any(|(k, _)| k == &key) {
                continue;
            }
            entries.push((
                key,
                StrategyEntry {
                    state: item.state,
                    failures: item.failures,
                    retry_at_ms: item
                        .retry_at_ms
                        .min(now_ms.saturating_add(MAX_STRATEGY_TTL_MS)),
                    updated_at_ms: item.updated_at_ms.min(now_ms),
                    probing: false,
                },
            ));
        }
        enforce_cap(&mut entries);
    }

    pub fn reset(&self, key: Option<&str>) {
        let mut entries = self.inner.entries.lock();
        match key {
            Some(target) => entries.retain(|(k, _)| k != target),
            None => entries.clear(),
        }
    }
}

fn prune_stale(entries: &mut Vec<(String, StrategyEntry)>, now_ms: u64) {
    entries.retain(|(_, entry)| {
        entry.probing || now_ms.saturating_sub(entry.updated_at_ms) <= MAX_STRATEGY_AGE_MS
    });
}

fn enforce_cap(entries: &mut Vec<(String, StrategyEntry)>) {
    while entries.len() > MAX_STRATEGY_ENTRIES {
        if let Some(idx) = entries.iter().position(|(_, e)| !e.probing) {
            entries.remove(idx);
        } else {
            break;
        }
    }
}
