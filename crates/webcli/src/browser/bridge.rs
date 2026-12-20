use crate::browser::leases::{
    build_session_busy_failure, is_session_lease_command, session_lease_key, SessionLeaseRegistry,
};
use crate::browser::protocol::{
    now_epoch_ms, resolve_profile_route, BrowserProfileStatus, DaemonCommand, DaemonResult,
    DaemonStatus, ExtensionMessage, ProfileRouteResult, COMMAND_RESULT_UNKNOWN_CODE,
    COMMAND_RESULT_UNKNOWN_HINT, DAEMON_VERSION, DEFAULT_CONTEXT_ID, MAX_COMMAND_BODY_BYTES,
    MAX_WS_MESSAGE_BYTES, PROFILE_DISCONNECTED_HINT,
};
use crate::browser::slots::{SiteSlotScheduler, SLOT_WAIT_DEFAULT_MS};
use crate::config::SiteSlotPolicy;
use axum::body::Body;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::net::{Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot, watch, Notify};
use tokio::task::JoinHandle;
use tracing::{info, warn};

const LOG_BUFFER_SIZE: usize = 200;
const WS_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogEntry {
    pub level: String,
    pub msg: String,
    pub ts: u64,
}

struct ExtensionProfileConnection {
    conn_id: u64,
    context_id: String,
    ws_tx: mpsc::UnboundedSender<Message>,
    close_tx: Option<oneshot::Sender<()>>,
    extension_version: Option<String>,
    extension_compat_range: Option<String>,
    last_seen_at: u64,
}

struct PendingEntry {
    context_id: String,
    action: String,
    dispatched: bool,
    settlers: Vec<oneshot::Sender<(u16, DaemonResult)>>,
    lease_key: Option<String>,
    run_id: Option<String>,
    timeout_handle: Option<JoinHandle<()>>,
}

struct BridgeState {
    profiles: HashMap<String, ExtensionProfileConnection>,
    pending: HashMap<String, PendingEntry>,
    leases: SessionLeaseRegistry,
    logs: VecDeque<LogEntry>,
    command_result_unknown: u64,
}

struct BridgeInner {
    port: u16,
    started_at: Instant,
    next_conn_id: AtomicU64,
    shutting_down: AtomicBool,
    cb_fired: AtomicBool,
    state: Mutex<BridgeState>,
    site_slots: Arc<SiteSlotScheduler>,
    profile_notify: Notify,
    shutdown_tx: watch::Sender<bool>,
    shutdown_cb: Option<Arc<dyn Fn() + Send + Sync>>,
    server_handles: Mutex<Vec<JoinHandle<()>>>,
}

impl BridgeInner {
    fn is_shut_down(&self) -> bool {
        self.shutting_down.load(Ordering::Acquire)
    }

    fn push_log(&self, entry: LogEntry) {
        let mut st = self.state.lock().unwrap();
        if st.logs.len() >= LOG_BUFFER_SIZE {
            st.logs.pop_front();
        }
        st.logs.push_back(entry);
    }

    fn has_pending_work_locked(state: &BridgeState, run_id: &str) -> bool {
        state
            .pending
            .values()
            .any(|p| p.run_id.as_deref() == Some(run_id))
    }

    fn has_pending_work(&self, run_id: &str) -> bool {
        let st = self.state.lock().unwrap();
        Self::has_pending_work_locked(&st, run_id)
    }

    fn settle_pending_locked(
        state: &mut BridgeState,
        id: &str,
        status: u16,
        result: DaemonResult,
    ) -> Option<String> {
        let mut entry = state.pending.remove(id)?;
        if let Some(handle) = entry.timeout_handle.take() {
            handle.abort();
        }
        if let (Some(ref lease_key), Some(ref run_id)) = (&entry.lease_key, &entry.run_id) {
            state.leases.heartbeat(lease_key, run_id, now_epoch_ms());
        }
        let settled_run_id = entry.run_id.clone();
        for tx in entry.settlers {
            let _ = tx.send((status, result.clone()));
        }
        settled_run_id
    }

    fn settle_pending(&self, id: &str, status: u16, result: DaemonResult) {
        let settled_run_id = {
            let mut st = self.state.lock().unwrap();
            Self::settle_pending_locked(&mut st, id, status, result)
        };
        if let Some(run_id) = settled_run_id {
            self.site_slots.on_work_settled(&run_id);
        }
    }

    fn register_profile(
        &self,
        conn_id: u64,
        raw_context_id: Option<&str>,
        version: Option<String>,
        compat_range: Option<String>,
        ws_tx: mpsc::UnboundedSender<Message>,
        close_tx: Option<oneshot::Sender<()>>,
    ) -> String {
        let context_id = raw_context_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_CONTEXT_ID)
            .to_string();

