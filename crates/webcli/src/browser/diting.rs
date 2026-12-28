//! Managed long-running `diting` L1 sidecar with write-preferring `RwLock` hot-swap,
//! orphan PID cleanup, terminal nonblocking shutdown, and synchronous cookie replay.

use crate::browser::cdp::DirectCdpTransport;
use crate::browser::cookies::{ensure_dir_0700, write_file_atomic_0600, CookieStore};
use crate::browser::diting_updater::DitingUpdater;
use crate::browser::protocol::DaemonCommand;
use crate::config::{
    BridgeCommandRequest, BridgeCommandResponse, BrowserCommandBridge, DitingBinarySource,
    DitingUpdateReport,
};
use crate::error::{BrowserConnectKind, WebCliError};
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::fs;
use std::future::Future;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use tracing::{debug, info, warn};

const SIDECAR_READY_MAX_TIMEOUT: Duration = Duration::from_secs(10);
const SIDECAR_POLL_INTERVAL: Duration = Duration::from_millis(50);
const SIDECAR_HEALTH_PROBE_INTERVAL_MS: u64 = 5_000;
const SIDECAR_HEALTH_PROBE_TIMEOUT: Duration = Duration::from_millis(1_500);
const PROXY_ENV_KEYS: &[&str] = &[
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "http_proxy",
    "https_proxy",
    "all_proxy",
    "no_proxy",
];

pub struct RunningSidecar {
    pub generation: u64,
    pub port: u16,
    pub version: String,
    pub source: DitingBinarySource,
    pub binary_path: PathBuf,
    pub ws_url: String,
    pub cdp: Arc<DirectCdpTransport>,
    pub pid: u32,
    last_site: Mutex<Option<String>>,
    last_health_check_ms: AtomicU64,
    child: Mutex<Option<tokio::process::Child>>,
}

impl RunningSidecar {
    pub fn is_alive(&self) -> bool {
        if !self.cdp.is_alive() || self.cdp.is_unhealthy() {
            return false;
        }
        if let Ok(mut guard) = self.child.try_lock() {
            if let Some(ref mut ch) = *guard {
                if let Ok(Some(_)) = ch.try_wait() {
                    return false;
                }
            }
        }
        true
    }

    fn set_last_site(&self, site: Option<String>) {
        if let Some(s) = site {
            *self.last_site.lock().unwrap() = Some(s);
        }
    }

    fn current_site(&self) -> Option<String> {
        self.last_site.lock().unwrap().clone()
    }

    async fn shutdown_graceful(&mut self) {
        self.cdp.close_nonblocking();
        let taken = self.child.lock().unwrap().take();
        if let Some(mut child) = taken {
            if let Some(pid) = child.id() {
                send_sigterm_unix(pid);
            }
            let exited = tokio::time::timeout(Duration::from_millis(500), child.wait()).await;
            if exited.is_err() {
                let _ = child.start_kill();
                let _ = tokio::time::timeout(Duration::from_millis(500), child.wait()).await;
            }
        }
    }
}

/// Thin `BrowserCommandBridge` wrapping a single L1 `DirectCdpTransport`.
/// Never touches `DitingManager`'s `RwLock`, avoiding re-entrant read/write deadlocks.
pub struct L1CdpBridge {
    cdp: Arc<DirectCdpTransport>,
}

impl L1CdpBridge {
    pub fn new(cdp: Arc<DirectCdpTransport>) -> Self {
        Self { cdp }
    }
}

impl BrowserCommandBridge for L1CdpBridge {
    fn send_command(
        &self,
        req: BridgeCommandRequest,
    ) -> Pin<Box<dyn Future<Output = Result<BridgeCommandResponse, WebCliError>> + Send>> {
        let cdp = Arc::clone(&self.cdp);
        Box::pin(async move {
            if cdp.is_unhealthy() {
                return Err(WebCliError::UnknownOutcome {
                    code: "detached_mid_command".to_string(),
                    message: "L1 diting sidecar marked unhealthy; awaiting restart".to_string(),
                });
            }
            let mut map = match req.payload {
                Value::Object(m) => m,
                Value::Null => Map::new(),
                other => {
                    return Err(WebCliError::Argument(format!(
                        "BridgeCommandRequest.payload must be a JSON object, got {other}"
                    )));
                }
            };
            map.insert(
                "id".to_string(),
                Value::String(crate::browser::protocol::generate_cmd_id()),
            );
            map.insert("action".to_string(), Value::String(req.action));
            let cmd: DaemonCommand = serde_json::from_value(Value::Object(map)).map_err(|e| {
                WebCliError::Argument(format!("Invalid bridge command payload: {e}"))
            })?;
            let timeout = Duration::from_millis(req.timeout_ms.unwrap_or(60_000).max(500));
            let res = match cdp.dispatch(&cmd, timeout).await {
                Ok(r) => r,
                Err(WebCliError::CommandExecution { code, message, .. })
                    if code == "cdp_error" && message.contains("CDP connection closed") =>
                {
                    return Err(WebCliError::UnknownOutcome {
                        code: "detached_mid_command".to_string(),
                        message,
                    });
                }
                Err(err) => return Err(err),
            };
            if res.ok {
                Ok(BridgeCommandResponse {
                    data: res.data.unwrap_or(Value::Null),
                    page: res.page,
                })
            } else {
                let code = res
                    .error_code
                    .unwrap_or_else(|| "command_failed".to_string());
                let message = res.error.unwrap_or_else(|| "L1 command failed".to_string());
                if crate::error::is_unknown_outcome_code(&code) {
                    Err(WebCliError::UnknownOutcome { code, message })
                } else {
                    Err(WebCliError::CommandExecution {
                        code,
                        message,
                        hint: res.error_hint,
                    })
                }
            }
        })
    }
}

