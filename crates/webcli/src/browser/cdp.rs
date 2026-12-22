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

struct CdpState {
    pending: HashMap<u64, oneshot::Sender<Result<Value, String>>>,
    capturing: bool,
    capture_pattern: Option<String>,
    captured: Vec<CapturedNetworkEntry>,
}

/// Minimal direct Chrome DevTools Protocol (`tokio-tungstenite`) transport
/// for headless / remote Chrome environments without the Browser Bridge extension.
pub struct DirectCdpTransport {
    endpoint: String,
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
        let state = Arc::new(Mutex::new(CdpState {
            pending: HashMap::new(),
            capturing: false,
            capture_pattern: None,
            captured: Vec::new(),
        }));

        let state_reader = Arc::clone(&state);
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
                                handle_cdp_event(&state_reader, method, val.get("params"));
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

            writer.abort();
            let mut st = state_reader.lock().unwrap();
            for (_, tx) in st.pending.drain() {
                let _ = tx.send(Err("CDP connection closed".to_string()));
            }
        });

        Ok(Arc::new(Self {
            endpoint: endpoint.to_string(),
            next_id: AtomicU64::new(1),
            mute_script_installed: AtomicBool::new(false),
            out_tx,
            state,
            reader_task: Mutex::new(Some(task)),
        }))
    }

    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    pub fn close_nonblocking(&self) {
        let _ = self.out_tx.send(Message::Close(None));
        if let Some(handle) = self.reader_task.lock().unwrap().take() {
            handle.abort();
        }
    }

    /// Issue a raw CDP JSON-RPC call and await its result within `timeout`.
    pub async fn call(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, WebCliError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        {
            self.state.lock().unwrap().pending.insert(id, tx);
        }

        let payload = json!({
            "id": id,
            "method": method,
            "params": params,
        });
        if self
            .out_tx
            .send(Message::Text(payload.to_string().into()))
            .is_err()
        {
            self.state.lock().unwrap().pending.remove(&id);
            return Err(WebCliError::BrowserConnect {
                kind: BrowserConnectKind::ProfileDisconnected,
                message: "CDP WebSocket is closed.".to_string(),
                hint: None,
            });
        }

        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(Ok(val))) => Ok(val),
            Ok(Ok(Err(msg))) => Err(WebCliError::CommandExecution {
                code: "cdp_error".to_string(),
                message: msg,
                hint: None,
            }),
            Ok(Err(_)) => Err(WebCliError::UnknownOutcome {
                code: "detached_mid_command".to_string(),
                message: format!("CDP connection dropped during {method}"),
            }),
            Err(_) => {
                self.state.lock().unwrap().pending.remove(&id);
                Err(WebCliError::UnknownOutcome {
                    code: "cdp_timeout".to_string(),
                    message: format!("CDP method {method} timed out after {}s", timeout.as_secs()),
                })
            }
        }
    }

    /// Dispatch a `DaemonCommand` over direct CDP, supporting core browser actions.
    pub async fn dispatch(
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

                let mut out = Vec::with_capacity(entries.len());
                for e in entries {
                    let body_resp = if e.completed {
                        self.call(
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

fn handle_cdp_event(state: &Arc<Mutex<CdpState>>, method: &str, params: Option<&Value>) {
    let Some(params) = params else {
        return;
    };
    let mut st = state.lock().unwrap();
    if !st.capturing {
        return;
    }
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
            st.captured.push(CapturedNetworkEntry {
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
                if let Some(entry) = st.captured.iter_mut().find(|e| e.request_id == req_id) {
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
                if let Some(entry) = st.captured.iter_mut().find(|e| e.request_id == req_id) {
                    entry.completed = true;
                }
            }
        }
        _ => {}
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
