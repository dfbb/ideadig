use crate::browser::protocol::{DaemonCommand, DaemonResult, MAX_WS_MESSAGE_BYTES};
use crate::error::{BrowserConnectKind, WebCliError};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::Message;
use tracing::warn;

const CDP_RESPONSE_BODY_CAPTURE_LIMIT: usize = 8 * 1024 * 1024;
const MUTE_SDK_MODULE_SOURCE: &str = include_str!("../../assets/sdk/browser/mute.js");

/// Returns `true` when a CDP JSON-RPC error message indicates the browser
/// runtime / V8 isolate is wedged or timed out rather than a normal script error.
pub fn is_cdp_unresponsive_message(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    const MARKERS: &[&str] = &[
        "promise evaluation timed out",
        "frozen realm",
        "isolate cordoned",
        "execution terminated",
        "cdp connection closed",
    ];
    MARKERS.iter().any(|m| lower.contains(m))
}

/// Extracts the self-executing page-mute script directly from `assets/sdk/browser/mute.js`
/// so Direct CDP pre-navigation injection and Extension `exec` share one source of truth.
pub(crate) fn page_mute_init_js() -> &'static str {
    let start = MUTE_SDK_MODULE_SOURCE
        .find('`')
        .expect("mute.js must contain opening template backtick")
        + 1;
    let end = MUTE_SDK_MODULE_SOURCE
        .rfind('`')
        .expect("mute.js must contain closing template backtick");
    assert!(end > start, "mute.js template body must be non-empty");
    &MUTE_SDK_MODULE_SOURCE[start..end]
}

#[derive(Debug, Clone)]
struct CapturedNetworkEntry {
    request_id: String,
    url: String,
    method: String,
    status: Option<u16>,
    mime_type: Option<String>,
    completed: bool,
}

struct TargetEntry {
    target_id: String,
    cdp_session_id: String,
    url: String,
    title: String,
    nav_seq: u64,
    mute_installed: bool,
    capturing: bool,
    capture_pattern: Option<String>,
    captured: Vec<CapturedNetworkEntry>,
}

#[derive(Default)]
struct SessionTabGroup {
    target_ids: Vec<String>,
    active_target_id: Option<String>,
}

#[derive(Default)]
struct TargetPool {
    anchor_target_id: Option<String>,
    targets: HashMap<String, TargetEntry>,
    session_to_target: HashMap<String, String>,
    sessions: HashMap<String, SessionTabGroup>,
}

impl TargetPool {
    fn remove_target(&mut self, target_id: &str) {
        if self.anchor_target_id.as_deref() == Some(target_id) {
            self.anchor_target_id = None;
        }
        if let Some(entry) = self.targets.remove(target_id) {
            self.session_to_target.remove(&entry.cdp_session_id);
        }
        for group in self.sessions.values_mut() {
            group.target_ids.retain(|id| id != target_id);
            if group.active_target_id.as_deref() == Some(target_id) {
                group.active_target_id = group.target_ids.last().cloned();
            }
        }
    }

    fn resolve_target(&self, session_key: &str, page: Option<&str>) -> Option<(String, String)> {
        let group = self.sessions.get(session_key)?;
        let target_id = match page {
            Some(p) => {
                if !group.target_ids.iter().any(|id| id == p) {
                    return None;
                }
                p
            }
            None => group.active_target_id.as_deref()?,
        };
        self.targets
            .get(target_id)
            .map(|e| (e.target_id.clone(), e.cdp_session_id.clone()))
    }

    fn resolve_tab_by_spec(
        &self,
        session_key: &str,
        page: Option<&str>,
        index: Option<u64>,
        default_active: bool,
    ) -> Option<String> {
        let group = self.sessions.get(session_key)?;
        if let Some(p) = page {
            return (group.target_ids.iter().any(|id| id == p) && self.targets.contains_key(p))
                .then(|| p.to_string());
        }
        if let Some(i) = index {
            return group.target_ids.get(i as usize).cloned();
        }
        if default_active {
            return group
                .active_target_id
                .clone()
                .filter(|id| self.targets.contains_key(id));
        }
        None
    }
}

struct CdpState {
    pending: HashMap<u64, oneshot::Sender<Result<Value, String>>>,
    capturing: bool,
    capture_pattern: Option<String>,
    captured: Vec<CapturedNetworkEntry>,
    pool: TargetPool,
}

