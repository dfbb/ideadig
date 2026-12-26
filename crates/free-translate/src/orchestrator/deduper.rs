use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use parking_lot::Mutex;
use sha2::{Digest, Sha256};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::error::TranslateError;
use crate::ports::SharedClock;
use crate::types::{BatchMode, LangCode};

/// Computes a canonical length-prefixed SHA-256 hex digest for request deduplication.
pub fn sha256_request_key(
    source_lang: &LangCode,
    target_lang: &LangCode,
    batch_mode: &BatchMode,
    accept_unchanged: bool,
    protected_tokens: &[String],
    texts: &[String],
) -> String {
    let mut hasher = Sha256::new();
    let hash_str = |h: &mut Sha256, s: &str| {
        h.update((s.len() as u64).to_be_bytes());
        h.update(s.as_bytes());
    };
    hash_str(&mut hasher, source_lang.canonical_tag());
    hash_str(&mut hasher, target_lang.canonical_tag());
    match batch_mode {
        BatchMode::Standard => hash_str(&mut hasher, "std"),
        BatchMode::StrictPrivacy => hash_str(&mut hasher, "strict"),
        BatchMode::Document => hash_str(&mut hasher, "doc"),
        BatchMode::Image { label_slots } => {
            hash_str(&mut hasher, "img");
            if let Some(slots) = label_slots {
                hasher.update((slots.len() as u64).to_be_bytes());
                for &s in slots {
                    hasher.update((s as u64).to_be_bytes());
                }
            } else {
                hasher.update(u64::MAX.to_be_bytes());
            }
        }
    }
    hasher.update([u8::from(accept_unchanged)]);
    hasher.update((protected_tokens.len() as u64).to_be_bytes());
    for tok in protected_tokens {
        hash_str(&mut hasher, tok);
    }
    hasher.update((texts.len() as u64).to_be_bytes());
    for text in texts {
        hash_str(&mut hasher, text);
    }
    hex::encode(hasher.finalize())
}

struct SharedInFlight<T> {
    active_waiters: AtomicUsize,
    finished: AtomicBool,
    shared_cancel: CancellationToken,
    rx: watch::Receiver<Option<Result<T, TranslateError>>>,
}

struct WaiterGuard<T> {
    key: String,
    entry: Arc<SharedInFlight<T>>,
    map: Arc<Mutex<HashMap<String, Arc<SharedInFlight<T>>>>>,
}

impl<T> Drop for WaiterGuard<T> {
    fn drop(&mut self) {
        let prev = self.entry.active_waiters.fetch_sub(1, Ordering::AcqRel);
        if prev == 1 {
            // Only the very last waiter may cancel the shared upstream work.
            let mut map = self.map.lock();
            if map
                .get(&self.key)
                .is_some_and(|existing| Arc::ptr_eq(existing, &self.entry))
            {
                map.remove(&self.key);
            }
            drop(map);
            if !self.entry.finished.load(Ordering::Acquire) {
                self.entry.shared_cancel.cancel();
            }
        }
    }
}

/// Reference-counted SHA-256 single-flight deduplicator.
///
/// Partial waiter cancellation or timeout only decrements `active_waiters`;
/// the shared upstream future is cancelled solely when `active_waiters` reaches zero.
#[derive(Clone)]
pub struct InFlightDeduper<T> {
    entries: Arc<Mutex<HashMap<String, Arc<SharedInFlight<T>>>>>,
}

impl<T> Default for InFlightDeduper<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> InFlightDeduper<T> {
    pub fn new() -> Self {
        Self {
            entries: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn in_flight_count(&self) -> usize {
        self.entries.lock().len()
    }

    pub async fn execute_or_join<F, Fut>(
        &self,
        key: String,
        caller_cancel: CancellationToken,
        deadline_at_ms: u64,
        clock: &SharedClock,
        start: F,
    ) -> Result<T, TranslateError>
    where
        T: Clone + Send + Sync + 'static,
        F: FnOnce(CancellationToken) -> Fut,
        Fut: Future<Output = Result<T, TranslateError>> + Send + 'static,
    {
        if caller_cancel.is_cancelled() {
            return Err(TranslateError::Cancelled);
        }
        let now_ms = clock.now_ms();
        if now_ms >= deadline_at_ms {
            return Err(TranslateError::DeadlineExceeded { retry_after: None });
        }

        let (entry, to_spawn) = {
            let mut map = self.entries.lock();
            if let Some(existing) = map.get(&key) {
                existing.active_waiters.fetch_add(1, Ordering::AcqRel);
                (Arc::clone(existing), None)
            } else {
                let (tx, rx) = watch::channel(None);
                let shared_cancel = CancellationToken::new();
                let entry = Arc::new(SharedInFlight {
                    active_waiters: AtomicUsize::new(1),
                    finished: AtomicBool::new(false),
                    shared_cancel: shared_cancel.clone(),
                    rx,
                });
                map.insert(key.clone(), Arc::clone(&entry));
                (entry, Some((tx, shared_cancel)))
            }
        };

        let _guard = WaiterGuard {
            key: key.clone(),
            entry: Arc::clone(&entry),
            map: Arc::clone(&self.entries),
        };

        if let Some((tx, shared_cancel)) = to_spawn {
            let entry_for_task = Arc::clone(&entry);
            let map_for_task = Arc::clone(&self.entries);
            let key_for_task = key;
            let fut = start(shared_cancel);
            tokio::spawn(async move {
                let result = fut.await;
                entry_for_task.finished.store(true, Ordering::Release);
                {
                    let mut map = map_for_task.lock();
                    if map
                        .get(&key_for_task)
                        .is_some_and(|existing| Arc::ptr_eq(existing, &entry_for_task))
                    {
                        map.remove(&key_for_task);
                    }
                }
                let _ = tx.send(Some(result));
            });
        }

        let mut rx = entry.rx.clone();
        loop {
            if let Some(res) = rx.borrow().clone() {
                return res;
            }
            let remaining_ms = deadline_at_ms.saturating_sub(clock.now_ms());
            if remaining_ms == 0 {
                return Err(TranslateError::DeadlineExceeded { retry_after: None });
            }
            tokio::select! {
                changed = rx.changed() => {
                    if changed.is_err() {
                        return rx.borrow().clone().unwrap_or(Err(TranslateError::Cancelled));
                    }
                }
                _ = caller_cancel.cancelled() => {
                    return Err(TranslateError::Cancelled);
                }
                _ = tokio::time::sleep(Duration::from_millis(remaining_ms)) => {
                    return Err(TranslateError::DeadlineExceeded { retry_after: None });
                }
            }
        }
    }
}