        let mut old_close = None;
        {
            let mut st = self.state.lock().unwrap();
            // Remove any previous context mapping owned by this same conn_id
            let old_key = st
                .profiles
                .iter()
                .find(|(k, v)| v.conn_id == conn_id && k.as_str() != context_id.as_str())
                .map(|(k, _)| k.clone());
            if let Some(k) = old_key {
                st.profiles.remove(&k);
            }

            if let Some(prev) = st.profiles.get_mut(&context_id) {
                if prev.conn_id != conn_id {
                    let _ = prev.ws_tx.send(Message::Close(None));
                    old_close = prev.close_tx.take();
                }
            }

            let preserved_close = close_tx.or_else(|| {
                st.profiles
                    .get_mut(&context_id)
                    .filter(|p| p.conn_id == conn_id)
                    .and_then(|p| p.close_tx.take())
            });

            st.profiles.insert(
                context_id.clone(),
                ExtensionProfileConnection {
                    conn_id,
                    context_id: context_id.clone(),
                    ws_tx,
                    close_tx: preserved_close,
                    extension_version: version,
                    extension_compat_range: compat_range,
                    last_seen_at: now_epoch_ms(),
                },
            );
        }

        if let Some(tx) = old_close {
            let _ = tx.send(());
        }
        self.profile_notify.notify_waiters();
        context_id
    }

    fn unregister_connection(&self, conn_id: u64) {
        let settled_runs: Vec<String> = {
            let mut st = self.state.lock().unwrap();
            let ctx = st
                .profiles
                .iter()
                .find(|(_, v)| v.conn_id == conn_id)
                .map(|(k, _)| k.clone());
            let Some(context_id) = ctx else {
                return;
            };
            st.profiles.remove(&context_id);

            let affected_ids: Vec<(String, String, bool)> = st
                .pending
                .iter()
                .filter(|(_, p)| p.context_id == context_id)
                .map(|(id, p)| (id.clone(), p.action.clone(), p.dispatched))
                .collect();

            let mut runs = Vec::new();
            for (id, action, dispatched) in affected_ids {
                let (status, result) = if dispatched {
                    st.command_result_unknown += 1;
                    warn!(
                        "[bridge] Command result unknown after extension disconnect (id={id}, action={action}, context={context_id})"
                    );
                    (
                        503,
                        DaemonResult::err(
                            &id,
                            COMMAND_RESULT_UNKNOWN_CODE,
                            format!(
                                "Browser connection dropped after the {action} command was dispatched; it may have completed."
                            ),
                            Some(COMMAND_RESULT_UNKNOWN_HINT.to_string()),
                        ),
                    )
                } else {
                    (
                        503,
                        DaemonResult::err(
                            &id,
                            "profile_disconnected",
                            format!("Browser profile \"{context_id}\" disconnected before command dispatch"),
                            Some(PROFILE_DISCONNECTED_HINT.to_string()),
                        ),
                    )
                };
                if let Some(rid) = Self::settle_pending_locked(&mut st, &id, status, result) {
                    runs.push(rid);
                }
            }
            runs
        };

        for rid in settled_runs {
            self.site_slots.on_work_settled(&rid);
        }
    }

    fn status(&self, context_id: Option<&str>, preferred_context_id: Option<&str>) -> DaemonStatus {
        let now = now_epoch_ms();
        let (
            extension_connected,
            extension_version,
            extension_compat_range,
            resolved_ctx,
            profile_required,
            profile_disconnected,
            profiles,
            pending_count,
            leases_json,
            command_result_unknown,
            pending_runs,
        ) = {
            let st = self.state.lock().unwrap();
            let connected_ids: Vec<String> = st.profiles.keys().cloned().collect();
            let route = resolve_profile_route(context_id, preferred_context_id, &connected_ids);

            let profiles: Vec<BrowserProfileStatus> = st
                .profiles
                .values()
                .map(|p| BrowserProfileStatus {
                    context_id: p.context_id.clone(),
                    extension_connected: true,
                    extension_version: p.extension_version.clone(),
                    extension_compat_range: p.extension_compat_range.clone(),
                    pending: st
                        .pending
                        .values()
                        .filter(|entry| entry.context_id == p.context_id)
                        .count(),
                    last_seen_at: Some(p.last_seen_at),
                })
                .collect();

            let (
                extension_connected,
                extension_version,
                extension_compat_range,
                resolved_ctx,
                profile_required,
                profile_disconnected,
            ) = match route {
                ProfileRouteResult::Matched { context_id: cid, .. } => {
                    let conn = st.profiles.get(&cid);
                    (
                        conn.is_some(),
                        conn.and_then(|c| c.extension_version.clone()),
                        conn.and_then(|c| c.extension_compat_range.clone()),
                        Some(cid),
                        false,
                        false,
                    )
                }
                ProfileRouteResult::Failed { error_code, .. } => (
                    false,
                    None,
                    None,
                    context_id.map(str::to_string),
                    error_code == crate::browser::protocol::ProfileRouteErrorCode::ProfileRequired,
                    error_code
                        == crate::browser::protocol::ProfileRouteErrorCode::ProfileDisconnected,
                ),
            };

            let pending_runs: HashSet<String> = st
                .pending
                .values()
                .filter_map(|p| p.run_id.clone())
                .collect();

            let leases_json: Vec<Value> = st
                .leases
                .snapshot(now, |rid| pending_runs.contains(rid))
                .into_iter()
                .filter_map(|entry| serde_json::to_value(entry).ok())
                .collect();

            (
                extension_connected,
                extension_version,
                extension_compat_range,
                resolved_ctx,
                profile_required,
                profile_disconnected,
                profiles,
                st.pending.len(),
                leases_json,
                st.command_result_unknown,
                pending_runs,
            )
        };

        // Call SiteSlotScheduler ONLY after releasing `self.state` lock to prevent lock-order inversion.
        let slots_json: Vec<Value> = self
            .site_slots
            .list(&|rid| pending_runs.contains(rid))
            .into_iter()
            .filter_map(|entry| serde_json::to_value(entry).ok())
            .collect();

        DaemonStatus {
            ok: true,
            pid: None, // NEVER expose host PID
            uptime: self.started_at.elapsed().as_secs_f64(),
            daemon_version: Some(DAEMON_VERSION.to_string()),
            extension_connected,
            extension_version,
            extension_compat_range,
            context_id: resolved_ctx,
            profile_required,
            profile_disconnected,
            profiles,
            pending: pending_count,
            session_leases: leases_json,
            site_slots: slots_json,
            command_result_unknown,
            port: self.port,
        }
    }

    async fn dispatch_command(self: &Arc<Self>, cmd: DaemonCommand) -> (u16, DaemonResult) {
        if cmd.id.is_empty() {
            return (
                400,
                DaemonResult::err("", "invalid_request", "Missing command id", None),
            );
        }

        if self.is_shut_down() {
            return (
                503,
                DaemonResult::err(
                    &cmd.id,
                    "daemon_shutting_down",
                    "Daemon shutting down before the command completed.",
                    Some("The daemon is being replaced; a journaling extension replays the command result on retry.".to_string()),
                ),
            );
        }

        // Daemon-local lease & slot release (never dispatched to extension)
        if cmd.action == "lease-release" {
            if let Some(ref run_id) = cmd.run_id {
                {
                    let mut st = self.state.lock().unwrap();
                    st.leases.release(run_id);
                }
                self.site_slots.release(run_id);
            }
            return (200, DaemonResult::ok(cmd.id, None, None));
        }

        // Resolve extension profile route
        let resolved_context_id = {
            let st = self.state.lock().unwrap();
            let connected_ids: Vec<String> = st.profiles.keys().cloned().collect();
            match resolve_profile_route(
                cmd.context_id.as_deref(),
                cmd.preferred_context_id.as_deref(),
                &connected_ids,
            ) {
                ProfileRouteResult::Matched { context_id, .. } => context_id,
                ProfileRouteResult::Failed {
                    error_code,
                    error,
                    error_hint,
                } => {
                    return (
                        error_code.http_status(),
                        DaemonResult::err(cmd.id, error_code.as_str(), error, error_hint),
                    );
                }
            }
        };

        // Daemon-local slot-acquire
        if cmd.action == "slot-acquire" {
            let Some(site) = cmd.site.as_deref().filter(|s| !s.is_empty()) else {
                return (
                    400,
                    DaemonResult::err(
                        cmd.id,
                        "invalid_request",
                        "slot-acquire needs site, runId, poolSize",
                        None,
                    ),
                );
            };
            let Some(run_id) = cmd.run_id.as_deref().filter(|s| !s.is_empty()) else {
                return (
                    400,
                    DaemonResult::err(
                        cmd.id,
                        "invalid_request",
                        "slot-acquire needs site, runId, poolSize",
                        None,
                    ),
                );
            };
            let Some(pool_size) = cmd.pool_size else {
                return (
                    400,
                    DaemonResult::err(
                        cmd.id,
                        "invalid_request",
                        "slot-acquire needs site, runId, poolSize",
                        None,
                    ),
                );
            };
            let min_ms = cmd.min_interval_ms.unwrap_or(0);
            let max_ms = cmd.max_interval_ms.unwrap_or(min_ms).max(min_ms);
            let policy = SiteSlotPolicy {
                pool_size,
                min_interval_ms: min_ms,
                max_interval_ms: max_ms,
            };
            let wait_ms = cmd.wait_ms.unwrap_or(SLOT_WAIT_DEFAULT_MS);
            let inner_ref = Arc::clone(self);
            let has_pending = move |rid: &str| inner_ref.has_pending_work(rid);

            return match self
                .site_slots
                .acquire_for_run(
                    &resolved_context_id,
                    site,
                    run_id,
                    &policy,
                    Duration::from_millis(wait_ms),
                    &has_pending,
                )
                .await
            {
                Ok(grant) => {
                    // Post-wait route recheck: profile may have disconnected while queued.
                    let still_connected = {
                        let st = self.state.lock().unwrap();
                        st.profiles.contains_key(&resolved_context_id)
                    };
                    if !still_connected {
                        self.site_slots.release(run_id);
                        return (
                            503,
                            DaemonResult::err(
                                cmd.id,
                                "profile_disconnected",
                                format!(
                                    "Browser profile \"{resolved_context_id}\" is not connected."
                                ),
                                Some(PROFILE_DISCONNECTED_HINT.to_string()),
                            ),
                        );
                    }
                    (
                        200,
                        DaemonResult::ok(
                            cmd.id,
                            Some(json!({
                                "session": grant.session,
                                "slot": grant.slot_index,
                                "waitedMs": grant.waited_ms,
                            })),
                            None,
                        ),
                    )
                }
                Err(err) => (
                    err.http_status(),
                    DaemonResult::err(cmd.id, err.error_code(), err.message(), None),
                ),
            };
        }

        // Gate command against site slot ownership
        {
            let inner_ref = Arc::clone(self);
            if let Err(msg) = self.site_slots.admit_command(
                &resolved_context_id,
                cmd.session.as_deref(),
                cmd.run_id.as_deref(),
                &|rid| inner_ref.has_pending_work(rid),
            ) {
                return (409, DaemonResult::err(cmd.id, "session_busy", msg, None));
            }
        }

        // Compute timeout / deadline before entering pending map
        let now = now_epoch_ms();
        let timeout_ms = if let Some(deadline_at) = cmd.deadline_at.filter(|&d| d > 0) {
            if deadline_at <= now {
                return (
                    408,
                    DaemonResult::err(
                        cmd.id,
                        "command_expired",
                        "Command deadline already expired before dispatch.",
                        None,
                    ),
                );
            }
            deadline_at - now
        } else if let Some(secs) = cmd.timeout.filter(|&s| s > 0) {
            secs.saturating_mul(1000)
        } else {
            120_000
        };

        let rx = {
            let mut st = self.state.lock().unwrap();

            // Same-id deduplication: attach to existing in-flight command without re-dispatching
            if let Some(existing) = st.pending.get_mut(&cmd.id) {
                let (tx, rx) = oneshot::channel();
                existing.settlers.push(tx);
                rx
            } else {
                // Session write lease arbitration
                let mut lease_key_opt = None;
                let mut lease_run_id_opt = None;
                if is_session_lease_command(&cmd) {
                    let surface = cmd.surface.as_deref().unwrap_or("adapter");
                    let session = cmd.session.as_deref().unwrap_or("");
                    let run_id = cmd.run_id.as_deref().unwrap_or("");
                    let cmd_label = cmd
                        .command
                        .as_deref()
                        .filter(|s| !s.is_empty())
                        .unwrap_or(&cmd.action);
                    let key = session_lease_key(&resolved_context_id, surface, session);
                    let pending_runs: Vec<String> = st
                        .pending
                        .values()
                        .filter_map(|p| p.run_id.clone())
                        .collect();
                    let touch = st.leases.acquire_or_refresh(
                        &key,
                        run_id,
                        cmd_label,
                        now,
                        |rid| pending_runs.iter().any(|r| r == rid),
                    );
                    if !touch.granted {
                        let failure = build_session_busy_failure(session, &touch.holder, now);
                        return (
                            failure.status,
                            DaemonResult::err(
                                cmd.id,
                                failure.error_code,
                                failure.message,
                                Some(failure.error_hint),
                            ),
                        );
                    }
                    lease_key_opt = Some(key);
                    lease_run_id_opt = Some(run_id.to_string());
                }

                let ws_tx = match st.profiles.get(&resolved_context_id) {
                    Some(conn) => conn.ws_tx.clone(),
                    None => {
                        return (
                            503,
                            DaemonResult::err(
                                cmd.id,
                                "profile_disconnected",
                                format!(
                                    "Browser profile \"{resolved_context_id}\" is not connected."
                                ),
                                Some(PROFILE_DISCONNECTED_HINT.to_string()),
                            ),
                        );
                    }
                };

                let payload = match serde_json::to_string(&cmd) {
                    Ok(s) => s,
                    Err(err) => {
                        return (
                            400,
                            DaemonResult::err(
                                cmd.id,
                                "invalid_request",
                                format!("Failed to serialize command: {err}"),
                                None,
                            ),
                        );
                    }
                };

                let (tx, rx) = oneshot::channel();
                let run_id_for_entry = lease_run_id_opt.or_else(|| {
                    cmd.run_id
                        .as_deref()
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                });

                // Dispatch frame to extension WS
                if ws_tx.send(Message::Text(payload.into())).is_err() {
                    return (
                        503,
                        DaemonResult::err(
                            cmd.id,
                            "profile_disconnected",
                            format!(
                                "Browser profile \"{resolved_context_id}\" disconnected before command dispatch"
                            ),
                            Some(PROFILE_DISCONNECTED_HINT.to_string()),
                        ),
                    );
                }

                let inner_timeout = Arc::clone(self);
                let cmd_id_timeout = cmd.id.clone();
                let action_timeout = cmd.action.clone();
                let timeout_handle = tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(timeout_ms)).await;
                    let settled_run = {
                        let mut st = inner_timeout.state.lock().unwrap();
                        if let Some(entry) = st.pending.get(&cmd_id_timeout) {
                            if entry.dispatched {
                                st.command_result_unknown += 1;
                            }
                            let secs = (timeout_ms as f64 / 1000.0).round() as u64;
                            let res = DaemonResult::err(
                                &cmd_id_timeout,
                                COMMAND_RESULT_UNKNOWN_CODE,
                                format!(
                                    "Browser {action_timeout} command timed out after {secs}s; it may still complete in the browser."
                                ),
                                Some(COMMAND_RESULT_UNKNOWN_HINT.to_string()),
                            );
                            Self::settle_pending_locked(&mut st, &cmd_id_timeout, 408, res)
                        } else {
                            None
                        }
                    };
                    if let Some(rid) = settled_run {
                        inner_timeout.site_slots.on_work_settled(&rid);
                    }
                });

                st.pending.insert(
                    cmd.id.clone(),
                    PendingEntry {
                        context_id: resolved_context_id,
                        action: cmd.action,
                        dispatched: true,
                        settlers: vec![tx],
                        lease_key: lease_key_opt,
                        run_id: run_id_for_entry,
                        timeout_handle: Some(timeout_handle),
                    },
                );
                rx
            }
        };

        match rx.await {
            Ok(outcome) => outcome,
            Err(_) => (
                503,
                DaemonResult::err(
                    "",
                    COMMAND_RESULT_UNKNOWN_CODE,
                    "Command channel closed unexpectedly.",
                    Some(COMMAND_RESULT_UNKNOWN_HINT.to_string()),
                ),
            ),
        }
    }

    /// Fast shutdown (<300ms): fire shutdown callback (so AdaptiveTransport enters cooldown),
    /// settle all pending commands, close all extension WebSockets, and stop listeners.
    fn shutdown_fast(&self) {
        self.shutting_down.store(true, Ordering::Release);

        // Fire shutdown callback FIRST so AdaptiveTransport immediately transitions
        // to ExternalClient + 10s rebind cooldown before pending callers wake up.
        if !self.cb_fired.swap(true, Ordering::AcqRel) {
            if let Some(ref cb) = self.shutdown_cb {
                cb();
            }
        }

        // Immediately settle all pending commands and close all WS connections
        let close_signals: Vec<oneshot::Sender<()>> = {
            let mut st = self.state.lock().unwrap();
            let pending_ids: Vec<(String, String, bool)> = st
                .pending
                .iter()
                .map(|(id, p)| (id.clone(), p.context_id.clone(), p.dispatched))
                .collect();

            for (id, ctx, dispatched) in pending_ids {
                let res = if dispatched {
                    DaemonResult::err(
                        &id,
                        "daemon_shutting_down",
                        "Daemon shutting down before the command completed.",
                        Some("The daemon is being replaced; a journaling extension replays the command result on retry.".to_string()),
                    )
                } else {
                    DaemonResult::err(
                        &id,
                        "profile_disconnected",
                        format!("Browser profile \"{ctx}\" disconnected before command dispatch"),
                        Some(PROFILE_DISCONNECTED_HINT.to_string()),
                    )
                };
                Self::settle_pending_locked(&mut st, &id, 503, res);
            }

            let mut closes = Vec::new();
            for (_, mut profile) in st.profiles.drain() {
                let _ = profile.ws_tx.send(Message::Close(None));
                if let Some(tx) = profile.close_tx.take() {
                    closes.push(tx);
                }
            }
            closes
        };

        for tx in close_signals {
            let _ = tx.send(());
        }

        // Signal IPv4 & IPv6 listeners to drop their sockets immediately
        let _ = self.shutdown_tx.send(true);
    }

    fn abort_servers(&self) {
        let mut handles = self.server_handles.lock().unwrap();
        for h in handles.drain(..) {
            h.abort();
        }
    }
}

