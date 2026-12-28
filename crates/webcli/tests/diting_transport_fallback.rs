//! Integration tests for `DitingWithExtensionFallback` 2-tier transport,
//! non-fatal L2 probing, WAF classifier, L1->L2 fallback, cookie backfill,
//! write `UnknownOutcome` safety, and `build_with_transport` bypass.

use axum::extract::ws::{Message as AxumWsMsg, WebSocketUpgrade};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::StreamExt;
use serde_json::{json, Value};
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::TcpListener;
use webcli::browser::{CookieStore, CurrentPointer, DitingUpdater};
use webcli::config::{
    AccessPolicy, BridgeCommandRequest, BridgeCommandResponse, BridgeMode, BrowserCommandBridge,
    CallRequest, SiteSlotPolicy, WebCliBuilder, WebCliConfig,
};
use webcli::error::WebCliError;
use webcli::{is_waf_or_captcha_error, AuthLoginOptions, AuthStatusMode, AuthStatusOptions};

/// Writes an isolated mock `diting` script under `<state_dir>/diting/versions/0.18.2/diting`
/// and registers `<state_dir>/diting/current.json` so parallel tests never race on env vars.
#[cfg(unix)]
fn install_mock_diting_sidecar(state_dir: &Path, ws_url: &str, version: &str) {
    use std::os::unix::fs::PermissionsExt;

    let ver_dir = state_dir.join("diting").join("versions").join(version);
    fs::create_dir_all(&ver_dir).unwrap();
    let bin = ver_dir.join("diting");
    let script = format!(
        r#"#!/bin/sh
if [ "$1" = "--version" ]; then
  echo "diting {version}"
  exit 0
fi
PORT="${{DITING_BIND##*:}}"
exec python3 -c "
import http.server, json
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path == '/health':
            b = json.dumps({{'status':'ok','version':'{version}'}}).encode()
        elif self.path == '/json/version':
            b = json.dumps({{'webSocketDebuggerUrl':'{ws_url}'}}).encode()
        else:
            self.send_response(404); self.end_headers(); return
        self.send_response(200)
        self.send_header('Content-Type','application/json')
        self.send_header('Content-Length', str(len(b)))
        self.end_headers()
        self.wfile.write(b)
    def log_message(self, *args): pass
http.server.HTTPServer(('127.0.0.1', int('$PORT')), H).serve_forever()
"
"#
    );
    fs::write(&bin, script.as_bytes()).unwrap();
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();

    let updater = DitingUpdater::new(state_dir);
    updater
        .write_current_pointer_atomic(&CurrentPointer {
            version: version.to_string(),
            binary_path: bin,
            sha256: "mock".to_string(),
            previous_version: None,
            previous_binary_path: None,
        })
        .unwrap();
}

#[derive(Clone, Default)]
struct CdpMockState {
    set_cookies_calls: Arc<Mutex<Vec<Value>>>,
    eval_mode: Arc<Mutex<String>>,
}

