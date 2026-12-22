//! Direct Chrome CDP cookie provider (no Chrome extension, no foreground tab creation).

pub mod cookies;
pub mod discovery;
#[cfg(test)]
mod tests;

#[allow(unused_imports)]
pub use cookies::{
    cookie_matches_host, filter_cookies_for_domains, format_set_cookie_header, matches_cookie_domain,
};
#[allow(unused_imports)]
pub use discovery::{
    CdpTarget, discover_cdp_endpoint, parse_devtools_active_port, select_cdp_target,
};

use crate::config::{BrowserCookie, CdpConfig, CdpStatus, Platform};
use crate::error::{Result, VidCliError};
use cookies::{RawCdpCookie, filter_raw_cdp_cookies};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

type WsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

struct PersistentWs {
    ws_url: String,
    next_req_id: u64,
    stream: WsStream,
}

enum CdpRpcError {
    Protocol(VidCliError),
    Transport(VidCliError),
}

#[derive(Debug, Deserialize)]
struct VersionResponse {
    #[serde(rename = "Browser")]
    browser: Option<String>,
    #[serde(rename = "webSocketDebuggerUrl")]
    web_socket_debugger_url: Option<String>,
}

enum ResolvedWs {
    Browser(String),
    Page(String),
}

#[derive(Clone)]
pub struct CdpCookieProvider {
    config: CdpConfig,
    http: reqwest::Client,
    cache: Arc<RwLock<HashMap<Platform, (Instant, Vec<BrowserCookie>)>>>,
    browser_snapshot: Arc<RwLock<Option<(Instant, Vec<RawCdpCookie>)>>>,
    session: Arc<tokio::sync::Mutex<Option<PersistentWs>>>,
}

impl CdpCookieProvider {
    pub fn new(config: CdpConfig) -> Result<Self> {
        crate::install_crypto_provider();
        let http = reqwest::Client::builder()
            .no_proxy()
            .timeout(config.timeout)
            .build()
            .map_err(|e| VidCliError::CdpConnect {
                endpoint: config.endpoint.clone(),
                message: format!("failed to build CDP HTTP client: {e}"),
            })?;
        Ok(Self {
            config,
            http,
            cache: Arc::new(RwLock::new(HashMap::new())),
            browser_snapshot: Arc::new(RwLock::new(None)),
            session: Arc::new(tokio::sync::Mutex::new(None)),
        })
    }

    pub async fn check(&self) -> Result<CdpStatus> {
        let endpoint = discover_cdp_endpoint(&self.config);
        if is_ws_url(&endpoint) {
            let ws_url = endpoint.clone();
            let mut guard = self.session.lock().await;
            let already_open = guard.as_ref().is_some_and(|s| s.ws_url == ws_url);
            if !already_open {
                let stream = connect_ws(&endpoint, &ws_url, self.config.timeout).await?;
                *guard = Some(PersistentWs {
                    ws_url: ws_url.clone(),
                    next_req_id: 1,
                    stream,
                });
            }
            return Ok(CdpStatus {
                endpoint,
                browser: None,
                websocket_url: ws_url,
            });
        }

        let base = endpoint.trim_end_matches('/').to_string();
        if let Ok(Some((browser, ws_url))) = self.fetch_browser_version(&base).await {
            return Ok(CdpStatus {
                endpoint: base,
                browser,
                websocket_url: ws_url,
            });
        }

        let ws_url = self.fetch_page_target_ws(&base).await?;
        Ok(CdpStatus {
            endpoint: base,
            browser: None,
            websocket_url: ws_url,
        })
    }

    pub async fn get_cookies(
        &self,
        platform: Platform,
        domains: &[&str],
    ) -> Result<Vec<BrowserCookie>> {
        if self.config.cookie_cache_ttl > Duration::ZERO {
            let now_unix = current_unix_secs();
            {
                let guard = self.cache.read().unwrap_or_else(|e| e.into_inner());
                if let Some((fetched_at, cookies)) = guard.get(&platform)
                    && fetched_at.elapsed() < self.config.cookie_cache_ttl
                {
                    return Ok(cookies
                        .iter()
                        .filter(|c| c.expires <= 0.0 || c.expires > now_unix)
                        .cloned()
                        .collect());
                }
            }

            let snapshot_hit = {
                let snap = self
                    .browser_snapshot
                    .read()
                    .unwrap_or_else(|e| e.into_inner());
                snap.as_ref().and_then(|(fetched_at, raw)| {
                    (fetched_at.elapsed() < self.config.cookie_cache_ttl)
                        .then(|| filter_raw_cdp_cookies(raw, domains, now_unix))
                })
            };
            if let Some(filtered) = snapshot_hit {
                let mut guard = self.cache.write().unwrap_or_else(|e| e.into_inner());
                guard.insert(platform, (Instant::now(), filtered.clone()));
                return Ok(filtered);
            }
        }
        self.refresh_cookies(platform, domains).await
    }