/// Embedded HTTP + WebSocket bridge 100% wire-compatible with Chrome Extension v1.0.28.
pub struct EmbeddedBridge {
    inner: Arc<BridgeInner>,
    local_addr: SocketAddr,
}

impl EmbeddedBridge {
    /// Start the embedded bridge bound to `bind_addr` (IPv4 first, then best-effort IPv6 `[::1]:port`).
    pub async fn start(
        bind_addr: SocketAddr,
        ipv6_best_effort: bool,
        shutdown_cb: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Result<Self, std::io::Error> {
        Self::start_with_slots(
            bind_addr,
            ipv6_best_effort,
            SiteSlotScheduler::with_default_ttl(),
            shutdown_cb,
        )
        .await
    }

    /// Start the embedded bridge sharing an existing `SiteSlotScheduler`.
    pub async fn start_with_slots(
        bind_addr: SocketAddr,
        ipv6_best_effort: bool,
        site_slots: Arc<SiteSlotScheduler>,
        shutdown_cb: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Result<Self, std::io::Error> {
        let v4_listener = TcpListener::bind(bind_addr).await?;
        let local_addr = v4_listener.local_addr()?;

        let v6_listener = if ipv6_best_effort && bind_addr.is_ipv4() {
            let v6_addr = SocketAddr::from((Ipv6Addr::LOCALHOST, local_addr.port()));
            match TcpListener::bind(v6_addr).await {
                Ok(l) => Some(l),
                Err(err) => {
                    warn!("[bridge] Not listening on {v6_addr} ({err}); IPv4 loopback only.");
                    None
                }
            }
        } else {
            None
        };

        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let inner = Arc::new(BridgeInner {
            port: local_addr.port(),
            started_at: Instant::now(),
            next_conn_id: AtomicU64::new(1),
            shutting_down: AtomicBool::new(false),
            cb_fired: AtomicBool::new(false),
            state: Mutex::new(BridgeState {
                profiles: HashMap::new(),
                pending: HashMap::new(),
                leases: SessionLeaseRegistry::default(),
                logs: VecDeque::with_capacity(LOG_BUFFER_SIZE),
                command_result_unknown: 0,
            }),
            site_slots,
            profile_notify: Notify::new(),
            shutdown_tx,
            shutdown_cb,
            server_handles: Mutex::new(Vec::new()),
        });

        let router = build_router(Arc::clone(&inner));
        let mut handles = Vec::new();

        {
            let r = router.clone();
            let mut rx = shutdown_rx.clone();
            handles.push(tokio::spawn(async move {
                let _ = axum::serve(v4_listener, r)
                    .with_graceful_shutdown(async move {
                        while !*rx.borrow() {
                            if rx.changed().await.is_err() {
                                break;
                            }
                        }
                    })
                    .await;
            }));
        }

        if let Some(l6) = v6_listener {
            let r = router;
            let mut rx = shutdown_rx;
            handles.push(tokio::spawn(async move {
                let _ = axum::serve(l6, r)
                    .with_graceful_shutdown(async move {
                        while !*rx.borrow() {
                            if rx.changed().await.is_err() {
                                break;
                            }
                        }
                    })
                    .await;
            }));
        }

        *inner.server_handles.lock().unwrap() = handles;
        info!("[bridge] Listening on http://{local_addr}");

        Ok(Self { inner, local_addr })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn port(&self) -> u16 {
        self.local_addr.port()
    }

    pub fn is_shut_down(&self) -> bool {
        self.inner.is_shut_down()
    }

    pub fn site_slots(&self) -> &Arc<SiteSlotScheduler> {
        &self.inner.site_slots
    }

    /// Notify handle signalled whenever a Chrome Extension profile registers via `hello`.
    pub fn profile_notify(&self) -> &Notify {
        &self.inner.profile_notify
    }

    /// In-process direct command dispatch (no HTTP loopback hop).
    pub async fn dispatch_local(&self, cmd: DaemonCommand) -> DaemonResult {
        self.inner.dispatch_command(cmd).await.1
    }

    /// Snapshot of bridge status matching `GET /status` (never exposes host PID).
    pub fn status(
        &self,
        context_id: Option<&str>,
        preferred_context_id: Option<&str>,
    ) -> DaemonStatus {
        self.inner.status(context_id, preferred_context_id)
    }

    /// Non-blocking fast shutdown (<300ms): immediately settles pending commands,
    /// closes all WS connections, and stops IPv4+IPv6 listeners.
    pub fn shutdown_fast(&self) {
        self.inner.shutdown_fast();
        let inner = Arc::clone(&self.inner);
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                tokio::time::sleep(Duration::from_millis(50)).await;
                inner.abort_servers();
            });
        } else {
            self.inner.abort_servers();
        }
    }
}