/// Minimal direct Chrome DevTools Protocol (`tokio-tungstenite`) transport
/// supporting both legacy page-level (`/devtools/page/...`) and browser-level
/// multiplexed (`/devtools/browser/...`) endpoints such as `diting`.
pub struct DirectCdpTransport {
    endpoint: String,
    is_browser_level: bool,
    alive: Arc<AtomicBool>,
    unhealthy: AtomicBool,
    next_id: AtomicU64,
    mute_script_installed: AtomicBool,
    out_tx: mpsc::UnboundedSender<Message>,
    state: Arc<Mutex<CdpState>>,
    reader_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl DirectCdpTransport {
    /// Connect to a CDP WebSocket URL (`ws://...`) or HTTP debugging endpoint (`http://127.0.0.1:9222`).
    pub async fn connect(endpoint: &str, timeout: Duration) -> Result<Arc<Self>, WebCliError> {
        let ws_url = resolve_cdp_ws_url(endpoint, timeout).await?;
        let is_browser_level = ws_url.contains("/devtools/browser/");
        let ws_config = WebSocketConfig::default()
            .max_message_size(Some(MAX_WS_MESSAGE_BYTES))
            .max_frame_size(Some(MAX_WS_MESSAGE_BYTES));

        let connect_fut =
            tokio_tungstenite::connect_async_with_config(&ws_url, Some(ws_config), false);
        let (ws_stream, _) = tokio::time::timeout(timeout, connect_fut)
            .await
            .map_err(|_| WebCliError::Timeout {
                label: "CDP connect".to_string(),
                seconds: timeout.as_secs().max(1),
                outcome_unknown: false,
            })?
            .map_err(|err| WebCliError::BrowserConnect {
                kind: BrowserConnectKind::DaemonUnavailable,
                message: format!("Failed to connect to CDP endpoint '{ws_url}': {err}"),
                hint: Some(
                    "Verify Chrome is running with --remote-debugging-port and the endpoint is reachable."
                        .to_string(),
                ),
            })?;

        let (mut sink, mut stream) = ws_stream.split();
        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Message>();
        let alive = Arc::new(AtomicBool::new(true));
        let state = Arc::new(Mutex::new(CdpState {
            pending: HashMap::new(),
            capturing: false,
            capture_pattern: None,
            captured: Vec::new(),
            pool: TargetPool::default(),
        }));

        let state_reader = Arc::clone(&state);
        let alive_reader = Arc::clone(&alive);
        let task = tokio::spawn(async move {
            let writer = tokio::spawn(async move {
                while let Some(msg) = out_rx.recv().await {
                    if sink.send(msg).await.is_err() {
                        break;
                    }
                }
            });

            while let Some(frame) = stream.next().await {
                match frame {
                    Ok(Message::Text(text)) => {
                        if let Ok(val) = serde_json::from_str::<Value>(text.as_str()) {
                            if let Some(id) = val.get("id").and_then(Value::as_u64) {
                                let sender = state_reader.lock().unwrap().pending.remove(&id);
                                if let Some(tx) = sender {
                                    if let Some(err) = val.get("error") {
                                        let msg = err
                                            .get("message")
                                            .and_then(Value::as_str)
                                            .unwrap_or("CDP command error")
                                            .to_string();
                                        let _ = tx.send(Err(msg));
                                    } else {
                                        let _ = tx.send(Ok(val
                                            .get("result")
                                            .cloned()
                                            .unwrap_or(Value::Null)));
                                    }
                                }
                            } else if let Some(method) = val.get("method").and_then(Value::as_str) {
                                handle_cdp_event(
                                    &state_reader,
                                    val.get("sessionId").and_then(Value::as_str),
                                    method,
                                    val.get("params"),
                                );
                            }
                        }
                    }
                    Ok(Message::Close(_)) => break,
                    Err(err) => {
                        warn!("[cdp] WebSocket read error: {err}");
                        break;
                    }
                    _ => {}
                }
            }

            alive_reader.store(false, Ordering::Release);
            writer.abort();
            let mut st = state_reader.lock().unwrap();
            for (_, tx) in st.pending.drain() {
                let _ = tx.send(Err("CDP connection closed".to_string()));
            }
        });

        let transport = Arc::new(Self {
            endpoint: endpoint.to_string(),
            is_browser_level,
            alive,
            unhealthy: AtomicBool::new(false),
            next_id: AtomicU64::new(1),
            mute_script_installed: AtomicBool::new(false),
            out_tx,
            state,
            reader_task: Mutex::new(Some(task)),
        });

        // Create a retained idle about:blank anchor target so browser-level default
        // BrowserContext cookie jars (e.g. diting) are materialized before Storage.setCookies.
        if is_browser_level {
            match transport
                .call_session(
                    None,
                    "Target.createTarget",
                    json!({ "url": "about:blank" }),
                    timeout,
                )
                .await
            {
                Ok(res) => {
                    let target_id = res
                        .get("targetId")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                        .ok_or_else(|| {
                            transport.close_nonblocking();
                            WebCliError::CommandExecution {
                                code: "cdp_error".to_string(),
                                message: "Target.createTarget did not return 'targetId'".to_string(),
                                hint: None,
                            }
                        })?;
                    transport.state.lock().unwrap().pool.anchor_target_id = Some(target_id);
                }
                Err(err) => {
                    transport.close_nonblocking();
                    return Err(err);
                }
            }
        }

        Ok(transport)
    }

    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    pub fn is_browser_level(&self) -> bool {
        self.is_browser_level
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    pub fn is_unhealthy(&self) -> bool {
        self.unhealthy.load(Ordering::Acquire)
    }

    pub fn mark_unhealthy(&self) {
        self.unhealthy.store(true, Ordering::Release);
    }

    pub fn close_nonblocking(&self) {
        self.alive.store(false, Ordering::Release);
        let _ = self.out_tx.send(Message::Close(None));
        if let Some(handle) = self.reader_task.lock().unwrap().take() {
            handle.abort();
        }
    }

    /// Inject cookies into the browser-level default context via `Storage.setCookies`.
    pub async fn set_browser_cookies(
        &self,
        cookies: &[Value],
        timeout: Duration,
    ) -> Result<(), WebCliError> {
        if cookies.is_empty() {
            return Ok(());
        }
        self.call_session(
            None,
            "Storage.setCookies",
            json!({ "cookies": cookies }),
            timeout,
        )
        .await?;
        Ok(())
    }

    /// Read cookies from the browser-level default context via `Storage.getCookies`.
    pub async fn get_browser_cookies(&self, timeout: Duration) -> Result<Vec<Value>, WebCliError> {
        let res = self
            .call_session(None, "Storage.getCookies", json!({}), timeout)
            .await?;
        Ok(res
            .get("cookies")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default())
    }

    /// Issue a raw browser/page-level CDP JSON-RPC call and await its result within `timeout`.
    pub async fn call(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, WebCliError> {
        self.call_session(None, method, params, timeout).await
    }

    /// Issue a CDP JSON-RPC call, attaching `sessionId` when targeting a flattened session.
    pub(crate) async fn call_session(
        &self,
        session_id: Option<&str>,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, WebCliError> {
        if self.is_unhealthy() {
            return Err(WebCliError::UnknownOutcome {
                code: "detached_mid_command".to_string(),
                message: format!(
                    "CDP transport marked unhealthy before {method}; awaiting sidecar restart"
                ),
            });
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        {
            self.state.lock().unwrap().pending.insert(id, tx);
        }

        let mut payload = json!({
            "id": id,
            "method": method,
            "params": params,
        });
        if let Some(sid) = session_id {
            payload["sessionId"] = json!(sid);
        }
        if self
            .out_tx
            .send(Message::Text(payload.to_string().into()))
            .is_err()
        {
            self.state.lock().unwrap().pending.remove(&id);
            self.mark_unhealthy();
            return Err(WebCliError::BrowserConnect {
                kind: BrowserConnectKind::ProfileDisconnected,
                message: "CDP WebSocket is closed.".to_string(),
                hint: None,
            });
        }

        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(Ok(val))) => Ok(val),
            Ok(Ok(Err(msg))) => {
                if is_cdp_unresponsive_message(&msg) {
                    self.mark_unhealthy();
                }
                Err(WebCliError::CommandExecution {
                    code: "cdp_error".to_string(),
                    message: msg,
                    hint: None,
                })
            }
            Ok(Err(_)) => {
                self.mark_unhealthy();
                Err(WebCliError::UnknownOutcome {
                    code: "detached_mid_command".to_string(),
                    message: format!("CDP connection dropped during {method}"),
                })
            }
            Err(_) => {
                self.state.lock().unwrap().pending.remove(&id);
                self.mark_unhealthy();
                Err(WebCliError::UnknownOutcome {
                    code: "cdp_timeout".to_string(),
                    message: format!("CDP method {method} timed out after {}s", timeout.as_secs()),
                })
            }
        }
    }

    /// Dispatch a `DaemonCommand` over direct CDP (browser-level multi-target or legacy page-level).
    pub async fn dispatch(
        &self,
        cmd: &DaemonCommand,
        timeout: Duration,
    ) -> Result<DaemonResult, WebCliError> {
        if self.is_browser_level {
            return self.dispatch_browser_level(cmd, timeout).await;
        }
        self.dispatch_page_level(cmd, timeout).await
    }

    async fn create_and_attach_target(
        &self,
        session_key: &str,
        url: &str,
        muted: bool,
        timeout: Duration,
    ) -> Result<(String, String), WebCliError> {
        let created = self
            .call_session(None, "Target.createTarget", json!({ "url": url }), timeout)
            .await?;
        let target_id = created
            .get("targetId")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| WebCliError::CommandExecution {
                code: "cdp_error".to_string(),
                message: "Target.createTarget did not return 'targetId'".to_string(),
                hint: None,
            })?;

        let attached = match self
            .call_session(
                None,
                "Target.attachToTarget",
                json!({ "targetId": target_id, "flatten": true }),
                timeout,
            )
            .await
        {
            Ok(val) => val,
            Err(err) => {
                let _ = self
                    .call_session(
                        None,
                        "Target.closeTarget",
                        json!({ "targetId": target_id }),
                        Duration::from_secs(2),
                    )
                    .await;
                return Err(err);
            }
        };
        let cdp_session_id = attached
            .get("sessionId")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| WebCliError::CommandExecution {
                code: "cdp_error".to_string(),
                message: "Target.attachToTarget did not return 'sessionId'".to_string(),
                hint: None,
            })?;

        let _ = self
            .call_session(Some(&cdp_session_id), "Page.enable", json!({}), timeout)
            .await;

        let mute_installed = if muted {
            self.call_session(
                Some(&cdp_session_id),
                "Page.addScriptToEvaluateOnNewDocument",
                json!({ "source": page_mute_init_js() }),
                timeout,
            )
            .await
            .is_ok()
        } else {
            false
        };

        {
            let mut st = self.state.lock().unwrap();
            st.pool.session_to_target.insert(cdp_session_id.clone(), target_id.clone());
            st.pool.targets.insert(
                target_id.clone(),
                TargetEntry {
                    target_id: target_id.clone(),
                    cdp_session_id: cdp_session_id.clone(),
                    url: url.to_string(),
                    title: String::new(),
                    nav_seq: 0,
                    mute_installed,
                    capturing: false,
                    capture_pattern: None,
                    captured: Vec::new(),
                },
            );
            let group = st.pool.sessions.entry(session_key.to_string()).or_default();
            group.target_ids.push(target_id.clone());
            group.active_target_id = Some(target_id.clone());
        }

        Ok((target_id, cdp_session_id))
    }

    async fn ensure_mute_on_target(
        &self,
        target_id: &str,
        cdp_session_id: &str,
        timeout: Duration,
    ) {
        let should_install = {
            let mut st = self.state.lock().unwrap();
            if let Some(entry) = st.pool.targets.get_mut(target_id) {
                if entry.mute_installed {
                    false
                } else {
                    entry.mute_installed = true;
                    true
                }
            } else {
                false
            }
        };
        if !should_install {
            return;
        }
        if self
            .call_session(
                Some(cdp_session_id),
                "Page.addScriptToEvaluateOnNewDocument",
                json!({ "source": page_mute_init_js() }),
                timeout,
            )
            .await
            .is_err()
        {
            let mut st = self.state.lock().unwrap();
            if let Some(entry) = st.pool.targets.get_mut(target_id) {
                entry.mute_installed = false;
            }
        }
    }

    async fn ensure_target(
        &self,
        session_key: &str,
        page: Option<&str>,
        muted: bool,
        timeout: Duration,
    ) -> Result<Option<(String, String)>, WebCliError> {
        let existing = { self.state.lock().unwrap().pool.resolve_target(session_key, page) };
        if let Some(pair) = existing {
            return Ok(Some(pair));
        }
        if page.is_some() {
            return Ok(None);
        }
        self.create_and_attach_target(session_key, "about:blank", muted, timeout)
            .await
            .map(Some)
    }

    async fn close_target(&self, target_id: &str, timeout: Duration) -> Result<(), WebCliError> {
        let res = self
            .call_session(
                None,
                "Target.closeTarget",
                json!({ "targetId": target_id }),
                timeout,
            )
            .await;
        self.state.lock().unwrap().pool.remove_target(target_id);
        res.map(|_| ())
    }

    async fn collect_network_entries(
        &self,
        session_id: Option<&str>,
        entries: Vec<CapturedNetworkEntry>,
    ) -> Value {
        let mut out = Vec::with_capacity(entries.len());
        for e in entries {
            let body_resp = if e.completed {
                self.call_session(
                    session_id,
                    "Network.getResponseBody",
                    json!({ "requestId": e.request_id }),
                    Duration::from_secs(5),
                )
                .await
                .ok()
            } else {
                None
            };
            let (response_preview, response_body_full_size, response_body_truncated) =
                if let Some(body_str) = body_resp
                    .as_ref()
                    .and_then(|v| v.get("body"))
                    .and_then(Value::as_str)
                {
                    let base64_encoded = body_resp
                        .as_ref()
                        .and_then(|v| v.get("base64Encoded"))
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let full_size = body_str.len();
                    let truncated = full_size > CDP_RESPONSE_BODY_CAPTURE_LIMIT;
                    let stored = if truncated {
                        let mut end = CDP_RESPONSE_BODY_CAPTURE_LIMIT;
                        while end > 0 && !body_str.is_char_boundary(end) {
                            end -= 1;
                        }
                        &body_str[..end]
                    } else {
                        body_str
                    };
                    let preview = if base64_encoded {
                        format!("base64:{stored}")
                    } else {
                        stored.to_string()
                    };
                    (Some(preview), Some(full_size), Some(truncated))
                } else {
                    (None, None, None)
                };
            out.push(json!({
                "kind": "cdp",
                "requestId": e.request_id,
                "url": e.url,
                "method": e.method,
                "responseStatus": e.status,
                "responseContentType": e.mime_type,
                "responsePreview": response_preview,
                "responseBodyFullSize": response_body_full_size,
                "responseBodyTruncated": response_body_truncated,
                "captureComplete": e.completed,
            }));
        }
        Value::Array(out)
    }

    async fn dispatch_browser_level(
        &self,
        cmd: &DaemonCommand,
        timeout: Duration,
    ) -> Result<DaemonResult, WebCliError> {
        let session_key = cmd.session.as_deref().unwrap_or("default");

        match cmd.action.as_str() {
            "bind" => {
                let active = {
                    let mut st = self.state.lock().unwrap();
                    let group = st.pool.sessions.entry(session_key.to_string()).or_default();
                    group.active_target_id.clone()
                };
                Ok(DaemonResult::ok(
                    &cmd.id,
                    Some(json!({ "session": session_key, "bound": true })),
                    active,
                ))
            }
            "navigate" => {
                let url = cmd
                    .extra
                    .get("url")
                    .and_then(Value::as_str)
                    .ok_or_else(|| WebCliError::Argument("navigate requires 'url'".to_string()))?;
                let muted = cmd.muted.unwrap_or(true);
                let Some((target_id, sid)) = self
                    .ensure_target(session_key, cmd.page.as_deref(), muted, timeout)
                    .await?
                else {
                    return Ok(DaemonResult::err(
                        &cmd.id,
                        "page_not_found",
                        format!("Page not found: {}", cmd.page.as_deref().unwrap_or("")),
                        None,
                    ));
                };
                if muted {
                    self.ensure_mute_on_target(&target_id, &sid, timeout).await;
                }
                let prev_nav_seq = {
                    let mut st = self.state.lock().unwrap();
                    if let Some(group) = st.pool.sessions.get_mut(session_key) {
                        group.active_target_id = Some(target_id.clone());
                    }
                    st.pool.targets.get(&target_id).map(|e| e.nav_seq).unwrap_or(0)
                };

                let res = self
                    .call_session(Some(&sid), "Page.navigate", json!({ "url": url }), timeout)
                    .await?;

                let event_url = {
                    let st = self.state.lock().unwrap();
                    st.pool.targets.get(&target_id).and_then(|e| {
                        (e.nav_seq > prev_nav_seq && !e.url.is_empty()).then(|| e.url.clone())
                    })
                };
                let landed_url = match event_url {
                    Some(u) => u,
                    None => {
                        let eval_url = self
                            .call_session(
                                Some(&sid),
                                "Runtime.evaluate",
                                json!({ "expression": "location.href", "returnByValue": true }),
                                timeout,
                            )
                            .await
                            .ok()
                            .and_then(|v| {
                                v.get("result")
                                    .and_then(|r| r.get("value"))
                                    .and_then(Value::as_str)
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_string)
                            });
                        let resolved = eval_url.unwrap_or_else(|| url.to_string());
                        if let Some(entry) = self.state.lock().unwrap().pool.targets.get_mut(&target_id) {
                            entry.url = resolved.clone();
                        }
                        resolved
                    }
                };

                Ok(DaemonResult::ok(
                    &cmd.id,
                    Some(json!({
                        "url": landed_url,
                        "frameId": res.get("frameId"),
                        "timedOut": false,
                    })),
                    Some(target_id),
                ))
            }
            "exec" => {
                let code = cmd
                    .extra
                    .get("code")
                    .and_then(Value::as_str)
                    .ok_or_else(|| WebCliError::Argument("exec requires 'code'".to_string()))?;
                let Some((target_id, sid)) = self
                    .ensure_target(
                        session_key,
                        cmd.page.as_deref(),
                        cmd.muted.unwrap_or(true),
                        timeout,
                    )
                    .await?
                else {
                    return Ok(DaemonResult::err(
                        &cmd.id,
                        "page_not_found",
                        format!("Page not found: {}", cmd.page.as_deref().unwrap_or("")),
                        None,
                    ));
                };

                let mut params = json!({
                    "expression": code,
                    "awaitPromise": true,
                    "returnByValue": true,
                });

                if let Some(frame_idx) = cmd.extra.get("frameIndex").and_then(Value::as_u64) {
                    let tree_res = self
                        .call_session(Some(&sid), "Page.getFrameTree", json!({}), timeout)
                        .await?;
                    let frames = tree_res
                        .get("frameTree")
                        .map(flatten_frame_tree)
                        .unwrap_or_default();
                    let Some(frame_id) = frames
                        .get(frame_idx as usize)
                        .and_then(|f| f.get("id"))
                        .and_then(Value::as_str)
                    else {
                        return Ok(DaemonResult::err(
                            &cmd.id,
                            "frame_not_found",
                            format!("Frame index {frame_idx} out of range ({} frames)", frames.len()),
                            None,
                        ));
                    };
                    let world = self
                        .call_session(
                            Some(&sid),
                            "Page.createIsolatedWorld",
                            json!({ "frameId": frame_id, "worldName": "webcli_frame" }),
                            timeout,
                        )
                        .await?;
                    let ctx_id = world
                        .get("executionContextId")
                        .and_then(Value::as_u64)
                        .ok_or_else(|| WebCliError::CommandExecution {
                            code: "cdp_error".to_string(),
                            message: "Page.createIsolatedWorld did not return executionContextId"
                                .to_string(),
                            hint: None,
                        })?;
                    params["contextId"] = json!(ctx_id);
                }

                let res = self
                    .call_session(Some(&sid), "Runtime.evaluate", params, timeout)
                    .await?;
                if let Some(exc) = res.get("exceptionDetails") {
                    let msg = exc
                        .get("exception")
                        .and_then(|e| e.get("description"))
                        .and_then(Value::as_str)
                        .or_else(|| exc.get("text").and_then(Value::as_str))
                        .unwrap_or("Page evaluation failed")
                        .to_string();
                    return Ok(DaemonResult::err(&cmd.id, "evaluation_failed", msg, None));
                }
                let val = res
                    .get("result")
                    .and_then(|r| r.get("value"))
                    .cloned()
                    .unwrap_or(Value::Null);
                Ok(DaemonResult::ok(&cmd.id, Some(val), Some(target_id)))
            }
            "cookies" => {
                let mut cookies = self.get_browser_cookies(timeout).await?;
                for cookie in &mut cookies {
                    normalize_diting_cookie_domain(cookie);
                }
                if let Some(url_str) = cmd.extra.get("url").and_then(Value::as_str) {
                    if let Ok(parsed) = url::Url::parse(url_str) {
                        let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
                        let path = parsed.path();
                        let is_https = parsed.scheme() == "https";
                        cookies.retain(|c| cookie_matches_url(c, &host, path, is_https));
                    }
                }
                if let Some(domain) = cmd.extra.get("domain").and_then(Value::as_str) {
                    filter_cookies_by_domain(&mut cookies, domain);
                }
                Ok(DaemonResult::ok(&cmd.id, Some(Value::Array(cookies)), None))
            }
            "tabs" => {
                let op = cmd.extra.get("op").and_then(Value::as_str).unwrap_or("list");
                match op {
                    "list" => {
                        let list = {
                            let st = self.state.lock().unwrap();
                            match st.pool.sessions.get(session_key) {
                                Some(group) => group
                                    .target_ids
                                    .iter()
                                    .filter_map(|tid| st.pool.targets.get(tid))
                                    .enumerate()
                                    .map(|(index, entry)| {
                                        json!({
                                            "index": index,
                                            "page": entry.target_id,
                                            "url": entry.url,
                                            "title": entry.title,
                                            "active": group.active_target_id.as_deref() == Some(entry.target_id.as_str()),
                                        })
                                    })
                                    .collect::<Vec<_>>(),
                                None => Vec::new(),
                            }
                        };
                        Ok(DaemonResult::ok(&cmd.id, Some(Value::Array(list)), None))
                    }
                    "new" | "new-fresh" => {
                        let url = cmd
                            .extra
                            .get("url")
                            .and_then(Value::as_str)
                            .unwrap_or("about:blank");
                        let muted = cmd.muted.unwrap_or(true);
                        let (target_id, _) = self
                            .create_and_attach_target(session_key, url, muted, timeout)
                            .await?;
                        Ok(DaemonResult::ok(
                            &cmd.id,
                            Some(json!({ "page": target_id })),
                            Some(target_id),
                        ))
                    }
                    "close" => {
                        let index = cmd.extra.get("index").and_then(Value::as_u64);
                        let resolved = self.state.lock().unwrap().pool.resolve_tab_by_spec(
                            session_key,
                            cmd.page.as_deref(),
                            index,
                            true,
                        );
                        let Some(target_id) = resolved else {
                            return Ok(DaemonResult::err(
                                &cmd.id,
                                "page_not_found",
                                "No matching tab to close",
                                None,
                            ));
                        };
                        self.close_target(&target_id, timeout).await?;
                        Ok(DaemonResult::ok(
                            &cmd.id,
                            Some(json!({ "closed": target_id })),
                            None,
                        ))
                    }
                    "select" => {
                        let index = cmd.extra.get("index").and_then(Value::as_u64);
                        let resolved = {
                            let mut st = self.state.lock().unwrap();
                            let tid = st.pool.resolve_tab_by_spec(
                                session_key,
                                cmd.page.as_deref(),
                                index,
                                false,
                            );
                            if let Some(ref target_id) = tid {
                                let group = st
                                    .pool
                                    .sessions
                                    .entry(session_key.to_string())
                                    .or_default();
                                group.active_target_id = Some(target_id.clone());
                            }
                            tid
                        };
                        let Some(target_id) = resolved else {
                            return Ok(DaemonResult::err(
                                &cmd.id,
                                "page_not_found",
                                "No matching tab to select",
                                None,
                            ));
                        };
                        Ok(DaemonResult::ok(
                            &cmd.id,
                            Some(json!({ "page": target_id })),
                            Some(target_id),
                        ))
                    }
                    other => Ok(DaemonResult::err(
                        &cmd.id,
                        "invalid_op",
                        format!("Unknown tabs op: {other}"),
                        None,
                    )),
                }
            }
            "frames" => {
                let target = {
                    self.state
                        .lock()
                        .unwrap()
                        .pool
                        .resolve_target(session_key, cmd.page.as_deref())
                };
                let Some((target_id, sid)) = target else {
                    return Ok(DaemonResult::err(
                        &cmd.id,
                        "page_not_found",
                        "No active tab for frames",
                        None,
                    ));
                };
                let res = self
                    .call_session(Some(&sid), "Page.getFrameTree", json!({}), timeout)
                    .await?;
                let frames = res
                    .get("frameTree")
                    .map(flatten_frame_tree)
                    .unwrap_or_default();
                Ok(DaemonResult::ok(
                    &cmd.id,
                    Some(Value::Array(frames)),
                    Some(target_id),
                ))
            }
            "screenshot" => {
                let target = {
                    self.state
                        .lock()
                        .unwrap()
                        .pool
                        .resolve_target(session_key, cmd.page.as_deref())
                };
                let Some((target_id, sid)) = target else {
                    return Ok(DaemonResult::err(
                        &cmd.id,
                        "page_not_found",
                        "No active tab for screenshot",
                        None,
                    ));
                };
                let format = cmd
                    .extra
                    .get("format")
                    .and_then(Value::as_str)
                    .unwrap_or("png");
                let mut params = serde_json::Map::new();
                params.insert("format".to_string(), json!(format));
                if let Some(q) = cmd.extra.get("quality").and_then(Value::as_u64) {
                    params.insert("quality".to_string(), json!(q));
                }
                if let Some(fp) = cmd.extra.get("fullPage").and_then(Value::as_bool) {
                    params.insert("captureBeyondViewport".to_string(), json!(fp));
                }
                let res = self
                    .call_session(
                        Some(&sid),
                        "Page.captureScreenshot",
                        Value::Object(params),
                        timeout,
                    )
                    .await?;
                let data = res
                    .get("data")
                    .and_then(Value::as_str)
                    .map(|s| Value::String(s.to_string()))
                    .ok_or_else(|| WebCliError::CommandExecution {
                        code: "cdp_error".to_string(),
                        message: "Page.captureScreenshot did not return base64 'data'".to_string(),
                        hint: None,
                    })?;
                Ok(DaemonResult::ok(&cmd.id, Some(data), Some(target_id)))
            }
            "network-capture-start" => {
                let pattern = cmd
                    .extra
                    .get("pattern")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let target = {
                    let mut st = self.state.lock().unwrap();
                    let resolved = st.pool.resolve_target(session_key, cmd.page.as_deref());
                    if let Some((ref tid, _)) = resolved {
                        if let Some(entry) = st.pool.targets.get_mut(tid) {
                            entry.capturing = true;
                            entry.capture_pattern = pattern;
                            entry.captured.clear();
                        }
                    }
                    resolved
                };
                let Some((target_id, sid)) = target else {
                    return Ok(DaemonResult::err(
                        &cmd.id,
                        "page_not_found",
                        "No active tab for network-capture-start",
                        None,
                    ));
                };
                if let Err(err) = self
                    .call_session(Some(&sid), "Network.enable", json!({}), timeout)
                    .await
                {
                    let mut st = self.state.lock().unwrap();
                    if let Some(entry) = st.pool.targets.get_mut(&target_id) {
                        entry.capturing = false;
                    }
                    return Err(err);
                }
                Ok(DaemonResult::ok(
                    &cmd.id,
                    Some(json!({ "started": true })),
                    Some(target_id),
                ))
            }
            "network-capture-read" => {
                let pattern = cmd
                    .extra
                    .get("pattern")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let retain_incomplete = cmd
                    .extra
                    .get("retainIncomplete")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let extracted = {
                    let mut st = self.state.lock().unwrap();
                    st.pool
                        .resolve_target(session_key, cmd.page.as_deref())
                        .map(|(tid, sid)| {
                            let entries = if let Some(entry) = st.pool.targets.get_mut(&tid) {
                                let active_pat = pattern.or_else(|| entry.capture_pattern.clone());
                                let matched = entry
                                    .captured
                                    .iter()
                                    .filter(|e| {
                                        active_pat
                                            .as_deref()
                                            .map(|p| e.url.contains(p))
                                            .unwrap_or(true)
                                    })
                                    .cloned()
                                    .collect();
                                if retain_incomplete {
                                    entry.captured.retain(|e| !e.completed);
                                } else {
                                    entry.captured.clear();
                                }
                                matched
                            } else {
                                Vec::new()
                            };
                            (tid, sid, entries)
                        })
                };
                let Some((target_id, sid, entries)) = extracted else {
                    return Ok(DaemonResult::err(
                        &cmd.id,
                        "page_not_found",
                        "No active tab for network-capture-read",
                        None,
                    ));
                };
                let data = self.collect_network_entries(Some(&sid), entries).await;
                Ok(DaemonResult::ok(&cmd.id, Some(data), Some(target_id)))
            }
            "cdp" => {
                let method = cmd
                    .cdp_method
                    .as_deref()
                    .ok_or_else(|| WebCliError::Argument("cdp action requires 'cdpMethod'".to_string()))?;
                let params = cmd.cdp_params.clone().unwrap_or_else(|| json!({}));
                let target = {
                    self.state
                        .lock()
                        .unwrap()
                        .pool
                        .resolve_target(session_key, cmd.page.as_deref())
                };
                let Some((target_id, sid)) = target else {
                    return Ok(DaemonResult::err(
                        &cmd.id,
                        "page_not_found",
                        "No active tab for cdp",
                        None,
                    ));
                };
                let data = self.call_session(Some(&sid), method, params, timeout).await?;
                Ok(DaemonResult::ok(&cmd.id, Some(data), Some(target_id)))
            }
            "close-owned-tab" => {
                let active_tid = {
                    let st = self.state.lock().unwrap();
                    st.pool
                        .sessions
                        .get(session_key)
                        .and_then(|g| g.active_target_id.clone())
                        .filter(|tid| st.pool.targets.contains_key(tid))
                };
                if let Some(tid) = active_tid {
                    self.close_target(&tid, timeout).await?;
                    Ok(DaemonResult::ok(
                        &cmd.id,
                        Some(json!({ "tabCleanup": "closed-owned-tab" })),
                        None,
                    ))
                } else {
                    Ok(DaemonResult::ok(
                        &cmd.id,
                        Some(json!({ "tabCleanup": "no-owned-tab" })),
                        None,
                    ))
                }
            }
            "close-window" => {
                let tids = {
                    self.state
                        .lock()
                        .unwrap()
                        .pool
                        .sessions
                        .remove(session_key)
                        .map(|g| g.target_ids)
                        .unwrap_or_default()
                };
                for tid in tids {
                    let _ = self.close_target(&tid, timeout).await;
                }
                Ok(DaemonResult::ok(&cmd.id, Some(json!({ "ok": true })), None))
            }
            "lease-release" => Ok(DaemonResult::ok(&cmd.id, Some(json!({ "ok": true })), None)),
            other => Err(WebCliError::UnsupportedCapability {
                site: "diting-cdp".to_string(),
                command: other.to_string(),
                reason: format!(
                    "Browser-level DirectCdpTransport does not support action '{other}'"
                ),
            }),
        }
    }

