//! Browser-level multi-target CDP pool tests for `DirectCdpTransport`.

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
use tokio_tungstenite::tungstenite::Message;
use webcli::browser::{DaemonCommand, DirectCdpTransport};
use webcli::error::WebCliError;

#[derive(Debug, Clone)]
struct RecordedCall {
    method: String,
    session_id: Option<String>,
    params: Value,
}

#[derive(Default)]
struct MockState {
    calls: Vec<RecordedCall>,
    cookies: Vec<Value>,
    target_urls: HashMap<String, String>,
    attached_sessions: HashMap<String, String>, // session_id -> target_id
    closed_targets: Vec<String>,
    frames_by_target: HashMap<String, Value>,
}

struct MockCdpServer {
    ws_url: String,
    state: Arc<Mutex<MockState>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for MockCdpServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn start_mock_cdp(path: &'static str) -> MockCdpServer {
    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .await
        .expect("bind mock cdp listener");
    let addr = listener.local_addr().unwrap();
    let state = Arc::new(Mutex::new(MockState::default()));
    let state_srv = Arc::clone(&state);
    let next_target = Arc::new(AtomicU64::new(1));
    let next_session = Arc::new(AtomicU64::new(1));

    let task = tokio::spawn(async move {
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        let expected = path.to_string();
        let ws_stream = tokio_tungstenite::accept_hdr_async(stream, move |req: &Request, resp: Response| {
            assert_eq!(req.uri().path(), expected);
            Ok(resp)
        })
        .await
        .expect("accept mock cdp ws");

        let (mut sink, mut stream) = ws_stream.split();

        while let Some(Ok(Message::Text(txt))) = stream.next().await {
            let req: Value = serde_json::from_str(txt.as_str()).unwrap();
            let id = req["id"].as_u64().unwrap();
            let method = req["method"].as_str().unwrap().to_string();
            let session_id = req.get("sessionId").and_then(Value::as_str).map(str::to_string);
            let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

            let (result, event) = {
                let mut st = state_srv.lock().unwrap();
                st.calls.push(RecordedCall {
                    method: method.clone(),
                    session_id: session_id.clone(),
                    params: params.clone(),
                });

                match method.as_str() {
                    "Target.createTarget" => {
                        let n = next_target.fetch_add(1, Ordering::Relaxed);
                        let tid = format!("target-{n}");
                        let url = params
                            .get("url")
                            .and_then(Value::as_str)
                            .unwrap_or("about:blank")
                            .to_string();
                        st.target_urls.insert(tid.clone(), url);
                        (json!({ "targetId": tid }), None)
                    }
                    "Target.attachToTarget" => {
                        let tid = params["targetId"].as_str().unwrap().to_string();
                        let n = next_session.fetch_add(1, Ordering::Relaxed);
                        let sid = format!("sid-{n}");
                        st.attached_sessions.insert(sid.clone(), tid);
                        (json!({ "sessionId": sid }), None)
                    }
                    "Target.closeTarget" => {
                        let tid = params["targetId"].as_str().unwrap().to_string();
                        st.closed_targets.push(tid.clone());
                        st.target_urls.remove(&tid);
                        st.attached_sessions.retain(|_, v| v != &tid);
                        (json!({ "success": true }), None)
                    }
                    "Storage.setCookies" => {
                        if let Some(arr) = params.get("cookies").and_then(Value::as_array) {
                            st.cookies = arr.clone();
                        }
                        (json!({}), None)
                    }
                    "Storage.getCookies" => (json!({ "cookies": st.cookies.clone() }), None),
                    "Page.enable" | "Network.enable" => (json!({}), None),
                    "Page.addScriptToEvaluateOnNewDocument" => (json!({ "identifier": "1" }), None),
                    "Page.navigate" => {
                        let url = params["url"].as_str().unwrap().to_string();
                        if let Some(sid) = session_id.as_deref() {
                            if let Some(tid) = st.attached_sessions.get(sid).cloned() {
                                st.target_urls.insert(tid, url.clone());
                            }
                        }
                        let ev = json!({
                            "method": "Page.frameNavigated",
                            "sessionId": session_id,
                            "params": {
                                "frame": {
                                    "id": "frame-root",
                                    "url": url,
                                }
                            }
                        });
                        (json!({ "frameId": "frame-root" }), Some(ev))
                    }
                    "Page.getFrameTree" => {
                        let tid = session_id
                            .as_deref()
                            .and_then(|sid| st.attached_sessions.get(sid))
                            .cloned()
                            .unwrap_or_default();
                        let tree = st.frames_by_target.get(&tid).cloned().unwrap_or_else(|| {
                            let url = st
                                .target_urls
                                .get(&tid)
                                .cloned()
                                .unwrap_or_else(|| "https://example.com".to_string());
                            json!({
                                "frame": {
                                    "id": "frame-root",
                                    "name": "",
                                    "url": url,
                                },
                                "childFrames": [
                                    {
                                        "frame": {
                                            "id": "frame-child-1",
                                            "parentId": "frame-root",
                                            "name": "inner",
                                            "url": "https://example.com/embed",
                                        },
                                        "childFrames": []
                                    }
                                ]
                            })
                        });
                        (json!({ "frameTree": tree }), None)
                    }
                    "Page.createIsolatedWorld" => {
                        let fid = params["frameId"].as_str().unwrap();
                        (json!({ "executionContextId": if fid == "frame-child-1" { 42 } else { 1 } }), None)
                    }
                    "Runtime.evaluate" => {
                        let expr = params["expression"].as_str().unwrap_or("");
                        let ctx_id = params.get("contextId").and_then(Value::as_u64);
                        let value = if expr == "location.href" {
                            let tid = session_id
                                .as_deref()
                                .and_then(|sid| st.attached_sessions.get(sid));
                            tid.and_then(|t| st.target_urls.get(t))
                                .cloned()
                                .map(Value::String)
                                .unwrap_or(Value::Null)
                        } else if let Some(cid) = ctx_id {
                            json!({ "expr": expr, "contextId": cid })
                        } else {
                            json!({ "expr": expr, "session": session_id })
                        };
                        (json!({ "result": { "type": "object", "value": value } }), None)
                    }
                    "Page.captureScreenshot" => (json!({ "data": "cG5n" }), None),
                    "Input.insertText" => (json!({}), None),
                    "DOM.getDocument" => (json!({ "root": { "nodeId": 1 } }), None),
                    "DOM.querySelector" => (json!({ "nodeId": 7 }), None),
                    "DOM.setFileInputFiles" => (json!({}), None),
                    _ => (json!({}), None),
                }
            };

            if let Some(ev) = event {
                let _ = sink.send(Message::Text(ev.to_string().into())).await;
            }
            let reply = json!({ "id": id, "result": result });
            let _ = sink.send(Message::Text(reply.to_string().into())).await;
        }
    });

    MockCdpServer {
        ws_url: format!("ws://{addr}{path}"),
        state,
        task,
    }
}

fn make_cmd(id: &str, action: &str, session: Option<&str>, extra: Value) -> DaemonCommand {
    let mut cmd = DaemonCommand {
        id: id.to_string(),
        action: action.to_string(),
        session: session.map(str::to_string),
        ..Default::default()
    };
    if let Value::Object(mut map) = extra {
        if let Some(page) = map.remove("page").and_then(|v| v.as_str().map(str::to_string)) {
            cmd.page = Some(page);
        }
        cmd.extra = map;
    }
    cmd
}

#[tokio::test]
async fn browser_level_cdp_creates_anchor_target_and_injects_cookies() {
    let srv = start_mock_cdp("/devtools/browser/test-id").await;
    let cdp = DirectCdpTransport::connect(&srv.ws_url, Duration::from_secs(5))
        .await
        .expect("connect browser-level cdp");

    assert!(cdp.is_browser_level());
    assert!(cdp.is_alive());

    // Anchor target (about:blank) must be created on connect at browser level
    {
        let st = srv.state.lock().unwrap();
        assert_eq!(st.calls.len(), 1);
        assert_eq!(st.calls[0].method, "Target.createTarget");
        assert!(st.calls[0].session_id.is_none());
        assert_eq!(st.calls[0].params["url"], json!("about:blank"));
    }

    // Browser-level Storage.setCookies has no sessionId
    let sample_cookies = vec![
        json!({ "name": "sid", "value": "abc", "domain": ".example.com", "path": "/" }),
        json!({ "name": "tok", "value": "xyz", "domain": ".other.com", "path": "/" }),
    ];
    cdp.set_browser_cookies(&sample_cookies, Duration::from_secs(5))
        .await
        .expect("set_browser_cookies");

    {
        let st = srv.state.lock().unwrap();
        let set_call = st
            .calls
            .iter()
            .find(|c| c.method == "Storage.setCookies")
            .expect("Storage.setCookies recorded");
        assert!(set_call.session_id.is_none());
        assert_eq!(set_call.params["cookies"].as_array().unwrap().len(), 2);
    }

    let got = cdp
        .get_browser_cookies(Duration::from_secs(5))
        .await
        .expect("get_browser_cookies");
    assert_eq!(got.len(), 2);

    // `cookies` action filters by domain
    let filtered = cdp
        .dispatch(
            &make_cmd("c1", "cookies", None, json!({ "domain": "example.com" })),
            Duration::from_secs(5),
        )
        .await
        .expect("cookies dispatch");
    assert!(filtered.ok);
    let arr = filtered.data.unwrap().as_array().unwrap().clone();
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["name"], json!("sid"));

