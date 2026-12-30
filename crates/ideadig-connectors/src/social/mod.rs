//! Social media connector (`webcli` + `vidcli` + HTTP) split by domain capability.

mod bookmarks;
mod filter_time;
mod hydrate;
mod search;
mod twitter_enrich;

pub use bookmarks::{
    BOOKMARK_EARLY_STOP_CONSECUTIVE_SEEN, BookmarkSyncReport, MAX_BOOKMARKS_PER_PLATFORM,
    apply_bookmark_early_stop, clamp_bookmark_limit, merge_bookmark_streams,
};
#[allow(unused_imports)]
pub(crate) use bookmarks::parse_skipped_unsupported;
pub use filter_time::{
    ACTIVE_SEARCH_MAX_AGE_DAYS, ACTIVE_SEARCH_SUBSEQUENT_MAX_AGE_DAYS, ActiveSearchFilter,
    active_search_item_keys, apply_twitter_since_operator, is_published_within_days,
    parse_published_timestamp,
};
#[allow(unused_imports)]
pub(crate) use filter_time::normalize_timestamp;
pub use search::is_youtube_url;
pub use twitter_enrich::{
    derive_non_url_title_from_markdown, is_bare_url_title, is_url_titled_twitter_item,
};
pub use webcli::{DitingBinarySource, DitingUpdateReport};

use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use serde_json::{Map, Value};
use vidcli::VidCli;
use webcli::{
    AccessPolicy, AuthLoginOptions, AuthLoginResult, AuthStatusMode, AuthStatusOptions,
    AuthStatusRow, BridgeStatus, BrowserConnectKind, Comment, CommentsQuery, CommentsTarget,
    FsPolicy, WebCli, WebCliError, WindowMode,
};

use hydrate::reset_vidcli_temp_dir;
use crate::RawFeedItem;
use crate::adapters::materialize_tier1_adapters;
use crate::error::ConnectorError;
use crate::media::MediaLocalizer;
use crate::video::{LocalAsrFallbackConfig, OpenRouterAsrConfig, build_default_vidcli};

const HTTP_TIMEOUT_SECS: u64 = 60;
const BRIDGE_CONNECT_TIMEOUT_SECS: u64 = 12;
const AUTH_STATUS_TIMEOUT_SECS: u64 = 12;

#[derive(Clone)]
pub struct SocialConnector {
    webcli: WebCli,
    http: reqwest::Client,
    media_dir: Arc<RwLock<Option<PathBuf>>>,
    media: MediaLocalizer,
    vidcli: VidCli,
    vidcli_temp_dir: PathBuf,
    asr_config: Arc<RwLock<Option<OpenRouterAsrConfig>>>,
    local_asr_config: Arc<RwLock<Option<LocalAsrFallbackConfig>>>,
}


impl SocialConnector {
    pub fn new(state_dir: PathBuf, adapters_dir: PathBuf) -> Result<Self, ConnectorError> {
        materialize_tier1_adapters(&adapters_dir)?;
        let vidcli_temp_dir = state_dir.join("vidcli_tmp");
        reset_vidcli_temp_dir(&vidcli_temp_dir);

        let webcli = WebCli::builder()
            .access_policy(AccessPolicy::ReadOnly)
            .window_mode(WindowMode::Background)
            .fs_policy(FsPolicy::NoDiskIo)
            .connect_timeout(Duration::from_secs(BRIDGE_CONNECT_TIMEOUT_SECS))
            .state_dir(state_dir)
            .external_adapters_dir(adapters_dir)
            .build()?;

        let http = build_http_client()?;
        let media = MediaLocalizer::new()?;
        let vidcli = build_default_vidcli(Some(vidcli_temp_dir.clone()))?;
        Ok(Self {
            webcli,
            http,
            media_dir: Arc::new(RwLock::new(None)),
            media,
            vidcli,
            vidcli_temp_dir,
            asr_config: Arc::new(RwLock::new(None)),
            local_asr_config: Arc::new(RwLock::new(None)),
        })
    }

    pub fn new_with_media_dir(
        state_dir: PathBuf,
        adapters_dir: PathBuf,
        media_dir: PathBuf,
    ) -> Result<Self, ConnectorError> {
        let connector = Self::new(state_dir, adapters_dir)?;
        connector.set_media_dir(media_dir);
        Ok(connector)
    }

    pub fn with_media_dir(self, media_dir: PathBuf) -> Self {
        self.set_media_dir(media_dir);
        self
    }

    pub fn set_media_dir(&self, media_dir: PathBuf) {
        if let Ok(mut guard) = self.media_dir.write() {
            *guard = Some(media_dir);
        }
    }

    pub fn media_dir(&self) -> Option<PathBuf> {
        self.media_dir.read().ok().and_then(|guard| guard.clone())
    }