    async fn dispatch_page_level(
        &self,
        cmd: &DaemonCommand,
        timeout: Duration,
    ) -> Result<DaemonResult, WebCliError> {
        let data = match cmd.action.as_str() {
            "navigate" => {
                let url = cmd
                    .extra
                    .get("url")
                    .and_then(Value::as_str)
                    .ok_or_else(|| WebCliError::Argument("navigate requires 'url'".to_string()))?;
                let _ = self.call("Page.enable", json!({}), timeout).await;
                if cmd.muted.unwrap_or(true)
                    && self
                        .mute_script_installed
                        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                        .is_ok()
                    && self
                        .call(
                            "Page.addScriptToEvaluateOnNewDocument",
                            json!({ "source": page_mute_init_js() }),
                            timeout,
                        )
                        .await
                        .is_err()
                {
                    self.mute_script_installed.store(false, Ordering::SeqCst);
                }
                let res = self.call("Page.navigate", json!({ "url": url }), timeout).await?;
                json!({ "url": url, "frameId": res.get("frameId") })
            }
            "exec" => {
                let code = cmd
                    .extra
                    .get("code")
                    .and_then(Value::as_str)
                    .ok_or_else(|| WebCliError::Argument("exec requires 'code'".to_string()))?;
                let res = self
                    .call(
                        "Runtime.evaluate",
                        json!({
                            "expression": code,
                            "awaitPromise": true,
                            "returnByValue": true,
                        }),
                        timeout,
                    )
                    .await?;
                if let Some(exc) = res.get("exceptionDetails") {
                    let msg = exc
                        .get("exception")
                        .and_then(|e| e.get("description"))
                        .and_then(Value::as_str)
                        .or_else(|| exc.get("text").and_then(Value::as_str))
                        .unwrap_or("Page evaluation failed")
                        .to_string();
                    return Ok(DaemonResult::err(
                        &cmd.id,
                        "evaluation_failed",
                        msg,
                        None,
                    ));
                }
                res.get("result")
                    .and_then(|r| r.get("value"))
                    .cloned()
                    .unwrap_or(Value::Null)
            }
            "cookies" => {
                let domain_filter = cmd.extra.get("domain").and_then(Value::as_str);
                let url_filter = cmd.extra.get("url").and_then(Value::as_str);
                let params = match url_filter {
                    Some(u) => json!({ "urls": [u] }),
                    None => json!({}),
                };
                let res = self.call("Network.getCookies", params, timeout).await?;
                let mut cookies = res
                    .get("cookies")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                if let Some(domain) = domain_filter {
                    filter_cookies_by_domain(&mut cookies, domain);
                }
                Value::Array(cookies)
            }
            "screenshot" => {
                let format = cmd
                    .extra
                    .get("format")
                    .and_then(Value::as_str)
                    .unwrap_or("png");
                let mut params = serde_json::Map::new();
                params.insert("format".to_string(), json!(format));
                if let Some(q) = cmd.extra.get("quality").and_then(Value::as_u64) {
                    params.insert("quality".to_string(), json!(q));
                }
                if let Some(fp) = cmd.extra.get("fullPage").and_then(Value::as_bool) {
                    params.insert("captureBeyondViewport".to_string(), json!(fp));
                }
                let res = self
                    .call("Page.captureScreenshot", Value::Object(params), timeout)
                    .await?;
                res.get("data")
                    .and_then(Value::as_str)
                    .map(|s| Value::String(s.to_string()))
                    .ok_or_else(|| WebCliError::CommandExecution {
                        code: "cdp_error".to_string(),
                        message: "Page.captureScreenshot did not return base64 'data'".to_string(),
                        hint: None,
                    })?
            }
            "network-capture-start" => {
                let pattern = cmd
                    .extra
                    .get("pattern")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                {
                    let mut st = self.state.lock().unwrap();
                    st.capturing = true;
                    st.capture_pattern = pattern;
                    st.captured.clear();
                }
                if let Err(err) = self.call("Network.enable", json!({}), timeout).await {
                    let mut st = self.state.lock().unwrap();
                    st.capturing = false;
                    return Err(err);
                }
                json!({ "started": true })
            }
            "network-capture-read" => {
                let pattern = cmd
                    .extra
                    .get("pattern")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let retain_incomplete = cmd
                    .extra
                    .get("retainIncomplete")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let entries: Vec<CapturedNetworkEntry> = {
                    let mut st = self.state.lock().unwrap();
                    let active_pat = pattern.or_else(|| st.capture_pattern.clone());
                    let matched: Vec<CapturedNetworkEntry> = st
                        .captured
                        .iter()
                        .filter(|e| {
                            active_pat
                                .as_deref()
                                .map(|p| e.url.contains(p))
                                .unwrap_or(true)
                        })
                        .cloned()
                        .collect();
                    if retain_incomplete {
                        st.captured.retain(|e| !e.completed);
                    } else {
                        st.captured.clear();
                    }
                    matched
                };
                self.collect_network_entries(None, entries).await
            }
            "cdp" => {
                let method = cmd
                    .cdp_method
                    .as_deref()
                    .ok_or_else(|| WebCliError::Argument("cdp action requires 'cdpMethod'".to_string()))?;
                let params = cmd.cdp_params.clone().unwrap_or_else(|| json!({}));
                self.call(method, params, timeout).await?
            }
            "insert-text" => {
                let text = cmd
                    .extra
                    .get("text")
                    .and_then(Value::as_str)
                    .ok_or_else(|| WebCliError::Argument("insert-text requires 'text'".to_string()))?;
                self.call("Input.insertText", json!({ "text": text }), timeout)
                    .await?;
                json!({ "inserted": true })
            }
            "set-file-input" => {
                let selector = cmd
                    .extra
                    .get("selector")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        WebCliError::Argument("set-file-input requires 'selector'".to_string())
                    })?;
                let files = cmd.files.clone().unwrap_or_default();
                let doc = self.call("DOM.getDocument", json!({}), timeout).await?;
                let root_id = doc
                    .get("root")
                    .and_then(|r| r.get("nodeId"))
                    .and_then(Value::as_u64)
                    .ok_or_else(|| WebCliError::CommandExecution {
                        code: "cdp_error".to_string(),
                        message: "DOM.getDocument did not return root nodeId".to_string(),
                        hint: None,
                    })?;
                let queried = self
                    .call(
                        "DOM.querySelector",
                        json!({ "nodeId": root_id, "selector": selector }),
                        timeout,
                    )
                    .await?;
                let node_id = queried
                    .get("nodeId")
                    .and_then(Value::as_u64)
                    .filter(|&id| id > 0)
                    .ok_or_else(|| WebCliError::CommandExecution {
                        code: "element_not_found".to_string(),
                        message: format!("No element matched selector '{selector}'"),
                        hint: None,
                    })?;
                self.call(
                    "DOM.setFileInputFiles",
                    json!({ "nodeId": node_id, "files": files }),
                    timeout,
                )
                .await?;
                json!({ "count": files.len() })
            }
            "lease-release" | "close-owned-tab" | "close-window" => json!({ "ok": true }),
            other => {
                return Err(WebCliError::UnsupportedCapability {
                    site: "cdp".to_string(),
                    command: other.to_string(),
                    reason: format!("DirectCdpTransport does not support action '{other}'"),
                });
            }
        };

        Ok(DaemonResult::ok(&cmd.id, Some(data), None))
    }
}