impl Drop for EmbeddedBridge {
    fn drop(&mut self) {
        if !self.inner.is_shut_down() {
            self.shutdown_fast();
        }
    }
}

// ─── HTTP & WebSocket Handlers ───────────────────────────────────────────────

fn build_router(inner: Arc<BridgeInner>) -> Router {
    Router::new()
        .route("/ping", get(handle_ping).options(handle_options))
        .route("/status", get(handle_status).options(handle_options))
        .route(
            "/logs",
            get(handle_get_logs)
                .delete(handle_delete_logs)
                .options(handle_options),
        )
        .route("/command", post(handle_command).options(handle_options))
        .route("/shutdown", post(handle_shutdown).options(handle_options))
        .route("/ext", get(handle_ws_upgrade))
        .fallback(any(handle_not_found))
        .with_state(inner)
}

fn check_origin(headers: &HeaderMap) -> Result<Option<String>, Response> {
    if let Some(val) = headers.get(header::ORIGIN) {
        let origin = val.to_str().unwrap_or("");
        if !origin.is_empty() && !origin.starts_with("chrome-extension://") {
            return Err((
                StatusCode::FORBIDDEN,
                Json(json!({ "ok": false, "error": "Forbidden: cross-origin request blocked" })),
            )
                .into_response());
        }
        return Ok(Some(origin.to_string()));
    }
    Ok(None)
}

