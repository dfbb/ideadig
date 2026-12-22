use super::discovery::{DEFAULT_CDP_ENDPOINT, discover_cdp_endpoint_with};
use super::{
    CdpCookieProvider, CdpTarget, cookie_matches_host, filter_cookies_for_domains,
    format_set_cookie_header, matches_cookie_domain, parse_devtools_active_port, select_cdp_target,
};
use crate::config::{BrowserCookie, CdpConfig, Platform};
use futures_util::{SinkExt, StreamExt};
use reqwest::cookie::CookieStore;
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;
use url::Url;

fn make_cookie(
    name: &str,
    value: &str,
    domain: &str,
    path: &str,
    expires: f64,
    secure: bool,
) -> BrowserCookie {
    BrowserCookie {
        name: name.to_string(),
        value: value.to_string(),
        domain: domain.to_string(),
        path: path.to_string(),
        expires,
        http_only: false,
        secure,
    }
}

async fn spawn_mock_http<F>(handler: F) -> SocketAddr
where
    F: Fn(&str) -> (u16, String) + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handler = Arc::new(handler);

    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let handler = Arc::clone(&handler);
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let Ok(n) = stream.read(&mut buf).await else {
                    return;
                };
                if n == 0 {
                    return;
                }
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or("/");
                let (status, body) = handler(path);
                let reason = match status {
                    200 => "OK",
                    404 => "Not Found",
                    _ => "Error",
                };
                let resp = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });

    addr
}

async fn spawn_mock_ws<F>(handler: F) -> SocketAddr
where
    F: Fn(Value) -> Vec<Value> + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handler = Arc::new(handler);

    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let handler = Arc::clone(&handler);
            tokio::spawn(async move {
                let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else {
                    return;
                };
                while let Some(Ok(msg)) = ws.next().await {
                    match msg {
                        Message::Text(text) => {
                            let Ok(val) = serde_json::from_str::<Value>(&text) else {
                                continue;
                            };
                            for reply in handler(val) {
                                if ws.send(Message::Text(reply.to_string().into())).await.is_err() {
                                    return;
                                }
                            }
                        }
                        Message::Close(_) => {
                            let _ = ws.close(None).await;
                            return;
                        }
                        _ => {}
                    }
                }
            });
        }
    });

    addr
}

#[test]
fn test_parse_devtools_active_port() {
    assert_eq!(
        parse_devtools_active_port("9222\n/devtools/browser/abc-123\n"),
        Some("ws://127.0.0.1:9222/devtools/browser/abc-123".to_string())
    );
    assert_eq!(parse_devtools_active_port(""), None);
    assert_eq!(parse_devtools_active_port("notaport\n/devtools/browser/abc\n"), None);
    assert_eq!(parse_devtools_active_port("0\n/devtools/browser/abc\n"), None);
    assert_eq!(parse_devtools_active_port("9222\n"), None);

    // Verify endpoint discovery priority chain
    let tmp = tempfile::tempdir().unwrap();
    let port_file = tmp.path().join("DevToolsActivePort");
    std::fs::write(&port_file, "9333\n/devtools/browser/from-file\n").unwrap();

    let cfg_explicit = CdpConfig {
        endpoint: Some("http://127.0.0.1:9555".to_string()),
        ..CdpConfig::auto()
    };
    assert_eq!(
        discover_cdp_endpoint_with(&cfg_explicit, |_| Some("http://env".into()), &[port_file.clone()]),
        "http://127.0.0.1:9555"
    );

    let cfg_auto = CdpConfig::auto();
    assert_eq!(
        discover_cdp_endpoint_with(
            &cfg_auto,
            |k| match k {
                "VIDCLI_CDP_ENDPOINT" => Some("http://127.0.0.1:9444".into()),
                "OPENCLI_CDP_ENDPOINT" => Some("http://127.0.0.1:9445".into()),
                _ => None,
            },
            &[port_file.clone()]
        ),
        "http://127.0.0.1:9444"
    );
    assert_eq!(
        discover_cdp_endpoint_with(
            &cfg_auto,
            |k| (k == "OPENCLI_CDP_ENDPOINT").then(|| "http://127.0.0.1:9445".into()),
            &[port_file.clone()]
        ),
        "http://127.0.0.1:9445"
    );
    assert_eq!(
        discover_cdp_endpoint_with(&cfg_auto, |_| None, &[port_file]),
        "ws://127.0.0.1:9333/devtools/browser/from-file"
    );
    assert_eq!(
        discover_cdp_endpoint_with(&cfg_auto, |_| None, &[]),
        DEFAULT_CDP_ENDPOINT
    );
}