/// `diting`'s `Storage.getCookies` strips leading dots from domain cookies and omits `hostOnly`.
/// Restore the leading dot unless `hostOnly: true` is explicitly set so OpenCLI's JS `cookiesForUrl`
/// matches parent-domain cookies (e.g. `zhihu.com` -> `www.zhihu.com`, `reddit.com` -> `www.reddit.com`).
fn normalize_diting_cookie_domain(cookie: &mut Value) {
    if cookie.get("hostOnly").and_then(Value::as_bool) == Some(true) {
        return;
    }
    let Some(raw) = cookie.get("domain").and_then(Value::as_str) else {
        return;
    };
    if !raw.is_empty()
        && !raw.starts_with('.')
        && raw.contains('.')
        && raw.parse::<std::net::IpAddr>().is_err()
    {
        let dotted = format!(".{raw}");
        if let Some(obj) = cookie.as_object_mut() {
            obj.insert("domain".to_string(), Value::String(dotted));
        }
    }
}

fn filter_cookies_by_domain(cookies: &mut Vec<Value>, domain: &str) {
    let target = domain.trim_start_matches('.').to_ascii_lowercase();
    cookies.retain(|c| {
        c.get("domain")
            .and_then(Value::as_str)
            .map(|d| {
                let norm = d.trim_start_matches('.').to_ascii_lowercase();
                norm == target || norm.ends_with(&format!(".{target}"))
            })
            .unwrap_or(false)
    });
}

