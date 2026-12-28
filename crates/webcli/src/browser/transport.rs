use crate::browser::bridge::EmbeddedBridge;
use crate::browser::cdp::DirectCdpTransport;
use crate::browser::cookies::{CanonicalCookie, Channel2Importer, CookieStore};
use crate::browser::diting::{DitingManager, L1CdpBridge};
use crate::browser::protocol::{
    generate_cmd_id, is_daemon_version_compatible, is_pre_dispatch_error, now_epoch_ms,
    supports_command_journal, DaemonCommand, DaemonResult, DaemonStatus,
    COMMAND_RESULT_UNKNOWN_CODE, COMMAND_RESULT_UNKNOWN_HINT, DAEMON_HOST,
    MIN_COMPATIBLE_DAEMON_VERSION,
};
use crate::browser::slots::SiteSlotScheduler;
use crate::config::{
    BridgeCommandRequest, BridgeCommandResponse, BridgeMode, BridgeStatus, BrowserCommandBridge,
    BrowserProfileInfo, FsPolicy, ProfileSelection, WebCliConfig, WindowMode,
};
use crate::error::{is_unknown_outcome_code, BrowserConnectKind, WebCliError};
use serde_json::{Map, Value};
use std::future::Future;
use std::io::ErrorKind;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use tracing::{info, warn};

/// Maximum transport attempts for a single logical command (preserving `cmd.id`).
const TRANSPORT_MAX_ATTEMPTS: usize = 4;

/// Cooldown after external `POST /shutdown` during which `AdaptiveTransport`
/// will NOT rebind the embedded port (preventing port ping-pong with replacement daemon).
const REBIND_COOLDOWN: Duration = Duration::from_secs(10);

/// Margin added to HTTP client timeout past the daemon's own command deadline.
const HTTP_TIMEOUT_MARGIN_MS: u64 = 10_000;

/// Headroom past an extension-side operation's own timer (e.g. `wait-download`).
const EXTENSION_OP_TIMEOUT_MARGIN_MS: u64 = 15_000;

/// Short probe timeout for external `/status` checks.
const STATUS_PROBE_TIMEOUT: Duration = Duration::from_millis(1_500);

#[derive(Debug, Clone)]
struct ReadyInfo {
    context_id: Option<String>,
    executor_journaled: bool,
}

fn same_pinned_context(pinned: &Option<String>, current: &Option<String>) -> bool {
    match (pinned, current) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    }
}

#[derive(Clone)]
enum ActiveTransport {
    Uninit,
    Embedded(Arc<EmbeddedBridge>),
    ExternalClient {
        rebind_blocked_until: Option<Instant>,
    },
    DirectCdp(Arc<DirectCdpTransport>),
}

enum RoundtripOutcome {
    Result(DaemonResult),
    TransportError {
        is_pre_connect: bool,
        is_timeout: bool,
        message: String,
    },
}

struct TransportInner {
    config: Arc<WebCliConfig>,
    profile_override: RwLock<Option<ProfileSelection>>,
    http: reqwest::Client,
    site_slots: Arc<SiteSlotScheduler>,
    diting: Arc<DitingManager>,
    cookie_importer: Arc<Channel2Importer>,
    mode: Mutex<ActiveTransport>,
    init_lock: tokio::sync::Mutex<()>,
}

/// Adaptive browser transport managing the 2-tier L1 `diting` ↔ L2 `Embedded/ExternalClient`
/// state machine (plus optional `DirectCdp`), 4-attempt idempotent retry loop, `FsPolicy`
/// enforcement, and separate `connect_timeout` vs `command_timeout` budgets.
#[derive(Clone)]
pub struct AdaptiveTransport {
    inner: Arc<TransportInner>,
}

impl AdaptiveTransport {
    pub fn new(config: Arc<WebCliConfig>) -> Self {
        let http = reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("failed to build reqwest client for loopback bridge");
        let initial_profile = config.profile.clone();
        let diting = Arc::new(DitingManager::new(
            &config.state_dir,
            config.env_overrides.clone(),
        ));
        let cookie_importer = Arc::new(Channel2Importer::new(&config.state_dir));
        Self {
            inner: Arc::new(TransportInner {
                config,
                profile_override: RwLock::new(initial_profile),
                http,
                site_slots: SiteSlotScheduler::with_default_ttl(),
                diting,
                cookie_importer,
                mode: Mutex::new(ActiveTransport::Uninit),
                init_lock: tokio::sync::Mutex::new(()),
            }),
        }
    }

    pub fn site_slots(&self) -> &Arc<SiteSlotScheduler> {
        &self.inner.site_slots
    }

    pub fn diting_manager(&self) -> &Arc<DitingManager> {
        &self.inner.diting
    }

    pub fn cookie_importer(&self) -> &Arc<Channel2Importer> {
        &self.inner.cookie_importer
    }

    pub fn l1_bridge_for_cdp(&self, cdp: Arc<DirectCdpTransport>) -> Arc<dyn BrowserCommandBridge> {
        Arc::new(L1CdpBridge::new(cdp))
    }

    pub fn l2_bridge(&self) -> Arc<dyn BrowserCommandBridge> {
        Arc::new(self.clone())
    }

    pub async fn ensure_l1_ready(&self, budget: Duration) -> Result<(), WebCliError> {
        let capped = budget.min(Duration::from_secs(10));
        self.inner.diting.ensure_running(capped).await
    }

    pub async fn ensure_l1_ready_for_site(
        &self,
        site: Option<&str>,
        budget: Duration,
    ) -> Result<(), WebCliError> {
        let capped = budget.min(Duration::from_secs(10));
        self.inner
            .diting
            .ensure_running_for_site(site, capped)
            .await
    }

    pub async fn restart_l1(&self, reason: &str, budget: Duration) -> Result<(), WebCliError> {
        let capped = budget.min(Duration::from_secs(10));
        self.inner.diting.restart(reason, capped).await
    }

    pub async fn ensure_l2_ready(
        &self,
        profile: Option<&ProfileSelection>,
        budget: Duration,
    ) -> Result<(), WebCliError> {
        let capped = budget.min(Duration::from_secs(3));
        let (req_ctx, pref_ctx) = match profile {
            Some(ProfileSelection::Required(c)) => (Some(c.clone()), None),
            Some(ProfileSelection::Preferred(c)) => (None, Some(c.clone())),
            None => self.inner.profile_route_params(None, None),
        };
        self.inner
            .wait_for_ready(req_ctx.as_deref(), pref_ctx.as_deref(), capped)
            .await
            .map(|_| ())
    }