#[test]
fn test_select_cdp_target_scoring() {
    let rejected = vec![
        CdpTarget {
            target_type: "page".into(),
            url: "devtools://devtools/bundled/inspector.html".into(),
            title: "DevTools".into(),
            web_socket_debugger_url: Some("ws://127.0.0.1:9222/devtools/page/1".into()),
        },
        CdpTarget {
            target_type: "page".into(),
            url: "chrome-extension://abcdef/popup.html".into(),
            title: "Extension".into(),
            web_socket_debugger_url: Some("ws://127.0.0.1:9222/devtools/page/2".into()),
        },
        CdpTarget {
            target_type: "service_worker".into(),
            url: "https://www.bilibili.com/sw.js".into(),
            title: "SW".into(),
            web_socket_debugger_url: Some("ws://127.0.0.1:9222/devtools/page/3".into()),
        },
        CdpTarget {
            target_type: "page".into(),
            url: "about:blank".into(),
            title: "".into(),
            web_socket_debugger_url: Some("ws://127.0.0.1:9222/devtools/page/4".into()),
        },
        CdpTarget {
            target_type: "page".into(),
            url: "chrome://tab-search.top-chrome/".into(),
            title: "Tab Search".into(),
            web_socket_debugger_url: Some("ws://127.0.0.1:9222/devtools/page/5".into()),
        },
        CdpTarget {
            target_type: "page".into(),
            url: "chrome-untrusted://read-anything-side-panel.top-chrome/".into(),
            title: "Side Panel".into(),
            web_socket_debugger_url: Some("ws://127.0.0.1:9222/devtools/page/6".into()),
        },
    ];
    assert!(select_cdp_target(&rejected).is_none());

    let mut targets = rejected;
    targets.push(CdpTarget {
        target_type: "page".into(),
        url: "chrome://settings/".into(),
        title: "Settings".into(),
        web_socket_debugger_url: Some("ws://127.0.0.1:9222/devtools/page/settings".into()),
    });
    targets.push(CdpTarget {
        target_type: "page".into(),
        url: "https://www.bilibili.com/video/BV1xx".into(),
        title: "Bilibili".into(),
        web_socket_debugger_url: Some("ws://127.0.0.1:9222/devtools/page/bili".into()),
    });

    let picked = select_cdp_target(&targets).expect("should select https page");
    assert_eq!(
        picked.web_socket_debugger_url.as_deref(),
        Some("ws://127.0.0.1:9222/devtools/page/bili")
    );
}