    pub fn with_vidcli_temp_dir(mut self, dir: PathBuf) -> Self {
        reset_vidcli_temp_dir(&dir);
        self.vidcli_temp_dir = dir.clone();
        if let Ok(cli) = build_default_vidcli(Some(dir)) {
            self.vidcli = cli;
        }
        self
    }

    pub fn set_asr_config(&self, config: Option<OpenRouterAsrConfig>) {
        if let Ok(mut guard) = self.asr_config.write() {
            *guard = config;
        }
    }

    pub fn asr_config(&self) -> Option<OpenRouterAsrConfig> {
        self.asr_config.read().ok().and_then(|guard| guard.clone())
    }

    pub fn set_local_asr_config(&self, config: Option<LocalAsrFallbackConfig>) {
        if let Ok(mut guard) = self.local_asr_config.write() {
            *guard = config;
        }
    }

    pub fn local_asr_config(&self) -> Option<LocalAsrFallbackConfig> {
        self.local_asr_config
            .read()
            .ok()
            .and_then(|guard| guard.clone())
    }

    pub fn with_webcli(webcli: WebCli) -> Self {
        let http = build_http_client().unwrap_or_else(|_| reqwest::Client::new());
        let media = MediaLocalizer::fallback_default();
        let vidcli_temp_dir = std::env::temp_dir().join(format!(
            "ideadig_vidcli_tmp_{}",
            std::process::id()
        ));
        reset_vidcli_temp_dir(&vidcli_temp_dir);
        let vidcli = build_default_vidcli(Some(vidcli_temp_dir.clone()))
            .or_else(|_| VidCli::new().map_err(ConnectorError::from))
            .expect("default VidCli construction must not fail");
        Self {
            webcli,
            http,
            media_dir: Arc::new(RwLock::new(None)),
            media,
            vidcli,
            vidcli_temp_dir,
            asr_config: Arc::new(RwLock::new(None)),
            local_asr_config: Arc::new(RwLock::new(None)),
        }
    }

    pub fn webcli(&self) -> &WebCli {
        &self.webcli
    }

    pub fn set_diting_auto_update(&self, enabled: bool) {
        self.webcli.set_diting_auto_update(enabled);
    }

    pub async fn restart_diting(&self, reason: &str) -> Result<(), ConnectorError> {
        Ok(self.webcli.restart_diting(reason).await?)
    }

    pub async fn check_diting_update(
        &self,
        apply: bool,
    ) -> Result<webcli::DitingUpdateReport, ConnectorError> {
        Ok(self.webcli.check_diting_update(apply).await?)
    }

    pub async fn bridge_status(&self) -> BridgeStatus {
        match self.webcli.bridge_status().await {
            Ok(status) => status,
            Err(_) => BridgeStatus {
                mode: "disconnected".to_string(),
                connected: false,
                daemon_version: None,
                port: 19825,
                profiles: Vec::new(),
                active_leases: 0,
                ..Default::default()
            },
        }
    }

    /// Returns whether `platform` depends on the Chrome Extension bridge
    /// (as opposed to direct HTTP sources like `hackernews` or `arxiv`).
    pub fn platform_requires_browser(platform: &str) -> bool {
        !matches!(normalize_platform(platform).as_str(), "hackernews" | "arxiv")
    }

    /// Returns true when `err` indicates the Chrome Extension bridge is disconnected/unavailable.
    pub fn is_bridge_unavailable_error(err: &ConnectorError) -> bool {
        matches!(
            err,
            ConnectorError::WebCli(WebCliError::BrowserConnect {
                kind: BrowserConnectKind::ExtensionNotConnected
                    | BrowserConnectKind::DaemonUnavailable
                    | BrowserConnectKind::ProfileDisconnected,
                ..
            })
        )
    }

    /// Checks bridge connectivity, briefly waiting up to `max_wait` for a waking extension.
    pub async fn wait_for_bridge_connected(&self, max_wait: Duration) -> BridgeStatus {
        let mut status = self.bridge_status().await;
        if status.connected || max_wait.is_zero() {
            return status;
        }
        let deadline = Instant::now() + max_wait;
        while Instant::now() < deadline {
            let remaining = deadline.saturating_duration_since(Instant::now());
            tokio::time::sleep(remaining.min(Duration::from_millis(250))).await;
            status = self.bridge_status().await;
            if status.connected {
                break;
            }
        }
        status
    }

