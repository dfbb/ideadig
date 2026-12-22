use crate::config::{BrowserCookie, Platform};
use crate::error::{Result, VidCliError};
use crate::js::QuickJsRunner;
use crate::platform::bilibili::BilibiliExtractor;
use rdlp::download::{DownloadOptions, download_format};
use rdlp::info::{Format, Info};
use rdlp::{Client, Options};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct RdlpClientParams {
    pub proxy: Option<String>,
    pub user_agent: Option<String>,
    pub timeout: Duration,
    pub concurrency: usize,
    pub max_concurrency: usize,
    pub retries: u32,
    pub host_overrides: Vec<(String, SocketAddr)>,
}

impl Default for RdlpClientParams {
    fn default() -> Self {
        Self {
            proxy: None,
            user_agent: None,
            timeout: Duration::from_secs(30),
            concurrency: 8,
            max_concurrency: 16,
            retries: 5,
            host_overrides: Vec::new(),
        }
    }
}

/// RAII cleanup guard removing both `<path>` and `rdlp`'s `<path>.ctrl` resume file on drop.
pub struct DownloadTempGuard {
    path: PathBuf,
    ctrl_path: PathBuf,
    active: bool,
}

impl DownloadTempGuard {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let mut ctrl = path.as_os_str().to_os_string();
        ctrl.push(".ctrl");
        Self {
            path,
            ctrl_path: PathBuf::from(ctrl),
            active: true,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    #[cfg(test)]
    pub fn ctrl_path(&self) -> &Path {
        &self.ctrl_path
    }

    /// Disarms deletion of `<path>` (e.g. after moving it to its final destination).
    /// `<path>.ctrl` is still cleaned up on drop.
    #[cfg(test)]
    pub fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for DownloadTempGuard {
    fn drop(&mut self) {
        if self.active {
            let _ = std::fs::remove_file(&self.path);
        }
        let _ = std::fs::remove_file(&self.ctrl_path);
    }
}

pub struct RdlpBridge;

impl RdlpBridge {
    /// Builds an isolated `rdlp::Client` with `ytdlp_fallback: false`, `quiet: true`,
    /// forwarded `host_overrides`, optional embedded `QuickJsRunner`, and scoped platform cookies.
    pub fn build_client(
        opts: &RdlpClientParams,
        platform: Platform,
        cookies: &[BrowserCookie],
        js_runner: Option<Arc<QuickJsRunner>>,
    ) -> Result<Client> {
        crate::install_crypto_provider();
        let rdlp_opts = Options {
            user_agent: opts
                .user_agent
                .clone()
                .unwrap_or_else(|| rdlp::client::CHROME_UA.to_string()),
            proxy: opts.proxy.clone(),
            quiet: true,
            ytdlp_fallback: false,
            concurrency: opts.concurrency,
            max_concurrency: opts.max_concurrency,
            retries: opts.retries,
            timeout: opts.timeout,
            js_runner: js_runner.map(QuickJsRunner::into_handle),
            host_overrides: opts.host_overrides.clone(),
            ..Default::default()
        };
        let client = Client::new(rdlp_opts).map_err(|e| map_rdlp_error(platform, e, None))?;
        for cookie in cookies {
            let (origin, header) = crate::cdp::format_set_cookie_header(cookie);
            client.set_cookie(&origin, &header);
        }
        Ok(client)
    }

    /// Extracts one or more media entries for `platform`, rejecting live streams and surfacing
    /// captured QuickJS failures on YouTube as [`VidCliError::JsChallenge`].
    pub async fn extract_entries(
        client: &Client,
        platform: Platform,
        url: &str,
        bili: &BilibiliExtractor,
        item_index: Option<usize>,
        all_pages: bool,
        js_runner: Option<&QuickJsRunner>,
    ) -> Result<Vec<Info>> {
        if let Some(jr) = js_runner {
            let _ = jr.take_last_error();
        }

        let extracted = if platform == Platform::Bilibili {
            bili.extract(client, url, item_index, all_pages).await?
        } else {
            client.extract(url).await.map_err(|e| {
                let js_err = if platform == Platform::YouTube {
                    js_runner.and_then(QuickJsRunner::take_last_error)
                } else {
                    None
                };
                map_rdlp_error(platform, e, js_err)
            })?
        };

        let entries = extracted.into_entries();
        reject_live_entries(&entries, url)?;

        if platform == Platform::YouTube
            && (entries.is_empty() || entries.iter().all(|e| e.formats.is_empty()))
            && let Some(js_err) = js_runner.and_then(QuickJsRunner::take_last_error)
        {
            return Err(VidCliError::JsChallenge(js_err));
        }

        Ok(entries)
    }

    /// Downloads a single candidate format to `temp_path`. Returns `true` if the downloaded
    /// container is MPEG-TS (e.g. HLS TS segments) requiring ADTS/TS remux.
    pub async fn download_candidate(
        client: &Client,
        candidate: &Format,
        temp_path: &Path,
        dl_opts: &DownloadOptions,
    ) -> Result<bool> {
        download_format(client, candidate, temp_path, dl_opts)
            .await
            .map_err(|e| match e {
                rdlp::Error::Io(io_err) => VidCliError::Io(io_err),
                rdlp::Error::Status { status, url } => VidCliError::Network {
                    status: Some(status),
                    message: format!("HTTP {status} for {url}"),
                },
                rdlp::Error::Http(http_err) => VidCliError::Network {
                    status: http_err.status().map(|s| s.as_u16()),
                    message: http_err.to_string(),
                },
                other => VidCliError::Download(other.detail()),
            })
    }
}

/// Rejects any extracted entry marked as an active live stream (`is_live == Some(true)`).
pub(crate) fn reject_live_entries(entries: &[Info], url: &str) -> Result<()> {
    for entry in entries {
        if entry.is_live == Some(true) {
            return Err(VidCliError::LiveStreamUnsupported(
                if entry.title.is_empty() {
                    url.to_string()
                } else {
                    entry.title.clone()
                },
            ));
        }
    }
    Ok(())
}

fn map_rdlp_error(
    platform: Platform,
    err: rdlp::Error,
    js_error: Option<String>,
) -> VidCliError {
    if platform == Platform::YouTube
        && let Some(js_msg) = js_error
        && !matches!(
            err,
            rdlp::Error::LoginRequired { .. }
                | rdlp::Error::Http(_)
                | rdlp::Error::Status { .. }
                | rdlp::Error::Io(_)
        )
    {
        return VidCliError::JsChallenge(format!("{js_msg} ({err})"));
    }

    match err {
        rdlp::Error::Unsupported(u) => VidCliError::UnsupportedSite(u),
        rdlp::Error::LoginRequired { message, .. } => VidCliError::AuthRequired {
            platform,
            message,
            hint: auth_hint(platform).to_string(),
        },
        rdlp::Error::Status { status, url } => VidCliError::Network {
            status: Some(status),
            message: format!("HTTP {status} for {url}"),
        },
        rdlp::Error::Http(e) => VidCliError::Network {
            status: e.status().map(|s| s.as_u16()),
            message: e.to_string(),
        },
        rdlp::Error::Io(e) => VidCliError::Io(e),
        rdlp::Error::FormatNotAvailable(msg) => VidCliError::NoAudioStream(msg),
        rdlp::Error::Extract { message, .. } => VidCliError::Download(message),
        other => VidCliError::Download(other.detail()),
    }
}

fn auth_hint(platform: Platform) -> &'static str {
    match platform {
        Platform::YouTube => {
            "This YouTube video requires sign-in or age verification, which is unsupported without SAPISIDHASH."
        }
        Platform::Bilibili => {
            "Open bilibili.com in Chrome and sign in so CDP can supply fresh SESSDATA cookies."
        }
        Platform::Douyin => {
            "Open douyin.com in Chrome to refresh anti-bot cookies (such as s_v_web_id and ttwid)."
        }
        Platform::XiaoHongShu => {
            "Use a share link with a fresh xsec_token or sign in to xiaohongshu.com in Chrome."
        }
        Platform::Twitter => {
            "Sign in to x.com in Chrome so CDP can provide auth_token and ct0 cookies."
        }
    }
}