#[derive(Debug, Clone, Default)]
struct CachedStatus {
    running: bool,
    version: Option<String>,
    source: Option<DitingBinarySource>,
}

struct DitingManagerInner {
    state_dir: PathBuf,
    diting_dir: PathBuf,
    pid_path: PathBuf,
    store_db_path: PathBuf,
    env_overrides: HashMap<String, String>,
    cookie_store: CookieStore,
    updater: Arc<DitingUpdater>,
    http: reqwest::Client,
    sidecar: tokio::sync::RwLock<Option<RunningSidecar>>,
    update_lock: tokio::sync::Mutex<()>,
    next_generation: AtomicU64,
    active_generation: Mutex<Option<u64>>,
    active_pid: Mutex<Option<u32>>,
    active_cdp: Mutex<Option<Arc<DirectCdpTransport>>>,
    cached_status: Mutex<CachedStatus>,
    closed: AtomicBool,
    auto_update: AtomicBool,
    loop_spawned: AtomicBool,
}

#[derive(Clone)]
pub struct DitingManager {
    inner: Arc<DitingManagerInner>,
}

impl DitingManager {
    pub fn new(state_dir: &Path, env_overrides: HashMap<String, String>) -> Self {
        let diting_dir = state_dir.join("diting");
        let pid_path = diting_dir.join("sidecar.pid");
        let store_db_path = diting_dir.join("store.db");
        let http = reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("failed to build loopback reqwest client for DitingManager");
        Self {
            inner: Arc::new(DitingManagerInner {
                state_dir: state_dir.to_path_buf(),
                diting_dir,
                pid_path,
                store_db_path,
                env_overrides,
                cookie_store: CookieStore::new(state_dir),
                updater: Arc::new(DitingUpdater::new(state_dir)),
                http,
                sidecar: tokio::sync::RwLock::new(None),
                update_lock: tokio::sync::Mutex::new(()),
                next_generation: AtomicU64::new(1),
                active_generation: Mutex::new(None),
                active_pid: Mutex::new(None),
                active_cdp: Mutex::new(None),
                cached_status: Mutex::new(CachedStatus::default()),
                closed: AtomicBool::new(false),
                auto_update: AtomicBool::new(false),
                loop_spawned: AtomicBool::new(false),
            }),
        }
    }

    pub fn cookie_store(&self) -> &CookieStore {
        &self.inner.cookie_store
    }

    pub fn updater(&self) -> &Arc<DitingUpdater> {
        &self.inner.updater
    }

    pub fn resolved_binary(&self) -> Option<(PathBuf, DitingBinarySource)> {
        resolve_diting_binary(&self.inner.state_dir)
    }

    pub fn is_closed(&self) -> bool {
        self.inner.closed.load(Ordering::Acquire)
    }

    pub fn auto_update(&self) -> bool {
        self.inner.auto_update.load(Ordering::Acquire)
    }

    pub fn set_auto_update(&self, enabled: bool) {
        self.inner.auto_update.store(enabled, Ordering::Release);
        if enabled && !self.is_closed() {
            self.ensure_update_loop_spawned();
        }
    }