fn require_opencli_header(headers: &HeaderMap) -> Result<(), Response> {
    let ok = headers
        .get("x-opencli")
        .and_then(|v| v.to_str().ok())
        .map(|s| !s.is_empty())
        .unwrap_or(false);
    if !ok {
        return Err((
            StatusCode::FORBIDDEN,
            Json(json!({ "ok": false, "error": "Forbidden: missing X-OpenCLI header" })),
        )
            .into_response());
    }
    Ok(())
}

async fn handle_options(headers: HeaderMap) -> Response {
    if let Err(resp) = check_origin(&headers) {
        return resp;
    }
    // No ACAO/ACAH headers so browser preflight denies cross-origin requests.
    StatusCode::NO_CONTENT.into_response()
}

async fn handle_ping(headers: HeaderMap) -> Response {
    let origin = match check_origin(&headers) {
        Ok(o) => o,
        Err(resp) => return resp,
    };
    let mut resp = (StatusCode::OK, Json(json!({ "ok": true }))).into_response();
    if let Some(orig) = origin.filter(|o| o.starts_with("chrome-extension://")) {
        if let Ok(hv) = HeaderValue::from_str(&orig) {
            resp.headers_mut()
                .insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, hv);
            resp.headers_mut()
                .insert(header::VARY, HeaderValue::from_static("Origin"));
        }
    }
    resp
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StatusQuery {
    context_id: Option<String>,
    preferred_context_id: Option<String>,
}