    pub async fn refresh_cookies(
        &self,
        platform: Platform,
        domains: &[&str],
    ) -> Result<Vec<BrowserCookie>> {
        let (is_browser_wide, raw) = self.fetch_raw_cookies(domains).await?;
        let now_unix = current_unix_secs();
        let fetched_at = Instant::now();
        if is_browser_wide {
            let mut snap = self
                .browser_snapshot
                .write()
                .unwrap_or_else(|e| e.into_inner());
            *snap = Some((fetched_at, raw.clone()));
        }
        let filtered = filter_raw_cdp_cookies(&raw, domains, now_unix);
        let mut guard = self.cache.write().unwrap_or_else(|e| e.into_inner());
        guard.insert(platform, (fetched_at, filtered.clone()));
        Ok(filtered)
    }

    pub fn invalidate(&self, platform: Platform) {
        {
            let mut guard = self.cache.write().unwrap_or_else(|e| e.into_inner());
            guard.remove(&platform);
        }
        let mut snap = self
            .browser_snapshot
            .write()
            .unwrap_or_else(|e| e.into_inner());
        *snap = None;
    }

    async fn fetch_raw_cookies(&self, domains: &[&str]) -> Result<(bool, Vec<RawCdpCookie>)> {
        let endpoint = discover_cdp_endpoint(&self.config);
        let resolved = self.resolve_ws(&endpoint).await?;
        match resolved {
            ResolvedWs::Browser(ws_url) => {
                let raw = self
                    .cdp_get_cookies(&endpoint, &ws_url, "Storage.getCookies", json!({}))
                    .await?;
                Ok((true, raw))
            }
            ResolvedWs::Page(ws_url) => {
                let urls = build_urls_for_domains(domains);
                let params = if urls.is_empty() {
                    json!({})
                } else {
                    json!({ "urls": urls })
                };
                let raw = self
                    .cdp_get_cookies(&endpoint, &ws_url, "Network.getCookies", params)
                    .await?;
                Ok((false, raw))
            }
        }
    }

    async fn resolve_ws(&self, endpoint: &str) -> Result<ResolvedWs> {
        if is_ws_url(endpoint) {
            if endpoint.contains("/devtools/page/") {
                return Ok(ResolvedWs::Page(endpoint.to_string()));
            }
            return Ok(ResolvedWs::Browser(endpoint.to_string()));
        }

        let base = endpoint.trim_end_matches('/');
        if let Ok(Some((_, ws_url))) = self.fetch_browser_version(base).await {
            return Ok(ResolvedWs::Browser(ws_url));
        }

        let ws_url = self.fetch_page_target_ws(base).await?;
        Ok(ResolvedWs::Page(ws_url))
    }

    async fn fetch_browser_version(
        &self,
        base: &str,
    ) -> Result<Option<(Option<String>, String)>> {
        let url = format!("{base}/json/version");
        let resp = self
            .http
            .get(&url)
            .send()
            .await
            .map_err(|e| VidCliError::CdpConnect {
                endpoint: Some(base.to_string()),
                message: format!("GET {url} failed: {e}"),
            })?;
        if !resp.status().is_success() {
            return Ok(None);
        }
        let body: VersionResponse = resp.json().await.map_err(|e| VidCliError::CdpConnect {
            endpoint: Some(base.to_string()),
            message: format!("invalid JSON from {url}: {e}"),
        })?;
        let Some(ws_url) = body
            .web_socket_debugger_url
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        else {
            return Ok(None);
        };
        Ok(Some((body.browser, ws_url)))
    }

    async fn fetch_page_target_ws(&self, base: &str) -> Result<String> {
        let url = format!("{base}/json");
        let resp = self
            .http
            .get(&url)
            .send()
            .await
            .map_err(|e| VidCliError::CdpConnect {
                endpoint: Some(base.to_string()),
                message: format!("GET {url} failed: {e}"),
            })?;
        if !resp.status().is_success() {
            return Err(VidCliError::CdpConnect {
                endpoint: Some(base.to_string()),
                message: format!("GET {url} returned HTTP {}", resp.status().as_u16()),
            });
        }
        let targets: Vec<CdpTarget> = resp.json().await.map_err(|e| VidCliError::CdpConnect {
            endpoint: Some(base.to_string()),
            message: format!("invalid JSON from {url}: {e}"),
        })?;
        let target = select_cdp_target(&targets).ok_or_else(|| VidCliError::CdpConnect {
            endpoint: Some(base.to_string()),
            message: "no inspectable CDP page target found".to_string(),
        })?;
        target
            .web_socket_debugger_url
            .clone()
            .ok_or_else(|| VidCliError::CdpConnect {
                endpoint: Some(base.to_string()),
                message: "selected CDP target missing webSocketDebuggerUrl".to_string(),
            })
    }