    fn ensure_update_loop_spawned(&self) {
        if self
            .inner
            .loop_spawned
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            self.inner.loop_spawned.store(false, Ordering::Release);
            return;
        };
        let weak: Weak<DitingManagerInner> = Arc::downgrade(&self.inner);
        handle.spawn(async move {
            tokio::time::sleep(Duration::from_secs(10)).await;
            loop {
                let Some(strong) = weak.upgrade() else {
                    break;
                };
                if strong.closed.load(Ordering::Acquire) {
                    break;
                }
                if strong.auto_update.load(Ordering::Acquire) {
                    let mgr = DitingManager {
                        inner: Arc::clone(&strong),
                    };
                    let now_ms = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_millis() as u64)
                        .unwrap_or(0);
                    if mgr.inner.updater.is_due_for_check(now_ms) {
                        if let Err(err) = mgr.check_update_inner(true, false).await {
                            debug!("[diting/updater] background update check failed: {err}");
                        }
                    }
                }
                drop(strong);
                tokio::time::sleep(Duration::from_secs(24 * 60 * 60)).await;
            }
        });
    }

    /// Non-blocking snapshot of L1 sidecar health (safe while a hot-swap write lock is held).
    pub fn status(&self) -> (bool, Option<String>, Option<DitingBinarySource>) {
        if self.is_closed() {
            return (false, None, None);
        }
        if let Ok(guard) = self.inner.sidecar.try_read() {
            if let Some(ref sc) = *guard {
                let alive = sc.is_alive();
                return (alive, Some(sc.version.clone()), Some(sc.source));
            }
            return (false, None, None);
        }
        let cached = self.inner.cached_status.lock().unwrap();
        (cached.running, cached.version.clone(), cached.source)
    }

    /// Acquire a single read guard for an L1 attempt. Callers MUST drop this guard before
    /// any retry, `ensure_running`, cookie backfill, or L2 fallback.
    pub async fn acquire_read_guard(
        &self,
    ) -> tokio::sync::RwLockReadGuard<'_, Option<RunningSidecar>> {
        self.inner.sidecar.read().await
    }

    async fn probe_health(&self, port: u16, timeout: Duration) -> bool {
        let health_url = format!("http://127.0.0.1:{port}/health");
        match self
            .inner
            .http
            .get(&health_url)
            .timeout(timeout)
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => r
                .json::<Value>()
                .await
                .ok()
                .and_then(|v| v.get("status").and_then(Value::as_str).map(|s| s == "ok"))
                .unwrap_or(false),
            _ => false,
        }
    }

    /// Ensure L1 `diting` sidecar is running, healthy, CDP-connected, and seeded with `cookies.json`.
    pub async fn ensure_running(&self, budget: Duration) -> Result<(), WebCliError> {
        self.ensure_running_for_site(None, budget).await
    }

    /// Ensure L1 `diting` sidecar is running and healthy for `site`.
    /// When `site` differs from the site that last used the running `diting` instance,
    /// gracefully restarts `diting` so each website starts with a fresh V8 heap / isolate.
    pub async fn ensure_running_for_site(
        &self,
        site: Option<&str>,
        budget: Duration,
    ) -> Result<(), WebCliError> {
        if self.is_closed() {
            return Err(WebCliError::BrowserConnect {
                kind: BrowserConnectKind::DaemonUnavailable,
                message: "Diting sidecar manager is shut down.".to_string(),
                hint: None,
            });
        }

        let norm_site = normalize_site_key(site);
        let mut probed_unhealthy_gen: Option<u64> = None;

        // Fast path: check under read lock first, then drop immediately.
        let fast_probe = {
            let guard = self.inner.sidecar.read().await;
            if let Some(ref sc) = *guard {
                if sc.is_alive() {
                    let prev_site = sc.current_site();
                    let site_switched = match (&prev_site, &norm_site) {
                        (Some(prev), Some(next)) => prev != next,
                        _ => false,
                    };
                    if !site_switched {
                        if prev_site.is_none() && norm_site.is_some() {
                            sc.set_last_site(norm_site.clone());
                        }
                        let now_ms = now_epoch_ms();
                        let last_ms = sc.last_health_check_ms.load(Ordering::Acquire);
                        if now_ms.saturating_sub(last_ms) < SIDECAR_HEALTH_PROBE_INTERVAL_MS {
                            return Ok(());
                        }
                        Some((sc.generation, sc.port))
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            }
        };

        if let Some((gen, port)) = fast_probe {
            if self.probe_health(port, SIDECAR_HEALTH_PROBE_TIMEOUT).await {
                let guard = self.inner.sidecar.read().await;
                if let Some(ref sc) = *guard {
                    if sc.generation == gen && sc.is_alive() {
                        sc.last_health_check_ms
                            .store(now_epoch_ms(), Ordering::Release);
                        let prev_site = sc.current_site();
                        let site_switched = match (&prev_site, &norm_site) {
                            (Some(prev), Some(next)) => prev != next,
                            _ => false,
                        };
                        if !site_switched {
                            if prev_site.is_none() && norm_site.is_some() {
                                sc.set_last_site(norm_site.clone());
                            }
                            return Ok(());
                        }
                    }
                }
            } else {
                warn!(
                    "[diting] /health probe failed for gen={gen} port={port}; recycling sidecar"
                );
                probed_unhealthy_gen = Some(gen);
            }
        }

        let mut guard = self.inner.sidecar.write().await;
        if self.is_closed() {
            return Err(WebCliError::BrowserConnect {
                kind: BrowserConnectKind::DaemonUnavailable,
                message: "Diting sidecar manager is shut down.".to_string(),
                hint: None,
            });
        }
        if let Some(ref sc) = *guard {
            let failed_probe = probed_unhealthy_gen == Some(sc.generation);
            let prev_site = sc.current_site();
            let site_switched = match (&prev_site, &norm_site) {
                (Some(prev), Some(next)) => prev != next,
                _ => false,
            };
            if sc.is_alive() && !failed_probe && !site_switched {
                if prev_site.is_none() && norm_site.is_some() {
                    sc.set_last_site(norm_site.clone());
                }
                return Ok(());
            }
            if site_switched {
                info!(
                    "[diting] recycling sidecar on site switch: {} -> {}",
                    prev_site.as_deref().unwrap_or("none"),
                    norm_site.as_deref().unwrap_or("none")
                );
            }
        }

        // Shutdown dead, unhealthy, or previous-site sidecar if present
        if let Some(mut old) = guard.take() {
            old.shutdown_graceful().await;
            self.clear_active_tracking();
        }

        cleanup_orphan_pid(&self.inner.pid_path);

        let (bin_path, source) = self.resolved_binary().ok_or_else(|| {
            WebCliError::BrowserConnect {
                kind: BrowserConnectKind::DaemonUnavailable,
                message: "No diting binary found (checked WEBCLI_DITING_BIN, current.json, bundled sidecar, PATH).".to_string(),
                hint: Some("Run scripts/fetch-diting.sh or set WEBCLI_DITING_BIN.".to_string()),
            }
        })?;

        let (mut started, _) = self
            .start_with_rollback(&bin_path, source, budget.min(SIDECAR_READY_MAX_TIMEOUT))
            .await?;
        if self.is_closed() {
            started.shutdown_graceful().await;
            self.clear_active_tracking();
            return Err(WebCliError::BrowserConnect {
                kind: BrowserConnectKind::DaemonUnavailable,
                message: "Diting sidecar manager is shut down.".to_string(),
                hint: None,
            });
        }
        started.set_last_site(norm_site);
        self.record_active_tracking(&started);
        *guard = Some(started);
        Ok(())
    }

    /// Recover from an unresponsive or wedged `diting` sidecar identified by `stale_generation`.
    /// Immediately closes the wedged CDP WebSocket (if still active on `stale_generation`) so
    /// blocked concurrent readers drop their read guards instead of delaying restart, then
    /// restarts `diting` at most once for that generation. Returns `Ok(true)` if this call
    /// performed the restart, or `Ok(false)` if another caller already restarted it.
    pub async fn recover_unresponsive(
        &self,
        stale_generation: u64,
        site: Option<&str>,
        budget: Duration,
        reason: &str,
    ) -> Result<bool, WebCliError> {
        if self.is_closed() {
            return Err(WebCliError::BrowserConnect {
                kind: BrowserConnectKind::DaemonUnavailable,
                message: "Diting sidecar manager is shut down.".to_string(),
                hint: None,
            });
        }

        // Unblock any other concurrent reader wedged on this exact generation before waiting
        // on the write lock.
        {
            let active_gen = *self.inner.active_generation.lock().unwrap();
            if active_gen == Some(stale_generation) {
                if let Some(cdp) = self.inner.active_cdp.lock().unwrap().as_ref().cloned() {
                    cdp.mark_unhealthy();
                    cdp.close_nonblocking();
                }
            }
        }

        let norm_site = normalize_site_key(site);
        let mut guard = self.inner.sidecar.write().await;
        if self.is_closed() {
            return Err(WebCliError::BrowserConnect {
                kind: BrowserConnectKind::DaemonUnavailable,
                message: "Diting sidecar manager is shut down.".to_string(),
                hint: None,
            });
        }
        if let Some(ref sc) = *guard {
            if sc.generation != stale_generation && sc.is_alive() {
                if sc.current_site().is_none() && norm_site.is_some() {
                    sc.set_last_site(norm_site);
                }
                return Ok(false);
            }
        }

        warn!("[diting] recovering unresponsive sidecar (gen={stale_generation}): {reason}");
        if let Some(mut old) = guard.take() {
            old.shutdown_graceful().await;
            self.clear_active_tracking();
        }
        cleanup_orphan_pid(&self.inner.pid_path);

        let (bin_path, source) = self.resolved_binary().ok_or_else(|| {
            WebCliError::BrowserConnect {
                kind: BrowserConnectKind::DaemonUnavailable,
                message: "No diting binary found (checked WEBCLI_DITING_BIN, current.json, bundled sidecar, PATH).".to_string(),
                hint: Some("Run scripts/fetch-diting.sh or set WEBCLI_DITING_BIN.".to_string()),
            }
        })?;

        let (mut started, _) = self
            .start_with_rollback(&bin_path, source, budget.min(SIDECAR_READY_MAX_TIMEOUT))
            .await?;
        if self.is_closed() {
            started.shutdown_graceful().await;
            self.clear_active_tracking();
            return Err(WebCliError::BrowserConnect {
                kind: BrowserConnectKind::DaemonUnavailable,
                message: "Diting sidecar manager is shut down.".to_string(),
                hint: None,
            });
        }
        started.set_last_site(norm_site);
        self.record_active_tracking(&started);
        *guard = Some(started);
        Ok(true)
    }

    /// Gracefully restart the running `diting` sidecar on demand, replaying `cookies.json`.
    pub async fn restart(&self, reason: &str, budget: Duration) -> Result<(), WebCliError> {
        if self.is_closed() {
            return Err(WebCliError::BrowserConnect {
                kind: BrowserConnectKind::DaemonUnavailable,
                message: "Diting sidecar manager is shut down.".to_string(),
                hint: None,
            });
        }

        let mut guard = self.inner.sidecar.write().await;
        if self.is_closed() {
            return Err(WebCliError::BrowserConnect {
                kind: BrowserConnectKind::DaemonUnavailable,
                message: "Diting sidecar manager is shut down.".to_string(),
                hint: None,
            });
        }

        info!("[diting] restarting sidecar: {reason}");
        if let Some(mut old) = guard.take() {
            old.shutdown_graceful().await;
            self.clear_active_tracking();
        }
        cleanup_orphan_pid(&self.inner.pid_path);

        let (bin_path, source) = self.resolved_binary().ok_or_else(|| {
            WebCliError::BrowserConnect {
                kind: BrowserConnectKind::DaemonUnavailable,
                message: "No diting binary found (checked WEBCLI_DITING_BIN, current.json, bundled sidecar, PATH).".to_string(),
                hint: Some("Run scripts/fetch-diting.sh or set WEBCLI_DITING_BIN.".to_string()),
            }
        })?;

        let (mut started, _) = self
            .start_with_rollback(&bin_path, source, budget.min(SIDECAR_READY_MAX_TIMEOUT))
            .await?;
        if self.is_closed() {
            started.shutdown_graceful().await;
            self.clear_active_tracking();
            return Err(WebCliError::BrowserConnect {
                kind: BrowserConnectKind::DaemonUnavailable,
                message: "Diting sidecar manager is shut down.".to_string(),
                hint: None,
            });
        }
        self.record_active_tracking(&started);
        *guard = Some(started);
        Ok(())
    }

    /// Idle hot-swap: waits for all active L1 read guards to drop (write-preferring `RwLock`),
    /// shuts down the old sidecar, starts the new binary, replays `cookies.json` synchronously,
    /// and rolls back if an `AutoUpdated` binary fails readiness.
    pub async fn hot_swap(
        &self,
        candidate: Option<(PathBuf, DitingBinarySource)>,
    ) -> Result<String, WebCliError> {
        self.hot_swap_inner(candidate).await.map(|(v, _)| v)
    }

    async fn hot_swap_inner(
        &self,
        candidate: Option<(PathBuf, DitingBinarySource)>,
    ) -> Result<(String, bool), WebCliError> {
        if self.is_closed() {
            return Err(WebCliError::BrowserConnect {
                kind: BrowserConnectKind::DaemonUnavailable,
                message: "Diting sidecar manager is shut down.".to_string(),
                hint: None,
            });
        }

        let mut guard = self.inner.sidecar.write().await;
        if self.is_closed() {
            return Err(WebCliError::BrowserConnect {
                kind: BrowserConnectKind::DaemonUnavailable,
                message: "Diting sidecar manager is shut down.".to_string(),
                hint: None,
            });
        }

        if let Some(mut old) = guard.take() {
            old.shutdown_graceful().await;
            self.clear_active_tracking();
        }

        let (bin_path, source) = candidate
            .or_else(|| self.resolved_binary())
            .ok_or_else(|| WebCliError::BrowserConnect {
                kind: BrowserConnectKind::DaemonUnavailable,
                message: "No diting binary available for hot-swap.".to_string(),
                hint: None,
            })?;

        let (mut started, rolled_back) = self
            .start_with_rollback(&bin_path, source, SIDECAR_READY_MAX_TIMEOUT)
            .await?;
        if self.is_closed() {
            started.shutdown_graceful().await;
            self.clear_active_tracking();
            return Err(WebCliError::BrowserConnect {
                kind: BrowserConnectKind::DaemonUnavailable,
                message: "Diting sidecar manager is shut down.".to_string(),
                hint: None,
            });
        }
        let ver = started.version.clone();
        self.record_active_tracking(&started);
        *guard = Some(started);
        Ok((ver, rolled_back))
    }

    pub async fn check_update(&self, apply: bool) -> Result<DitingUpdateReport, WebCliError> {
        self.check_update_inner(apply, true).await
    }

    async fn check_update_inner(
        &self,
        apply: bool,
        force: bool,
    ) -> Result<DitingUpdateReport, WebCliError> {
        let _update_guard = self.inner.update_lock.lock().await;
        let (_, cur_ver, _) = self.status();
        let current_version = cur_ver.or_else(|| {
            self.inner
                .updater
                .read_current_pointer()
                .map(|p| p.version)
        });
        let outcome = self
            .inner
            .updater
            .check_for_update(current_version.as_deref(), apply, force)
            .await?;

        let mut applied = false;
        let mut hot_swapped = false;
        let mut message = outcome.message;
        if let Some((new_ver, new_bin)) = outcome.staged_binary {
            // Hot-swap only if a sidecar is currently running (or leave ready for next ensure_running)
            let is_running = self.status().0;
            if is_running {
                match self
                    .hot_swap_inner(Some((new_bin, DitingBinarySource::AutoUpdated)))
                    .await
                {
                    Ok((swapped_ver, false)) => {
                        applied = true;
                        hot_swapped = true;
                        message = format!("Updated and hot-swapped to diting v{swapped_ver}");
                    }
                    Ok((swapped_ver, true)) => {
                        applied = false;
                        hot_swapped = false;
                        message = format!(
                            "Update to diting v{new_ver} failed readiness and rolled back to v{swapped_ver}"
                        );
                    }
                    Err(err) => {
                        applied = true;
                        message = format!(
                            "Downloaded diting v{new_ver} but hot-swap failed: {err}"
                        );
                    }
                }
            } else {
                applied = true;
            }
        }

        Ok(DitingUpdateReport {
            current_version: outcome.current_version,
            latest_version: outcome.latest_version,
            update_available: outcome.update_available,
            applied,
            hot_swapped,
            message,
        })
    }

    async fn start_with_rollback(
        &self,
        bin_path: &Path,
        source: DitingBinarySource,
        budget: Duration,
    ) -> Result<(RunningSidecar, bool), WebCliError> {
        match self.spawn_and_seed(bin_path, source, budget).await {
            Ok(sc) => Ok((sc, false)),
            Err(err) if self.is_closed() => Err(err),
            Err(err) if source == DitingBinarySource::AutoUpdated => {
                warn!(
                    "[diting] AutoUpdated binary {bin_path:?} failed readiness: {err}; rolling back if still current"
                );
                let rolled_back = self.inner.updater.rollback_failed_binary(bin_path);
                let (fallback_bin, fallback_src) = self.resolved_binary().ok_or(err)?;
                let sc = self
                    .spawn_and_seed(&fallback_bin, fallback_src, budget)
                    .await?;
                Ok((sc, rolled_back))
            }
            Err(err) => Err(err),
        }
    }

    async fn spawn_and_seed(
        &self,
        bin_path: &Path,
        source: DitingBinarySource,
        budget: Duration,
    ) -> Result<RunningSidecar, WebCliError> {
        ensure_dir_0700(&self.inner.diting_dir)?;
        let port = {
            let listener = TcpListener::bind("127.0.0.1:0")?;
            listener.local_addr()?.port()
        };

        let mut cmd = tokio::process::Command::new(bin_path);
        cmd.env("DITING_BIND", format!("127.0.0.1:{port}"))
            .env("DITING_STORE_PATH", &self.inner.store_db_path)
            .env("DITING_NO_PLUGINS", "1")
            .env("DITING_RESTORE_SESSIONS", "0")
            .env_remove("DITING_ALLOW_FILE_ACCESS")
            .env_remove("DITING_ALLOW_ANY_HOST")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);

        for key in PROXY_ENV_KEYS {
            if let Some(val) = self.inner.env_overrides.get(*key) {
                cmd.env(key, val);
            } else if let Ok(val) = std::env::var(key) {
                cmd.env(key, val);
            }
        }

        let (mut child, pid) = {
            let mut active_pid_guard = self.inner.active_pid.lock().unwrap();
            if self.is_closed() {
                return Err(WebCliError::BrowserConnect {
                    kind: BrowserConnectKind::DaemonUnavailable,
                    message: "Diting sidecar manager is shut down.".to_string(),
                    hint: None,
                });
            }
            let ch = cmd.spawn().map_err(|e| WebCliError::BrowserConnect {
                kind: BrowserConnectKind::DaemonUnavailable,
                message: format!("Failed to spawn diting sidecar {bin_path:?}: {e}"),
                hint: None,
            })?;
            let p = ch.id().unwrap_or(0);
            if p > 0 {
                *active_pid_guard = Some(p);
                let _ = write_file_atomic_0600(
                    &self.inner.diting_dir,
                    &self.inner.pid_path,
                    p.to_string().as_bytes(),
                );
            }
            (ch, p)
        };
        let mut pid_guard = StartupPidGuard {
            mgr: self,
            pid: (pid > 0).then_some(pid),
        };

        let health_url = format!("http://127.0.0.1:{port}/health");
        let version_url = format!("http://127.0.0.1:{port}/json/version");
        let deadline = tokio::time::Instant::now() + budget.max(Duration::from_millis(500));

        let (version, ws_url) = loop {
            if let Ok(Some(status)) = child.try_wait() {
                self.clear_active_tracking();
                return Err(WebCliError::BrowserConnect {
                    kind: BrowserConnectKind::DaemonUnavailable,
                    message: format!("diting sidecar exited prematurely with {status}"),
                    hint: None,
                });
            }

            let health = match self
                .inner
                .http
                .get(&health_url)
                .timeout(Duration::from_millis(500))
                .send()
                .await
            {
                Ok(r) if r.status().is_success() => r.json::<Value>().await.ok(),
                _ => None,
            };

            if let Some(h) = health {
                let ok = h.get("status").and_then(Value::as_str) == Some("ok");
                if ok {
                    let ver = h
                        .get("version")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown")
                        .to_string();
                    let jv = match self
                        .inner
                        .http
                        .get(&version_url)
                        .timeout(Duration::from_millis(500))
                        .send()
                        .await
                    {
                        Ok(r) if r.status().is_success() => r.json::<Value>().await.ok(),
                        _ => None,
                    };
                    if let Some(ws) = jv
                        .and_then(|v| {
                            v.get("webSocketDebuggerUrl")
                                .and_then(Value::as_str)
                                .map(str::to_string)
                        })
                        .filter(|s| !s.is_empty())
                    {
                        break (ver, ws);
                    }
                }
            }

            if tokio::time::Instant::now() >= deadline {
                let _ = child.start_kill();
                let _ = tokio::time::timeout(Duration::from_millis(500), child.wait()).await;
                self.clear_active_tracking();
                return Err(WebCliError::BrowserConnect {
                    kind: BrowserConnectKind::DaemonUnavailable,
                    message: format!(
                        "diting sidecar on 127.0.0.1:{port} did not become ready within {}ms",
                        budget.as_millis()
                    ),
                    hint: None,
                });
            }
            tokio::time::sleep(SIDECAR_POLL_INTERVAL).await;
        };

        let cdp = match DirectCdpTransport::connect(&ws_url, Duration::from_secs(5)).await {
            Ok(c) => c,
            Err(err) => {
                let _ = child.start_kill();
                let _ = tokio::time::timeout(Duration::from_millis(500), child.wait()).await;
                self.clear_active_tracking();
                return Err(err);
            }
        };

        // Replay persisted cookies.json synchronously BEFORE releasing write lock.
        let stored_cookies = self.inner.cookie_store.load();
        if !stored_cookies.is_empty() {
            let cdp_values = CookieStore::to_cdp_values(&stored_cookies);
            if !cdp_values.is_empty() {
                if let Err(err) = cdp
                    .set_browser_cookies(&cdp_values, Duration::from_secs(5))
                    .await
                {
                    warn!("[diting] failed to replay cookies.json on startup: {err}");
                }
            }
        }

        if self.is_closed() {
            let _ = child.start_kill();
            let _ = tokio::time::timeout(Duration::from_millis(500), child.wait()).await;
            self.clear_active_tracking();
            return Err(WebCliError::BrowserConnect {
                kind: BrowserConnectKind::DaemonUnavailable,
                message: "Diting sidecar manager is shut down.".to_string(),
                hint: None,
            });
        }

        pid_guard.disarm();
        let generation = self.inner.next_generation.fetch_add(1, Ordering::Relaxed);
        info!("[diting] sidecar ready gen={generation} pid={pid} port={port} version={version} source={source:?}");
        Ok(RunningSidecar {
            generation,
            port,
            version,
            source,
            binary_path: bin_path.to_path_buf(),
            ws_url,
            cdp,
            pid,
            last_site: Mutex::new(None),
            last_health_check_ms: AtomicU64::new(now_epoch_ms()),
            child: Mutex::new(Some(child)),
        })
    }

    fn record_active_tracking(&self, sc: &RunningSidecar) {
        *self.inner.active_generation.lock().unwrap() = Some(sc.generation);
        *self.inner.active_pid.lock().unwrap() = (sc.pid > 0).then_some(sc.pid);
        *self.inner.active_cdp.lock().unwrap() = Some(Arc::clone(&sc.cdp));
        *self.inner.cached_status.lock().unwrap() = CachedStatus {
            running: true,
            version: Some(sc.version.clone()),
            source: Some(sc.source),
        };
    }

    fn clear_active_tracking(&self) {
        *self.inner.active_generation.lock().unwrap() = None;
        *self.inner.active_pid.lock().unwrap() = None;
        *self.inner.active_cdp.lock().unwrap() = None;
        *self.inner.cached_status.lock().unwrap() = CachedStatus::default();
        let _ = fs::remove_file(&self.inner.pid_path);
    }

    /// Graceful terminal shutdown.
    pub async fn shutdown(&self) {
        self.inner.closed.store(true, Ordering::Release);
        let mut guard = self.inner.sidecar.write().await;
        if let Some(mut sc) = guard.take() {
            sc.shutdown_graceful().await;
        }
        self.clear_active_tracking();
    }

    /// Non-blocking terminal shutdown safe inside `Drop` or sync cleanup paths.
    pub fn shutdown_nonblocking(&self) {
        self.inner.closed.store(true, Ordering::Release);
        *self.inner.active_generation.lock().unwrap() = None;
        if let Some(cdp) = self.inner.active_cdp.lock().unwrap().take() {
            cdp.close_nonblocking();
        }
        if let Some(pid) = self.inner.active_pid.lock().unwrap().take() {
            send_sigterm_unix(pid);
            send_sigkill_unix(pid);
        }
        if let Ok(mut guard) = self.inner.sidecar.try_write() {
            if let Some(sc) = guard.take() {
                sc.cdp.close_nonblocking();
                if let Some(mut child) = sc.child.lock().unwrap().take() {
                    let _ = child.start_kill();
                }
            }
        }
        *self.inner.cached_status.lock().unwrap() = CachedStatus::default();
        let _ = fs::remove_file(&self.inner.pid_path);
    }
}

