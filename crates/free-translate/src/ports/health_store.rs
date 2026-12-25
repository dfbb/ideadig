use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

#[cfg(feature = "persistence-json")]
use std::io::ErrorKind;
#[cfg(feature = "persistence-json")]
use std::path::Path;
#[cfg(feature = "persistence-json")]
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
#[cfg(feature = "persistence-json")]
use std::time::Instant;

#[cfg(feature = "persistence-json")]
use parking_lot::Mutex;
#[cfg(feature = "persistence-json")]
use tokio::sync::Notify;

use crate::ports::transport::BoxFuture;
use crate::types::PersistedHealth;

pub const HEALTH_LOAD_TIMEOUT: Duration = Duration::from_millis(1_000);
pub const HEALTH_SAVE_THROTTLE: Duration = Duration::from_millis(5_000);

#[derive(Debug, Clone, PartialEq)]
pub enum HealthLoadResult {
    Loaded(PersistedHealth),
    Missing,
    /// Timed out or failed to read/parse: caller MUST NOT lock empty state or overwrite disk.
    TimedOutOrError,
}

pub trait HealthStore: Send + Sync + 'static {
    fn load<'a>(&'a self) -> BoxFuture<'a, HealthLoadResult>;
    fn save_immediate(&self, snapshot: PersistedHealth);
    fn save_throttled(&self, snapshot: PersistedHealth);
    fn rebind_path(&self, new_path: PathBuf);
    fn has_backing_path(&self) -> bool {
        false
    }
}

pub type SharedHealthStore = Arc<dyn HealthStore>;

#[derive(Debug, Default)]
pub struct InMemoryHealthStore;

impl HealthStore for InMemoryHealthStore {
    fn load<'a>(&'a self) -> BoxFuture<'a, HealthLoadResult> {
        Box::pin(async { HealthLoadResult::Missing })
    }

    fn save_immediate(&self, _snapshot: PersistedHealth) {}

    fn save_throttled(&self, _snapshot: PersistedHealth) {}

    fn rebind_path(&self, _new_path: PathBuf) {}
}

#[cfg(feature = "persistence-json")]
struct PendingWrite {
    snapshot: PersistedHealth,
    epoch: u64,
    immediate: bool,
}

#[cfg(feature = "persistence-json")]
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

/// Atomic JSON health store persisted at `<data_root>/cache/free-translate-health.json`
/// with `1s` load timeout protection and `5s` write throttling.
#[cfg(feature = "persistence-json")]
#[derive(Clone)]
pub struct JsonFileHealthStore {
    inner: Arc<StoreInner>,
}

#[cfg(feature = "persistence-json")]
impl JsonFileHealthStore {
    pub fn new(path: PathBuf) -> Self {
        Self::with_timings(path, HEALTH_LOAD_TIMEOUT, HEALTH_SAVE_THROTTLE)
    }

    pub fn with_timings(path: PathBuf, load_timeout: Duration, save_throttle: Duration) -> Self {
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
        let epoch = self.inner.target.lock().1;
        {
            let mut guard = self.inner.pending.lock();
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
                && self.inner.pending.lock().is_none();
            if idle {
                return;
            }
            self.inner.done_notify.notified().await;
        }
    }
}

#[cfg(feature = "persistence-json")]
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

#[cfg(feature = "persistence-json")]
async fn run_writer_loop(inner: Arc<StoreInner>) {
    loop {
        let wait_dur = {
            let pending_guard = inner.pending.lock();
            let Some(ref pending) = *pending_guard else {
                inner.writer_running.store(false, Ordering::Release);
                inner.done_notify.notify_waiters();
                return;
            };
            if pending.immediate {
                Duration::ZERO
            } else {
                let elapsed = inner.last_write_at.lock().map(|t| t.elapsed());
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
        let Some(item) = inner.pending.lock().take() else {
            continue;
        };
        let (path, current_epoch) = inner.target.lock().clone();
        // Never write stale state to an old directory after `rebind_path`.
        if item.epoch != current_epoch {
            continue;
        }
        if let Ok(bytes) = serde_json::to_vec_pretty(&item.snapshot) {
            let seq = inner.tmp_seq.fetch_add(1, Ordering::Relaxed);
            if let Err(err) = write_atomic(&path, &bytes, seq).await {
                tracing::warn!(error = %err.kind(), "failed to persist free-translate health snapshot");
            } else {
                *inner.last_write_at.lock() = Some(Instant::now());
            }
        }
    }
}

#[cfg(feature = "persistence-json")]
impl HealthStore for JsonFileHealthStore {
    fn load<'a>(&'a self) -> BoxFuture<'a, HealthLoadResult> {
        let path = self.inner.target.lock().0.clone();
        let timeout = self.inner.load_timeout;
        Box::pin(async move {
            match tokio::time::timeout(timeout, tokio::fs::read(&path)).await {
                Err(_) => {
                    tracing::warn!(
                        "free-translate health load timed out; keeping non-overwriting state"
                    );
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
        {
            let mut target = self.inner.target.lock();
            target.0 = new_path;
            target.1 = target.1.wrapping_add(1);
        }
        *self.inner.pending.lock() = None;
        *self.inner.last_write_at.lock() = None;
        self.inner.notify.notify_one();
    }

    fn has_backing_path(&self) -> bool {
        true
    }
}
