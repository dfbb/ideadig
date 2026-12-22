//! Layer 3 Chrome Extension 19825 Bridge & Adaptive Transport Conformance Suite.
//!
//! Covers all 7 conformance groups in Task 6 plus DirectCdpTransport mock verification.

use axum::extract::ws::{Message as AxumWsMsg, WebSocketUpgrade};
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::Message as TungMsg;
use webcli::browser::{
    generate_cmd_id, generate_run_id, now_epoch_ms, AdaptiveTransport, EmbeddedBridge,
    SiteSlotScheduler, MAX_COMMAND_BODY_BYTES, MAX_WS_MESSAGE_BYTES,
};
use webcli::config::{
    AccessPolicy, BridgeCommandRequest, BridgeMode, BrowserCommandBridge, CallRequest, FsPolicy,
    ProfileSelection, SiteSessionMode, SiteSlotPolicy, WebCliBuilder,
};
use webcli::error::{BrowserConnectKind, WebCliError};
use webcli::WebCli;

type WsStream =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

fn pick_free_port() -> u16 {
    let listener = std::net::TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).unwrap();
    listener.local_addr().unwrap().port()
}

fn loopback_http() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

async fn connect_mock_extension(
    port: u16,
    context_id: &str,
    version: &str,
    compat_range: Option<&str>,
) -> WsStream {
    let url = format!("ws://127.0.0.1:{port}/ext");
    let mut req = url.into_client_request().unwrap();
    req.headers_mut().insert(
        "Origin",
        "chrome-extension://testextensionid123456".parse().unwrap(),
    );
    let ws_cfg = WebSocketConfig::default()
        .max_message_size(Some(MAX_WS_MESSAGE_BYTES))
        .max_frame_size(Some(MAX_WS_MESSAGE_BYTES));
    let (mut ws, _) = tokio_tungstenite::connect_async_with_config(req, Some(ws_cfg), false)
        .await
        .expect("connect mock extension ws");

    let mut hello = json!({
        "type": "hello",
        "contextId": context_id,
        "version": version,
    });
    if let Some(cr) = compat_range {
        hello["compatRange"] = json!(cr);
    }
    ws.send(TungMsg::Text(hello.to_string().into()))
        .await
        .unwrap();
    ws
}