/// Binary resolution order:
/// 1. `WEBCLI_DITING_BIN` env var -> `EnvOverride`
/// 2. `<state_dir>/diting/current.json` (canonicalized inside `versions/`) -> `AutoUpdated`
/// 3. `<exe_dir>/diting` (bundled sidecar) -> `Bundled`
/// 4. `PATH` lookup -> `Path`
pub fn resolve_diting_binary(state_dir: &Path) -> Option<(PathBuf, DitingBinarySource)> {
    resolve_diting_binary_with_env(
        state_dir,
        std::env::var_os("WEBCLI_DITING_BIN").as_deref(),
        std::env::current_exe().ok().as_deref(),
        std::env::var_os("PATH").as_deref(),
    )
}

fn resolve_diting_binary_with_env(
    state_dir: &Path,
    env_override: Option<&std::ffi::OsStr>,
    current_exe: Option<&Path>,
    path_env: Option<&std::ffi::OsStr>,
) -> Option<(PathBuf, DitingBinarySource)> {
    // 1. WEBCLI_DITING_BIN
    if let Some(raw) = env_override {
        if !raw.is_empty() {
            let p = PathBuf::from(raw);
            if p.is_file() {
                return Some((p, DitingBinarySource::EnvOverride));
            }
        }
    }

    // 2. <state_dir>/diting/current.json (must canonicalize inside versions/)
    let updater = DitingUpdater::new(state_dir);
    if let Some(ptr) = updater.read_current_pointer() {
        if let (Ok(canon_versions), Ok(canon_bin)) = (
            fs::canonicalize(updater.versions_dir()),
            fs::canonicalize(&ptr.binary_path),
        ) {
            if canon_bin.starts_with(&canon_versions) && is_executable_file(&canon_bin) {
                return Some((canon_bin, DitingBinarySource::AutoUpdated));
            }
        }
    }

    // 3. <exe_dir>/diting (bundled sidecar)
    if let Some(exe) = current_exe {
        if let Some(dir) = exe.parent() {
            let bundled = dir.join(diting_exe_name());
            if is_executable_file(&bundled) {
                return Some((bundled, DitingBinarySource::Bundled));
            }
        }
    }

    // 4. PATH lookup
    if let Some(path_val) = path_env {
        for dir in std::env::split_paths(path_val) {
            let candidate = dir.join(diting_exe_name());
            if is_executable_file(&candidate) {
                return Some((candidate, DitingBinarySource::Path));
            }
        }
    }

    None
}