async fn handle_status(
    State(inner): State<Arc<BridgeInner>>,
    headers: HeaderMap,
    Query(query): Query<StatusQuery>,
) -> Response {
    if let Err(resp) = check_origin(&headers) {
        return resp;
    }
    if let Err(resp) = require_opencli_header(&headers) {
        return resp;
    }
    let status = inner.status(
        query.context_id.as_deref(),
        query.preferred_context_id.as_deref(),
    );
    (StatusCode::OK, Json(status)).into_response()
}

#[derive(Deserialize)]
struct LogsQuery {
    level: Option<String>,
}

async fn handle_get_logs(
    State(inner): State<Arc<BridgeInner>>,
    headers: HeaderMap,
    Query(query): Query<LogsQuery>,
) -> Response {
    if let Err(resp) = check_origin(&headers) {
        return resp;
    }
    if let Err(resp) = require_opencli_header(&headers) {
        return resp;
    }
    let logs: Vec<LogEntry> = {
        let st = inner.state.lock().unwrap();
        match query.level.as_deref() {
            Some(lvl) => st
                .logs
                .iter()
                .filter(|e| e.level == lvl)
                .cloned()
                .collect(),
            None => st.logs.iter().cloned().collect(),
        }
    };
    (StatusCode::OK, Json(json!({ "ok": true, "logs": logs }))).into_response()
}