    async fn cdp_get_cookies(
        &self,
        endpoint: &str,
        ws_url: &str,
        method: &str,
        params: Value,
    ) -> Result<Vec<RawCdpCookie>> {
        let timeout = self.config.timeout;
        let mut guard = self.session.lock().await;

        for attempt in 0..2 {
            let (mut conn, reused) = match guard.take() {
                Some(existing) if existing.ws_url == ws_url => (existing, true),
                _ => {
                    let stream = connect_ws(endpoint, ws_url, timeout).await?;
                    (
                        PersistentWs {
                            ws_url: ws_url.to_string(),
                            next_req_id: 1,
                            stream,
                        },
                        false,
                    )
                }
            };

            match send_cdp_cookies_rpc(endpoint, &mut conn, method, &params, timeout).await {
                Ok(cookies) => {
                    *guard = Some(conn);
                    return Ok(cookies);
                }
                Err(CdpRpcError::Protocol(err)) => {
                    *guard = Some(conn);
                    return Err(err);
                }
                Err(CdpRpcError::Transport(err)) => {
                    if reused && attempt == 0 {
                        continue;
                    }
                    return Err(err);
                }
            }
        }

        unreachable!("CDP retry loop always returns on attempt 1")
    }
}

async fn connect_ws(endpoint: &str, ws_url: &str, timeout: Duration) -> Result<WsStream> {
    let (stream, _) = tokio::time::timeout(timeout, tokio_tungstenite::connect_async(ws_url))
        .await
        .map_err(|_| VidCliError::CdpConnect {
            endpoint: Some(endpoint.to_string()),
            message: format!("timed out connecting to CDP WebSocket after {timeout:?}"),
        })?
        .map_err(|e| VidCliError::CdpConnect {
            endpoint: Some(endpoint.to_string()),
            message: format!("WebSocket connect to {ws_url} failed: {e}"),
        })?;
    Ok(stream)
}

async fn send_cdp_cookies_rpc(
    endpoint: &str,
    conn: &mut PersistentWs,
    method: &str,
    params: &Value,
    timeout: Duration,
) -> std::result::Result<Vec<RawCdpCookie>, CdpRpcError> {
    let req_id = conn.next_req_id;
    conn.next_req_id = conn.next_req_id.wrapping_add(1).max(1);
    let endpoint_owned = endpoint.to_string();

    tokio::time::timeout(timeout, async {
        let req = json!({
            "id": req_id,
            "method": method,
            "params": params,
        });
        conn.stream
            .send(Message::Text(req.to_string().into()))
            .await
            .map_err(|e| {
                CdpRpcError::Transport(VidCliError::CdpConnect {
                    endpoint: Some(endpoint_owned.clone()),
                    message: format!("CDP send '{method}' failed: {e}"),
                })
            })?;

        while let Some(frame) = conn.stream.next().await {
            let msg = frame.map_err(|e| {
                CdpRpcError::Transport(VidCliError::CdpConnect {
                    endpoint: Some(endpoint_owned.clone()),
                    message: format!("CDP WebSocket read failed: {e}"),
                })
            })?;

            match msg {
                Message::Ping(data) => {
                    let _ = conn.stream.send(Message::Pong(data)).await;
                }
                Message::Close(_) => break,
                Message::Text(text) => {
                    let Ok(val) = serde_json::from_str::<Value>(&text) else {
                        continue;
                    };
                    if val.get("id").and_then(Value::as_u64) != Some(req_id) {
                        continue;
                    }

                    if let Some(err) = val.get("error") {
                        let msg = err
                            .get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("unknown CDP RPC error");
                        return Err(CdpRpcError::Protocol(VidCliError::CdpConnect {
                            endpoint: Some(endpoint_owned.clone()),
                            message: format!("CDP '{method}' error: {msg}"),
                        }));
                    }

                    let cookies_val = val
                        .get("result")
                        .and_then(|r| r.get("cookies"))
                        .cloned()
                        .unwrap_or_else(|| Value::Array(Vec::new()));
                    let cookies: Vec<RawCdpCookie> = serde_json::from_value(cookies_val)
                        .map_err(|e| {
                            CdpRpcError::Protocol(VidCliError::CdpConnect {
                                endpoint: Some(endpoint_owned.clone()),
                                message: format!("failed to parse CDP cookies: {e}"),
                            })
                        })?;
                    return Ok(cookies);
                }
                _ => {}
            }
        }

        Err(CdpRpcError::Transport(VidCliError::CdpConnect {
            endpoint: Some(endpoint_owned),
            message: format!("CDP WebSocket closed before '{method}' response"),
        }))
    })
    .await
    .map_err(|_| {
        CdpRpcError::Transport(VidCliError::CdpConnect {
            endpoint: Some(endpoint.to_string()),
            message: format!("CDP '{method}' timed out after {timeout:?}"),
        })
    })?
}

fn current_unix_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn is_ws_url(url: &str) -> bool {
    url.starts_with("ws://") || url.starts_with("wss://")
}

fn build_urls_for_domains(domains: &[&str]) -> Vec<String> {
    let mut urls = Vec::with_capacity(domains.len() * 2);
    for domain in domains {
        let root = domain.trim().trim_start_matches('.');
        if root.is_empty() {
            continue;
        }
        urls.push(format!("https://{root}/"));
        if !root.starts_with("www.") {
            urls.push(format!("https://www.{root}/"));
        }
    }
    urls
}