#[test]
fn test_cookie_domain_and_expiry_filtering() {
    // (a) OpenCLI root-domain scope matching
    assert!(matches_cookie_domain("www.douyin.com", "douyin.com"));
    assert!(matches_cookie_domain(".bilibili.com", "bilibili.com"));
    assert!(!matches_cookie_domain("evilbilibili.com", "bilibili.com"));

    // (b) RFC 6265 request-level host matching
    assert!(!cookie_matches_host("www.douyin.com", "v.douyin.com"));
    assert!(cookie_matches_host("www.douyin.com", "www.douyin.com"));
    assert!(cookie_matches_host(".bilibili.com", "api.bilibili.com"));
    assert!(cookie_matches_host(".bilibili.com", "bilibili.com"));
    assert!(!cookie_matches_host(".bilibili.com", "evilbilibili.com"));

    // (c) Expiry & domain filtering
    let cookies = vec![
        make_cookie("expired", "1", ".bilibili.com", "/", 100.0, false),
        make_cookie("session_neg", "2", ".bilibili.com", "/", -1.0, true),
        make_cookie("session_zero", "3", "www.bilibili.com", "/", 0.0, false),
        make_cookie("valid_future", "4", ".bilibili.com", "/", 300.0, true),
        make_cookie("other_site", "5", ".youtube.com", "/", 300.0, true),
    ];
    let filtered = filter_cookies_for_domains(&cookies, &["bilibili.com"], 200.0);
    let names: Vec<&str> = filtered.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, vec!["session_neg", "session_zero", "valid_future"]);

    // (d) format_set_cookie_header + real reqwest::cookie::Jar RFC 6265 enforcement
    let jar = reqwest::cookie::Jar::default();
    let test_cookies = [
        make_cookie("host_only", "h1", "www.douyin.com", "/", -1.0, false),
        make_cookie("domain_wide", "d1", ".bilibili.com", "/", -1.0, false),
        make_cookie("scoped_path", "p1", "www.douyin.com", "/video", -1.0, false),
        make_cookie("only_https", "s1", "www.douyin.com", "/", -1.0, true),
    ];
    for c in &test_cookies {
        let (origin, header) = format_set_cookie_header(c);
        jar.add_cookie_str(&header, &Url::parse(&origin).unwrap());
    }

    // Host-only: sent to www.douyin.com, NOT to v.douyin.com
    let www_http = jar
        .cookies(&Url::parse("http://www.douyin.com/").unwrap())
        .map(|v| v.to_str().unwrap().to_string())
        .unwrap_or_default();
    assert!(www_http.contains("host_only=h1"));
    assert!(!www_http.contains("only_https=s1")); // Secure NOT sent over http://
    assert!(!www_http.contains("scoped_path=p1")); // Path=/video NOT sent to /

    assert!(jar.cookies(&Url::parse("http://v.douyin.com/").unwrap()).is_none());

    // Path boundary: /video sent to /video/123, NOT to /api
    let video_http = jar
        .cookies(&Url::parse("http://www.douyin.com/video/123").unwrap())
        .map(|v| v.to_str().unwrap().to_string())
        .unwrap_or_default();
    assert!(video_http.contains("scoped_path=p1"));

    let api_http = jar
        .cookies(&Url::parse("http://www.douyin.com/api/123").unwrap())
        .map(|v| v.to_str().unwrap().to_string())
        .unwrap_or_default();
    assert!(!api_http.contains("scoped_path=p1"));

    // Secure boundary: sent over https://
    let www_https = jar
        .cookies(&Url::parse("https://www.douyin.com/").unwrap())
        .map(|v| v.to_str().unwrap().to_string())
        .unwrap_or_default();
    assert!(www_https.contains("only_https=s1"));

    // Domain cookie: sent to api.bilibili.com
    let bili_api = jar
        .cookies(&Url::parse("https://api.bilibili.com/x/web-interface/nav").unwrap())
        .map(|v| v.to_str().unwrap().to_string())
        .unwrap_or_default();
    assert!(bili_api.contains("domain_wide=d1"));
}