    // tabs(list) MUST exclude the internal anchor target
    let listed = cdp
        .dispatch(
            &make_cmd("t1", "tabs", Some("default"), json!({ "op": "list" })),
            Duration::from_secs(5),
        )
        .await
        .expect("tabs list");
    assert!(listed.ok);
    assert_eq!(listed.data.unwrap(), json!([]));

    cdp.close_nonblocking();
    assert!(!cdp.is_alive());
}

#[tokio::test]
async fn browser_level_cdp_multiplexes_tabs_mute_frames_and_cleanup() {
    let srv = start_mock_cdp("/devtools/browser/test-id").await;
    let cdp = DirectCdpTransport::connect(&srv.ws_url, Duration::from_secs(5))
        .await
        .unwrap();

    // navigate auto-creates + attaches target with flatten:true + installs mute script once
    let nav1 = cdp
        .dispatch(
            &make_cmd(
                "n1",
                "navigate",
                Some("site:a"),
                json!({ "url": "https://example.com/one" }),
            ),
            Duration::from_secs(5),
        )
        .await
        .unwrap();
    assert!(nav1.ok);
    let page_a1 = nav1.page.clone().expect("navigate returns target page id");
    assert_eq!(nav1.data.as_ref().unwrap()["url"], json!("https://example.com/one"));
    assert_eq!(nav1.data.as_ref().unwrap()["timedOut"], json!(false));

    // Second navigate on same target does NOT reinstall mute script
    let mut nav2_cmd = make_cmd(
        "n2",
        "navigate",
        Some("site:a"),
        json!({ "url": "https://example.com/two" }),
    );
    nav2_cmd.page = Some(page_a1.clone());
    let nav2 = cdp.dispatch(&nav2_cmd, Duration::from_secs(5)).await.unwrap();
    assert_eq!(nav2.page.as_deref(), Some(page_a1.as_str()));

    {
        let st = srv.state.lock().unwrap();
        let attach_call = st
            .calls
            .iter()
            .find(|c| c.method == "Target.attachToTarget" && c.params["targetId"] == page_a1)
            .expect("attachToTarget called");
        assert_eq!(attach_call.params["flatten"], json!(true));

        let mute_calls: Vec<_> = st
            .calls
            .iter()
            .filter(|c| c.method == "Page.addScriptToEvaluateOnNewDocument")
            .collect();
        assert_eq!(mute_calls.len(), 1, "mute script installed once per target");
        let src = mute_calls[0].params["source"].as_str().unwrap();
        assert!(src.contains("HTMLMediaElement"));
    }

    // tabs(new) and tabs(new-fresh) create isolated targets in the session
    let new_tab = cdp
        .dispatch(
            &make_cmd(
                "tn1",
                "tabs",
                Some("site:a"),
                json!({ "op": "new", "url": "https://example.com/new" }),
            ),
            Duration::from_secs(5),
        )
        .await
        .unwrap();
    let page_a2 = new_tab.page.clone().unwrap();
    assert_ne!(page_a1, page_a2);

    let fresh_tab = cdp
        .dispatch(
            &make_cmd("tn2", "tabs", Some("site:a"), json!({ "op": "new-fresh" })),
            Duration::from_secs(5),
        )
        .await
        .unwrap();
    let page_a3 = fresh_tab.page.clone().unwrap();
    assert_ne!(page_a2, page_a3);

    // tabs(list) lists the 3 session targets (never the anchor target)
    let list = cdp
        .dispatch(
            &make_cmd("tl1", "tabs", Some("site:a"), json!({ "op": "list" })),
            Duration::from_secs(5),
        )
        .await
        .unwrap();
    let tabs = list.data.unwrap().as_array().unwrap().clone();
    assert_eq!(tabs.len(), 3);
    assert_eq!(tabs[2]["page"], json!(page_a3));
    assert_eq!(tabs[2]["active"], json!(true));

    // tabs(select) switches active target
    let sel = cdp
        .dispatch(
            &make_cmd(
                "ts1",
                "tabs",
                Some("site:a"),
                json!({ "op": "select", "index": 0 }),
            ),
            Duration::from_secs(5),
        )
        .await
        .unwrap();
    assert_eq!(sel.page.as_deref(), Some(page_a1.as_str()));

    // frames flattens Page.getFrameTree in preorder
    let mut frames_cmd = make_cmd("fr1", "frames", Some("site:a"), json!({}));
    frames_cmd.page = Some(page_a1.clone());
    let frames_res = cdp.dispatch(&frames_cmd, Duration::from_secs(5)).await.unwrap();
    let frames = frames_res.data.unwrap().as_array().unwrap().clone();
    assert_eq!(frames.len(), 2);
    assert_eq!(frames[0]["index"], json!(0));
    assert_eq!(frames[0]["id"], json!("frame-root"));
    assert_eq!(frames[1]["index"], json!(1));
    assert_eq!(frames[1]["id"], json!("frame-child-1"));
    assert_eq!(frames[1]["parentId"], json!("frame-root"));

    // exec with frameIndex creates isolated world and evaluates in that context
    let mut exec_frame_cmd = make_cmd(
        "ex1",
        "exec",
        Some("site:a"),
        json!({ "code": "document.title", "frameIndex": 1 }),
    );
    exec_frame_cmd.page = Some(page_a1.clone());
    let exec_res = cdp
        .dispatch(&exec_frame_cmd, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(exec_res.data.unwrap()["contextId"], json!(42));

    // tabs(close) closes a specific target
    let close_res = cdp
        .dispatch(
            &make_cmd(
                "tc1",
                "tabs",
                Some("site:a"),
                json!({ "op": "close", "page": page_a3 }),
            ),
            Duration::from_secs(5),
        )
        .await
        .unwrap();
    assert_eq!(close_res.data.unwrap()["closed"], json!(page_a3));

    // close-owned-tab closes active target (page_a1) and acknowledges cleanup
    let owned = cdp
        .dispatch(
            &make_cmd("co1", "close-owned-tab", Some("site:a"), json!({})),
            Duration::from_secs(5),
        )
        .await
        .unwrap();
    assert_eq!(owned.data.unwrap()["tabCleanup"], json!("closed-owned-tab"));

    // close-window closes remaining targets in the session (page_a2), leaving anchor untouched
    let cw = cdp
        .dispatch(
            &make_cmd("cw1", "close-window", Some("site:a"), json!({})),
            Duration::from_secs(5),
        )
        .await
        .unwrap();
    assert_eq!(cw.data.unwrap()["ok"], json!(true));

    // Another close-owned-tab reports no-owned-tab
    let owned_none = cdp
        .dispatch(
            &make_cmd("co2", "close-owned-tab", Some("site:a"), json!({})),
            Duration::from_secs(5),
        )
        .await
        .unwrap();
    assert_eq!(owned_none.data.unwrap()["tabCleanup"], json!("no-owned-tab"));

    let st = srv.state.lock().unwrap();
    assert!(st.closed_targets.contains(&page_a1));
    assert!(st.closed_targets.contains(&page_a2));
    assert!(st.closed_targets.contains(&page_a3));
    assert!(!st.closed_targets.contains(&"target-1".to_string()), "anchor target must stay alive");

    cdp.close_nonblocking();
}

#[tokio::test]
async fn browser_level_cdp_marks_unsupported_actions_for_l2_fallback() {
    let srv_browser = start_mock_cdp("/devtools/browser/test-id").await;
    let cdp_browser = DirectCdpTransport::connect(&srv_browser.ws_url, Duration::from_secs(5))
        .await
        .unwrap();
    assert!(cdp_browser.is_browser_level());

    for action in ["wait-download", "insert-text", "set-file-input"] {
        let err = cdp_browser
            .dispatch(
                &make_cmd("u1", action, Some("default"), json!({})),
                Duration::from_secs(5),
            )
            .await
            .expect_err(&format!("{action} must return UnsupportedCapability"));
        assert!(
            matches!(err, WebCliError::UnsupportedCapability { .. }),
            "expected UnsupportedCapability for {action}, got {err:?}"
        );
    }
    cdp_browser.close_nonblocking();

    // Legacy page-level mode keeps insert-text and set-file-input working
    let srv_page = start_mock_cdp("/devtools/page/legacy").await;
    let cdp_page = DirectCdpTransport::connect(&srv_page.ws_url, Duration::from_secs(5))
        .await
        .unwrap();
    assert!(!cdp_page.is_browser_level());

    let ins = cdp_page
        .dispatch(
            &make_cmd("p1", "insert-text", None, json!({ "text": "hello" })),
            Duration::from_secs(5),
        )
        .await
        .expect("legacy insert-text succeeds");
    assert_eq!(ins.data.unwrap()["inserted"], json!(true));

    let mut sfi = make_cmd("p2", "set-file-input", None, json!({ "selector": "input[type=file]" }));
    sfi.files = Some(vec!["/tmp/a.png".to_string()]);
    let file_res = cdp_page
        .dispatch(&sfi, Duration::from_secs(5))
        .await
        .expect("legacy set-file-input succeeds");
    assert_eq!(file_res.data.unwrap()["count"], json!(1));

    cdp_page.close_nonblocking();
}

#[tokio::test]
async fn browser_level_cdp_enforces_session_page_ownership_and_rfc6265_cookie_matching() {
    let srv = start_mock_cdp("/devtools/browser/test-id").await;
    let cdp = DirectCdpTransport::connect(&srv.ws_url, Duration::from_secs(5))
        .await
        .unwrap();

    // Create a target owned by session "site:a"
    let nav_a = cdp
        .dispatch(
            &make_cmd(
                "ow1",
                "navigate",
                Some("site:a"),
                json!({ "url": "https://example.com/a" }),
            ),
            Duration::from_secs(5),
        )
        .await
        .unwrap();
    let page_a = nav_a.page.unwrap();
    let targets_before = srv
        .state
        .lock()
        .unwrap()
        .calls
        .iter()
        .filter(|c| c.method == "Target.createTarget")
        .count();

    // Cross-session explicit page access/close/select/navigate/exec must return page_not_found
    for (id, action, extra) in [
        ("ow2", "navigate", json!({ "url": "https://example.com/b", "page": page_a })),
        ("ow3", "exec", json!({ "code": "1", "page": page_a })),
        ("ow4", "tabs", json!({ "op": "select", "page": page_a })),
        ("ow5", "tabs", json!({ "op": "close", "page": page_a })),
        ("ow6", "frames", json!({ "page": page_a })),
        ("ow7", "screenshot", json!({ "page": page_a })),
    ] {
        let res = cdp
            .dispatch(&make_cmd(id, action, Some("site:b"), extra), Duration::from_secs(5))
            .await
            .unwrap();
        assert!(!res.ok, "{action} must fail for foreign session page");
        assert_eq!(res.error_code.as_deref(), Some("page_not_found"), "{action}");
    }

    // Missing explicit page on owning session must also return page_not_found without creating a tab
    let stale_nav = cdp
        .dispatch(
            &make_cmd(
                "ow8",
                "navigate",
                Some("site:a"),
                json!({ "url": "https://example.com/stale", "page": "target-missing" }),
            ),
            Duration::from_secs(5),
        )
        .await
        .unwrap();
    assert!(!stale_nav.ok);
    assert_eq!(stale_nav.error_code.as_deref(), Some("page_not_found"));
    assert_eq!(
        stale_nav.error.as_deref(),
        Some("Page not found: target-missing")
    );
    let targets_after = srv
        .state
        .lock()
        .unwrap()
        .calls
        .iter()
        .filter(|c| c.method == "Target.createTarget")
        .count();
    assert_eq!(targets_before, targets_after, "must not auto-create tab for missing explicit page");

    // Explicit hostOnly cookie must NOT match subdomain; diting dot-stripped domain cookie MUST match
    // subdomains while rejecting lookalike hosts; path "/admin" must NOT match "/administrator".
    cdp.set_browser_cookies(
        &[
            json!({ "name": "hostonly", "value": "1", "domain": "example.com", "hostOnly": true, "path": "/" }),
            json!({ "name": "domainwide", "value": "2", "domain": ".example.com", "path": "/" }),
            json!({ "name": "diting_nodot", "value": "4", "domain": "zhihu.com", "path": "/" }),
            json!({ "name": "sub_only", "value": "5", "domain": "api.zhihu.com", "path": "/" }),
            json!({ "name": "adminonly", "value": "3", "domain": ".example.com", "path": "/admin" }),
        ],
        Duration::from_secs(5),
    )
    .await
    .unwrap();

    let sub_cookies = cdp
        .dispatch(
            &make_cmd(
                "ck1",
                "cookies",
                None,
                json!({ "url": "https://sub.example.com/administrator" }),
            ),
            Duration::from_secs(5),
        )
        .await
        .unwrap();
    let sub_data = sub_cookies.data.unwrap();
    let names: Vec<&str> = sub_data
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["domainwide"]);

    let zhihu_cookies = cdp
        .dispatch(
            &make_cmd(
                "ck_zhihu",
                "cookies",
                None,
                json!({ "url": "https://www.zhihu.com" }),
            ),
            Duration::from_secs(5),
        )
        .await
        .unwrap();
    let zhihu_data = zhihu_cookies.data.unwrap();
    let zhihu_arr = zhihu_data.as_array().unwrap();
    let zhihu_names: Vec<&str> = zhihu_arr
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert_eq!(zhihu_names, vec!["diting_nodot"]);
    assert_eq!(
        zhihu_arr[0]["domain"].as_str(),
        Some(".zhihu.com"),
        "leading dot must be restored so JS cookiesForUrl matches www.zhihu.com"
    );

    let evil_cookies = cdp
        .dispatch(
            &make_cmd(
                "ck_evil",
                "cookies",
                None,
                json!({ "url": "https://evilzhihu.com" }),
            ),
            Duration::from_secs(5),
        )
        .await
        .unwrap();
    assert!(evil_cookies.data.unwrap().as_array().unwrap().is_empty());

    let admin_cookies = cdp
        .dispatch(
            &make_cmd(
                "ck2",
                "cookies",
                None,
                json!({ "url": "https://example.com/admin/settings" }),
            ),
            Duration::from_secs(5),
        )
        .await
        .unwrap();
    let admin_data = admin_cookies.data.unwrap();
    let admin_names: Vec<&str> = admin_data
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert_eq!(admin_names, vec!["hostonly", "domainwide", "adminonly"]);

    cdp.close_nonblocking();
}