    pub async fn is_extension_connected_fast(&self) -> bool {
        self.is_extension_connected_fast_for_profile(None).await
    }

    pub async fn is_extension_connected_fast_for_profile(
        &self,
        profile: Option<&ProfileSelection>,
    ) -> bool {
        let (req_ctx, pref_ctx) = match profile {
            Some(ProfileSelection::Required(c)) => (Some(c.clone()), None),
            Some(ProfileSelection::Preferred(c)) => (None, Some(c.clone())),
            None => self.inner.profile_route_params(None, None),
        };
        let active = {
            let guard = self.inner.mode.lock().unwrap();
            guard.clone()
        };
        match active {
            ActiveTransport::Embedded(bridge) if !bridge.is_shut_down() => {
                bridge
                    .status(req_ctx.as_deref(), pref_ctx.as_deref())
                    .extension_connected
            }
            _ => self
                .inner
                .fetch_external_status(
                    req_ctx.as_deref(),
                    pref_ctx.as_deref(),
                    Duration::from_millis(500),
                )
                .await
                .ok()
                .flatten()
                .is_some_and(|st| {
                    is_daemon_version_compatible(st.daemon_version.as_deref())
                        && st.extension_connected
                }),
        }
    }

    /// Channel 1: fetch cookies for explicit target domains from connected L2 `19825` extension.
    pub async fn fetch_extension_cookies(
        &self,
        domains: &[String],
        timeout: Duration,
    ) -> Result<Vec<CanonicalCookie>, WebCliError> {
        self.fetch_extension_cookies_for_profile(None, domains, timeout)
            .await
    }

    pub async fn fetch_extension_cookies_for_profile(
        &self,
        profile: Option<&ProfileSelection>,
        domains: &[String],
        timeout: Duration,
    ) -> Result<Vec<CanonicalCookie>, WebCliError> {
        if domains.is_empty() {
            return Ok(Vec::new());
        }
        let mut collected = Vec::new();
        for domain in domains {
            let mut payload = serde_json::json!({ "domain": domain });
            if let Some(obj) = payload.as_object_mut() {
                match profile {
                    Some(ProfileSelection::Required(c)) => {
                        obj.insert("contextId".to_string(), Value::String(c.clone()));
                    }
                    Some(ProfileSelection::Preferred(c)) => {
                        obj.insert("preferredContextId".to_string(), Value::String(c.clone()));
                    }
                    None => {}
                }
            }
            let resp = self
                .send_command(BridgeCommandRequest {
                    action: "cookies".to_string(),
                    payload,
                    timeout_ms: Some(timeout.as_millis() as u64),
                })
                .await?;
            collected.extend(CookieStore::from_extension_cookies(&resp.data));
        }
        Ok(collected)
    }

    pub fn profile(&self) -> Option<ProfileSelection> {
        self.inner.profile_override.read().unwrap().clone()
    }

    pub fn set_profile(&self, profile: Option<ProfileSelection>) {
        *self.inner.profile_override.write().unwrap() = profile;
    }

    /// Spawn a non-blocking startup probe/bind in `DitingWithExtensionFallback`, `Auto`, or `EmbeddedOnly` mode.
    pub fn prewarm(&self) {
        match self.inner.config.bridge_mode {
            BridgeMode::DitingWithExtensionFallback => {
                if let Ok(handle) = tokio::runtime::Handle::try_current() {
                    let inner = Arc::clone(&self.inner);
                    handle.spawn(async move {
                        let _ = inner.ensure_transport().await;
                    });
                    let diting = Arc::clone(&self.inner.diting);
                    handle.spawn(async move {
                        let _ = diting.ensure_running(Duration::from_secs(10)).await;
                    });
                }
            }
            BridgeMode::Auto | BridgeMode::EmbeddedOnly => {
                if let Ok(handle) = tokio::runtime::Handle::try_current() {
                    let inner = Arc::clone(&self.inner);
                    handle.spawn(async move {
                        let _ = inner.ensure_transport().await;
                    });
                }
            }
            BridgeMode::ExternalOnly | BridgeMode::DirectCdp(_) => {}
        }
    }

    /// Returns true if this transport is currently in its 10s post-shutdown rebind cooldown.
    pub fn is_in_rebind_cooldown(&self) -> bool {
        let mode = self.inner.mode.lock().unwrap();
        matches!(
            &*mode,
            ActiveTransport::ExternalClient {
                rebind_blocked_until: Some(until)
            } if Instant::now() < *until
        )
    }