async fn handle_delete_logs(State(inner): State<Arc<BridgeInner>>, headers: HeaderMap) -> Response {
    if let Err(resp) = check_origin(&headers) {
        return resp;
    }
    if let Err(resp) = require_opencli_header(&headers) {
        return resp;
    }
    inner.state.lock().unwrap().logs.clear();
    (StatusCode::OK, Json(json!({ "ok": true }))).into_response()
}

async fn handle_shutdown(State(inner): State<Arc<BridgeInner>>, headers: HeaderMap) -> Response {
    if let Err(resp) = check_origin(&headers) {
        return resp;
    }
    if let Err(resp) = require_opencli_header(&headers) {
        return resp;
    }

    // Respond 200 OK immediately, then execute fast shutdown (<300ms total).
    let inner_bg = Arc::clone(&inner);
    tokio::spawn(async move {
        // Brief flush window for the 200 OK response to leave the socket.
        tokio::time::sleep(Duration::from_millis(25)).await;
        inner_bg.shutdown_fast();
        // Brief flush window for settled 503 pending responses before force-closing idle HTTP connections.
        tokio::time::sleep(Duration::from_millis(50)).await;
        inner_bg.abort_servers();
    });

    (
        StatusCode::OK,
        Json(json!({ "ok": true, "message": "Shutting down" })),
    )
        .into_response()
}

async fn handle_command(
    State(inner): State<Arc<BridgeInner>>,
    req: Request<Body>,
) -> Response {
    let headers = req.headers().clone();
    if let Err(resp) = check_origin(&headers) {
        return resp;
    }
    if let Err(resp) = require_opencli_header(&headers) {
        return resp;
    }

    let bytes = match axum::body::to_bytes(req.into_body(), MAX_COMMAND_BODY_BYTES).await {
        Ok(b) => b,
        Err(_) => {
            return (
                StatusCode::PAYLOAD_TOO_LARGE,
                Json(json!({ "ok": false, "error": "Body too large" })),
            )
                .into_response();
        }
    };

    let cmd: DaemonCommand = match serde_json::from_slice(&bytes) {
        Ok(c) => c,
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": format!("Invalid request: {err}") })),
            )
                .into_response();
        }
    };

    let (status_code, result) = inner.dispatch_command(cmd).await;
    let code = StatusCode::from_u16(status_code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (code, Json(result)).into_response()
}

async fn handle_not_found(method: Method, headers: HeaderMap) -> Response {
    if let Err(resp) = check_origin(&headers) {
        return resp;
    }
    if method == Method::OPTIONS {
        return StatusCode::NO_CONTENT.into_response();
    }
    if let Err(resp) = require_opencli_header(&headers) {
        return resp;
    }
    (StatusCode::NOT_FOUND, Json(json!({ "error": "Not found" }))).into_response()
}

async fn handle_ws_upgrade(
    State(inner): State<Arc<BridgeInner>>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    if let Err(resp) = check_origin(&headers) {
        return resp;
    }
    ws.max_message_size(MAX_WS_MESSAGE_BYTES)
        .max_frame_size(MAX_WS_MESSAGE_BYTES)
        .on_upgrade(move |socket| handle_extension_socket(inner, socket))
}

