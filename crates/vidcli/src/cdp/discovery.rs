use crate::config::CdpConfig;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub const DEFAULT_CDP_ENDPOINT: &str = "http://127.0.0.1:9222";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CdpTarget {
    #[serde(rename = "type")]
    pub target_type: String,
    pub url: String,
    pub title: String,
    pub web_socket_debugger_url: Option<String>,
}

/// Parses Chrome's `DevToolsActivePort` file (`<port>\n<ws_path>\n`) into a `ws://127.0.0.1:<port><ws_path>` URL.
pub fn parse_devtools_active_port(content: &str) -> Option<String> {
    let mut lines = content.lines().map(str::trim).filter(|l| !l.is_empty());
    let port_str = lines.next()?;
    let ws_path = lines.next()?;
    let port: u16 = port_str.parse().ok()?;
    if port == 0 {
        return None;
    }
    if ws_path.starts_with('/') {
        Some(format!("ws://127.0.0.1:{port}{ws_path}"))
    } else {
        Some(format!("ws://127.0.0.1:{port}/{ws_path}"))
    }
}

/// Selects the best inspectable CDP page target (1:1 aligned with OpenCLI `selectCDPTarget`).
///
/// Excludes non-`page` targets, `devtools://`, `chrome-extension://`, `about:blank`, and
/// `chrome(-untrusted)://*.top-chrome`, prioritizing `http(s)` pages.
pub fn select_cdp_target(targets: &[CdpTarget]) -> Option<&CdpTarget> {
    let preferred = std::env::var("OPENCLI_CDP_TARGET")
        .ok()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());

    targets
        .iter()
        .enumerate()
        .filter_map(|(index, target)| {
            score_cdp_target(target, preferred.as_deref()).map(|score| (score, index, target))
        })
        .max_by(|(score_a, idx_a, _), (score_b, idx_b, _)| {
            score_a.cmp(score_b).then_with(|| idx_b.cmp(idx_a))
        })
        .map(|(_, _, target)| target)
}

fn score_cdp_target(target: &CdpTarget, preferred: Option<&str>) -> Option<i32> {
    let ws_url = target.web_socket_debugger_url.as_deref()?.trim();
    if ws_url.is_empty() {
        return None;
    }

    let target_type = target.target_type.trim().to_ascii_lowercase();
    let url = target.url.trim().to_ascii_lowercase();
    let title = target.title.trim().to_ascii_lowercase();
    let haystack = format!("{title} {url}");

    if target_type != "page" {
        return None;
    }
    if haystack.contains("devtools") {
        return None;
    }
    if url.starts_with("chrome-extension://") {
        return None;
    }
    if is_top_chrome_url(&url) {
        return None;
    }
    if url.is_empty() || url.starts_with("about:blank") {
        return None;
    }

    let mut score: i32 = 80; // type == "page"

    if let Some(pat) = preferred
        && haystack.contains(pat)
    {
        score += 1000;
    }

    if url.starts_with("https://") {
        score += 60;
    } else if url.starts_with("http://") {
        score += 50;
    }

    if !title.is_empty() && title != "devtools" {
        score += 25;
    }

    Some(score)
}

fn is_top_chrome_url(url: &str) -> bool {
    let rest = url
        .strip_prefix("chrome://")
        .or_else(|| url.strip_prefix("chrome-untrusted://"));
    let Some(rest) = rest else {
        return false;
    };
    let host = rest.split('/').next().unwrap_or("");
    host.ends_with(".top-chrome") || host == "top-chrome"
}

/// Resolves the Chrome CDP endpoint in priority order:
/// 1. `config.endpoint`
/// 2. `VIDCLI_CDP_ENDPOINT`
/// 3. `OPENCLI_CDP_ENDPOINT`
/// 4. OS `DevToolsActivePort` file
/// 5. `http://127.0.0.1:9222`
pub fn discover_cdp_endpoint(config: &CdpConfig) -> String {
    discover_cdp_endpoint_with(
        config,
        |key| std::env::var(key).ok(),
        &default_active_port_paths(),
    )
}

pub(crate) fn discover_cdp_endpoint_with<F>(
    config: &CdpConfig,
    env_get: F,
    active_port_paths: &[PathBuf],
) -> String
where
    F: Fn(&str) -> Option<String>,
{
    if let Some(ep) = config.endpoint.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        return ep.to_string();
    }

    for key in ["VIDCLI_CDP_ENDPOINT", "OPENCLI_CDP_ENDPOINT"] {
        if let Some(ep) = env_get(key).as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            return ep.to_string();
        }
    }

    for path in active_port_paths {
        if let Ok(content) = std::fs::read_to_string(path)
            && let Some(ws_url) = parse_devtools_active_port(&content)
        {
            return ws_url;
        }
    }

    DEFAULT_CDP_ENDPOINT.to_string()
}

fn default_active_port_paths() -> Vec<PathBuf> {
    #[allow(unused_mut)]
    let mut paths = Vec::new();

    #[cfg(target_os = "macos")]
    if let Some(home) = dirs::home_dir() {
        let app_support = home.join("Library/Application Support");
        for rel in [
            "Google/Chrome/DevToolsActivePort",
            "Google/Chrome Canary/DevToolsActivePort",
            "Chromium/DevToolsActivePort",
            "Microsoft Edge/DevToolsActivePort",
            "Arc/User Data/DevToolsActivePort",
            "BraveSoftware/Brave-Browser/DevToolsActivePort",
        ] {
            paths.push(app_support.join(rel));
        }
    }

    #[cfg(target_os = "linux")]
    if let Some(cfg) = dirs::config_dir() {
        for rel in [
            "google-chrome/DevToolsActivePort",
            "chromium/DevToolsActivePort",
            "microsoft-edge/DevToolsActivePort",
            "BraveSoftware/Brave-Browser/DevToolsActivePort",
        ] {
            paths.push(cfg.join(rel));
        }
    }

    #[cfg(target_os = "windows")]
    if let Some(local) = dirs::data_local_dir() {
        for rel in [
            "Google/Chrome/User Data/DevToolsActivePort",
            "Chromium/User Data/DevToolsActivePort",
            "Microsoft/Edge/User Data/DevToolsActivePort",
            "BraveSoftware/Brave-Browser/User Data/DevToolsActivePort",
        ] {
            paths.push(local.join(rel));
        }
    }

    paths
}