    pub async fn bridge_status(&self) -> Result<BridgeStatus, WebCliError> {
        let port = self.inner.config.bridge_port;
        match &self.inner.config.bridge_mode {
            BridgeMode::DirectCdp(endpoint) => {
                let connected = matches!(
                    &*self.inner.mode.lock().unwrap(),
                    ActiveTransport::DirectCdp(_)
                );
                Ok(BridgeStatus {
                    mode: format!("direct-cdp:{endpoint}"),
                    connected,
                    port,
                    ..Default::default()
                })
            }
            BridgeMode::DitingWithExtensionFallback => {
                let (diting_running, diting_version, diting_source) =
                    self.inner.diting.status();
                let (req_ctx, pref_ctx) = self.inner.profile_route_params(None, None);
                // Non-fatal L2 probe: any L2 error (e.g. incompatible daemon on 19825)
                // degrades strictly to extension_connected = false so healthy L1 stays connected.
                let l2_status = match self.inner.ensure_transport().await {
                    Ok(ActiveTransport::Embedded(bridge)) => {
                        let st = bridge.status(req_ctx.as_deref(), pref_ctx.as_deref());
                        Some(daemon_status_to_bridge_status("embedded", st))
                    }
                    Ok(ActiveTransport::ExternalClient { .. }) => self
                        .inner
                        .fetch_external_status(
                            req_ctx.as_deref(),
                            pref_ctx.as_deref(),
                            STATUS_PROBE_TIMEOUT,
                        )
                        .await
                        .ok()
                        .flatten()
                        .filter(|st| is_daemon_version_compatible(st.daemon_version.as_deref()))
                        .map(|st| daemon_status_to_bridge_status("external", st)),
                    _ => None,
                };
                let (extension_connected, extension_version, daemon_version, profiles, active_leases, l2_mode) =
                    match l2_status {
                        Some(st) => (
                            st.extension_connected,
                            st.extension_version,
                            st.daemon_version,
                            st.profiles,
                            st.active_leases,
                            st.mode,
                        ),
                        None => (false, None, None, Vec::new(), 0, "disconnected".to_string()),
                    };
                let mode = if diting_running && extension_connected {
                    "diting+extension".to_string()
                } else if diting_running {
                    "diting".to_string()
                } else if extension_connected {
                    l2_mode
                } else {
                    "disconnected".to_string()
                };
                Ok(BridgeStatus {
                    mode,
                    connected: diting_running || extension_connected,
                    daemon_version,
                    port,
                    profiles,
                    active_leases,
                    diting_running,
                    diting_version,
                    diting_source,
                    extension_connected,
                    extension_version,
                })
            }
            _ => {
                let active = self.inner.ensure_transport().await?;
                let (req_ctx, pref_ctx) = self.inner.profile_route_params(None, None);
                match active {
                    ActiveTransport::Embedded(bridge) => {
                        let st = bridge.status(req_ctx.as_deref(), pref_ctx.as_deref());
                        Ok(daemon_status_to_bridge_status("embedded", st))
                    }
                    ActiveTransport::ExternalClient { .. } => {
                        match self
                            .inner
                            .fetch_external_status(
                                req_ctx.as_deref(),
                                pref_ctx.as_deref(),
                                STATUS_PROBE_TIMEOUT,
                            )
                            .await?
                        {
                            Some(st) => Ok(daemon_status_to_bridge_status("external", st)),
                            None => Ok(BridgeStatus {
                                mode: "external".to_string(),
                                port,
                                ..Default::default()
                            }),
                        }
                    }
                    ActiveTransport::DirectCdp(_) | ActiveTransport::Uninit => Ok(BridgeStatus {
                        mode: "uninit".to_string(),
                        port,
                        ..Default::default()
                    }),
                }
            }
        }
    }

    pub async fn profiles(&self) -> Result<Vec<BrowserProfileInfo>, WebCliError> {
        let st = self.bridge_status().await?;
        Ok(st.profiles)
    }

    /// Wait for the active transport & browser profile to become ready under `budget`
    /// (`connect_timeout`), separately from per-command execution timeout.
    pub async fn ensure_ready(
        &self,
        profile: Option<&ProfileSelection>,
        budget: Duration,
    ) -> Result<(), WebCliError> {
        let (req_ctx, pref_ctx) = match profile {
            Some(ProfileSelection::Required(c)) => (Some(c.clone()), None),
            Some(ProfileSelection::Preferred(c)) => (None, Some(c.clone())),
            None => self.inner.profile_route_params(None, None),
        };
        self.inner
            .wait_for_ready(req_ctx.as_deref(), pref_ctx.as_deref(), budget)
            .await
            .map(|_| ())
    }

    /// Graceful async shutdown of L1 `diting` sidecar and any embedded bridge or direct CDP connection.
    pub async fn shutdown(&self) -> Result<(), WebCliError> {
        self.inner.diting.shutdown().await;
        self.shutdown_nonblocking();
        tokio::time::sleep(Duration::from_millis(30)).await;
        Ok(())
    }

    /// Non-blocking shutdown safe to call inside `Drop` (even outside a Tokio runtime).
    pub fn shutdown_nonblocking(&self) {
        self.inner.diting.shutdown_nonblocking();
        let prev = {
            let mut guard = self.inner.mode.lock().unwrap();
            std::mem::replace(&mut *guard, ActiveTransport::Uninit)
        };
        match prev {
            ActiveTransport::Embedded(bridge) => bridge.shutdown_fast(),
            ActiveTransport::DirectCdp(cdp) => cdp.close_nonblocking(),
            ActiveTransport::ExternalClient { .. } | ActiveTransport::Uninit => {}
        }
    }
}

impl BrowserCommandBridge for AdaptiveTransport {
    fn send_command(
        &self,
        req: BridgeCommandRequest,
    ) -> Pin<Box<dyn Future<Output = Result<BridgeCommandResponse, WebCliError>> + Send>> {
        let inner = Arc::clone(&self.inner);
        Box::pin(async move { inner.send_command(req).await })
    }
}

impl TransportInner {
    fn base_url(&self) -> String {
        format!("http://{DAEMON_HOST}:{}", self.config.bridge_port)
    }

    fn profile_route_params(
        &self,
        cmd_ctx: Option<&str>,
        cmd_pref: Option<&str>,
    ) -> (Option<String>, Option<String>) {
        if cmd_ctx.is_some() || cmd_pref.is_some() {
            return (cmd_ctx.map(str::to_string), cmd_pref.map(str::to_string));
        }
        match self.profile_override.read().unwrap().as_ref() {
            Some(ProfileSelection::Required(c)) => (Some(c.clone()), None),
            Some(ProfileSelection::Preferred(c)) => (None, Some(c.clone())),
            None => (None, None),
        }
    }

    async fn fetch_external_status(
        &self,
        context_id: Option<&str>,
        preferred_context_id: Option<&str>,
        timeout: Duration,
    ) -> Result<Option<DaemonStatus>, WebCliError> {
        let mut url = format!("{}/status", self.base_url());
        let mut qs = Vec::new();
        if let Some(c) = context_id {
            qs.push(format!("contextId={}", urlencoding_simple(c)));
        }
        if let Some(p) = preferred_context_id {
            qs.push(format!("preferredContextId={}", urlencoding_simple(p)));
        }
        if !qs.is_empty() {
            url.push('?');
            url.push_str(&qs.join("&"));
        }

        let resp = match self
            .http
            .get(&url)
            .header("X-OpenCLI", "1")
            .timeout(timeout)
            .send()
            .await
        {
            Ok(r) => r,
            Err(_) => return Ok(None),
        };
        if !resp.status().is_success() {
            return Ok(None);
        }
        match resp.json::<DaemonStatus>().await {
            Ok(st) => Ok(Some(st)),
            Err(_) => Ok(None),
        }
    }

