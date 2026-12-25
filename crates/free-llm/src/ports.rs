use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::stream::BoxStream;

use crate::types::{PersistedDiscovery, PersistedHealth};

/// Boxed future helper for object-safe async seams.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// HTTP methods used by `free-llm` providers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpMethod {
    Get,
    Post,
}

/// Outbound HTTP request passed across the `HttpTransport` seam.
#[derive(Debug, Clone)]
pub struct HttpRequest {
    pub method: HttpMethod,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    pub timeout: Duration,
}

impl HttpRequest {
    pub fn get(url: impl Into<String>, timeout: Duration) -> Self {
        Self {
            method: HttpMethod::Get,
            url: url.into(),
            headers: Vec::new(),
            body: None,
            timeout,
        }
    }

    pub fn post_json(url: impl Into<String>, body: Vec<u8>, timeout: Duration) -> Self {
        Self {
            method: HttpMethod::Post,
            url: url.into(),
            headers: vec![("content-type".to_string(), "application/json".to_string())],
            body: Some(body),
            timeout,
        }
    }
}

/// Streaming HTTP response returned across the `HttpTransport` seam.
pub struct HttpResponse {
    pub status: u16,
    pub headers: HashMap<String, String>,
    pub body: BoxStream<'static, Result<Vec<u8>, HttpError>>,
}

impl HttpResponse {
    /// Collects the full response body into memory.
    pub async fn collect_bytes(mut self) -> Result<Vec<u8>, HttpError> {
        use futures_util::StreamExt;
        let mut buf = Vec::new();
        while let Some(chunk) = self.body.next().await {
            buf.extend_from_slice(&chunk?);
        }
        Ok(buf)
    }

    /// Reads a header value case-insensitively.
    pub fn header(&self, name: &str) -> Option<&str> {
        let lower = name.to_ascii_lowercase();
        self.headers.get(&lower).map(String::as_str)
    }
}

/// Sanitized transport error (never includes response bodies, prompts, or tokens).
#[derive(Debug, Clone, thiserror::Error)]
pub enum HttpError {
    #[error("blocked non-public destination address")]
    BlockedAddress,
    #[error("request timed out")]
    Timeout,
    #[error("invalid request url")]
    InvalidUrl,
    #[error("transport error: {0}")]
    Transport(&'static str),
}

/// Injection seam for HTTP execution (production: `ReqwestTransport`, tests: Wiremock adapter).
pub trait HttpTransport: Send + Sync + 'static {
    fn execute<'a>(&'a self, req: HttpRequest) -> BoxFuture<'a, Result<HttpResponse, HttpError>>;
}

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

/// Result of attempting to load persisted health state.
#[derive(Debug, Clone, PartialEq)]
pub enum HealthLoadResult {
    Loaded(PersistedHealth),
    Missing,
    /// Timed out or failed to read/parse: caller MUST NOT treat as empty baseline to overwrite disk.
    TimedOutOrError,
}

/// Injection seam for health persistence.
pub trait HealthStore: Send + Sync + 'static {
    fn load<'a>(&'a self) -> BoxFuture<'a, HealthLoadResult>;
    fn save_immediate(&self, snapshot: PersistedHealth);
    fn save_throttled(&self, snapshot: PersistedHealth);
    fn rebind_path(&self, new_path: PathBuf);
    fn has_backing_path(&self) -> bool {
        false
    }
}

/// No-op in-memory store used when no cache directory is configured.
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

/// Result of attempting to load persisted discovery state.
#[derive(Debug, Clone, PartialEq)]
pub enum DiscoveryLoadResult {
    Loaded(PersistedDiscovery),
    Missing,
    /// Timed out or failed to read/parse: caller MUST NOT treat as empty baseline to overwrite disk.
    TimedOutOrError,
}

/// Injection seam for auto-discovery persistence (`free-llm-discovered.json`).
pub trait DiscoveryStore: Send + Sync + 'static {
    fn load<'a>(&'a self) -> BoxFuture<'a, DiscoveryLoadResult>;
    fn save_immediate<'a>(&'a self, snapshot: PersistedDiscovery) -> BoxFuture<'a, ()>;
    fn rebind_path(&self, new_path: PathBuf);
    fn has_backing_path(&self) -> bool {
        false
    }
}

/// No-op in-memory discovery store used when no cache directory is configured.
#[derive(Debug, Default)]
pub struct InMemoryDiscoveryStore;

impl DiscoveryStore for InMemoryDiscoveryStore {
    fn load<'a>(&'a self) -> BoxFuture<'a, DiscoveryLoadResult> {
        Box::pin(async { DiscoveryLoadResult::Missing })
    }

    fn save_immediate<'a>(&'a self, _snapshot: PersistedDiscovery) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }

    fn rebind_path(&self, _new_path: PathBuf) {}
}

/// Helper to wrap `Arc<dyn Trait>` concisely.
pub type SharedTransport = Arc<dyn HttpTransport>;
pub type SharedClock = Arc<dyn Clock>;
pub type SharedRng = Arc<dyn RngSource>;
pub type SharedHealthStore = Arc<dyn HealthStore>;
pub type SharedDiscoveryStore = Arc<dyn DiscoveryStore>;