    pub async fn auth_status(
        &self,
        sites: &[&str],
    ) -> Result<Vec<AuthStatusRow>, ConnectorError> {
        let opts = AuthStatusOptions {
            sites: if sites.is_empty() {
                None
            } else {
                Some(sites.iter().map(|s| (*s).to_string()).collect())
            },
            mode: AuthStatusMode::Quick,
            timeout: Some(Duration::from_secs(AUTH_STATUS_TIMEOUT_SECS)),
            ..Default::default()
        };
        let mut rows = self.webcli.auth_status(opts).await?;
        let fallback_sites: Vec<String> = rows
            .iter()
            .filter(|r| r.logged_in.is_none() && r.checked == "skipped")
            .map(|r| r.site.clone())
            .collect();
        if !fallback_sites.is_empty()
            && let Ok(full_rows) = self
                .webcli
                .auth_status(AuthStatusOptions {
                    sites: Some(fallback_sites),
                    mode: AuthStatusMode::Full,
                    timeout: Some(Duration::from_secs(AUTH_STATUS_TIMEOUT_SECS)),
                    ..Default::default()
                })
                .await
        {
            for full in full_rows {
                if let Some(slot) = rows.iter_mut().find(|r| r.site == full.site) {
                    *slot = full;
                }
            }
        }
        Ok(rows)
    }

    pub async fn auth_login(&self, site: &str) -> Result<AuthLoginResult, ConnectorError> {
        let opts = AuthLoginOptions {
            window_mode: Some(WindowMode::Foreground),
            ..Default::default()
        };
        Ok(self.webcli.auth_login(site, opts).await?)
    }

    pub async fn fetch_comments(
        &self,
        url: &str,
        _platform: &str,
        limit: usize,
    ) -> Result<Vec<Comment>, ConnectorError> {
        let query = CommentsQuery {
            target: CommentsTarget::Url {
                url: url.to_string(),
            },
            limit: Some(limit.clamp(1, u32::MAX as usize) as u32),
            with_replies: Some(true),
            profile: None,
            extra: Map::new(),
        };

        match self.webcli.comments(query).await {
            Ok(res) => Ok(res.comments),
            Err(WebCliError::EmptyResult { .. }) => Ok(Vec::new()),
            Err(err) => Err(err.into()),
        }
    }

    async fn localize_markdown(
        &self,
        markdown: &str,
        extra_images: &[(String, String)],
        platform: &str,
    ) -> String {
        let media_dir = self.media_dir();
        self.media
            .localize_markdown_images(markdown, extra_images, platform, media_dir.as_deref())
            .await
    }

    async fn localize_items_media(&self, items: &mut [RawFeedItem], platform: &str) {
        let Some(media_dir) = self.media_dir() else {
            return;
        };
        for item in items {
            item.content = self
                .media
                .localize_markdown_images(&item.content, &[], platform, Some(media_dir.as_path()))
                .await;
        }
    }
}

fn is_media_localized_platform(platform: &str) -> bool {
    matches!(platform, "weibo" | "zhihu" | "twitter")
}

fn labeled_images(urls: &[String]) -> Vec<(String, String)> {
    urls.iter()
        .enumerate()
        .map(|(i, u)| (format!("图片 {}", i + 1), u.clone()))
        .collect()
}

fn append_missing_images(markdown: &mut String, image_urls: &[String]) {
    let mut added = Vec::new();
    for (idx, raw) in image_urls.iter().enumerate() {
        let url = raw.trim();
        if url.is_empty() || url.starts_with("data:") || markdown.contains(url) {
            continue;
        }
        added.push(format!("![图片 {}]({url})", idx + 1));
    }
    if !added.is_empty() {
        if !markdown.trim().is_empty() {
            markdown.push_str("\n\n");
        }
        markdown.push_str(&added.join("\n\n"));
    }
}

fn extract_string_list(val: Option<&Value>) -> Vec<String> {
    val.and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

fn looks_like_html_markup(s: &str) -> bool {
    let t = s.trim();
    t.starts_with('<')
        && t.contains('>')
        && (t.contains("</") || t.contains("<p") || t.contains("<div") || t.contains("<figure"))
}

fn build_http_client() -> Result<reqwest::Client, ConnectorError> {
    Ok(reqwest::Client::builder()
        .timeout(Duration::from_secs(HTTP_TIMEOUT_SECS))
        .user_agent("IdeaDig/0.1 (+https://ideadig.local)")
        .build()?)
}

fn normalize_platform(platform: &str) -> String {
    match platform.trim().to_ascii_lowercase().as_str() {
        "x" => "twitter".to_string(),
        "hn" | "hacker_news" => "hackernews".to_string(),
        other => other.to_string(),
    }
}

fn extract_rows(data: &Value) -> Vec<&Map<String, Value>> {
    if let Some(arr) = data.as_array() {
        return arr.iter().filter_map(Value::as_object).collect();
    }
    if let Some(arr) = data.get("items").and_then(Value::as_array) {
        return arr.iter().filter_map(Value::as_object).collect();
    }
    Vec::new()
}

fn value_as_string(val: Option<&Value>) -> Option<String> {
    match val? {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}