async fn handle_extension_socket(inner: Arc<BridgeInner>, socket: WebSocket) {
    let conn_id = inner.next_conn_id.fetch_add(1, Ordering::Relaxed);
    info!("[bridge] Extension WebSocket connected (conn={conn_id})");

    let (mut ws_sink, mut ws_stream) = socket.split();
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Message>();
    let (close_tx, mut close_rx) = oneshot::channel::<()>();
    let mut close_tx_opt = Some(close_tx);

    let writer_task = tokio::spawn(async move {
        while let Some(msg) = out_rx.recv().await {
            let is_close = matches!(msg, Message::Close(_));
            if ws_sink.send(msg).await.is_err() || is_close {
                break;
            }
        }
    });

    let mut heartbeat = tokio::time::interval(WS_HEARTBEAT_INTERVAL);
    heartbeat.tick().await; // consume immediate first tick
    let mut missed_pongs: u8 = 0;

    loop {
        tokio::select! {
            _ = &mut close_rx => {
                break;
            }
            _ = heartbeat.tick() => {
                if missed_pongs >= 2 {
                    warn!("[bridge] Extension heartbeat lost (conn={conn_id}), closing");
                    break;
                }
                missed_pongs += 1;
                if out_tx.send(Message::Ping(Vec::new().into())).is_err() {
                    break;
                }
            }
            frame = ws_stream.next() => {
                let Some(frame) = frame else {
                    break;
                };
                match frame {
                    Ok(Message::Text(text)) => {
                        match serde_json::from_str::<ExtensionMessage>(text.as_ref()) {
                            Ok(ExtensionMessage::Hello { context_id, version, compat_range }) => {
                                let registered = inner.register_profile(
                                    conn_id,
                                    context_id.as_deref(),
                                    version,
                                    compat_range,
                                    out_tx.clone(),
                                    close_tx_opt.take(),
                                );
                                info!("[bridge] Extension profile registered: {registered} (conn={conn_id})");
                            }
                            Ok(ExtensionMessage::Log { level, msg, ts }) => {
                                inner.push_log(LogEntry {
                                    level,
                                    msg,
                                    ts: ts.unwrap_or_else(now_epoch_ms),
                                });
                            }
                            Ok(ExtensionMessage::Ping) => {
                                // MV3 service-worker keepalive: silently ignore, NEVER send JSON pong.
                            }
                            Ok(ExtensionMessage::Result(res)) => {
                                let id = res.id.clone();
                                inner.settle_pending(&id, 200, res);
                            }
                            Err(err) => {
                                let preview: String = text.as_str().chars().take(200).collect();
                                warn!("[bridge] Ignoring malformed WS message from extension: {err} (preview={preview:?})");
                            }
                        }
                    }
                    Ok(Message::Pong(_)) => {
                        missed_pongs = 0;
                    }
                    Ok(Message::Ping(payload)) => {
                        let _ = out_tx.send(Message::Pong(payload));
                    }
                    Ok(Message::Close(_)) => {
                        break;
                    }
                    Ok(Message::Binary(_)) => {}
                    Err(err) => {
                        warn!("[bridge] Extension WS read error (conn={conn_id}): {err}");
                        break;
                    }
                }
            }
        }
    }

    inner.unregister_connection(conn_id);
    drop(out_tx);
    writer_task.abort();
    let _ = writer_task.await;
    info!("[bridge] Extension WebSocket disconnected (conn={conn_id})");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    #[tokio::test]
    async fn ping_cors_and_command_csrf_and_status_no_pid() {
        let bridge = EmbeddedBridge::start(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            false,
            None,
        )
        .await
        .unwrap();
        let base = format!("http://{}", bridge.local_addr());
        let client = reqwest::Client::new();

        // /ping allows chrome-extension:// CORS without X-OpenCLI
        let ping_res = client
            .get(format!("{base}/ping"))
            .header("Origin", "chrome-extension://abcdefghijklmnop")
            .send()
            .await
            .unwrap();
        assert_eq!(ping_res.status(), StatusCode::OK);
        assert_eq!(
            ping_res
                .headers()
                .get("access-control-allow-origin")
                .unwrap(),
            "chrome-extension://abcdefghijklmnop"
        );

        // /command rejects non-extension Origin
        let bad_origin = client
            .post(format!("{base}/command"))
            .header("Origin", "https://evil.example.com")
            .header("X-OpenCLI", "1")
            .json(&json!({ "id": "cmd_w1", "action": "tabs" }))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_origin.status(), StatusCode::FORBIDDEN);

        // /command rejects missing X-OpenCLI header
        let no_hdr = client
            .post(format!("{base}/command"))
            .json(&json!({ "id": "cmd_w1", "action": "tabs" }))
            .send()
            .await
            .unwrap();
        assert_eq!(no_hdr.status(), StatusCode::FORBIDDEN);

        // /status omits pid and reports daemonVersion 2.1.0
        let status_res = client
            .get(format!("{base}/status"))
            .header("X-OpenCLI", "1")
            .send()
            .await
            .unwrap();
        assert_eq!(status_res.status(), StatusCode::OK);
        let status_json: Value = status_res.json().await.unwrap();
        assert!(status_json.get("pid").is_none());
        assert_eq!(status_json["daemonVersion"], "2.1.0");
        assert_eq!(status_json["port"], bridge.port());

        bridge.shutdown_fast();
    }
}