async fn start_mock_cdp_server(mode: &str) -> (String, CdpMockState, tokio::task::JoinHandle<()>) {
    let state = CdpMockState {
        set_cookies_calls: Arc::new(Mutex::new(Vec::new())),
        eval_mode: Arc::new(Mutex::new(mode.to_string())),
    };
    let st_c = state.clone();
    let app = Router::new().route(
        "/devtools/browser/mock",
        get(move |ws: WebSocketUpgrade| {
            let st = st_c.clone();
            async move { ws.on_upgrade(move |socket| handle_cdp_ws(socket, st)) }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("ws://{addr}/devtools/browser/mock"), state, handle)
}

async fn handle_cdp_ws(mut ws: axum::extract::ws::WebSocket, state: CdpMockState) {
    let mut target_seq = 1u64;
    while let Some(Ok(AxumWsMsg::Text(txt))) = ws.next().await {
        let msg: Value = match serde_json::from_str(&txt) {
            Ok(v) => v,
            Err(_) => continue,
        };
        let id = msg["id"].as_u64().unwrap_or(0);
        let method = msg["method"].as_str().unwrap_or("");
        let params = &msg["params"];
        let session_id = msg.get("sessionId").cloned();

        let result = match method {
            "Target.createTarget" => {
                let tid = format!("t_{target_seq}");
                target_seq += 1;
                json!({ "targetId": tid })
            }
            "Target.attachToTarget" => {
                let tid = params["targetId"].as_str().unwrap_or("t_1");
                json!({ "sessionId": format!("sid_{tid}") })
            }
            "Target.closeTarget" => json!({ "success": true }),
            "Page.enable" | "Page.addScriptToEvaluateOnNewDocument" | "Network.enable" => json!({}),
            "Page.navigate" => json!({ "frameId": "f1" }),
            "Page.getFrameTree" => json!({
                "frameTree": {
                    "frame": { "id": "f1", "url": "https://example.com/" },
                    "childFrames": []
                }
            }),
            "Storage.setCookies" => {
                if let Some(c) = params.get("cookies") {
                    state.set_cookies_calls.lock().unwrap().push(c.clone());
                }
                json!({})
            }
            "Storage.getCookies" => json!({ "cookies": [] }),
            "Runtime.evaluate" => {
                let expr = params["expression"].as_str().unwrap_or("");
                if expr == "location.href" {
                    json!({ "result": { "type": "string", "value": "https://example.com/" } })
                } else if expr.contains("window.__items")
                    || expr.contains("window.__post")
                    || expr.contains("window.__whoami")
                    || expr.contains("window.__login")
                {
                    let mode = state.eval_mode.lock().unwrap().clone();
                    match mode.as_str() {
                        "ok" => json!({
                            "result": {
                                "type": "object",
                                "value": [{ "id": "1", "title": "from-l1" }]
                            }
                        }),
                        "auth_required" => json!({
                            "result": {
                                "type": "object",
                                "value": { "logged_in": false }
                            }
                        }),
                        "waf" => json!({
                            "exceptionDetails": {
                                "text": "Error",
                                "exception": { "description": "cf-challenge detected" }
                            }
                        }),
                        "unknown_outcome" => {
                            // Drop CDP WebSocket mid-eval so DirectCdpTransport returns UnknownOutcome (detached_mid_command).
                            drop(ws);
                            break;
                        }
                        _ => json!({
                            "result": {
                                "type": "object",
                                "value": { "logged_in": true, "identity": "l1_user" }
                            }
                        }),
                    }
                } else {
                    json!({ "result": { "type": "undefined" } })
                }
            }
            _ => json!({}),
        };

        let mut resp = json!({ "id": id, "result": result });
        if let Some(sid) = session_id {
            resp["sessionId"] = sid;
        }
        if ws.send(AxumWsMsg::Text(resp.to_string().into())).await.is_err() {
            break;
        }
    }
}

#[derive(Clone, Default)]
struct L2Counters {
    exec_hits: Arc<AtomicUsize>,
    wait_download_hits: Arc<AtomicUsize>,
    lease_release_hits: Arc<AtomicUsize>,
}

async fn start_mock_l2_daemon(
    daemon_version: &str,
    ext_connected: bool,
    eval_value: Value,
    cookies: Value,
) -> (u16, L2Counters, tokio::task::JoinHandle<()>) {
    let counters = L2Counters::default();
    let cnt_c = counters.clone();
    let dv = daemon_version.to_string();
    let app = Router::new()
        .route(
            "/status",
            get(move || {
                let dv = dv.clone();
                async move {
                    Json(json!({
                        "ok": true,
                        "daemonVersion": dv,
                        "port": 0,
                        "extensionConnected": ext_connected,
                        "extensionVersion": "1.0.28",
                        "extensionCompatRange": ">=2.1.0",
                        "profiles": if ext_connected {
                            json!([{ "contextId": "default", "extensionConnected": true, "extensionVersion": "1.0.28", "lastSeenAt": 1 }])
                        } else {
                            json!([])
                        },
                        "contextId": if ext_connected { json!("default") } else { Value::Null },
                        "sessionLeases": []
                    }))
                }
            }),
        )
        .route(
            "/command",
            post(move |Json(cmd): Json<Value>| {
                let cnt = cnt_c.clone();
                let eval_value = eval_value.clone();
                let cookies = cookies.clone();
                async move {
                    let id = cmd["id"].clone();
                    let action = cmd["action"].as_str().unwrap_or("");
                    if action == "cookies" {
                        return Json(json!({ "id": id, "ok": true, "data": cookies }));
                    }
                    if action == "navigate" {
                        return Json(json!({
                            "id": id,
                            "ok": true,
                            "page": "tab_l2",
                            "data": { "url": cmd["url"], "frameId": "f1", "timedOut": false }
                        }));
                    }
                    if action == "wait-download" {
                        cnt.wait_download_hits.fetch_add(1, Ordering::SeqCst);
                        return Json(json!({
                            "id": id,
                            "ok": true,
                            "data": { "filename": "downloaded.csv", "ok": true }
                        }));
                    }
                    if action == "lease-release" {
                        cnt.lease_release_hits.fetch_add(1, Ordering::SeqCst);
                        return Json(json!({ "id": id, "ok": true, "data": {} }));
                    }
                    if action == "exec" {
                        cnt.exec_hits.fetch_add(1, Ordering::SeqCst);
                        return Json(json!({ "id": id, "ok": true, "data": eval_value }));
                    }
                    Json(json!({ "id": id, "ok": true, "data": {} }))
                }
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (port, counters, handle)
}

fn write_test_adapter(ext_dir: &Path, site: &str, cmd: &str, body_js: &str) {
    let site_dir = ext_dir.join(site);
    fs::create_dir_all(&site_dir).unwrap();
    let js = format!(
        r#"import {{ cli, Strategy }} from '@jackwener/opencli/registry';
cli({{
  site: '{site}',
  name: '{cmd}',
  description: 'test adapter',
  domain: 'example.com',
  strategy: Strategy.COOKIE,
  access: 'read',
  browser: true,
  args: [],
  columns: ['id', 'title'],
  func: async (page, kwargs) => {{
    {body_js}
  }},
}});
"#
    );
    fs::write(site_dir.join(format!("{cmd}.js")), js).unwrap();
}

fn write_test_auth_adapter(ext_dir: &Path, site: &str) {
    let site_dir = ext_dir.join(site);
    fs::create_dir_all(&site_dir).unwrap();
    fs::write(
        site_dir.join("whoami.js"),
        format!(
            r#"import {{ cli, Strategy }} from '@jackwener/opencli/registry';
cli({{
  site: '{site}',
  name: 'whoami',
  description: 'test whoami',
  domain: 'example.com',
  strategy: Strategy.COOKIE,
  access: 'read',
  browser: true,
  args: [],
  func: async (page) => {{
    const res = await page.evaluate('window.__whoami');
    if (res && res.logged_in === false) {{
      const e = new Error('login required');
      e.code = 'AUTH_REQUIRED';
      e.domain = 'example.com';
      throw e;
    }}
    return res;
  }},
}});
"#
        ),
    )
    .unwrap();
    fs::write(
        site_dir.join("login.js"),
        format!(
            r#"import {{ cli, Strategy }} from '@jackwener/opencli/registry';
cli({{
  site: '{site}',
  name: 'login',
  description: 'test login',
  domain: 'example.com',
  strategy: Strategy.COOKIE,
  access: 'write',
  browser: true,
  args: [],
  func: async (page) => {{
    return await page.evaluate('window.__login');
  }},
}});
"#
        ),
    )
    .unwrap();
}

#[test]
fn defaults_use_diting_with_extension_fallback_and_auto_update_false() {
    let cfg = WebCliConfig::default();
    assert_eq!(cfg.bridge_mode, BridgeMode::DitingWithExtensionFallback);
    let b = WebCliBuilder::new().into_config();
    assert_eq!(b.bridge_mode, BridgeMode::DitingWithExtensionFallback);
}

#[test]
fn waf_classifier_ignores_generic_403_429_substrings() {
    let positive_cases = [
        WebCliError::LoginWall {
            status: 403,
            url: "https://x.com".to_string(),
            body_preview: "cf-challenge detected".to_string(),
        },
        WebCliError::CommandExecution {
            code: "err".to_string(),
            message: "Turnstile verification required".to_string(),
            hint: None,
        },
        WebCliError::CommandExecution {
            code: "err".to_string(),
            message: "Please verify you are human".to_string(),
            hint: None,
        },
        WebCliError::CommandExecution {
            code: "challenge_detected".to_string(),
            message: "blocked".to_string(),
            hint: None,
        },
        WebCliError::CommandExecution {
            code: "err".to_string(),
            message: "risk_control triggered".to_string(),
            hint: None,
        },
        WebCliError::CommandExecution {
            code: "err".to_string(),
            message: "DataDome anti-bot".to_string(),
            hint: None,
        },
    ];
    for err in &positive_cases {
        assert!(is_waf_or_captcha_error(err), "expected WAF match for {err}");
    }

    let negative_cases = [
        WebCliError::CommandExecution {
            code: "http_403".to_string(),
            message: "HTTP 403 forbidden".to_string(),
            hint: None,
        },
        WebCliError::CommandExecution {
            code: "http_429".to_string(),
            message: "429 Too Many Requests".to_string(),
            hint: None,
        },
        WebCliError::CommandExecution {
            code: "denied".to_string(),
            message: "access denied".to_string(),
            hint: None,
        },
    ];
    for err in &negative_cases {
        assert!(
            !is_waf_or_captcha_error(err),
            "expected NO WAF match for {err}"
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn transport_bridge_status_keeps_l1_connected_when_l2_port_incompatible() {
    let tmp = tempfile::tempdir().unwrap();
    let (ws_url, _cdp_state, cdp_srv) = start_mock_cdp_server("ok").await;
    install_mock_diting_sidecar(tmp.path(), &ws_url, "0.18.2");

    // Incompatible external daemon on bridge_port
    let (l2_port, _hits, l2_srv) = start_mock_l2_daemon("1.0.0", true, json!([]), json!([])).await;

    let webcli = WebCliBuilder::new()
        .state_dir(tmp.path())
        .bridge_port(l2_port)
        .disable_builtins(true)
        .open_extension_store_on_missing(false)
        .connect_timeout(Duration::from_secs(5))
        .build()
        .unwrap();

    assert!(!webcli.diting_auto_update());
    webcli.set_diting_auto_update(true);
    assert!(webcli.diting_auto_update());
    webcli.set_diting_auto_update(false);

    // Wait for L1 sidecar prewarm
    let mut st = webcli.bridge_status().await.unwrap();
    for _ in 0..40 {
        if st.diting_running {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        st = webcli.bridge_status().await.unwrap();
    }

    assert!(st.diting_running, "L1 diting should be running");
    assert!(st.connected, "connected must stay true when L1 is healthy");
    assert!(!st.extension_connected, "incompatible L2 must degrade to false");
    assert_eq!(st.diting_version.as_deref(), Some("0.18.2"));
    assert_eq!(st.mode, "diting");

    webcli.shutdown_nonblocking();
    cdp_srv.abort();
    l2_srv.abort();
}

#[cfg(unix)]
#[tokio::test]
async fn tier_fallback_routes_auth_waf_and_unsupported_to_l2_and_backfills_cookies() {
    let tmp = tempfile::tempdir().unwrap();
    let ext_dir = tmp.path().join("ext");
    write_test_adapter(
        &ext_dir,
        "fbtest",
        "fetch",
        "return await page.evaluate('window.__items');",
    );
    write_test_adapter(
        &ext_dir,
        "fbtest",
        "dl",
        "return await page.waitForDownload('', 1000);",
    );
    write_test_adapter(
        &ext_dir,
        "fbtest",
        "autherr",
        "const e = new Error('login required'); e.code = 'AUTH_REQUIRED'; e.domain = 'example.com'; throw e;",
    );
    write_test_adapter(
        &ext_dir,
        "fbtest",
        "waferr",
        "throw new Error('cf-challenge detected');",
    );

    let (ws_url, cdp_state, cdp_srv) = start_mock_cdp_server("ok").await;
    install_mock_diting_sidecar(tmp.path(), &ws_url, "0.18.2");

    let (l2_port, l2_hits, l2_srv) = start_mock_l2_daemon(
        "2.1.0",
        true,
        json!([{ "id": "2", "title": "from-l2" }]),
        json!([{
            "name": "session_token",
            "value": "fresh_l2_tok",
            "domain": ".example.com",
            "path": "/",
            "sameSite": "unspecified",
            "secure": true,
            "httpOnly": true
        }]),
    )
    .await;

    let webcli = WebCliBuilder::new()
        .state_dir(tmp.path())
        .external_adapters_dir(&ext_dir)
        .bridge_port(l2_port)
        .disable_builtins(true)
        .open_extension_store_on_missing(false)
        .connect_timeout(Duration::from_secs(5))
        .build()
        .unwrap();

    // 1. UnsupportedCapability (wait-download on L1) falls back to L2 and succeeds
    let res_dl = webcli.call("fbtest", "dl", json!({})).await.unwrap();
    assert_eq!(res_dl.data["filename"], json!("downloaded.csv"));
    assert!(
        l2_hits.wait_download_hits.load(Ordering::SeqCst) >= 1,
        "wait-download must fall back to L2"
    );

    // 2. WAF / auth error via L1 CDP eval succeeds when L2 returns data and backfills cookies
    let ck_before = cdp_state.set_cookies_calls.lock().unwrap().len();
    *cdp_state.eval_mode.lock().unwrap() = "waf".to_string();
    let res_waf = webcli.call("fbtest", "fetch", json!({})).await.unwrap();
    assert_eq!(res_waf.data, json!([{ "id": "2", "title": "from-l2" }]));
    assert!(l2_hits.exec_hits.load(Ordering::SeqCst) >= 1);

    // Cookies were persisted to cookies.json (0600) and replayed into L1 Storage.setCookies
    let store = CookieStore::new(tmp.path());
    let saved = store.load();
    assert!(saved.iter().any(|c| c.name == "session_token" && c.same_site.is_none()));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(store.path()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
    let ck_calls = cdp_state.set_cookies_calls.lock().unwrap();
    assert!(
        ck_calls.len() > ck_before
            && ck_calls[ck_before..]
                .iter()
                .any(|v| v.to_string().contains("fresh_l2_tok")),
        "L2 WAF fallback cookies must be backfilled to L1 Storage.setCookies"
    );
    drop(ck_calls);

    webcli.shutdown().await.unwrap();
    cdp_srv.abort();
    l2_srv.abort();
}

#[cfg(unix)]
#[tokio::test]
async fn tier_fallback_skips_l2_on_write_unknown_outcome_and_keeps_release_on_l1() {
    let tmp = tempfile::tempdir().unwrap();
    let ext_dir = tmp.path().join("ext");
    let site_dir = ext_dir.join("wtest");
    fs::create_dir_all(&site_dir).unwrap();
    fs::write(
        site_dir.join("post.js"),
        r#"import { cli, Strategy } from '@jackwener/opencli/registry';
cli({
  site: 'wtest',
  name: 'post',
  description: 'write command',
  domain: 'example.com',
  strategy: Strategy.COOKIE,
  access: 'write',
  browser: true,
  args: [],
  func: async (page) => {
    return await page.evaluate('window.__post');
  },
});
"#,
    )
    .unwrap();

    let (ws_url, cdp_state, cdp_srv) = start_mock_cdp_server("unknown_outcome").await;
    install_mock_diting_sidecar(tmp.path(), &ws_url, "0.18.2");

    let (l2_port, l2_hits, l2_srv) = start_mock_l2_daemon(
        "2.1.0",
        true,
        json!({ "ok": true }),
        json!([]),
    )
    .await;

    let webcli = WebCliBuilder::new()
        .state_dir(tmp.path())
        .external_adapters_dir(&ext_dir)
        .bridge_port(l2_port)
        .access_policy(AccessPolicy::ReadWrite)
        .disable_builtins(true)
        .open_extension_store_on_missing(false)
        .site_slot(
            "wtest",
            SiteSlotPolicy {
                pool_size: 1,
                min_interval_ms: 0,
                max_interval_ms: 0,
            },
        )
        .connect_timeout(Duration::from_secs(5))
        .build()
        .unwrap();

    let err = webcli.call("wtest", "post", json!({})).await.unwrap_err();
    assert!(err.is_outcome_unknown(), "expected unknown outcome, got {err}");
    assert_eq!(
        l2_hits.exec_hits.load(Ordering::SeqCst),
        0,
        "MUST NOT replay write command on L2 after UnknownOutcome"
    );

    // Offline build_with_transport bypasses tier fallback completely
    struct DummyBridge(Arc<AtomicBool>);
    impl BrowserCommandBridge for DummyBridge {
        fn send_command(
            &self,
            _req: BridgeCommandRequest,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<BridgeCommandResponse, WebCliError>> + Send>,
        > {
            self.0.store(true, Ordering::SeqCst);
            Box::pin(async {
                Ok(BridgeCommandResponse {
                    data: json!([{ "id": "off", "title": "offline" }]),
                    page: None,
                })
            })
        }
    }
    let called = Arc::new(AtomicBool::new(false));
    let offline_cli = WebCliBuilder::new()
        .state_dir(tmp.path())
        .external_adapters_dir(&ext_dir)
        .disable_builtins(true)
        .access_policy(AccessPolicy::ReadWrite)
        .build_with_transport(Arc::new(DummyBridge(Arc::clone(&called))))
        .unwrap();
    let res = offline_cli
        .call_with_options(CallRequest::new("wtest", "post", json!({})))
        .await
        .unwrap();
    assert!(called.load(Ordering::SeqCst));
    assert_eq!(res.data, json!([{ "id": "off", "title": "offline" }]));

    // Restore OK mode and verify an L1 pooled write releases strictly on L1 (0 L2 lease-release calls)
    let tmp_ok = tempfile::tempdir().unwrap();
    let (ws_ok, _cdp_ok_state, cdp_ok_srv) = start_mock_cdp_server("ok").await;
    install_mock_diting_sidecar(tmp_ok.path(), &ws_ok, "0.18.2");
    let ok_cli = WebCliBuilder::new()
        .state_dir(tmp_ok.path())
        .external_adapters_dir(&ext_dir)
        .bridge_port(l2_port)
        .access_policy(AccessPolicy::ReadWrite)
        .disable_builtins(true)
        .open_extension_store_on_missing(false)
        .site_slot(
            "wtest",
            SiteSlotPolicy {
                pool_size: 1,
                min_interval_ms: 0,
                max_interval_ms: 0,
            },
        )
        .connect_timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let ok_res = ok_cli.call("wtest", "post", json!({})).await.unwrap();
    assert_eq!(ok_res.data, json!([{ "id": "1", "title": "from-l1" }]));
    assert_eq!(
        l2_hits.lease_release_hits.load(Ordering::SeqCst),
        0,
        "L1 write release_known must NOT hit L2"
    );

    ok_cli.shutdown_nonblocking();
    cdp_ok_srv.abort();
    *cdp_state.eval_mode.lock().unwrap() = "ok".to_string();
    webcli.shutdown_nonblocking();
    cdp_srv.abort();
    l2_srv.abort();
}

#[cfg(unix)]
#[tokio::test]
async fn auth_runner_uses_tier_fallback_and_login_uses_l2() {
    let tmp = tempfile::tempdir().unwrap();
    let ext_dir = tmp.path().join("ext");
    write_test_auth_adapter(&ext_dir, "authtest");

    let (ws_url, cdp_state, cdp_srv) = start_mock_cdp_server("auth_required").await;
    install_mock_diting_sidecar(tmp.path(), &ws_url, "0.18.2");

    let (l2_port, l2_hits, l2_srv) = start_mock_l2_daemon(
        "2.1.0",
        true,
        json!({ "logged_in": true, "identity": "l2_user" }),
        json!([{
            "name": "auth_ck",
            "value": "val",
            "domain": "example.com",
            "path": "/"
        }]),
    )
    .await;

    let webcli = WebCliBuilder::new()
        .state_dir(tmp.path())
        .external_adapters_dir(&ext_dir)
        .bridge_port(l2_port)
        .disable_builtins(true)
        .open_extension_store_on_missing(false)
        .connect_timeout(Duration::from_secs(5))
        .build()
        .unwrap();

    // auth_status falls back from L1 AuthRequired -> L2 logged_in
    let rows = webcli
        .auth_status(AuthStatusOptions {
            sites: Some(vec!["authtest".to_string()]),
            mode: AuthStatusMode::Full,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].logged_in, Some(true), "row={:?}", rows[0]);
    assert_eq!(rows[0].identity, "l2_user");
    assert!(l2_hits.exec_hits.load(Ordering::SeqCst) >= 1);

    // auth_login routes directly to L2 and backfills cookies
    let before = l2_hits.exec_hits.load(Ordering::SeqCst);
    let ck_before = cdp_state.set_cookies_calls.lock().unwrap().len();
    let login_res = webcli
        .auth_login("authtest", AuthLoginOptions::default())
        .await
        .unwrap();
    assert!(login_res.logged_in);
    assert!(l2_hits.exec_hits.load(Ordering::SeqCst) > before);
    let ck_calls = cdp_state.set_cookies_calls.lock().unwrap();
    assert!(
        ck_calls.len() > ck_before
            && ck_calls[ck_before..]
                .iter()
                .any(|v| v.to_string().contains("auth_ck")),
        "auth_login must backfill L2 cookies to L1"
    );
    drop(ck_calls);

    webcli.shutdown_nonblocking();
    cdp_srv.abort();
    l2_srv.abort();
}

#[cfg(unix)]
#[tokio::test]
async fn multi_platform_auth_quickcheck_seeds_and_falls_back_to_l2() {
    let tmp = tempfile::tempdir().unwrap();
    let ext_dir = tmp.path().join("ext");
    let site_dir = ext_dir.join("quicktest");
    fs::create_dir_all(&site_dir).unwrap();
    fs::write(
        site_dir.join("whoami.js"),
        r#"import { cli, Strategy } from '@jackwener/opencli/registry';
cli({
  site: 'quicktest',
  name: 'whoami',
  description: 'test whoami with quickCheck',
  domain: 'example.com',
  strategy: Strategy.COOKIE,
  access: 'read',
  browser: true,
  args: [],
  authStatus: {
    quickCheck: async (page) => {
      return await page.evaluate('window.__whoami');
    },
  },
  func: async (page) => {
    return await page.evaluate('window.__whoami');
  },
});
"#,
    )
    .unwrap();

    // Pre-seed cookies.json for site A (other-site.example) only; site B (example.com) has no cookies yet.
    let store = CookieStore::new(tmp.path());
    store
        .merge_and_save_0600(&[webcli::browser::CanonicalCookie {
            name: "site_a_tok".to_string(),
            value: "keep_me".to_string(),
            domain: ".other-site.example".to_string(),
            path: "/".to_string(),
            secure: true,
            http_only: true,
            same_site: None,
            expires: None,
            host_only: None,
        }])
        .unwrap();
    assert!(!store.has_cookies_for_domains(&["example.com".to_string()]));

    let (ws_url, cdp_state, cdp_srv) = start_mock_cdp_server("auth_required").await;
    install_mock_diting_sidecar(tmp.path(), &ws_url, "0.18.2");

    // L2 is logged in for site B with fresh cookies
    let (l2_port, l2_hits, l2_srv) = start_mock_l2_daemon(
        "2.1.0",
        true,
        json!({ "logged_in": true, "identity": "l2_site_b" }),
        json!([{
            "name": "site_b_tok",
            "value": "fresh_b",
            "domain": "example.com",
            "path": "/"
        }]),
    )
    .await;

    let webcli = WebCliBuilder::new()
        .state_dir(tmp.path())
        .external_adapters_dir(&ext_dir)
        .bridge_port(l2_port)
        .disable_builtins(true)
        .open_extension_store_on_missing(false)
        .connect_timeout(Duration::from_secs(5))
        .build()
        .unwrap();

    // QuickCheck (returns Ok({ logged_in: false }) on L1) must still fall back to L2!
    let rows = webcli
        .auth_status(AuthStatusOptions {
            sites: Some(vec!["quicktest".to_string()]),
            mode: AuthStatusMode::Quick,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].logged_in, Some(true), "row={:?}", rows[0]);
    assert_eq!(rows[0].identity, "l2_site_b");
    assert!(l2_hits.exec_hits.load(Ordering::SeqCst) >= 1);

    // Site A cookie preserved AND site B cookie seeded/backfilled into cookies.json & L1 CDP
    let saved = store.load();
    assert!(saved.iter().any(|c| c.name == "site_a_tok" && c.value == "keep_me"));
    assert!(saved.iter().any(|c| c.name == "site_b_tok" && c.value == "fresh_b"));
    assert!(cdp_state
        .set_cookies_calls
        .lock()
        .unwrap()
        .iter()
        .any(|v| v.to_string().contains("fresh_b")));

    webcli.shutdown_nonblocking();
    cdp_srv.abort();
    l2_srv.abort();
}

#[cfg(unix)]
#[tokio::test]
async fn real_bundled_diting_binary_starts_connects_cdp_and_shuts_down() {
    let Some(triple) = webcli::browser::diting_updater::host_target_triple() else {
        eprintln!("skipping real_bundled_diting_binary smoke test: unsupported host triple");
        return;
    };
    let bin = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(format!("../../apps/desktop/src-tauri/binaries/diting-{triple}"));
    if !bin.is_file() {
        eprintln!("skipping real_bundled_diting_binary smoke test: {bin:?} not fetched");
        return;
    }

    let tmp = tempfile::tempdir().unwrap();
    let mgr = webcli::browser::DitingManager::new(tmp.path(), std::collections::HashMap::new());
    let ver = mgr
        .hot_swap(Some((bin, webcli::DitingBinarySource::Bundled)))
        .await
        .expect("real bundled diting sidecar must start and connect browser-level CDP");
    let (running, status_ver, source) = mgr.status();
    assert!(running, "real diting sidecar should report running");
    assert_eq!(status_ver.as_deref(), Some(ver.as_str()));
    assert_eq!(source, Some(webcli::DitingBinarySource::Bundled));
    assert!(tmp.path().join("diting/sidecar.pid").is_file());

    mgr.shutdown().await;
    assert!(!mgr.status().0);
    assert!(!tmp.path().join("diting/sidecar.pid").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn auth_login_imports_chrome_cookies_and_verifies_on_l1_when_l2_offline() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let ext_dir = tmp.path().join("ext");
    write_test_auth_adapter(&ext_dir, "ch2login");

    let (ws_url, cdp_state, cdp_srv) = start_mock_cdp_server("ok").await;

    // Install a mock diting sidecar that also serves Channel 2 /account/import_browser -> cookies.
    let ver_dir = tmp.path().join("diting").join("versions").join("0.18.2");
    fs::create_dir_all(&ver_dir).unwrap();
    let bin = ver_dir.join("diting");
    let script = format!(
        r#"#!/bin/sh
if [ "$1" = "--version" ]; then
  echo "diting 0.18.2"
  exit 0
fi
PORT="${{DITING_BIND##*:}}"
exec python3 -c "
import http.server, json
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path == '/health':
            b = json.dumps({{'status':'ok','version':'0.18.2'}}).encode()
        elif self.path == '/json/version':
            b = json.dumps({{'webSocketDebuggerUrl':'{ws_url}'}}).encode()
        elif self.path == '/session/mock-s/cookies':
            b = json.dumps({{'cookies':['z_c0=imported_tok; Domain=example.com; Path=/; Secure; HttpOnly; SameSite=Lax']}}).encode()
        else:
            self.send_response(404); self.end_headers(); return
        self.send_response(200)
        self.send_header('Content-Type','application/json')
        self.send_header('Content-Length', str(len(b)))
        self.end_headers()
        self.wfile.write(b)
    def do_POST(self):
        n = int(self.headers.get('Content-Length', '0'))
        if n > 0: self.rfile.read(n)
        if self.path == '/account/import_browser':
            b = json.dumps({{'imported':1}}).encode()
        elif self.path == '/session/create':
            b = json.dumps({{'session_id':'mock-s'}}).encode()
        else:
            self.send_response(404); self.end_headers(); return
        self.send_response(200)
        self.send_header('Content-Type','application/json')
        self.send_header('Content-Length', str(len(b)))
        self.end_headers()
        self.wfile.write(b)
    def log_message(self, *args): pass
http.server.HTTPServer(('127.0.0.1', int('$PORT')), H).serve_forever()
"
"#
    );
    fs::write(&bin, script.as_bytes()).unwrap();
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
    DitingUpdater::new(tmp.path())
        .write_current_pointer_atomic(&CurrentPointer {
            version: "0.18.2".to_string(),
            binary_path: bin,
            sha256: "mock".to_string(),
            previous_version: None,
            previous_binary_path: None,
        })
        .unwrap();

    // L2 Chrome Extension is disconnected (connected: false)
    let (l2_port, l2_hits, l2_srv) =
        start_mock_l2_daemon("2.1.0", false, json!({}), json!([])).await;

    let webcli = WebCliBuilder::new()
        .bridge_mode(BridgeMode::DitingWithExtensionFallback)
        .bridge_port(l2_port)
        .disable_builtins(true)
        .state_dir(tmp.path())
        .external_adapters_dir(&ext_dir)
        .connect_timeout(Duration::from_secs(4))
        .open_extension_store_on_missing(false)
        .build()
        .unwrap();

    let login = webcli
        .auth_login("ch2login", AuthLoginOptions::default())
        .await
        .expect("auth_login should import Chrome cookies via Channel 2 and verify on L1");
    assert!(login.logged_in);
    assert_eq!(login.site, "ch2login");
    assert_eq!(l2_hits.exec_hits.load(Ordering::SeqCst), 0);

    let saved = CookieStore::new(tmp.path()).load();
    assert!(
        saved
            .iter()
            .any(|c| c.name == "z_c0" && c.value == "imported_tok" && c.domain == ".example.com"),
        "expected imported cookie persisted with RFC 6265 leading dot: {saved:?}"
    );
    assert!(cdp_state
        .set_cookies_calls
        .lock()
        .unwrap()
        .iter()
        .any(|v| v.to_string().contains("imported_tok")));

    webcli.shutdown_nonblocking();
    cdp_srv.abort();
    l2_srv.abort();
}

#[cfg(unix)]
fn install_counting_mock_diting_sidecar(
    state_dir: &Path,
    ws_url: &str,
    version: &str,
    spawn_log: &Path,
) {
    use std::os::unix::fs::PermissionsExt;

    let ver_dir = state_dir.join("diting").join("versions").join(version);
    fs::create_dir_all(&ver_dir).unwrap();
    let bin = ver_dir.join("diting");
    let log_str = spawn_log.to_string_lossy();
    let script = format!(
        r#"#!/bin/sh
if [ "$1" = "--version" ]; then
  echo "diting {version}"
  exit 0
fi
echo "$$" >> "{log_str}"
PORT="${{DITING_BIND##*:}}"
exec python3 -c "
import http.server, json
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path == '/health':
            b = json.dumps({{'status':'ok','version':'{version}'}}).encode()
        elif self.path == '/json/version':
            b = json.dumps({{'webSocketDebuggerUrl':'{ws_url}'}}).encode()
        else:
            self.send_response(404); self.end_headers(); return
        self.send_response(200)
        self.send_header('Content-Type','application/json')
        self.send_header('Content-Length', str(len(b)))
        self.end_headers()
        self.wfile.write(b)
    def log_message(self, *args): pass
http.server.HTTPServer(('127.0.0.1', int('$PORT')), H).serve_forever()
"
"#
    );
    fs::write(&bin, script.as_bytes()).unwrap();
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();

    let updater = DitingUpdater::new(state_dir);
    updater
        .write_current_pointer_atomic(&CurrentPointer {
            version: version.to_string(),
            binary_path: bin,
            sha256: "mock".to_string(),
            previous_version: None,
            previous_binary_path: None,
        })
        .unwrap();
}

fn read_spawn_count(spawn_log: &Path) -> usize {
    fs::read_to_string(spawn_log)
        .map(|s| s.lines().filter(|l| !l.trim().is_empty()).count())
        .unwrap_or(0)
}

#[cfg(unix)]
#[tokio::test]
async fn unresponsive_diting_promise_timeout_auto_restarts_and_retries_read() {
    let tmp = tempfile::tempdir().unwrap();
    let ext_dir = tmp.path().join("ext");
    write_test_adapter(
        &ext_dir,
        "twitter",
        "bookmarks",
        "return await page.evaluate('window.__items');",
    );
    write_test_adapter(
        &ext_dir,
        "reddit",
        "saved",
        r#"try {
            return await page.evaluate('window.__items');
        } catch (err) {
            throw new Error('Reddit listing unavailable.');
        }"#,
    );

    let ws_conn_count = Arc::new(AtomicUsize::new(0));
    let conn_counter = Arc::clone(&ws_conn_count);
    let app = Router::new().route(
        "/devtools/browser/mock",
        get(move |ws: WebSocketUpgrade| {
            let conn_id = conn_counter.fetch_add(1, Ordering::SeqCst) + 1;
            async move {
                ws.on_upgrade(move |mut socket| async move {
                    let mut target_seq = 1u64;
                    while let Some(Ok(AxumWsMsg::Text(txt))) = socket.next().await {
                        let msg: Value = match serde_json::from_str(&txt) {
                            Ok(v) => v,
                            Err(_) => continue,
                        };
                        let id = msg["id"].as_u64().unwrap_or(0);
                        let method = msg["method"].as_str().unwrap_or("");
                        let params = &msg["params"];
                        let session_id = msg.get("sessionId").cloned();

                        if method == "Runtime.evaluate"
                            && params["expression"]
                                .as_str()
                                .unwrap_or("")
                                .contains("window.__items")
                            && (conn_id == 1 || conn_id == 3)
                        {
                            let mut err_resp = json!({
                                "id": id,
                                "error": {
                                    "code": -32000,
                                    "message": "Promise evaluation timed out"
                                }
                            });
                            if let Some(sid) = session_id {
                                err_resp["sessionId"] = sid;
                            }
                            let _ = socket
                                .send(AxumWsMsg::Text(err_resp.to_string().into()))
                                .await;
                            continue;
                        }

                        let result = match method {
                            "Target.createTarget" => {
                                let tid = format!("t_{target_seq}");
                                target_seq += 1;
                                json!({ "targetId": tid })
                            }
                            "Target.attachToTarget" => {
                                let tid = params["targetId"].as_str().unwrap_or("t_1");
                                json!({ "sessionId": format!("sid_{tid}") })
                            }
                            "Target.closeTarget" => json!({ "success": true }),
                            "Page.enable" | "Page.addScriptToEvaluateOnNewDocument" => json!({}),
                            "Page.navigate" => json!({ "frameId": "f1" }),
                            "Storage.setCookies" => json!({}),
                            "Storage.getCookies" => json!({ "cookies": [] }),
                            "Runtime.evaluate" => {
                                let expr = params["expression"].as_str().unwrap_or("");
                                if expr == "location.href" {
                                    json!({ "result": { "type": "string", "value": "https://example.com/" } })
                                } else {
                                    json!({
                                        "result": {
                                            "type": "object",
                                            "value": [{ "id": format!("conn-{conn_id}"), "title": "recovered" }]
                                        }
                                    })
                                }
                            }
                            _ => json!({}),
                        };
                        let mut resp = json!({ "id": id, "result": result });
                        if let Some(sid) = session_id {
                            resp["sessionId"] = sid;
                        }
                        if socket
                            .send(AxumWsMsg::Text(resp.to_string().into()))
                            .await
                            .is_err()
                        {
                            break;
                        }
                    }
                })
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let cdp_srv = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let ws_url = format!("ws://{addr}/devtools/browser/mock");

    let spawn_log = tmp.path().join("spawns.log");
    install_counting_mock_diting_sidecar(tmp.path(), &ws_url, "0.18.2", &spawn_log);
    CookieStore::new(tmp.path())
        .merge_and_save_0600(&[webcli::browser::CanonicalCookie {
            name: "sid".to_string(),
            value: "ok".to_string(),
            domain: ".example.com".to_string(),
            path: "/".to_string(),
            secure: true,
            http_only: true,
            same_site: None,
            expires: None,
            host_only: None,
        }])
        .unwrap();

    let (l2_port, _l2_hits, l2_srv) =
        start_mock_l2_daemon("2.1.0", false, json!({}), json!([])).await;

    let webcli = WebCliBuilder::new()
        .bridge_mode(BridgeMode::DitingWithExtensionFallback)
        .bridge_port(l2_port)
        .disable_builtins(true)
        .state_dir(tmp.path())
        .external_adapters_dir(&ext_dir)
        .connect_timeout(Duration::from_secs(5))
        .open_extension_store_on_missing(false)
        .build()
        .unwrap();

    let tw = webcli
        .call("twitter", "bookmarks", json!({}))
        .await
        .expect("twitter/bookmarks must recover after automatic diting restart");
    assert_eq!(tw.data, json!([{ "id": "conn-2", "title": "recovered" }]));
    assert_eq!(read_spawn_count(&spawn_log), 2);

    let rd = webcli
        .call("reddit", "saved", json!({}))
        .await
        .expect("reddit/saved must recover even when JS adapter re-wraps Promise timeout error");
    assert_eq!(rd.data, json!([{ "id": "conn-4", "title": "recovered" }]));
    assert_eq!(read_spawn_count(&spawn_log), 4);

    webcli.shutdown_nonblocking();
    cdp_srv.abort();
    l2_srv.abort();
}

#[cfg(unix)]
#[tokio::test]
async fn site_switch_recycles_diting_instance_while_same_site_reuses() {
    let tmp = tempfile::tempdir().unwrap();
    let ext_dir = tmp.path().join("ext");
    write_test_adapter(
        &ext_dir,
        "twitter",
        "bookmarks",
        "return await page.evaluate('window.__items');",
    );
    write_test_adapter(
        &ext_dir,
        "twitter",
        "likes",
        "return await page.evaluate('window.__items');",
    );
    write_test_adapter(
        &ext_dir,
        "zhihu",
        "collections",
        "return await page.evaluate('window.__items');",
    );
    write_test_adapter(
        &ext_dir,
        "zhihu",
        "collection",
        "return await page.evaluate('window.__items');",
    );
    write_test_adapter(
        &ext_dir,
        "weibo",
        "favorites",
        "return await page.evaluate('window.__items');",
    );

    let (ws_url, _cdp_state, cdp_srv) = start_mock_cdp_server("ok").await;
    let spawn_log = tmp.path().join("spawns.log");
    install_counting_mock_diting_sidecar(tmp.path(), &ws_url, "0.18.2", &spawn_log);
    CookieStore::new(tmp.path())
        .merge_and_save_0600(&[webcli::browser::CanonicalCookie {
            name: "sid".to_string(),
            value: "ok".to_string(),
            domain: ".example.com".to_string(),
            path: "/".to_string(),
            secure: true,
            http_only: true,
            same_site: None,
            expires: None,
            host_only: None,
        }])
        .unwrap();
    let (l2_port, _l2_hits, l2_srv) =
        start_mock_l2_daemon("2.1.0", false, json!({}), json!([])).await;

    let webcli = WebCliBuilder::new()
        .bridge_mode(BridgeMode::DitingWithExtensionFallback)
        .bridge_port(l2_port)
        .disable_builtins(true)
        .state_dir(tmp.path())
        .external_adapters_dir(&ext_dir)
        .connect_timeout(Duration::from_secs(5))
        .open_extension_store_on_missing(false)
        .build()
        .unwrap();

    webcli.call("twitter", "bookmarks", json!({})).await.unwrap();
    assert_eq!(read_spawn_count(&spawn_log), 1);
    webcli.call("twitter", "likes", json!({})).await.unwrap();
    assert_eq!(
        read_spawn_count(&spawn_log),
        1,
        "same-site calls must reuse the running diting sidecar"
    );

    webcli.call("zhihu", "collections", json!({})).await.unwrap();
    assert_eq!(
        read_spawn_count(&spawn_log),
        2,
        "switching twitter -> zhihu must restart diting"
    );
    webcli.call("zhihu", "collection", json!({})).await.unwrap();
    assert_eq!(read_spawn_count(&spawn_log), 2);

    webcli.call("weibo", "favorites", json!({})).await.unwrap();
    assert_eq!(
        read_spawn_count(&spawn_log),
        3,
        "switching zhihu -> weibo must restart diting"
    );

    // Explicit restart_diting also recycles cleanly
    webcli.restart_diting("manual test").await.unwrap();
    assert_eq!(read_spawn_count(&spawn_log), 4);

    webcli.shutdown_nonblocking();
    cdp_srv.abort();
    l2_srv.abort();
}