    fn verify_external_version(&self, status: &DaemonStatus) -> Result<(), WebCliError> {
        if is_daemon_version_compatible(status.daemon_version.as_deref()) {
            return Ok(());
        }
        let found = status.daemon_version.as_deref().unwrap_or("unknown");
        Err(WebCliError::BrowserConnect {
            kind: BrowserConnectKind::DaemonUnavailable,
            message: format!(
                "Incompatible external OpenCLI daemon version '{found}' on port {} (requires >= {MIN_COMPATIBLE_DAEMON_VERSION}).",
                self.config.bridge_port
            ),
            hint: Some(
                "Upgrade or stop the older OpenCLI daemon manually; webcli will not kill external processes."
                    .to_string(),
            ),
        })
    }

    async fn ensure_transport(self: &Arc<Self>) -> Result<ActiveTransport, WebCliError> {
        // Fast path without taking async init_lock
        {
            let guard = self.mode.lock().unwrap();
            match &*guard {
                ActiveTransport::Embedded(b) if !b.is_shut_down() => {
                    return Ok(ActiveTransport::Embedded(Arc::clone(b)));
                }
                ActiveTransport::DirectCdp(c) => {
                    return Ok(ActiveTransport::DirectCdp(Arc::clone(c)));
                }
                _ => {}
            }
        }

        let _init_guard = self.init_lock.lock().await;

        // Re-check under init_lock
        let current = self.mode.lock().unwrap().clone();
        match &self.config.bridge_mode {
            BridgeMode::DirectCdp(endpoint) => {
                if let ActiveTransport::DirectCdp(c) = current {
                    return Ok(ActiveTransport::DirectCdp(c));
                }
                let cdp = DirectCdpTransport::connect(endpoint, self.config.connect_timeout).await?;
                *self.mode.lock().unwrap() = ActiveTransport::DirectCdp(Arc::clone(&cdp));
                Ok(ActiveTransport::DirectCdp(cdp))
            }
            BridgeMode::ExternalOnly => {
                if let Some(st) = self
                    .fetch_external_status(None, None, STATUS_PROBE_TIMEOUT)
                    .await?
                {
                    self.verify_external_version(&st)?;
                }
                let next = ActiveTransport::ExternalClient {
                    rebind_blocked_until: None,
                };
                *self.mode.lock().unwrap() = next.clone();
                Ok(next)
            }
            BridgeMode::EmbeddedOnly => {
                if let ActiveTransport::Embedded(b) = current {
                    if !b.is_shut_down() {
                        return Ok(ActiveTransport::Embedded(b));
                    }
                }
                let bind_addr =
                    SocketAddr::from((Ipv4Addr::LOCALHOST, self.config.bridge_port));
                let bridge = EmbeddedBridge::start_with_slots(
                    bind_addr,
                    true,
                    Arc::clone(&self.site_slots),
                    None,
                )
                .await
                .map_err(|err| WebCliError::BrowserConnect {
                    kind: BrowserConnectKind::DaemonUnavailable,
                    message: format!("Failed to bind embedded bridge on {bind_addr}: {err}"),
                    hint: Some(
                        "Check whether another OpenCLI daemon is listening on this port, or use BridgeMode::Auto."
                            .to_string(),
                    ),
                })?;
                let arc = Arc::new(bridge);
                *self.mode.lock().unwrap() = ActiveTransport::Embedded(Arc::clone(&arc));
                Ok(ActiveTransport::Embedded(arc))
            }
            BridgeMode::Auto | BridgeMode::DitingWithExtensionFallback => {
                if let ActiveTransport::Embedded(b) = &current {
                    if !b.is_shut_down() {
                        return Ok(ActiveTransport::Embedded(Arc::clone(b)));
                    }
                }

                let existing_cooldown = match current {
                    ActiveTransport::ExternalClient {
                        rebind_blocked_until: Some(until),
                    } if Instant::now() < until => Some(until),
                    _ => None,
                };

                // 1. Probe external daemon first
                if let Some(st) = self
                    .fetch_external_status(None, None, STATUS_PROBE_TIMEOUT)
                    .await?
                {
                    self.verify_external_version(&st)?;
                    let next = ActiveTransport::ExternalClient {
                        rebind_blocked_until: existing_cooldown,
                    };
                    *self.mode.lock().unwrap() = next.clone();
                    return Ok(next);
                }

                // 2. Respect 10s rebind cooldown after external POST /shutdown
                if let Some(until) = existing_cooldown {
                    let next = ActiveTransport::ExternalClient {
                        rebind_blocked_until: Some(until),
                    };
                    *self.mode.lock().unwrap() = next.clone();
                    return Ok(next);
                }

                // 3. Small random jitter + re-probe to avoid startup bind races
                let jitter_ms = random_jitter_ms(10, 40);
                tokio::time::sleep(Duration::from_millis(jitter_ms)).await;
                if let Some(st) = self
                    .fetch_external_status(None, None, STATUS_PROBE_TIMEOUT)
                    .await?
                {
                    self.verify_external_version(&st)?;
                    let next = ActiveTransport::ExternalClient {
                        rebind_blocked_until: None,
                    };
                    *self.mode.lock().unwrap() = next.clone();
                    return Ok(next);
                }

                // 4. Bind EmbeddedBridge (IPv4 first, best-effort IPv6)
                let bind_addr =
                    SocketAddr::from((Ipv4Addr::LOCALHOST, self.config.bridge_port));
                let weak_inner = Arc::downgrade(self);
                let shutdown_cb: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
                    if let Some(strong) = weak_inner.upgrade() {
                        let mut guard = strong.mode.lock().unwrap();
                        info!(
                            "[transport] EmbeddedBridge shut down externally; switching to ExternalClient with {}s rebind cooldown",
                            REBIND_COOLDOWN.as_secs()
                        );
                        *guard = ActiveTransport::ExternalClient {
                            rebind_blocked_until: Some(Instant::now() + REBIND_COOLDOWN),
                        };
                    }
                });

                match EmbeddedBridge::start_with_slots(
                    bind_addr,
                    true,
                    Arc::clone(&self.site_slots),
                    Some(shutdown_cb),
                )
                .await
                {
                    Ok(bridge) => {
                        let arc = Arc::new(bridge);
                        *self.mode.lock().unwrap() = ActiveTransport::Embedded(Arc::clone(&arc));
                        Ok(ActiveTransport::Embedded(arc))
                    }
                    Err(err) if err.kind() == ErrorKind::AddrInUse => {
                        warn!(
                            "[transport] Port {} already in use during Auto bind; falling back to ExternalClient",
                            self.config.bridge_port
                        );
                        if let Some(st) = self
                            .fetch_external_status(None, None, STATUS_PROBE_TIMEOUT)
                            .await?
                        {
                            self.verify_external_version(&st)?;
                        }
                        let next = ActiveTransport::ExternalClient {
                            rebind_blocked_until: None,
                        };
                        *self.mode.lock().unwrap() = next.clone();
                        Ok(next)
                    }
                    Err(err) => Err(WebCliError::BrowserConnect {
                        kind: BrowserConnectKind::DaemonUnavailable,
                        message: format!("Failed to bind bridge on {bind_addr}: {err}"),
                        hint: None,
                    }),
                }
            }
        }
    }

    /// Wait until the browser bridge has a connected, routable Chrome Extension profile
    /// within `budget`. Returns the resolved `context_id` and whether extension journals commands.
    async fn wait_for_ready(
        self: &Arc<Self>,
        context_id: Option<&str>,
        preferred_context_id: Option<&str>,
        budget: Duration,
    ) -> Result<ReadyInfo, WebCliError> {
        let deadline = Instant::now() + budget;

        loop {
            let active = self.ensure_transport().await?;
            match active {
                ActiveTransport::DirectCdp(_) => {
                    return Ok(ReadyInfo {
                        context_id: None,
                        executor_journaled: false,
                    });
                }
                ActiveTransport::Embedded(bridge) => {
                    let st = bridge.status(context_id, preferred_context_id);
                    if st.extension_connected {
                        return Ok(ReadyInfo {
                            context_id: st.context_id,
                            executor_journaled: supports_command_journal(
                                st.extension_version.as_deref(),
                                st.extension_compat_range.as_deref(),
                            ),
                        });
                    }
                    if st.profile_required {
                        return Err(WebCliError::BrowserConnect {
                            kind: BrowserConnectKind::ProfileRequired,
                            message: "Multiple Browser Bridge profiles are connected; choose one with profile selection.".to_string(),
                            hint: Some("Call set_profile(Some(ProfileSelection::Required(...))) or configure WebCliBuilder::profile.".to_string()),
                        });
                    }
                    let (last_kind, last_msg) = if st.profile_disconnected {
                        (
                            BrowserConnectKind::ProfileDisconnected,
                            format!(
                                "Browser profile \"{}\" is not connected.",
                                context_id.unwrap_or("default")
                            ),
                        )
                    } else {
                        (
                            BrowserConnectKind::ExtensionNotConnected,
                            "Extension not connected. Please open Chrome with the OpenCLI Browser Bridge extension enabled.".to_string(),
                        )
                    };

                    let now = Instant::now();
                    if now >= deadline {
                        return Err(WebCliError::BrowserConnect {
                            kind: last_kind,
                            message: last_msg,
                            hint: None,
                        });
                    }
                    let wait = (deadline - now).min(Duration::from_millis(50));
                    let notified = bridge.profile_notify().notified();
                    tokio::select! {
                        _ = notified => {}
                        _ = tokio::time::sleep(wait) => {}
                    }
                }
                ActiveTransport::ExternalClient { .. } | ActiveTransport::Uninit => {
                    let now = Instant::now();
                    let probe_timeout = (deadline.saturating_duration_since(now))
                        .min(STATUS_PROBE_TIMEOUT)
                        .max(Duration::from_millis(100));
                    let (last_kind, last_msg) = match self
                        .fetch_external_status(context_id, preferred_context_id, probe_timeout)
                        .await?
                    {
                        Some(st) => {
                            self.verify_external_version(&st)?;
                            if st.extension_connected {
                                return Ok(ReadyInfo {
                                    context_id: st.context_id,
                                    executor_journaled: supports_command_journal(
                                        st.extension_version.as_deref(),
                                        st.extension_compat_range.as_deref(),
                                    ),
                                });
                            }
                            if st.profile_required {
                                return Err(WebCliError::BrowserConnect {
                                    kind: BrowserConnectKind::ProfileRequired,
                                    message: "Multiple Browser Bridge profiles are connected; choose one with profile selection.".to_string(),
                                    hint: None,
                                });
                            }
                            if st.profile_disconnected {
                                (
                                    BrowserConnectKind::ProfileDisconnected,
                                    format!(
                                        "Browser profile \"{}\" is not connected.",
                                        context_id.unwrap_or("default")
                                    ),
                                )
                            } else {
                                (
                                    BrowserConnectKind::ExtensionNotConnected,
                                    "Extension not connected.".to_string(),
                                )
                            }
                        }
                        None => (
                            BrowserConnectKind::DaemonUnavailable,
                            format!(
                                "Browser bridge daemon is not reachable on {}:{}.",
                                DAEMON_HOST, self.config.bridge_port
                            ),
                        ),
                    };

                    let now2 = Instant::now();
                    if now2 >= deadline {
                        return Err(WebCliError::BrowserConnect {
                            kind: last_kind,
                            message: last_msg,
                            hint: None,
                        });
                    }
                    let sleep_for = (deadline - now2).min(Duration::from_millis(50));
                    tokio::time::sleep(sleep_for).await;
                }
            }
        }
    }

    /// Single transport roundtrip beneath the outer 4-attempt retry loop:
    /// in-process `EmbeddedBridge::dispatch_local` OR HTTP `POST /command` OR `DirectCdpTransport`.
    async fn roundtrip(
        self: &Arc<Self>,
        cmd: &DaemonCommand,
        remaining_ms: u64,
    ) -> Result<RoundtripOutcome, WebCliError> {
        let active = self.ensure_transport().await?;
        match active {
            ActiveTransport::Embedded(bridge) => {
                let res = bridge.dispatch_local(cmd.clone()).await;
                Ok(RoundtripOutcome::Result(res))
            }
            ActiveTransport::DirectCdp(cdp) => {
                let res = cdp
                    .dispatch(cmd, Duration::from_millis(remaining_ms.max(1000)))
                    .await?;
                Ok(RoundtripOutcome::Result(res))
            }
            ActiveTransport::ExternalClient { .. } | ActiveTransport::Uninit => {
                let url = format!("{}/command", self.base_url());
                let http_timeout = Duration::from_millis(remaining_ms.saturating_add(HTTP_TIMEOUT_MARGIN_MS));
                let send_res = self
                    .http
                    .post(&url)
                    .header("X-OpenCLI", "1")
                    .timeout(http_timeout)
                    .json(cmd)
                    .send()
                    .await;

                match send_res {
                    Ok(resp) => match resp.json::<DaemonResult>().await {
                        Ok(result) => Ok(RoundtripOutcome::Result(result)),
                        Err(err) => Ok(RoundtripOutcome::TransportError {
                            is_pre_connect: false,
                            is_timeout: err.is_timeout(),
                            message: format!("Failed to decode bridge response: {err}"),
                        }),
                    },
                    Err(err) => Ok(RoundtripOutcome::TransportError {
                        is_pre_connect: err.is_connect(),
                        is_timeout: err.is_timeout(),
                        message: format!("HTTP transport error: {err}"),
                    }),
                }
            }
        }
    }

    async fn send_command(
        self: &Arc<Self>,
        req: BridgeCommandRequest,
    ) -> Result<BridgeCommandResponse, WebCliError> {
        // Build initial DaemonCommand from BridgeCommandRequest
        let mut cmd = build_daemon_command(&req, generate_cmd_id())?;

        // 1. Enforce FsPolicy BEFORE any browser connection or dispatch
        check_fs_policy_for_command(&self.config, &cmd)?;

        // Apply profile routing & default window mode
        let (context_id, preferred_context_id) = self.profile_route_params(
            cmd.context_id.as_deref(),
            cmd.preferred_context_id.as_deref(),
        );
        cmd.context_id = context_id.clone();
        cmd.preferred_context_id = preferred_context_id.clone();
        if cmd.window_mode.is_none() {
            cmd.window_mode = Some(match self.config.window_mode {
                WindowMode::Background => "background".to_string(),
                WindowMode::Foreground => "foreground".to_string(),
            });
        }

        // Fast-path fire-and-forget lease-release
        if cmd.action == "lease-release" {
            let _ = self.roundtrip(&cmd, 2_000).await;
            return Ok(BridgeCommandResponse {
                data: Value::Null,
                page: None,
            });
        }

        // 2. Separate connect_timeout: wait for bridge + extension readiness BEFORE starting command_timeout
        let ready_budget = if self.config.bridge_mode == BridgeMode::DitingWithExtensionFallback {
            self.config.connect_timeout.min(Duration::from_secs(3))
        } else {
            self.config.connect_timeout
        };
        let initial_ready = self
            .wait_for_ready(
                context_id.as_deref(),
                preferred_context_id.as_deref(),
                ready_budget,
            )
            .await?;
        let mut pinned_context_id = initial_ready.context_id;
        if let Some(ref pinned) = pinned_context_id {
            cmd.context_id = Some(pinned.clone());
            cmd.preferred_context_id = None;
        }

        // 3. Start command_timeout AFTER bridge is ready (preserving per-command timeout & op headroom)
        let base_ms = req
            .timeout_ms
            .or_else(|| {
                cmd.timeout
                    .filter(|&s| s > 0)
                    .map(|s| s.saturating_mul(1_000))
            })
            .unwrap_or_else(|| self.config.command_timeout.as_millis() as u64);
        let command_timeout_ms = match cmd.timeout_ms.filter(|&ms| ms > 0) {
            Some(op_ms) if cmd.action == "slot-acquire" => req.timeout_ms.unwrap_or(op_ms),
            Some(op_ms) => base_ms.max(op_ms.saturating_add(EXTENSION_OP_TIMEOUT_MARGIN_MS)),
            None => base_ms,
        }
        .max(100);
        let timeout_secs = command_timeout_ms.div_ceil(1000).max(1);
        let deadline_at = now_epoch_ms().saturating_add(command_timeout_ms);
        cmd.timeout = Some(timeout_secs);
        cmd.deadline_at = Some(deadline_at);

        let mut ensure_used = false;
        let mut semantic_retry_used = false;

        // 4. Outer 4-attempt retry loop preserving exact `cmd.id` across transport failover
        for attempt in 1..=TRANSPORT_MAX_ATTEMPTS {
            let now = now_epoch_ms();
            if attempt > 1 && now >= deadline_at {
                return Err(WebCliError::UnknownOutcome {
                    code: COMMAND_RESULT_UNKNOWN_CODE.to_string(),
                    message: "Browser command deadline exhausted across transport retries."
                        .to_string(),
                });
            }
            let remaining_ms = deadline_at.saturating_sub(now).max(1_000);

            match self.roundtrip(&cmd, remaining_ms).await? {
                RoundtripOutcome::Result(res) => {
                    if res.ok {
                        return Ok(BridgeCommandResponse {
                            data: res.data.unwrap_or(Value::Null),
                            page: res.page,
                        });
                    }

                    let code = res.error_code.as_deref();
                    let msg = res
                        .error
                        .clone()
                        .unwrap_or_else(|| "Daemon command failed".to_string());

                    // Terminal busy errors (never retried)
                    if matches!(
                        code,
                        Some("session_busy" | "slot_wait_timeout" | "slot_conflict")
                    ) {
                        return Err(WebCliError::SessionBusy {
                            session: cmd
                                .session
                                .clone()
                                .or_else(|| cmd.site.clone())
                                .unwrap_or_else(|| "default".to_string()),
                            holder_command: None,
                            hint: Some(match res.error_hint {
                                Some(h) => format!("{msg} {h}"),
                                None => msg,
                            }),
                        });
                    }

                    // Unknown outcome errors (never retried)
                    if let Some(c) = code {
                        if is_unknown_outcome_code(c) {
                            return Err(WebCliError::UnknownOutcome {
                                code: c.to_string(),
                                message: msg,
                            });
                        }
                    }

                    // Pre-dispatch bridge/profile errors: safe to resend same cmd.id on any extension
                    if is_pre_dispatch_error(code) && !ensure_used {
                        ensure_used = true;
                        let wait_budget = self
                            .config
                            .connect_timeout
                            .min(Duration::from_millis(remaining_ms));
                        let ready = self
                            .wait_for_ready(
                                context_id.as_deref(),
                                preferred_context_id.as_deref(),
                                wait_budget,
                            )
                            .await?;
                        pinned_context_id = ready.context_id;
                        if let Some(ref pinned) = pinned_context_id {
                            cmd.context_id = Some(pinned.clone());
                            cmd.preferred_context_id = None;
                        }
                        continue;
                    }

                    // Mid-command daemon shutdown: resend same cmd.id ONLY if same pinned profile AND journaled
                    if code == Some("daemon_shutting_down") && !ensure_used {
                        ensure_used = true;
                        let wait_budget = self
                            .config
                            .connect_timeout
                            .min(Duration::from_millis(remaining_ms));
                        match self
                            .wait_for_ready(
                                context_id.as_deref(),
                                preferred_context_id.as_deref(),
                                wait_budget,
                            )
                            .await
                        {
                            Ok(ready)
                                if ready.executor_journaled
                                    && same_pinned_context(
                                        &pinned_context_id,
                                        &ready.context_id,
                                    ) =>
                            {
                                continue;
                            }
                            _ => {
                                return Err(WebCliError::UnknownOutcome {
                                    code: COMMAND_RESULT_UNKNOWN_CODE.to_string(),
                                    message: "Daemon shut down mid-command and the original journaled Chrome profile could not be verified; the command may have already been applied."
                                        .to_string(),
                                });
                            }
                        }
                    }

                    // Semantic retry (ONE new logical attempt with a NEW cmd.id)
                    if matches!(code, Some("attach_failed" | "tab_gone")) && !semantic_retry_used {
                        semantic_retry_used = true;
                        cmd.id = generate_cmd_id();
                        let delay = Duration::from_millis(1_500).min(Duration::from_millis(remaining_ms));
                        tokio::time::sleep(delay).await;
                        continue;
                    }

                    return Err(map_daemon_error(code, msg, res.error_hint));
                }
                RoundtripOutcome::TransportError {
                    is_pre_connect,
                    is_timeout,
                    message,
                } => {
                    if is_timeout {
                        return Err(WebCliError::Timeout {
                            label: format!("browser {}", cmd.action),
                            seconds: timeout_secs,
                            outcome_unknown: true,
                        });
                    }

                    let wait_budget = self
                        .config
                        .connect_timeout
                        .min(Duration::from_millis(remaining_ms));

                    if is_pre_connect {
                        let ready = self
                            .wait_for_ready(
                                context_id.as_deref(),
                                preferred_context_id.as_deref(),
                                wait_budget,
                            )
                            .await?;
                        pinned_context_id = ready.context_id;
                        if let Some(ref pinned) = pinned_context_id {
                            cmd.context_id = Some(pinned.clone());
                            cmd.preferred_context_id = None;
                        }
                        continue;
                    }

                    match self
                        .wait_for_ready(
                            context_id.as_deref(),
                            preferred_context_id.as_deref(),
                            wait_budget,
                        )
                        .await
                    {
                        Ok(ready)
                            if ready.executor_journaled
                                && same_pinned_context(&pinned_context_id, &ready.context_id) =>
                        {
                            continue;
                        }
                        _ => {
                            return Err(WebCliError::UnknownOutcome {
                                code: COMMAND_RESULT_UNKNOWN_CODE.to_string(),
                                message: format!(
                                    "Connection to the daemon was lost mid-command ({message}); it may have already been applied. {COMMAND_RESULT_UNKNOWN_HINT}"
                                ),
                            });
                        }
                    }
                }
            }
        }

        Err(WebCliError::CommandExecution {
            code: "max_attempts_exhausted".to_string(),
            message: "Browser command transport retries exhausted.".to_string(),
            hint: None,
        })
    }
}

