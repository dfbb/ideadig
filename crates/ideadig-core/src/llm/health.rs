//! Local model slot health registry and sanitized global notice slots.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use tokio::sync::Notify;

use crate::local_ranker::truncate_chars;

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


static LAST_TOTAL_LLM_FAILURE: OnceLock<Mutex<Option<String>>> = OnceLock::new();
static LAST_DEGRADED_LLM_NOTICE: OnceLock<Mutex<Option<String>>> = OnceLock::new();

/// Deduplication key for the sanitized notification emitted when a configured primary LLM
/// fails and the shared `FreeLlmClient` takes over.
pub const DEGRADED_LLM_NOTICE_KEY: &str = "model_degraded_to_free";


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
    *guard = Some(truncate_chars(trimmed, 300));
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
    *guard = Some(truncate_chars(trimmed, 300));
}

/// Takes and clears the most recent degraded-to-free LLM notice, if any.
pub fn take_degraded_llm_notice() -> Option<String> {
    let mut guard = last_degraded_llm_notice_slot()
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    guard.take()
}