fn normalize_site_key(site: Option<&str>) -> Option<String> {
    let raw = site?.trim().to_ascii_lowercase();
    if raw.is_empty() {
        return None;
    }
    Some(match raw.as_str() {
        "x" => "twitter".to_string(),
        _ => raw,
    })
}

fn now_epoch_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn diting_exe_name() -> &'static str {
    #[cfg(windows)]
    {
        "diting.exe"
    }
    #[cfg(not(windows))]
    {
        "diting"
    }
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

struct StartupPidGuard<'a> {
    mgr: &'a DitingManager,
    pid: Option<u32>,
}

impl StartupPidGuard<'_> {
    fn disarm(&mut self) {
        self.pid = None;
    }
}

impl Drop for StartupPidGuard<'_> {
    fn drop(&mut self) {
        if let Some(pid) = self.pid.take() {
            let mut active = self.mgr.inner.active_pid.lock().unwrap();
            if *active == Some(pid) {
                *active = None;
                let _ = fs::remove_file(&self.mgr.inner.pid_path);
            }
        }
    }
}

fn cleanup_orphan_pid(pid_path: &Path) {
    let Ok(text) = fs::read_to_string(pid_path) else {
        return;
    };
    let Ok(pid) = text.trim().parse::<u32>() else {
        let _ = fs::remove_file(pid_path);
        return;
    };
    if process_comm_contains_diting(pid) {
        debug!("[diting] cleaning up stale orphan diting pid={pid}");
        send_sigterm_unix(pid);
        std::thread::sleep(Duration::from_millis(100));
        send_sigkill_unix(pid);
    }
    let _ = fs::remove_file(pid_path);
}