fn build_daemon_command(
    req: &BridgeCommandRequest,
    id: String,
) -> Result<DaemonCommand, WebCliError> {
    let mut map = match &req.payload {
        Value::Object(m) => m.clone(),
        Value::Null => Map::new(),
        other => {
            return Err(WebCliError::Argument(format!(
                "BridgeCommandRequest.payload must be a JSON object, got {other}"
            )));
        }
    };
    map.insert("id".to_string(), Value::String(id));
    map.insert("action".to_string(), Value::String(req.action.clone()));
    serde_json::from_value(Value::Object(map))
        .map_err(|err| WebCliError::Argument(format!("Invalid bridge command payload: {err}")))
}

/// Enforce `FsPolicy` on browser file-input actions (`set-file-input` and CDP `DOM.setFileInputFiles`)
/// before dispatching to the browser.
pub fn check_fs_policy_for_command(
    config: &WebCliConfig,
    cmd: &DaemonCommand,
) -> Result<(), WebCliError> {
    let (op, files): (&str, Vec<String>) = if cmd.action == "set-file-input" {
        ("set-file-input", cmd.files.clone().unwrap_or_default())
    } else if cmd.action == "cdp" && cmd.cdp_method.as_deref() == Some("DOM.setFileInputFiles") {
        let extracted = cmd
            .cdp_params
            .as_ref()
            .and_then(|p| p.get("files"))
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        ("cdp:DOM.setFileInputFiles", extracted)
    } else {
        return Ok(());
    };

    match &config.fs_policy {
        FsPolicy::NoDiskIo => {
            let path_display = files
                .first()
                .cloned()
                .unwrap_or_else(|| "<file-input>".to_string());
            Err(WebCliError::DiskAccessDenied {
                path: path_display,
                op: op.to_string(),
            })
        }
        FsPolicy::Sandbox {
            root,
            read_allowlist,
        } => {
            let forbidden_upstream = normalize_path(&config.upstream_cache_dir);
            let forbidden_ext = config.external_adapters_dir.as_deref().map(normalize_path);
            let allowed_roots: Vec<PathBuf> = std::iter::once(normalize_path(root))
                .chain(read_allowlist.iter().map(|p| normalize_path(p)))
                .collect();

            for file in &files {
                let norm = normalize_path(Path::new(file));
                if norm.starts_with(&forbidden_upstream) {
                    return Err(WebCliError::DiskAccessDenied {
                        path: file.clone(),
                        op: op.to_string(),
                    });
                }
                if let Some(ref ext) = forbidden_ext {
                    if norm.starts_with(ext) {
                        return Err(WebCliError::DiskAccessDenied {
                            path: file.clone(),
                            op: op.to_string(),
                        });
                    }
                }
                if !allowed_roots.iter().any(|allowed| norm.starts_with(allowed)) {
                    return Err(WebCliError::DiskAccessDenied {
                        path: file.clone(),
                        op: op.to_string(),
                    });
                }
            }
            Ok(())
        }
        FsPolicy::Unrestricted => Ok(()),
    }
}