#[tokio::test]
async fn test_cdp_client_ignores_proxy_and_installs_crypto() {
    fn assert_clone_send_sync<T: Clone + Send + Sync>() {}
    assert_clone_send_sync::<CdpCookieProvider>();

    let ws_addr = spawn_mock_ws(|req| {
        assert_eq!(req["method"], "Storage.getCookies");
        let id = req["id"].as_u64().unwrap();
        vec![
            // Emit an unsolicited CDP event frame first to verify skipping
            json!({ "method": "Target.targetCreated", "params": {} }),
            json!({
                "id": id,
                "result": {
                    "cookies": [
                        {
                            "name": "SESSDATA",
                            "value": "bili-secret",
                            "domain": ".bilibili.com",
                            "path": "/",
                            "expires": -1.0,
                            "httpOnly": true,
                            "secure": true
                        },
                        {
                            "name": "SID",
                            "value": "yt-secret",
                            "domain": ".youtube.com",
                            "path": "/",
                            "expires": -1.0,
                            "httpOnly": false,
                            "secure": true
                        },
                        {
                            "name": "EXPIRED_BILI",
                            "value": "old",
                            "domain": ".bilibili.com",
                            "path": "/",
                            "expires": 100.0,
                            "httpOnly": false,
                            "secure": false
                        }
                    ]
                }
            }),
        ]
    })
    .await;

    let ws_url = format!("ws://{ws_addr}/devtools/browser/test-id");
    let ws_url_for_http = ws_url.clone();
    let http_addr = spawn_mock_http(move |path| match path {
        "/json/version" => (
            200,
            json!({
                "Browser": "Chrome/132.0.0.0",
                "webSocketDebuggerUrl": ws_url_for_http,
            })
            .to_string(),
        ),
        _ => (404, "{}".to_string()),
    })
    .await;

    let endpoint = format!("http://{http_addr}");
    let provider = CdpCookieProvider::new(CdpConfig {
        endpoint: Some(endpoint.clone()),
        timeout: Duration::from_secs(5),
        cookie_cache_ttl: Duration::from_secs(60),
        allow_anonymous_fallback: false,
    })
    .expect("provider builds without prior rdlp::Client::new");

    let status = provider.check().await.expect("check() succeeds");
    assert_eq!(status.endpoint, endpoint);
    assert_eq!(status.browser.as_deref(), Some("Chrome/132.0.0.0"));
    assert_eq!(status.websocket_url, ws_url);

    let cookies = provider
        .get_cookies(Platform::Bilibili, &["bilibili.com"])
        .await
        .expect("get_cookies succeeds");
    assert_eq!(cookies.len(), 1);
    assert_eq!(cookies[0].name, "SESSDATA");
    assert_eq!(cookies[0].value, "bili-secret");
}