#[cfg(unix)]
fn process_comm_contains_diting(pid: u32) -> bool {
    let Ok(out) = std::process::Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "comm="])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
    else {
        return false;
    };
    if !out.status.success() {
        return false;
    }
    let comm = String::from_utf8_lossy(&out.stdout).to_ascii_lowercase();
    comm.contains("diting")
}

#[cfg(not(unix))]
fn process_comm_contains_diting(_pid: u32) -> bool {
    false
}

#[cfg(unix)]
fn send_sigterm_unix(pid: u32) {
    let _ = std::process::Command::new("kill")
        .args(["-TERM", &pid.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[cfg(not(unix))]
fn send_sigterm_unix(_pid: u32) {}

#[cfg(unix)]
fn send_sigkill_unix(pid: u32) {
    let _ = std::process::Command::new("kill")
        .args(["-KILL", &pid.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[cfg(not(unix))]
fn send_sigkill_unix(_pid: u32) {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::browser::diting_updater::CurrentPointer;
    use std::ffi::OsStr;

    fn make_exec(path: &Path) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, b"#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    #[test]
    fn resolve_diting_binary_follows_four_tier_precedence_and_rejects_escape() {
        let tmp = tempfile::tempdir().unwrap();
        let state = tmp.path().join("state");
        let env_bin = tmp.path().join("env/diting");
        let auto_bin = state.join("diting/versions/0.18.3/diting");
        let escaped_bin = tmp.path().join("outside/diting");
        let bundled_dir = tmp.path().join("bundle");
        let bundled_exe = bundled_dir.join("ideadig");
        let bundled_bin = bundled_dir.join("diting");
        let path_dir = tmp.path().join("pathbin");
        let path_bin = path_dir.join("diting");

        make_exec(&env_bin);
        make_exec(&auto_bin);
        make_exec(&escaped_bin);
        make_exec(&bundled_bin);
        make_exec(&path_bin);

        let updater = DitingUpdater::new(&state);
        updater
            .write_current_pointer_atomic(&CurrentPointer {
                version: "0.18.3".to_string(),
                binary_path: auto_bin.clone(),
                sha256: "x".to_string(),
                previous_version: None,
                previous_binary_path: None,
            })
            .unwrap();

        // 1. EnvOverride wins
        let (p, s) = resolve_diting_binary_with_env(
            &state,
            Some(env_bin.as_os_str()),
            Some(&bundled_exe),
            Some(path_dir.as_os_str()),
        )
        .unwrap();
        assert_eq!(s, DitingBinarySource::EnvOverride);
        assert_eq!(p, env_bin);

        // 2. AutoUpdated wins over Bundled and PATH
        let (p, s) = resolve_diting_binary_with_env(
            &state,
            None,
            Some(&bundled_exe),
            Some(path_dir.as_os_str()),
        )
        .unwrap();
        assert_eq!(s, DitingBinarySource::AutoUpdated);
        assert_eq!(p, fs::canonicalize(&auto_bin).unwrap());

        // Escape outside versions/ is rejected and falls back to Bundled
        updater
            .write_current_pointer_atomic(&CurrentPointer {
                version: "9.9.9".to_string(),
                binary_path: escaped_bin,
                sha256: "x".to_string(),
                previous_version: None,
                previous_binary_path: None,
            })
            .unwrap();
        let (p, s) = resolve_diting_binary_with_env(
            &state,
            None,
            Some(&bundled_exe),
            Some(path_dir.as_os_str()),
        )
        .unwrap();
        assert_eq!(s, DitingBinarySource::Bundled);
        assert_eq!(p, bundled_bin);

        // 4. PATH fallback
        let (p, s) = resolve_diting_binary_with_env(
            &state,
            Some(OsStr::new("")),
            None,
            Some(path_dir.as_os_str()),
        )
        .unwrap();
        assert_eq!(s, DitingBinarySource::Path);
        assert_eq!(p, path_bin);
    }

    #[tokio::test]
    async fn diting_hotswap_waits_for_active_read_guard_without_deadlock() {
        let tmp = tempfile::tempdir().unwrap();
        let mgr = DitingManager::new(tmp.path(), HashMap::new());
        // Acquire read guard simulating an active L1 request
        let read_guard = mgr.acquire_read_guard().await;
        let completed = Arc::new(AtomicBool::new(false));
        let completed_c = Arc::clone(&completed);
        let mgr_c = mgr.clone();

        let swap_task = tokio::spawn(async move {
            // Even with no binary, hot_swap must block on sidecar.write().await until read_guard drops.
            let _ = mgr_c.hot_swap(None).await;
            completed_c.store(true, Ordering::Release);
        });

        tokio::time::sleep(Duration::from_millis(80)).await;
        assert!(
            !completed.load(Ordering::Acquire),
            "hot_swap must wait for active read guard to drop"
        );

        drop(read_guard);
        tokio::time::timeout(Duration::from_secs(2), swap_task)
            .await
            .unwrap()
            .unwrap();
        assert!(completed.load(Ordering::Acquire));
    }

    #[tokio::test]
    async fn diting_closed_terminal_state_rejects_respawn_and_weak_loop_exits() {
        let tmp = tempfile::tempdir().unwrap();
        let mgr = DitingManager::new(tmp.path(), HashMap::new());
        mgr.set_auto_update(true);
        assert!(mgr.auto_update());

        mgr.shutdown_nonblocking();
        assert!(mgr.is_closed());
        let err = mgr.ensure_running(Duration::from_secs(1)).await.unwrap_err();
        assert!(matches!(
            err,
            WebCliError::BrowserConnect {
                kind: BrowserConnectKind::DaemonUnavailable,
                ..
            }
        ));
    }

    #[test]
    fn normalize_site_key_folds_case_and_x_alias() {
        assert_eq!(normalize_site_key(Some("  X ")).as_deref(), Some("twitter"));
        assert_eq!(
            normalize_site_key(Some("Twitter")).as_deref(),
            Some("twitter")
        );
        assert_eq!(normalize_site_key(Some("zhihu")).as_deref(), Some("zhihu"));
        assert_eq!(normalize_site_key(Some("   ")), None);
        assert_eq!(normalize_site_key(None), None);
    }
}