fn normalize_path(path: &Path) -> PathBuf {
    crate::js::node_fs::best_effort_canonical(path)
}

fn map_daemon_error(code: Option<&str>, message: String, hint: Option<String>) -> WebCliError {
    match code {
        Some("profile_required") => WebCliError::BrowserConnect {
            kind: BrowserConnectKind::ProfileRequired,
            message,
            hint,
        },
        Some("profile_disconnected") => WebCliError::BrowserConnect {
            kind: BrowserConnectKind::ProfileDisconnected,
            message,
            hint,
        },
        Some("extension_not_connected") => WebCliError::BrowserConnect {
            kind: BrowserConnectKind::ExtensionNotConnected,
            message,
            hint,
        },
        Some(other) => WebCliError::CommandExecution {
            code: other.to_string(),
            message,
            hint,
        },
        None => WebCliError::CommandExecution {
            code: "command_failed".to_string(),
            message,
            hint,
        },
    }
}

fn daemon_status_to_bridge_status(mode: &str, st: DaemonStatus) -> BridgeStatus {
    let default_ctx = st.context_id.as_deref();
    let profiles = st
        .profiles
        .into_iter()
        .map(|p| {
            let is_default = default_ctx == Some(p.context_id.as_str());
            BrowserProfileInfo {
                context_id: p.context_id,
                browser_name: None,
                extension_version: p.extension_version,
                connected_at_ms: p.last_seen_at,
                active_tabs: None,
                is_default,
            }
        })
        .collect();
    BridgeStatus {
        mode: mode.to_string(),
        connected: st.extension_connected,
        daemon_version: st.daemon_version,
        port: st.port,
        profiles,
        active_leases: st.session_leases.len(),
        extension_connected: st.extension_connected,
        extension_version: st.extension_version,
        ..Default::default()
    }
}

