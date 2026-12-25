use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

/// Injection seam for wall-clock time in milliseconds.
pub trait Clock: Send + Sync + 'static {
    fn now_ms(&self) -> u64;
}

/// Production wall-clock implementation.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    }
}

/// Injection seam for deterministic jitter and weighted routing draws.
pub trait RngSource: Send + Sync + 'static {
    /// Returns a float in `[0.0, 1.0)`.
    fn next_f64(&self) -> f64;
}

/// Production RNG implementation backed by `rand`.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemRng;

impl RngSource for SystemRng {
    fn next_f64(&self) -> f64 {
        rand::random::<f64>()
    }
}

pub type SharedClock = Arc<dyn Clock>;
pub type SharedRng = Arc<dyn RngSource>;