#[tokio::test]
async fn test_cdp_page_target_fallback_and_cache_invalidation() {
    let ws_hits = Arc::new(AtomicUsize::new(0));
    let ws_hits_srv = Arc::clone(&ws_hits);

    let ws_addr = spawn_mock_ws(move |req| {
        assert_eq!(req["method"], "Network.getCookies");
        let urls = req["params"]["urls"].as_array().expect("urls array");
        assert!(urls.iter().any(|u| u.as_str() == Some("https://douyin.com/")));
        let count = ws_hits_srv.fetch_add(1, Ordering::SeqCst) + 1;
        let id = req["id"].as_u64().unwrap();
        vec![json!({
            "id": id,
            "result": {
                "cookies": [
                    {
                        "name": "ttwid",
                        "value": format!("tok-{count}"),
                        "domain": "www.douyin.com",
                        "path": "/",
                        "expires": -1.0,
                        "httpOnly": false,
                        "secure": true
                    },
                    {
                        "name": "other",
                        "value": "ignore",
                        "domain": ".twitter.com",
                        "path": "/",
                        "expires": -1.0,
                        "httpOnly": false,
                        "secure": true
                    }
                ]
            }
        })]
    })
    .await;

    let page_ws_url = format!("ws://{ws_addr}/devtools/page/target-1");
    let http_addr = spawn_mock_http(move |path| match path {
        "/json/version" => (404, "not found".to_string()),
        "/json" => (
            200,
            json!([
                {
                    "type": "page",
                    "url": "devtools://devtools/bundled/inspector.html",
                    "title": "DevTools",
                    "webSocketDebuggerUrl": "ws://127.0.0.1:1/devtools/page/bad"
                },
                {
                    "type": "page",
                    "url": "https://www.douyin.com/",
                    "title": "Douyin",
                    "webSocketDebuggerUrl": page_ws_url
                }
            ])
            .to_string(),
        ),
        _ => (404, "{}".to_string()),
    })
    .await;

    let provider = CdpCookieProvider::new(CdpConfig {
        endpoint: Some(format!("http://{http_addr}")),
        timeout: Duration::from_secs(5),
        cookie_cache_ttl: Duration::from_secs(300),
        allow_anonymous_fallback: false,
    })
    .unwrap();

    // 1st call: falls back to /json -> page target -> Network.getCookies
    let c1 = provider
        .get_cookies(Platform::Douyin, &["douyin.com"])
        .await
        .unwrap();
    assert_eq!(c1.len(), 1);
    assert_eq!(c1[0].name, "ttwid");
    assert_eq!(c1[0].value, "tok-1");
    assert_eq!(ws_hits.load(Ordering::SeqCst), 1);

    // 2nd call: served from TTL cache without touching WS
    let c2 = provider
        .get_cookies(Platform::Douyin, &["douyin.com"])
        .await
        .unwrap();
    assert_eq!(c2[0].value, "tok-1");
    assert_eq!(ws_hits.load(Ordering::SeqCst), 1);

    // Invalidate cache -> triggers fresh WS fetch
    provider.invalidate(Platform::Douyin);
    let c3 = provider
        .get_cookies(Platform::Douyin, &["douyin.com"])
        .await
        .unwrap();
    assert_eq!(c3[0].value, "tok-2");
    assert_eq!(ws_hits.load(Ordering::SeqCst), 2);

    // refresh_cookies bypasses cache directly
    let c4 = provider
        .refresh_cookies(Platform::Douyin, &["douyin.com"])
        .await
        .unwrap();
    assert_eq!(c4[0].value, "tok-3");
    assert_eq!(ws_hits.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn test_cdp_cache_refilters_expired_and_jar_respects_max_age() {
    let ws_hits = Arc::new(AtomicUsize::new(0));
    let ws_hits_srv = Arc::clone(&ws_hits);

    let ws_addr = spawn_mock_ws(move |req| {
        ws_hits_srv.fetch_add(1, Ordering::SeqCst);
        let id = req["id"].as_u64().unwrap();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs_f64();
        vec![json!({
            "id": id,
            "result": {
                "cookies": [
                    {
                        "name": "SHORT",
                        "value": "ephemeral",
                        "domain": ".bilibili.com",
                        "path": "/",
                        "expires": now + 0.15,
                        "httpOnly": false,
                        "secure": false
                    },
                    {
                        "name": "SESS",
                        "value": "persistent-session",
                        "domain": ".bilibili.com",
                        "path": "/",
                        "expires": -1.0,
                        "httpOnly": true,
                        "secure": true
                    }
                ]
            }
        })]
    })
    .await;

    let provider = CdpCookieProvider::new(CdpConfig {
        endpoint: Some(format!("ws://{ws_addr}/devtools/browser/exp")),
        timeout: Duration::from_secs(5),
        cookie_cache_ttl: Duration::from_secs(300),
        allow_anonymous_fallback: false,
    })
    .unwrap();

    let first = provider
        .get_cookies(Platform::Bilibili, &["bilibili.com"])
        .await
        .unwrap();
    assert_eq!(first.len(), 2);
    assert_eq!(ws_hits.load(Ordering::SeqCst), 1);

    tokio::time::sleep(Duration::from_millis(220)).await;
    let cached = provider
        .get_cookies(Platform::Bilibili, &["bilibili.com"])
        .await
        .unwrap();
    assert_eq!(ws_hits.load(Ordering::SeqCst), 1, "still served from cache");
    let names: Vec<&str> = cached.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, vec!["SESS"], "expired cached cookie must be filtered out");

    // Verify format_set_cookie_header_at emits Max-Age for persistent cookies
    let expired_cookie = make_cookie("OLD", "1", ".bilibili.com", "/", 100.0, false);
    let (origin, hdr) = super::cookies::format_set_cookie_header_at(&expired_cookie, 200.0);
    assert!(hdr.contains("Max-Age=0"), "got: {hdr}");
    let jar = reqwest::cookie::Jar::default();
    jar.add_cookie_str(&hdr, &Url::parse(&origin).unwrap());
    assert!(jar.cookies(&Url::parse("http://api.bilibili.com/").unwrap()).is_none());

    let live_cookie = make_cookie("LIVE", "2", ".bilibili.com", "/", 260.0, false);
    let (origin2, hdr2) = super::cookies::format_set_cookie_header_at(&live_cookie, 200.0);
    assert!(hdr2.contains("Max-Age=60"), "got: {hdr2}");
    jar.add_cookie_str(&hdr2, &Url::parse(&origin2).unwrap());
    let sent = jar
        .cookies(&Url::parse("http://api.bilibili.com/").unwrap())
        .unwrap();
    assert!(sent.to_str().unwrap().contains("LIVE=2"));
}

#[tokio::test]
async fn test_cdp_ignores_unreachable_proxy_in_fresh_process() {
    if std::env::var_os("VIDCLI_CDP_PROXY_CHILD").is_none() {
        let exe = std::env::current_exe().unwrap();
        let output = std::process::Command::new(exe)
            .args([
                "--exact",
                "cdp::tests::test_cdp_ignores_unreachable_proxy_in_fresh_process",
                "--nocapture",
            ])
            .env("VIDCLI_CDP_PROXY_CHILD", "1")
            .env("HTTP_PROXY", "http://127.0.0.1:1")
            .env("HTTPS_PROXY", "http://127.0.0.1:1")
            .env("ALL_PROXY", "http://127.0.0.1:1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "fresh-process CDP proxy isolation child failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    // Fresh OS process: cold rustls CryptoProvider + broken HTTP/HTTPS/ALL_PROXY env vars
    let ws_addr = spawn_mock_ws(|req| {
        let id = req["id"].as_u64().unwrap();
        vec![json!({
            "id": id,
            "result": { "cookies": [{ "name": "SID", "value": "ok", "domain": ".bilibili.com", "path": "/", "expires": -1.0, "httpOnly": true, "secure": true }] }
        })]
    })
    .await;
    let ws_url = format!("ws://{ws_addr}/devtools/browser/proxy-test");
    let ws_url_http = ws_url.clone();
    let http_addr = spawn_mock_http(move |path| match path {
        "/json/version" => (
            200,
            json!({ "Browser": "Chrome/132", "webSocketDebuggerUrl": ws_url_http }).to_string(),
        ),
        _ => (404, "{}".into()),
    })
    .await;

    let provider = CdpCookieProvider::new(CdpConfig {
        endpoint: Some(format!("http://{http_addr}")),
        timeout: Duration::from_secs(5),
        cookie_cache_ttl: Duration::from_secs(60),
        allow_anonymous_fallback: false,
    })
    .expect("cold CdpCookieProvider::new must install crypto provider and ignore broken proxy");
    let status = provider.check().await.expect("check() must bypass HTTP_PROXY");
    assert_eq!(status.websocket_url, ws_url);
    let cookies = provider
        .get_cookies(Platform::Bilibili, &["bilibili.com"])
        .await
        .expect("get_cookies() must bypass proxy");
    assert_eq!(cookies.len(), 1);
    assert_eq!(cookies[0].name, "SID");
}

#[tokio::test]
async fn test_cdp_reuses_single_ws_connection_and_filters_chips_partition_keys() {
    let ws_connects = Arc::new(AtomicUsize::new(0));
    let rpc_calls = Arc::new(AtomicUsize::new(0));
    let ws_connects_srv = Arc::clone(&ws_connects);
    let rpc_calls_srv = Arc::clone(&rpc_calls);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ws_addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            ws_connects_srv.fetch_add(1, Ordering::SeqCst);
            let rpc_calls_srv = Arc::clone(&rpc_calls_srv);
            tokio::spawn(async move {
                let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else {
                    return;
                };
                while let Some(Ok(Message::Text(text))) = ws.next().await {
                    let Ok(req) = serde_json::from_str::<Value>(&text) else {
                        continue;
                    };
                    let id = req["id"].as_u64().unwrap();
                    let call_no = rpc_calls_srv.fetch_add(1, Ordering::SeqCst) + 1;
                    let reply = json!({
                        "id": id,
                        "result": {
                            "cookies": [
                                {
                                    "name": "SESSDATA",
                                    "value": format!("bili-{call_no}"),
                                    "domain": ".bilibili.com",
                                    "path": "/",
                                    "expires": -1.0,
                                    "httpOnly": true,
                                    "secure": true
                                },
                                {
                                    "name": "VISITOR_INFO1_LIVE",
                                    "value": "third-party-google",
                                    "domain": ".youtube.com",
                                    "path": "/",
                                    "expires": -1.0,
                                    "httpOnly": true,
                                    "secure": true,
                                    "partitionKey": {
                                        "topLevelSite": "https://google.com",
                                        "hasCrossSiteAncestor": true
                                    }
                                },
                                {
                                    "name": "VISITOR_INFO1_LIVE",
                                    "value": "same-site-partitioned",
                                    "domain": ".youtube.com",
                                    "path": "/",
                                    "expires": -1.0,
                                    "httpOnly": true,
                                    "secure": true,
                                    "partitionKey": {
                                        "topLevelSite": "https://youtube.com",
                                        "hasCrossSiteAncestor": false
                                    }
                                },
                                {
                                    "name": "VISITOR_INFO1_LIVE",
                                    "value": "real-top-level",
                                    "domain": ".youtube.com",
                                    "path": "/",
                                    "expires": -1.0,
                                    "httpOnly": true,
                                    "secure": true
                                },
                                {
                                    "name": "SAME_SITE_ONLY",
                                    "value": "kept-if-uncontested",
                                    "domain": ".youtube.com",
                                    "path": "/",
                                    "expires": -1.0,
                                    "httpOnly": false,
                                    "secure": true,
                                    "partitionKey": {
                                        "topLevelSite": "https://youtube.com",
                                        "hasCrossSiteAncestor": false
                                    }
                                }
                            ]
                        }
                    });
                    if ws.send(Message::Text(reply.to_string().into())).await.is_err() {
                        break;
                    }
                }
            });
        }
    });

    let provider = CdpCookieProvider::new(CdpConfig {
        endpoint: Some(format!("ws://{ws_addr}/devtools/browser/reuse-test")),
        timeout: Duration::from_secs(5),
        cookie_cache_ttl: Duration::from_secs(300),
        allow_anonymous_fallback: false,
    })
    .unwrap();

    // check() opens the single WS connection and keeps it open
    provider.check().await.unwrap();
    provider.check().await.unwrap();
    assert_eq!(ws_connects.load(Ordering::SeqCst), 1);

    // 1st platform reuses that exact WS (still 1 WS connect, 1 RPC)
    let bili = provider
        .get_cookies(Platform::Bilibili, &["bilibili.com"])
        .await
        .unwrap();
    assert_eq!(bili.len(), 1);
    assert_eq!(bili[0].value, "bili-1");
    assert_eq!(ws_connects.load(Ordering::SeqCst), 1);
    assert_eq!(rpc_calls.load(Ordering::SeqCst), 1);

    // 2nd platform served from shared browser snapshot (still 1 WS connect, 1 RPC)
    let yt = provider
        .get_cookies(Platform::YouTube, &["youtube.com", "google.com"])
        .await
        .unwrap();
    assert_eq!(ws_connects.load(Ordering::SeqCst), 1);
    assert_eq!(rpc_calls.load(Ordering::SeqCst), 1);
    assert_eq!(yt.len(), 2);
    let visitor = yt.iter().find(|c| c.name == "VISITOR_INFO1_LIVE").unwrap();
    assert_eq!(visitor.value, "real-top-level");
    let same_site = yt.iter().find(|c| c.name == "SAME_SITE_ONLY").unwrap();
    assert_eq!(same_site.value, "kept-if-uncontested");

    // Invalidate + refresh reuses the SAME WS connection with incremented req_id (still 1 WS connect, 2 RPCs)
    provider.invalidate(Platform::Bilibili);
    let bili2 = provider
        .get_cookies(Platform::Bilibili, &["bilibili.com"])
        .await
        .unwrap();
    assert_eq!(bili2[0].value, "bili-2");
    assert_eq!(ws_connects.load(Ordering::SeqCst), 1);
    assert_eq!(rpc_calls.load(Ordering::SeqCst), 2);
}