fn random_jitter_ms(min: u64, max: u64) -> u64 {
    let mut buf = [0u8; 8];
    let _ = getrandom::fill(&mut buf);
    let span = max.saturating_sub(min).saturating_add(1);
    min + (u64::from_le_bytes(buf) % span)
}

fn urlencoding_simple(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for byte in s.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::WebCliBuilder;
    use serde_json::json;

    #[test]
    fn fs_policy_blocks_file_inputs_under_no_disk_io_and_sandbox() {
        let cfg = WebCliBuilder::new().fs_policy(FsPolicy::NoDiskIo).into_config();
        let cmd1 = DaemonCommand {
            id: "cmd_w1".to_string(),
            action: "set-file-input".to_string(),
            files: Some(vec!["/etc/passwd".to_string()]),
            ..Default::default()
        };
        assert!(matches!(
            check_fs_policy_for_command(&cfg, &cmd1),
            Err(WebCliError::DiskAccessDenied { .. })
        ));

        let cmd2 = DaemonCommand {
            id: "cmd_w2".to_string(),
            action: "cdp".to_string(),
            cdp_method: Some("DOM.setFileInputFiles".to_string()),
            cdp_params: Some(json!({ "nodeId": 1, "files": ["/etc/passwd"] })),
            ..Default::default()
        };
        assert!(matches!(
            check_fs_policy_for_command(&cfg, &cmd2),
            Err(WebCliError::DiskAccessDenied { .. })
        ));

        // Non-file CDP methods remain allowed under NoDiskIo
        let cmd3 = DaemonCommand {
            id: "cmd_w3".to_string(),
            action: "cdp".to_string(),
            cdp_method: Some("Accessibility.getFullAXTree".to_string()),
            cdp_params: Some(json!({})),
            ..Default::default()
        };
        assert!(check_fs_policy_for_command(&cfg, &cmd3).is_ok());

        // Sandbox allows files inside root and rejects outside
        let tmp = tempfile::tempdir().unwrap();
        let allowed_file = tmp.path().join("upload.png");
        std::fs::write(&allowed_file, b"png").unwrap();
        let sandbox_cfg = WebCliBuilder::new()
            .fs_policy(FsPolicy::Sandbox {
                root: tmp.path().to_path_buf(),
                read_allowlist: vec![],
            })
            .into_config();
        let ok_cmd = DaemonCommand {
            id: "cmd_w4".to_string(),
            action: "set-file-input".to_string(),
            files: Some(vec![allowed_file.to_string_lossy().to_string()]),
            ..Default::default()
        };
        assert!(check_fs_policy_for_command(&sandbox_cfg, &ok_cmd).is_ok());
        assert!(matches!(
            check_fs_policy_for_command(&sandbox_cfg, &cmd1),
            Err(WebCliError::DiskAccessDenied { .. })
        ));
    }

    #[cfg(unix)]
    #[test]
    fn bug4_set_file_input_blocks_symlink_escape_under_sandbox() {
        use std::os::unix::fs::symlink;

        let tmp = tempfile::tempdir().unwrap();
        let sandbox = tmp.path().join("sandbox");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&sandbox).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        let secret = outside.join("secret.pem");
        std::fs::write(&secret, b"PRIVATE KEY").unwrap();
        let link_file = sandbox.join("upload_link.pem");
        symlink(&secret, &link_file).unwrap();

        let link_dir = sandbox.join("dir_link");
        symlink(&outside, &link_dir).unwrap();
        let leaf_via_dir = link_dir.join("future.pem");

        let sandbox_cfg = WebCliBuilder::new()
            .fs_policy(FsPolicy::Sandbox {
                root: sandbox,
                read_allowlist: vec![],
            })
            .into_config();

        for bad_path in [link_file, leaf_via_dir] {
            let cmd = DaemonCommand {
                id: "cmd_w_sym".to_string(),
                action: "set-file-input".to_string(),
                files: Some(vec![bad_path.to_string_lossy().to_string()]),
                ..Default::default()
            };
            assert!(
                matches!(
                    check_fs_policy_for_command(&sandbox_cfg, &cmd),
                    Err(WebCliError::DiskAccessDenied { .. })
                ),
                "expected symlink escape blocked for {:?}",
                bad_path
            );
        }
    }
}