fn cookie_matches_url(cookie: &Value, host: &str, path: &str, is_https: bool) -> bool {
    if cookie.get("secure").and_then(Value::as_bool).unwrap_or(false) && !is_https {
        return false;
    }
    let Some(raw_domain) = cookie.get("domain").and_then(Value::as_str) else {
        return false;
    };
    let host_only = cookie.get("hostOnly").and_then(Value::as_bool) == Some(true);
    let norm = raw_domain.trim_start_matches('.').to_ascii_lowercase();
    if norm.is_empty() {
        return false;
    }
    // `diting` strips leading dots in `Storage.getCookies` and omits `hostOnly`;
    // only restrict to exact host match when `hostOnly: true` is explicitly set.
    let domain_match = if host_only {
        host == norm
    } else {
        host == norm || host.ends_with(&format!(".{norm}"))
    };
    if !domain_match {
        return false;
    }
    let cookie_path = cookie.get("path").and_then(Value::as_str).unwrap_or("/");
    cookie_path.is_empty()
        || path == cookie_path
        || (path.starts_with(cookie_path)
            && (cookie_path.ends_with('/')
                || path.as_bytes().get(cookie_path.len()) == Some(&b'/')))
}

fn flatten_frame_tree(tree: &Value) -> Vec<Value> {
    fn walk(node: &Value, out: &mut Vec<Value>) {
        if let Some(frame) = node.get("frame") {
            let idx = out.len();
            out.push(json!({
                "index": idx,
                "id": frame.get("id").cloned().unwrap_or(Value::Null),
                "parentId": frame.get("parentId").cloned().unwrap_or(Value::Null),
                "name": frame.get("name").and_then(Value::as_str).unwrap_or(""),
                "url": frame.get("url").and_then(Value::as_str).unwrap_or(""),
            }));
        }
        if let Some(children) = node.get("childFrames").and_then(Value::as_array) {
            for child in children {
                walk(child, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(tree, &mut out);
    out
}

fn record_network_event(captured: &mut Vec<CapturedNetworkEntry>, method: &str, params: &Value) {
    match method {
        "Network.requestWillBeSent" => {
            let Some(req_id) = params.get("requestId").and_then(Value::as_str) else {
                return;
            };
            let url = params
                .get("request")
                .and_then(|r| r.get("url"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let req_method = params
                .get("request")
                .and_then(|r| r.get("method"))
                .and_then(Value::as_str)
                .unwrap_or("GET")
                .to_string();
            captured.push(CapturedNetworkEntry {
                request_id: req_id.to_string(),
                url,
                method: req_method,
                status: None,
                mime_type: None,
                completed: false,
            });
        }
        "Network.responseReceived" => {
            if let Some(req_id) = params.get("requestId").and_then(Value::as_str) {
                if let Some(entry) = captured.iter_mut().find(|e| e.request_id == req_id) {
                    entry.status = params
                        .get("response")
                        .and_then(|r| r.get("status"))
                        .and_then(Value::as_u64)
                        .map(|s| s as u16);
                    entry.mime_type = params
                        .get("response")
                        .and_then(|r| r.get("mimeType"))
                        .and_then(Value::as_str)
                        .map(str::to_string);
                }
            }
        }
        "Network.loadingFinished" => {
            if let Some(req_id) = params.get("requestId").and_then(Value::as_str) {
                if let Some(entry) = captured.iter_mut().find(|e| e.request_id == req_id) {
                    entry.completed = true;
                }
            }
        }
        _ => {}
    }
}

fn handle_cdp_event(
    state: &Arc<Mutex<CdpState>>,
    session_id: Option<&str>,
    method: &str,
    params: Option<&Value>,
) {
    let Some(params) = params else {
        return;
    };
    let mut st = state.lock().unwrap();
    if method == "Target.targetDestroyed" {
        if let Some(tid) = params.get("targetId").and_then(Value::as_str) {
            st.pool.remove_target(tid);
        }
        return;
    }

    if let Some(sid) = session_id {
        let Some(tid) = st.pool.session_to_target.get(sid).cloned() else {
            return;
        };
        let Some(entry) = st.pool.targets.get_mut(&tid) else {
            return;
        };
        if method == "Page.frameNavigated" {
            if let Some(frame) = params.get("frame") {
                if frame.get("parentId").is_none() {
                    if let Some(url) = frame.get("url").and_then(Value::as_str) {
                        if !url.is_empty() {
                            entry.url = url.to_string();
                            entry.nav_seq = entry.nav_seq.wrapping_add(1);
                        }
                    }
                }
            }
            return;
        }
        if entry.capturing {
            record_network_event(&mut entry.captured, method, params);
        }
        return;
    }

    if st.capturing {
        record_network_event(&mut st.captured, method, params);
    }
}

async fn resolve_cdp_ws_url(endpoint: &str, timeout: Duration) -> Result<String, WebCliError> {
    if endpoint.starts_with("ws://") || endpoint.starts_with("wss://") {
        return Ok(endpoint.to_string());
    }
    let base = endpoint.trim_end_matches('/');
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(timeout)
        .build()
        .map_err(|e| WebCliError::Other(e.to_string()))?;

    // Prefer a page target from /json/list, falling back to /json/version
    if let Ok(resp) = client.get(format!("{base}/json/list")).send().await {
        if resp.status().is_success() {
            if let Ok(targets) = resp.json::<Vec<Value>>().await {
                if let Some(ws) = targets
                    .iter()
                    .find(|t| t.get("type").and_then(Value::as_str) == Some("page"))
                    .and_then(|t| t.get("webSocketDebuggerUrl"))
                    .and_then(Value::as_str)
                {
                    return Ok(ws.to_string());
                }
            }
        }
    }

    let resp = client
        .get(format!("{base}/json/version"))
        .send()
        .await
        .map_err(|err| WebCliError::BrowserConnect {
            kind: BrowserConnectKind::DaemonUnavailable,
            message: format!("Failed to query CDP endpoint '{endpoint}': {err}"),
            hint: None,
        })?;
    let val: Value = resp
        .json()
        .await
        .map_err(|e| WebCliError::Other(format!("Invalid CDP /json/version JSON: {e}")))?;
    val.get("webSocketDebuggerUrl")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| WebCliError::BrowserConnect {
            kind: BrowserConnectKind::DaemonUnavailable,
            message: format!("CDP endpoint '{endpoint}' did not return webSocketDebuggerUrl"),
            hint: None,
        })
}