async fn wait_for_profile_count(port: u16, expected: usize) {
    let client = loopback_http();
    for _ in 0..50 {
        if let Ok(resp) = client
            .get(format!("http://127.0.0.1:{port}/status"))
            .header("X-OpenCLI", "1")
            .send()
            .await
        {
            if let Ok(val) = resp.json::<Value>().await {
                if val["profiles"].as_array().map(|a| a.len()) == Some(expected) {
                    return;
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for {expected} connected profiles on port {port}");
}

// ── Group 1: /ping CORS, CSRF rejection, 1 MiB body cap, WS origin & silent app ping ──

#[tokio::test]
async fn group1_cors_csrf_body_cap_and_silent_app_ping() {
    let bridge = EmbeddedBridge::start(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)), false, None)
        .await
        .unwrap();
    let port = bridge.port();
    let base = format!("http://127.0.0.1:{port}");
    let client = loopback_http();

    // 1a. /ping sets ACAO for chrome-extension:// without X-OpenCLI
    let ping = client
        .get(format!("{base}/ping"))
        .header("Origin", "chrome-extension://abc123")
        .send()
        .await
        .unwrap();
    assert_eq!(ping.status(), StatusCode::OK);
    assert_eq!(
        ping.headers().get("access-control-allow-origin").unwrap(),
        "chrome-extension://abc123"
    );
    assert_eq!(ping.headers().get("vary").unwrap(), "Origin");

    // 1b. Non-extension Origin blocked on /ping and /command
    let bad_ping = client
        .get(format!("{base}/ping"))
        .header("Origin", "https://attacker.example")
        .send()
        .await
        .unwrap();
    assert_eq!(bad_ping.status(), StatusCode::FORBIDDEN);

    let bad_cmd_origin = client
        .post(format!("{base}/command"))
        .header("Origin", "https://attacker.example")
        .header("X-OpenCLI", "1")
        .json(&json!({ "id": "cmd_w1", "action": "tabs" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_cmd_origin.status(), StatusCode::FORBIDDEN);

    // 1c. Missing X-OpenCLI rejected on /command and /status
    let missing_hdr = client
        .post(format!("{base}/command"))
        .json(&json!({ "id": "cmd_w1", "action": "tabs" }))
        .send()
        .await
        .unwrap();
    assert_eq!(missing_hdr.status(), StatusCode::FORBIDDEN);

    // 1d. WS upgrade rejects non-extension Origin
    let mut bad_ws_req = format!("ws://127.0.0.1:{port}/ext")
        .into_client_request()
        .unwrap();
    bad_ws_req
        .headers_mut()
        .insert("Origin", "https://attacker.example".parse().unwrap());
    assert!(
        tokio_tungstenite::connect_async(bad_ws_req).await.is_err(),
        "WS upgrade must reject web page origin"
    );

    // 1e. >1 MiB /command body rejected with 413
    let huge_body = "x".repeat(MAX_COMMAND_BODY_BYTES + 1024);
    let oversized = client
        .post(format!("{base}/command"))
        .header("X-OpenCLI", "1")
        .header("Content-Type", "application/json")
        .body(huge_body)
        .send()
        .await
        .unwrap();
    assert_eq!(oversized.status(), StatusCode::PAYLOAD_TOO_LARGE);

    // 1f. App-level JSON {"type":"ping"} is silently ignored (NEVER sends JSON pong!)
    let mut ws = connect_mock_extension(port, "default", "1.0.28", Some(">=2.1.0")).await;
    wait_for_profile_count(port, 1).await;

    ws.send(TungMsg::Text(r#"{"type":"ping"}"#.into()))
        .await
        .unwrap();
    ws.send(TungMsg::Text(
        r#"{"type":"log","level":"info","msg":"hello log","ts":1234}"#.into(),
    ))
    .await
    .unwrap();

    // Ensure NO frame is sent back in response to {"type":"ping"}
    let recv = tokio::time::timeout(Duration::from_millis(120), ws.next()).await;
    assert!(
        recv.is_err(),
        "bridge must NOT send JSON pong on app-level ping, got: {recv:?}"
    );

    // Verify /logs ring buffer & DELETE /logs
    let logs_resp: Value = client
        .get(format!("{base}/logs"))
        .header("X-OpenCLI", "1")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(logs_resp["logs"].as_array().unwrap().len(), 1);
    assert_eq!(logs_resp["logs"][0]["msg"], "hello log");

    let del = client
        .delete(format!("{base}/logs"))
        .header("X-OpenCLI", "1")
        .send()
        .await
        .unwrap();
    assert_eq!(del.status(), StatusCode::OK);

    let logs_after: Value = client
        .get(format!("{base}/logs"))
        .header("X-OpenCLI", "1")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(logs_after["logs"].as_array().unwrap().is_empty());

    bridge.shutdown_fast();
}

// ── Group 2: 20 MiB single-frame WS payload ──────────────────────────────────

#[tokio::test]
async fn group2_twenty_mib_single_ws_frame_succeeds() {
    let bridge = EmbeddedBridge::start(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)), false, None)
        .await
        .unwrap();
    let port = bridge.port();

    let mut ws = connect_mock_extension(port, "default", "1.0.28", Some(">=2.1.0")).await;
    wait_for_profile_count(port, 1).await;

    let payload_20mib = "A".repeat(20 * 1024 * 1024);
    let expected_len = payload_20mib.len();
    let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();

    let ext_task = tokio::spawn(async move {
        if let Some(Ok(TungMsg::Text(txt))) = ws.next().await {
            let cmd: Value = serde_json::from_str(txt.as_str()).unwrap();
            let id = cmd["id"].as_str().unwrap().to_string();
            // Send untagged 20 MiB result frame (no `type` field)
            let reply = json!({
                "id": id,
                "ok": true,
                "data": { "screenshot": payload_20mib },
            });
            ws.send(TungMsg::Text(reply.to_string().into()))
                .await
                .unwrap();
        }
        // Keep connection open until caller asserts extension is still connected
        let _ = done_rx.await;
    });

    let client = loopback_http();
    let res: Value = client
        .post(format!("http://127.0.0.1:{port}/command"))
        .header("X-OpenCLI", "1")
        .json(&json!({ "id": generate_cmd_id(), "action": "screenshot" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    assert_eq!(res["ok"], true);
    assert_eq!(
        res["data"]["screenshot"].as_str().unwrap().len(),
        expected_len
    );

    // Extension must still be connected after the 20 MiB frame
    let status = bridge.status(None, None);
    assert!(status.extension_connected);
    assert_eq!(status.command_result_unknown, 0);

    let _ = done_tx.send(());
    ext_task.await.unwrap();
    bridge.shutdown_fast();
}

// ── Group 3: Multi-profile routing (strict, preferred, profileRequired) ──────

#[tokio::test]
async fn group3_multi_profile_routing_arbitration() {
    let bridge = EmbeddedBridge::start(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)), false, None)
        .await
        .unwrap();
    let port = bridge.port();
    let base = format!("http://127.0.0.1:{port}");
    let client = loopback_http();

    let mut ws_work = connect_mock_extension(port, "work", "1.0.28", Some(">=2.1.0")).await;
    let mut ws_personal = connect_mock_extension(port, "personal", "1.0.28", Some(">=2.1.0")).await;
    wait_for_profile_count(port, 2).await;

    // 3a. No preference with 2 profiles -> profileRequired (409)
    let st_ambig: Value = client
        .get(format!("{base}/status"))
        .header("X-OpenCLI", "1")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(st_ambig["extensionConnected"], false);
    assert_eq!(st_ambig["profileRequired"], true);

    let cmd_ambig = client
        .post(format!("{base}/command"))
        .header("X-OpenCLI", "1")
        .json(&json!({ "id": generate_cmd_id(), "action": "tabs" }))
        .send()
        .await
        .unwrap();
    assert_eq!(cmd_ambig.status(), StatusCode::CONFLICT);
    let body: Value = cmd_ambig.json().await.unwrap();
    assert_eq!(body["errorCode"], "profile_required");

    // 3b. Strict contextId targeting offline profile -> profileDisconnected (503)
    let cmd_missing = client
        .post(format!("{base}/command"))
        .header("X-OpenCLI", "1")
        .json(&json!({ "id": generate_cmd_id(), "action": "tabs", "contextId": "ghost" }))
        .send()
        .await
        .unwrap();
    assert_eq!(cmd_missing.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body: Value = cmd_missing.json().await.unwrap();
    assert_eq!(body["errorCode"], "profile_disconnected");

    // 3c. preferredContextId selects "personal" cleanly
    let personal_responder = tokio::spawn(async move {
        if let Some(Ok(TungMsg::Text(txt))) = ws_personal.next().await {
            let cmd: Value = serde_json::from_str(txt.as_str()).unwrap();
            let id = cmd["id"].as_str().unwrap();
            ws_personal
                .send(TungMsg::Text(
                    json!({ "id": id, "ok": true, "data": "from-personal" })
                        .to_string()
                        .into(),
                ))
                .await
                .unwrap();
        }
        ws_personal
    });

    let pref_res: Value = client
        .post(format!("{base}/command"))
        .header("X-OpenCLI", "1")
        .json(&json!({
            "id": generate_cmd_id(),
            "action": "tabs",
            "preferredContextId": "personal"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(pref_res["ok"], true);
    assert_eq!(pref_res["data"], "from-personal");
    let ws_personal = personal_responder.await.unwrap();

    // 3d. Disconnect "personal" -> stale preferredContextId falls back to sole live "work" profile
    drop(ws_personal);
    wait_for_profile_count(port, 1).await;

    let work_responder = tokio::spawn(async move {
        if let Some(Ok(TungMsg::Text(txt))) = ws_work.next().await {
            let cmd: Value = serde_json::from_str(txt.as_str()).unwrap();
            let id = cmd["id"].as_str().unwrap();
            ws_work
                .send(TungMsg::Text(
                    json!({ "id": id, "ok": true, "data": "from-work-fallback" })
                        .to_string()
                        .into(),
                ))
                .await
                .unwrap();
        }
    });

    let fallback_res: Value = client
        .post(format!("{base}/command"))
        .header("X-OpenCLI", "1")
        .json(&json!({
            "id": generate_cmd_id(),
            "action": "tabs",
            "preferredContextId": "personal"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(fallback_res["ok"], true);
    assert_eq!(fallback_res["data"], "from-work-fallback");

    work_responder.await.unwrap();
    bridge.shutdown_fast();
}

// ── Group 4: Same-cmd.id deduplication, deadlineAt expiry, SessionLease busy (no PID) ──

#[tokio::test]
async fn group4_dedup_deadline_expiry_and_session_lease_no_pid() {
    let bridge = EmbeddedBridge::start(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)), false, None)
        .await
        .unwrap();
    let port = bridge.port();
    let base = format!("http://127.0.0.1:{port}");
    let client = loopback_http();

    let mut ws = connect_mock_extension(port, "default", "1.0.28", Some(">=2.1.0")).await;
    wait_for_profile_count(port, 1).await;

    let dispatched_count = Arc::new(AtomicUsize::new(0));
    let dispatched_clone = Arc::clone(&dispatched_count);

    let ext_task = tokio::spawn(async move {
        while let Some(Ok(TungMsg::Text(txt))) = ws.next().await {
            let cmd: Value = serde_json::from_str(txt.as_str()).unwrap();
            let id = cmd["id"].as_str().unwrap().to_string();
            let action = cmd["action"].as_str().unwrap_or("");
            dispatched_clone.fetch_add(1, Ordering::SeqCst);

            if action == "slow-dedup" {
                tokio::time::sleep(Duration::from_millis(120)).await;
                ws.send(TungMsg::Text(
                    json!({ "id": id, "ok": true, "data": "dedup-ok" })
                        .to_string()
                        .into(),
                ))
                .await
                .unwrap();
            } else if action == "never-reply" {
                // Intentionally never reply to trigger deadlineAt timeout
            } else {
                ws.send(TungMsg::Text(
                    json!({ "id": id, "ok": true, "data": "ok" })
                        .to_string()
                        .into(),
                ))
                .await
                .unwrap();
            }
        }
    });

    // 4a. Same cmd.id sent concurrently twice -> dispatched ONCE to extension, both callers get result
    let shared_id = generate_cmd_id();
    let c1 = client.clone();
    let b1 = base.clone();
    let id1 = shared_id.clone();
    let req1 = tokio::spawn(async move {
        c1.post(format!("{b1}/command"))
            .header("X-OpenCLI", "1")
            .json(&json!({ "id": id1, "action": "slow-dedup" }))
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()
    });
    tokio::time::sleep(Duration::from_millis(25)).await;
    let res2: Value = client
        .post(format!("{base}/command"))
        .header("X-OpenCLI", "1")
        .json(&json!({ "id": shared_id, "action": "slow-dedup" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let res1 = req1.await.unwrap();
    assert_eq!(res1["ok"], true);
    assert_eq!(res2["ok"], true);
    assert_eq!(res1["data"], "dedup-ok");
    assert_eq!(res2["data"], "dedup-ok");
    assert_eq!(
        dispatched_count.load(Ordering::SeqCst),
        1,
        "duplicate cmd.id must attach to settlers without re-dispatching"
    );

    // 4b. Already-expired deadlineAt rejected pre-dispatch with 408 command_expired
    let expired_resp = client
        .post(format!("{base}/command"))
        .header("X-OpenCLI", "1")
        .json(&json!({
            "id": generate_cmd_id(),
            "action": "never-reply",
            "deadlineAt": now_epoch_ms().saturating_sub(500)
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(expired_resp.status(), StatusCode::REQUEST_TIMEOUT);
    let expired_body: Value = expired_resp.json().await.unwrap();
    assert_eq!(expired_body["errorCode"], "command_expired");
    assert_eq!(dispatched_count.load(Ordering::SeqCst), 1);

    // 4c. Short live deadlineAt times out with 408 command_result_unknown
    let live_timeout_resp = client
        .post(format!("{base}/command"))
        .header("X-OpenCLI", "1")
        .json(&json!({
            "id": generate_cmd_id(),
            "action": "never-reply",
            "deadlineAt": now_epoch_ms() + 100
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(live_timeout_resp.status(), StatusCode::REQUEST_TIMEOUT);
    let lt_body: Value = live_timeout_resp.json().await.unwrap();
    assert_eq!(lt_body["errorCode"], "command_result_unknown");

    // 4d. SessionLease write busy with run_w<uuid> -> NO host PID in /status or error message
    let host_pid = std::process::id().to_string();
    let run_a = generate_run_id();
    let run_b = generate_run_id();

    let lease_ok: Value = client
        .post(format!("{base}/command"))
        .header("X-OpenCLI", "1")
        .json(&json!({
            "id": generate_cmd_id(),
            "action": "exec",
            "surface": "adapter",
            "siteSession": "persistent",
            "access": "write",
            "session": "site:chatgpt",
            "runId": run_a,
            "command": "chatgpt ask"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(lease_ok["ok"], true);

    // Inspect /status: pid must be omitted and no host PID in sessionLeases
    let status_val: Value = client
        .get(format!("{base}/status"))
        .header("X-OpenCLI", "1")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(status_val.get("pid").is_none(), "/status must omit pid");
    assert_eq!(status_val["sessionLeases"][0]["pid"], Value::Null);

    // Second run_b blocked with 409 session_busy and NO host PID
    let busy_resp = client
        .post(format!("{base}/command"))
        .header("X-OpenCLI", "1")
        .json(&json!({
            "id": generate_cmd_id(),
            "action": "exec",
            "surface": "adapter",
            "siteSession": "persistent",
            "access": "write",
            "session": "site:chatgpt",
            "runId": run_b,
            "command": "chatgpt ask"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(busy_resp.status(), StatusCode::CONFLICT);
    let busy_body: Value = busy_resp.json().await.unwrap();
    assert_eq!(busy_body["errorCode"], "session_busy");
    let err_text = busy_body["error"].as_str().unwrap();
    let hint_text = busy_body["errorHint"].as_str().unwrap();
    assert!(!err_text.contains("pid"), "unexpected pid in: {err_text}");
    assert!(!hint_text.contains("kill "), "unexpected kill in: {hint_text}");
    assert!(!err_text.contains(&host_pid));
    assert!(!hint_text.contains(&host_pid));

    ext_task.abort();
    bridge.shutdown_fast();
}

// ── Group 5: POST /shutdown failover (<300ms release, 10s cooldown, same cmd.id) ──

#[tokio::test]
async fn group5_post_shutdown_failover_preserves_cmd_id_and_cooldown() {
    let port = pick_free_port();
    let cfg = Arc::new(
        WebCliBuilder::new()
            .bridge_mode(BridgeMode::Auto)
            .bridge_port(port)
            .connect_timeout(Duration::from_secs(5))
            .command_timeout(Duration::from_secs(10))
            .into_config(),
    );
    let transport = AdaptiveTransport::new(cfg);

    // Ensure embedded bridge binds `port`
    let initial_status = transport.bridge_status().await.unwrap();
    assert_eq!(initial_status.mode, "embedded");
    assert_eq!(initial_status.port, port);

    // Connect mock extension (v1.0.28 with journal support) to EmbeddedBridge
    let mut ws1 = connect_mock_extension(port, "default", "1.0.28", Some(">=2.1.0")).await;
    wait_for_profile_count(port, 1).await;

    let first_seen_cmd_id: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let first_seen_clone = Arc::clone(&first_seen_cmd_id);
    let first_received = Arc::new(tokio::sync::Notify::new());
    let first_received_clone = Arc::clone(&first_received);

    // Extension on EmbeddedBridge receives the slow command and does NOT reply before /shutdown
    let ext1_task = tokio::spawn(async move {
        if let Some(Ok(TungMsg::Text(txt))) = ws1.next().await {
            let cmd: Value = serde_json::from_str(txt.as_str()).unwrap();
            let id = cmd["id"].as_str().unwrap().to_string();
            *first_seen_clone.lock().unwrap() = Some(id);
            first_received_clone.notify_one();
        }
        // Wait until closed by bridge shutdown
        while let Some(Ok(_)) = ws1.next().await {}
    });

    // Dispatch slow command via AdaptiveTransport (in-process short-circuit!)
    let transport_cmd = transport.clone();
    let cmd_task = tokio::spawn(async move {
        transport_cmd
            .send_command(BridgeCommandRequest {
                action: "exec".to_string(),
                payload: json!({ "code": "1 + 1" }),
                timeout_ms: Some(10_000),
            })
            .await
    });

    // Wait until the embedded bridge has dispatched the command to ws1
    tokio::time::timeout(Duration::from_secs(2), first_received.notified())
        .await
        .expect("embedded bridge should dispatch command to ws1");

    // Send external POST /shutdown and time port release (<300ms)
    let client = loopback_http();
    let shutdown_t0 = Instant::now();
    let shutdown_resp = client
        .post(format!("http://127.0.0.1:{port}/shutdown"))
        .header("X-OpenCLI", "1")
        .send()
        .await
        .unwrap();
    assert_eq!(shutdown_resp.status(), StatusCode::OK);

    // Bind external replacement bridge on the SAME port as soon as it frees (<300ms)
    let replacement_bridge = loop {
        match EmbeddedBridge::start(SocketAddr::from((Ipv4Addr::LOCALHOST, port)), false, None).await
        {
            Ok(b) => break b,
            Err(_) if shutdown_t0.elapsed() < Duration::from_millis(300) => {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Err(err) => panic!(
                "port {port} was not released within 300ms (elapsed={:?}): {err}",
                shutdown_t0.elapsed()
            ),
        }
    };
    let release_ms = shutdown_t0.elapsed().as_millis();
    assert!(
        release_ms < 300,
        "expected port release in <300ms, got {release_ms}ms"
    );

    // Transport must now be in its 10s rebind cooldown
    assert!(
        transport.is_in_rebind_cooldown(),
        "AdaptiveTransport must enter 10s rebind cooldown after external POST /shutdown"
    );

    // Reconnect simulated Chrome Extension (1.0.28) to the replacement external bridge
    let mut ws2 = connect_mock_extension(port, "default", "1.0.28", Some(">=2.1.0")).await;
    let second_seen_cmd_id: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let second_seen_clone = Arc::clone(&second_seen_cmd_id);

    let ext2_task = tokio::spawn(async move {
        if let Some(Ok(TungMsg::Text(txt))) = ws2.next().await {
            let cmd: Value = serde_json::from_str(txt.as_str()).unwrap();
            let id = cmd["id"].as_str().unwrap().to_string();
            *second_seen_clone.lock().unwrap() = Some(id.clone());
            // Journal replays result for the exact same cmd.id!
            ws2.send(TungMsg::Text(
                json!({ "id": id, "ok": true, "data": 2, "page": "tab-42" })
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
        }
    });

    // Original in-flight send_command must seamlessly complete via replacement bridge!
    let final_res = tokio::time::timeout(Duration::from_secs(5), cmd_task)
        .await
        .expect("failover command should complete")
        .unwrap()
        .expect("failover command must succeed");
    assert_eq!(final_res.data, json!(2));
    assert_eq!(final_res.page.as_deref(), Some("tab-42"));

    let id_before = first_seen_cmd_id.lock().unwrap().clone().unwrap();
    let id_after = second_seen_cmd_id.lock().unwrap().clone().unwrap();
    assert!(id_before.starts_with("cmd_w"));
    assert_eq!(
        id_before, id_after,
        "retry across POST /shutdown failover MUST preserve exact cmd.id"
    );

    ext1_task.await.unwrap();
    ext2_task.await.unwrap();
    replacement_bridge.shutdown_fast();
    transport.shutdown().await.unwrap();
}

// ── Group 6: Auto mode reuses >=2.1.0 external daemon & errors (never kills) <2.1.0 ──

#[tokio::test]
async fn group6_auto_mode_external_version_reuse_and_no_kill() {
    // 6a. Compatible external daemon (2.2.0) -> reused via ExternalClient
    let ext_bridge =
        EmbeddedBridge::start(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)), false, None)
            .await
            .unwrap();
    let compat_port = ext_bridge.port();
    let mut ws = connect_mock_extension(compat_port, "work", "1.0.28", Some(">=2.1.0")).await;
    wait_for_profile_count(compat_port, 1).await;

    let ext_responder = tokio::spawn(async move {
        if let Some(Ok(TungMsg::Text(txt))) = ws.next().await {
            let cmd: Value = serde_json::from_str(txt.as_str()).unwrap();
            let id = cmd["id"].as_str().unwrap();
            ws.send(TungMsg::Text(
                json!({ "id": id, "ok": true, "data": "reused-external" })
                    .to_string()
                    .into(),
            ))
            .await
            .unwrap();
        }
    });

    let compat_cfg = Arc::new(
        WebCliBuilder::new()
            .bridge_mode(BridgeMode::Auto)
            .bridge_port(compat_port)
            .profile(Some(ProfileSelection::Required("work".to_string())))
            .into_config(),
    );
    let compat_transport = AdaptiveTransport::new(compat_cfg);
    let st = compat_transport.bridge_status().await.unwrap();
    assert_eq!(st.mode, "external");
    assert!(st.connected);
    assert_eq!(st.daemon_version.as_deref(), Some("2.1.0"));

    let res = compat_transport
        .send_command(BridgeCommandRequest {
            action: "tabs".to_string(),
            payload: json!({}),
            timeout_ms: Some(5_000),
        })
        .await
        .unwrap();
    assert_eq!(res.data, json!("reused-external"));
    ext_responder.await.unwrap();
    ext_bridge.shutdown_fast();

    // 6b. Stale external daemon (2.0.0) -> returns BrowserConnect error and NEVER calls /shutdown
    let shutdown_called = Arc::new(AtomicBool::new(false));
    let shutdown_flag = Arc::clone(&shutdown_called);

    let stale_app = Router::new()
        .route(
            "/status",
            get(|| async {
                Json(json!({
                    "ok": true,
                    "pid": 99999,
                    "uptime": 12.0,
                    "daemonVersion": "2.0.0",
                    "extensionConnected": true,
                    "profiles": [],
                    "pending": 0,
                    "port": 19825
                }))
            }),
        )
        .route(
            "/shutdown",
            axum::routing::post(move || {
                let flag = Arc::clone(&shutdown_flag);
                async move {
                    flag.store(true, Ordering::SeqCst);
                    Json(json!({ "ok": true }))
                }
            }),
        );

    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .unwrap();
    let stale_port = listener.local_addr().unwrap().port();
    let stale_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, stale_app).await;
    });

    let stale_cfg = Arc::new(
        WebCliBuilder::new()
            .bridge_mode(BridgeMode::Auto)
            .bridge_port(stale_port)
            .into_config(),
    );
    let stale_transport = AdaptiveTransport::new(stale_cfg);
    let err = stale_transport.bridge_status().await.unwrap_err();
    assert!(
        matches!(
            err,
            WebCliError::BrowserConnect {
                kind: BrowserConnectKind::DaemonUnavailable,
                ..
            }
        ),
        "expected BrowserConnect::DaemonUnavailable, got {err:?}"
    );
    assert!(
        !shutdown_called.load(Ordering::SeqCst),
        "AdaptiveTransport MUST NEVER kill/shutdown an older external daemon"
    );

    stale_handle.abort();
}

// ── Group 7: FsPolicy::NoDiskIo rejects set-file-input & CDP DOM.setFileInputFiles ──

#[tokio::test]
async fn group7_fs_policy_blocks_file_inputs_before_dispatch() {
    let port = pick_free_port();
    let cfg = Arc::new(
        WebCliBuilder::new()
            .bridge_mode(BridgeMode::ExternalOnly)
            .bridge_port(port)
            .fs_policy(FsPolicy::NoDiskIo)
            .connect_timeout(Duration::from_millis(200))
            .into_config(),
    );
    let transport = AdaptiveTransport::new(cfg);

    // Note: no bridge is even running on `port`, proving FsPolicy rejects BEFORE connection/dispatch!
    let err1 = transport
        .send_command(BridgeCommandRequest {
            action: "set-file-input".to_string(),
            payload: json!({
                "selector": "input[type=file]",
                "files": ["/etc/hosts"]
            }),
            timeout_ms: Some(1_000),
        })
        .await
        .unwrap_err();
    assert!(
        matches!(err1, WebCliError::DiskAccessDenied { .. }),
        "expected DiskAccessDenied for set-file-input, got {err1:?}"
    );

    let err2 = transport
        .send_command(BridgeCommandRequest {
            action: "cdp".to_string(),
            payload: json!({
                "cdpMethod": "DOM.setFileInputFiles",
                "cdpParams": {
                    "nodeId": 7,
                    "files": ["/etc/hosts"]
                }
            }),
            timeout_ms: Some(1_000),
        })
        .await
        .unwrap_err();
    assert!(
        matches!(err2, WebCliError::DiskAccessDenied { .. }),
        "expected DiskAccessDenied for DOM.setFileInputFiles, got {err2:?}"
    );
}

// ── Bonus: DirectCdpTransport mock verification ──────────────────────────────

#[tokio::test]
async fn direct_cdp_transport_core_actions_work_against_mock_cdp() {
    let app = Router::new().route(
        "/devtools/page/1",
        get(|ws: WebSocketUpgrade| async {
            ws.on_upgrade(|mut socket| async move {
                while let Some(Ok(AxumWsMsg::Text(txt))) = socket.next().await {
                    let req: Value = serde_json::from_str(txt.as_str()).unwrap();
                    let id = req["id"].as_u64().unwrap();
                    let method = req["method"].as_str().unwrap();
                    let result = match method {
                        "Page.enable" | "Network.enable" | "Input.insertText" => json!({}),
                        "Page.navigate" => json!({ "frameId": "frame-1" }),
                        "Runtime.evaluate" => json!({ "result": { "value": 42 } }),
                        "Network.getCookies" => json!({
                            "cookies": [
                                { "name": "sid", "value": "abc", "domain": ".example.com" },
                                { "name": "other", "value": "xyz", "domain": "other.org" }
                            ]
                        }),
                        "Page.captureScreenshot" => json!({ "data": "iVBORw0KGgo=" }),
                        "DOM.getDocument" => json!({ "root": { "nodeId": 1 } }),
                        "DOM.querySelector" => json!({ "nodeId": 7 }),
                        "DOM.setFileInputFiles" => json!({}),
                        "Network.getResponseBody" => json!({
                            "body": "{\"ok\":true}",
                            "base64Encoded": false
                        }),
                        _ => json!({ "echoMethod": method }),
                    };
                    let reply = json!({ "id": id, "result": result });
                    let _ = socket.send(AxumWsMsg::Text(reply.to_string().into())).await;
                    if method == "Network.enable" {
                        let ev1 = json!({
                            "method": "Network.requestWillBeSent",
                            "params": {
                                "requestId": "req-1",
                                "request": { "url": "https://api.example.com/feed", "method": "GET" }
                            }
                        });
                        let ev2 = json!({
                            "method": "Network.responseReceived",
                            "params": {
                                "requestId": "req-1",
                                "response": { "status": 200, "mimeType": "application/json" }
                            }
                        });
                        let ev3 = json!({
                            "method": "Network.loadingFinished",
                            "params": { "requestId": "req-1" }
                        });
                        for ev in [ev1, ev2, ev3] {
                            let _ = socket.send(AxumWsMsg::Text(ev.to_string().into())).await;
                        }
                    }
                }
            })
        }),
    );

    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let tmp = tempfile::tempdir().unwrap();
    let upload_file = tmp.path().join("photo.png");
    std::fs::write(&upload_file, b"png").unwrap();

    let cfg = Arc::new(
        WebCliBuilder::new()
            .bridge_mode(BridgeMode::DirectCdp(format!(
                "ws://{addr}/devtools/page/1"
            )))
            .fs_policy(FsPolicy::Sandbox {
                root: tmp.path().to_path_buf(),
                read_allowlist: vec![],
            })
            .into_config(),
    );
    let transport = AdaptiveTransport::new(cfg);

    let nav = transport
        .send_command(BridgeCommandRequest {
            action: "navigate".to_string(),
            payload: json!({ "url": "https://example.com" }),
            timeout_ms: Some(5_000),
        })
        .await
        .unwrap();
    assert_eq!(nav.data["frameId"], "frame-1");

    let eval = transport
        .send_command(BridgeCommandRequest {
            action: "exec".to_string(),
            payload: json!({ "code": "21 * 2" }),
            timeout_ms: Some(5_000),
        })
        .await
        .unwrap();
    assert_eq!(eval.data, json!(42));

    let cookies = transport
        .send_command(BridgeCommandRequest {
            action: "cookies".to_string(),
            payload: json!({ "domain": "example.com" }),
            timeout_ms: Some(5_000),
        })
        .await
        .unwrap();
    assert_eq!(cookies.data.as_array().unwrap().len(), 1);
    assert_eq!(cookies.data[0]["name"], "sid");

    // Bug 12a: screenshot returns bare base64 string (not {"data": "..."})
    let shot = transport
        .send_command(BridgeCommandRequest {
            action: "screenshot".to_string(),
            payload: json!({ "format": "png" }),
            timeout_ms: Some(5_000),
        })
        .await
        .unwrap();
    assert_eq!(shot.data, json!("iVBORw0KGgo="));

    // Bug 12b: set-file-input returns { "count": files.len() }
    let uploaded = transport
        .send_command(BridgeCommandRequest {
            action: "set-file-input".to_string(),
            payload: json!({
                "selector": "input[type=file]",
                "files": [upload_file.to_string_lossy().to_string()]
            }),
            timeout_ms: Some(5_000),
        })
        .await
        .unwrap();
    assert_eq!(uploaded.data, json!({ "count": 1 }));

    // Bug 12c: network-capture-read returns extension-compatible wire shape
    let _ = transport
        .send_command(BridgeCommandRequest {
            action: "network-capture-start".to_string(),
            payload: json!({ "pattern": "/feed" }),
            timeout_ms: Some(5_000),
        })
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(40)).await;
    let captured = transport
        .send_command(BridgeCommandRequest {
            action: "network-capture-read".to_string(),
            payload: json!({ "pattern": "/feed" }),
            timeout_ms: Some(5_000),
        })
        .await
        .unwrap();
    let arr = captured.data.as_array().unwrap();
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["responseStatus"], json!(200));
    assert_eq!(arr[0]["responseContentType"], json!("application/json"));
    assert_eq!(arr[0]["responsePreview"], json!("{\"ok\":true}"));
    assert_eq!(arr[0]["responseBodyFullSize"], json!(11));
    assert_eq!(arr[0]["responseBodyTruncated"], json!(false));
    assert_eq!(arr[0]["captureComplete"], json!(true));

    // FsPolicy still blocks set-file-input outside sandbox in DirectCdp mode
    let blocked = transport
        .send_command(BridgeCommandRequest {
            action: "set-file-input".to_string(),
            payload: json!({ "selector": "#f", "files": ["/etc/hosts"] }),
            timeout_ms: Some(5_000),
        })
        .await
        .unwrap_err();
    assert!(matches!(blocked, WebCliError::DiskAccessDenied { .. }));

    transport.shutdown().await.unwrap();
    server.abort();
}

// ── Regression Bug 1: /status + TTL-expiry admit_command concurrent deadlock test ──

#[tokio::test]
async fn bug1_status_and_slot_admit_ttl_expiry_no_deadlock() {
    let slots = SiteSlotScheduler::new(10); // 10ms TTL so has_pending_work is invoked
    let bridge = Arc::new(
        EmbeddedBridge::start_with_slots(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            false,
            Arc::clone(&slots),
            None,
        )
        .await
        .unwrap(),
    );
    let port = bridge.port();
    let mut ws = connect_mock_extension(port, "ctx-deadlock", "1.0.28", Some(">=2.1.0")).await;
    wait_for_profile_count(port, 1).await;

    let ext_task = tokio::spawn(async move {
        while let Some(Ok(TungMsg::Text(txt))) = ws.next().await {
            let cmd: Value = serde_json::from_str(txt.as_str()).unwrap();
            let id = cmd["id"].as_str().unwrap();
            let _ = ws
                .send(TungMsg::Text(
                    json!({ "id": id, "ok": true, "data": "ok" })
                        .to_string()
                        .into(),
                ))
                .await;
        }
    });

    // Acquire a slot and let TTL expire so every status()/admit_command() calls has_pending_work
    let run_id = generate_run_id();
    let acq = bridge
        .dispatch_local(serde_json::from_value(json!({
            "id": generate_cmd_id(),
            "action": "slot-acquire",
            "site": "demo",
            "runId": run_id,
            "poolSize": 1,
            "waitMs": 1000
        })).unwrap())
        .await;
    assert!(acq.ok);
    tokio::time::sleep(Duration::from_millis(25)).await;

    let b1 = Arc::clone(&bridge);
    let status_loop = tokio::spawn(async move {
        for _ in 0..200 {
            let _ = b1.status(None, None);
            tokio::task::yield_now().await;
        }
    });

    let b2 = Arc::clone(&bridge);
    let admit_loop = tokio::spawn(async move {
        for _ in 0..200 {
            let _ = b2
                .dispatch_local(serde_json::from_value(json!({
                    "id": generate_cmd_id(),
                    "action": "tabs",
                    "session": "site:demo#0",
                    "runId": run_id
                })).unwrap())
                .await;
            tokio::task::yield_now().await;
        }
    });

    tokio::time::timeout(Duration::from_secs(5), async {
        status_loop.await.unwrap();
        admit_loop.await.unwrap();
    })
    .await
    .expect("concurrent /status and slot admit_command deadlocked");

    ext_task.abort();
    bridge.shutdown_fast();
}

// ── Regression Bug 3: Cross-Chrome-Profile disconnect mid-write returns UnknownOutcome ──

#[tokio::test]
async fn bug3_cross_profile_disconnect_mid_write_returns_unknown_outcome_never_replays() {
    let port = pick_free_port();
    let cfg = Arc::new(
        WebCliBuilder::new()
            .bridge_mode(BridgeMode::Auto)
            .bridge_port(port)
            .connect_timeout(Duration::from_secs(3))
            .command_timeout(Duration::from_secs(10))
            .into_config(),
    );
    let transport = AdaptiveTransport::new(cfg);

    let initial_status = transport.bridge_status().await.unwrap();
    assert_eq!(initial_status.mode, "embedded");

    // Profile A connects (v1.0.28 journaled)
    let mut ws_a = connect_mock_extension(port, "profile-a", "1.0.28", Some(">=2.1.0")).await;
    wait_for_profile_count(port, 1).await;

    let a_received = Arc::new(tokio::sync::Notify::new());
    let a_received_clone = Arc::clone(&a_received);
    let ext_a_task = tokio::spawn(async move {
        if let Some(Ok(TungMsg::Text(_))) = ws_a.next().await {
            a_received_clone.notify_one();
        }
        while let Some(Ok(_)) = ws_a.next().await {}
    });

    // Send a write command while Profile A is active (profile: None)
    let t_cmd = transport.clone();
    let cmd_task = tokio::spawn(async move {
        t_cmd
            .send_command(BridgeCommandRequest {
                action: "exec".to_string(),
                payload: json!({ "code": "doWrite()", "access": "write" }),
                timeout_ms: Some(10_000),
            })
            .await
    });

    tokio::time::timeout(Duration::from_secs(2), a_received.notified())
        .await
        .expect("Profile A should receive initial write command");

    // Trigger daemon failover via POST /shutdown; Profile A never returns
    let client = loopback_http();
    let resp = client
        .post(format!("http://127.0.0.1:{port}/shutdown"))
        .header("X-OpenCLI", "1")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let replacement_bridge = loop {
        match EmbeddedBridge::start(SocketAddr::from((Ipv4Addr::LOCALHOST, port)), false, None).await
        {
            Ok(b) => break b,
            Err(_) => tokio::time::sleep(Duration::from_millis(10)).await,
        }
    };

    // ONLY Profile B reconnects to the replacement daemon (also journaled v1.0.28!)
    let mut ws_b = connect_mock_extension(port, "profile-b", "1.0.28", Some(">=2.1.0")).await;
    let b_received_count = Arc::new(AtomicUsize::new(0));
    let b_count_clone = Arc::clone(&b_received_count);
    let ext_b_task = tokio::spawn(async move {
        while let Some(Ok(TungMsg::Text(txt))) = ws_b.next().await {
            let cmd: Value = serde_json::from_str(txt.as_str()).unwrap();
            let id = cmd["id"].as_str().unwrap();
            b_count_clone.fetch_add(1, Ordering::SeqCst);
            let _ = ws_b
                .send(TungMsg::Text(
                    json!({ "id": id, "ok": true, "data": "replayed-on-b" })
                        .to_string()
                        .into(),
                ))
                .await;
        }
    });

    let outcome = tokio::time::timeout(Duration::from_secs(5), cmd_task)
        .await
        .expect("send_command must settle")
        .unwrap();
    assert!(
        matches!(outcome, Err(WebCliError::UnknownOutcome { .. })),
        "cross-profile failover MUST return UnknownOutcome, got: {outcome:?}"
    );
    assert_eq!(
        b_received_count.load(Ordering::SeqCst),
        0,
        "write command MUST NEVER be replayed onto Profile B"
    );

    ext_a_task.await.unwrap();
    ext_b_task.abort();
    replacement_bridge.shutdown_fast();
    transport.shutdown().await.unwrap();
}

// ── Regression Bug 5: SiteSlots with random contextId, External Daemon, Ephemeral, pooled writes ──

#[tokio::test]
async fn bug5_site_slots_random_context_id_external_daemon_ephemeral_and_pooled_writes() {
    let tmp = tempfile::tempdir().unwrap();
    let ext_dir = tmp.path().join("ext");
    std::fs::create_dir_all(ext_dir.join("slotdemo")).unwrap();
    std::fs::write(
        ext_dir.join("slotdemo/ops.js"),
        r#"
        import { cli, Strategy } from '@jackwener/opencli/registry';
        cli({
          site: 'slotdemo',
          name: 'read',
          access: 'read',
          strategy: Strategy.COOKIE,
          browser: true,
          navigateBefore: false,
          args: [],
          func: async (page) => {
            const v = await page.evaluate('1 + 1');
            return { ok: true, v };
          },
        });
        cli({
          site: 'slotdemo',
          name: 'write',
          access: 'write',
          strategy: Strategy.COOKIE,
          browser: true,
          navigateBefore: false,
          args: [],
          func: async (page) => {
            const v = await page.evaluate('write-ok');
            return { written: true, v };
          },
        });
        "#,
    )
    .unwrap();

    // Part (i): EmbeddedBridge with real random Chrome Extension contextId "pavmrekj" + profile: None
    let port = pick_free_port();
    let cli = WebCli::builder()
        .bridge_mode(BridgeMode::EmbeddedOnly)
        .bridge_port(port)
        .access_policy(AccessPolicy::ReadWrite)
        .external_adapters_dir(&ext_dir)
        .site_slot(
            "slotdemo",
            SiteSlotPolicy {
                pool_size: 1,
                min_interval_ms: 0,
                max_interval_ms: 0,
            },
        )
        .connect_timeout(Duration::from_secs(3))
        .command_timeout(Duration::from_secs(5))
        .js_pool_size(1)
        .build()
        .unwrap();

    // Ensure embedded bridge is bound before connecting mock extension
    let st = cli.bridge_status().await.unwrap();
    assert_eq!(st.mode, "embedded");

    let mut ws = connect_mock_extension(port, "pavmrekj", "1.0.28", Some(">=2.1.0")).await;
    wait_for_profile_count(port, 1).await;

    let ext_task = tokio::spawn(async move {
        while let Some(Ok(TungMsg::Text(txt))) = ws.next().await {
            let cmd: Value = serde_json::from_str(txt.as_str()).unwrap();
            let id = cmd["id"].as_str().unwrap();
            let action = cmd["action"].as_str().unwrap_or("");
            let data = if action == "tabs" {
                json!([])
            } else {
                json!("ok")
            };
            let _ = ws
                .send(TungMsg::Text(
                    json!({ "id": id, "ok": true, "data": data })
                        .to_string()
                        .into(),
                ))
                .await;
        }
    });

    // Pooled read + TWO back-to-back pooled writes MUST all succeed without 409 session_busy!
    let r1 = cli.call("slotdemo", "read", Value::Null).await.unwrap();
    assert_eq!(r1.data["ok"], json!(true));
    let w1 = cli.call("slotdemo", "write", Value::Null).await.unwrap();
    assert_eq!(w1.data["written"], json!(true));
    let w2 = cli.call("slotdemo", "write", Value::Null).await.unwrap();
    assert_eq!(w2.data["written"], json!(true));

    ext_task.abort();
    cli.shutdown().await.unwrap();

    // Part (ii) & (iii): ExternalOnly daemon records `slot-acquire` + `lease-release`, and Ephemeral skips `slot-acquire`
    let recorded_actions: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded_srv = Arc::clone(&recorded_actions);

    let ext_daemon_app = Router::new()
        .route(
            "/status",
            get(|| async {
                Json(json!({
                    "ok": true,
                    "uptime": 5.0,
                    "daemonVersion": "2.1.0",
                    "extensionConnected": true,
                    "extensionVersion": "1.0.28",
                    "extensionCompatRange": ">=2.1.0",
                    "contextId": "pavmrekj",
                    "profiles": [{
                        "contextId": "pavmrekj",
                        "extensionConnected": true,
                        "extensionVersion": "1.0.28",
                        "extensionCompatRange": ">=2.1.0",
                        "pending": 0
                    }],
                    "pending": 0,
                    "port": 19825
                }))
            }),
        )
        .route(
            "/command",
            axum::routing::post(move |Json(cmd): Json<Value>| {
                let rec = Arc::clone(&recorded_srv);
                async move {
                    let id = cmd["id"].as_str().unwrap_or("").to_string();
                    let action = cmd["action"].as_str().unwrap_or("").to_string();
                    rec.lock().unwrap().push(action.clone());
                    let data = match action.as_str() {
                        "slot-acquire" => json!({ "session": "site:slotdemo#0", "slot": 0, "waitedMs": 0 }),
                        "tabs" => json!([]),
                        _ => json!("ok"),
                    };
                    Json(json!({ "id": id, "ok": true, "data": data }))
                }
            }),
        );

    let ext_listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .unwrap();
    let ext_port = ext_listener.local_addr().unwrap().port();
    let ext_srv = tokio::spawn(async move {
        let _ = axum::serve(ext_listener, ext_daemon_app).await;
    });

    let cli_ext = WebCli::builder()
        .bridge_mode(BridgeMode::ExternalOnly)
        .bridge_port(ext_port)
        .access_policy(AccessPolicy::ReadWrite)
        .external_adapters_dir(&ext_dir)
        .site_slot(
            "slotdemo",
            SiteSlotPolicy {
                pool_size: 1,
                min_interval_ms: 0,
                max_interval_ms: 0,
            },
        )
        .js_pool_size(1)
        .build()
        .unwrap();

    // Pooled read via ExternalOnly -> MUST send slot-acquire and lease-release
    let r_ext = cli_ext.call("slotdemo", "read", Value::Null).await.unwrap();
    assert_eq!(r_ext.data["ok"], json!(true));
    {
        let acts = recorded_actions.lock().unwrap();
        assert!(
            acts.iter().any(|a| a == "slot-acquire"),
            "ExternalOnly pooled call must send slot-acquire, got: {acts:?}"
        );
        assert!(
            acts.iter().any(|a| a == "lease-release"),
            "ExternalOnly pooled call must send lease-release on completion, got: {acts:?}"
        );
    }

    // Ephemeral call -> MUST skip slot-acquire
    recorded_actions.lock().unwrap().clear();
    let mut eph_req = CallRequest::new("slotdemo", "read", Value::Null);
    eph_req.site_session = Some(SiteSessionMode::Ephemeral);
    let r_eph = cli_ext.call_with_options(eph_req).await.unwrap();
    assert_eq!(r_eph.data["ok"], json!(true));
    {
        let acts = recorded_actions.lock().unwrap();
        assert!(
            !acts.iter().any(|a| a == "slot-acquire"),
            "Ephemeral call must skip slot-acquire, got: {acts:?}"
        );
    }

    cli_ext.shutdown().await.unwrap();
    ext_srv.abort();
}

// ── Regression Bug 7 (connect_timeout separation): connect_timeout must NOT eat command_timeout ──

#[tokio::test]
async fn bug7_connect_timeout_does_not_eat_command_timeout() {
    let tmp = tempfile::tempdir().unwrap();
    let ext_dir = tmp.path().join("ext");
    std::fs::create_dir_all(ext_dir.join("slowconn")).unwrap();
    std::fs::write(
        ext_dir.join("slowconn/ping.js"),
        r#"
        import { cli, Strategy } from '@jackwener/opencli/registry';
        cli({
          site: 'slowconn',
          name: 'ping',
          access: 'read',
          strategy: Strategy.COOKIE,
          browser: true,
          navigateBefore: false,
          args: [],
          func: async (page) => {
            const v = await page.evaluate('1');
            return { pong: v };
          },
        });
        "#,
    )
    .unwrap();

    let port = pick_free_port();
    let cli = WebCli::builder()
        .bridge_mode(BridgeMode::EmbeddedOnly)
        .bridge_port(port)
        .external_adapters_dir(&ext_dir)
        .connect_timeout(Duration::from_secs(3))
        .command_timeout(Duration::from_millis(500))
        .js_pool_size(1)
        .build()
        .unwrap();

    // Ensure embedded bridge is listening on `port`
    let _ = cli.bridge_status().await.unwrap();

    // Connect mock extension AFTER 700ms (> command_timeout=500ms, < connect_timeout=3s)
    let delayed_ext = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(700)).await;
        let mut ws = connect_mock_extension(port, "delayed-ctx", "1.0.28", Some(">=2.1.0")).await;
        while let Some(Ok(TungMsg::Text(txt))) = ws.next().await {
            let cmd: Value = serde_json::from_str(txt.as_str()).unwrap();
            let id = cmd["id"].as_str().unwrap();
            let _ = ws
                .send(TungMsg::Text(
                    json!({ "id": id, "ok": true, "data": "ok" })
                        .to_string()
                        .into(),
                ))
                .await;
        }
    });

    let res = cli.call("slowconn", "ping", Value::Null).await.unwrap();
    assert_eq!(res.data["pong"], json!("ok"));

    delayed_ext.abort();
    cli.shutdown().await.unwrap();
}

#[tokio::test]
async fn direct_cdp_navigate_installs_mute_init_script_once_before_navigation() {
    let seen_methods: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_for_ws = Arc::clone(&seen_methods);

    let app = Router::new().route(
        "/devtools/page/mute",
        get(move |ws: WebSocketUpgrade| {
            let seen = Arc::clone(&seen_for_ws);
            async move {
                ws.on_upgrade(move |mut socket| async move {
                    while let Some(Ok(AxumWsMsg::Text(txt))) = socket.next().await {
                        let req: Value = serde_json::from_str(txt.as_str()).unwrap();
                        let id = req["id"].as_u64().unwrap();
                        let method = req["method"].as_str().unwrap().to_string();
                        let params = req.get("params").cloned().unwrap_or(Value::Null);
                        seen.lock().unwrap().push((method.clone(), params));
                        let result = match method.as_str() {
                            "Page.navigate" => json!({ "frameId": "frame-m1" }),
                            "Page.addScriptToEvaluateOnNewDocument" => json!({ "identifier": "1" }),
                            _ => json!({}),
                        };
                        let reply = json!({ "id": id, "result": result });
                        let _ = socket.send(AxumWsMsg::Text(reply.to_string().into())).await;
                    }
                })
            }
        }),
    );

    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let cfg = Arc::new(
        WebCliBuilder::new()
            .bridge_mode(BridgeMode::DirectCdp(format!(
                "ws://{addr}/devtools/page/mute"
            )))
            .into_config(),
    );
    let transport = AdaptiveTransport::new(cfg);

    // First navigate (default muted=true) must install init script BEFORE Page.navigate
    transport
        .send_command(BridgeCommandRequest {
            action: "navigate".to_string(),
            payload: json!({ "url": "https://example.com/1" }),
            timeout_ms: Some(5_000),
        })
        .await
        .unwrap();

    // Second navigate must NOT duplicate Page.addScriptToEvaluateOnNewDocument
    transport
        .send_command(BridgeCommandRequest {
            action: "navigate".to_string(),
            payload: json!({ "url": "https://example.com/2", "muted": true }),
            timeout_ms: Some(5_000),
        })
        .await
        .unwrap();

    let calls = seen_methods.lock().unwrap().clone();
    let add_script_indices: Vec<usize> = calls
        .iter()
        .enumerate()
        .filter(|(_, (m, _))| m == "Page.addScriptToEvaluateOnNewDocument")
        .map(|(i, _)| i)
        .collect();
    let nav_indices: Vec<usize> = calls
        .iter()
        .enumerate()
        .filter(|(_, (m, _))| m == "Page.navigate")
        .map(|(i, _)| i)
        .collect();

    assert_eq!(add_script_indices.len(), 1, "mute init script should be installed once");
    assert_eq!(nav_indices.len(), 2);
    assert!(
        add_script_indices[0] < nav_indices[0],
        "mute init script must be installed before first Page.navigate"
    );
    let src = calls[add_script_indices[0]]
        .1
        .get("source")
        .and_then(Value::as_str)
        .unwrap_or("");
    assert!(src.contains("__wcm_proto") && src.contains("HTMLMediaElement"));

    server.abort();
}
