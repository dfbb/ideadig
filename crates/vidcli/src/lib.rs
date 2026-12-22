pub mod config;
pub mod error;

pub(crate) mod cdp;
pub(crate) mod js;
pub(crate) mod media;
pub(crate) mod platform;
pub(crate) mod subtitle;

pub use config::*;
pub use error::{Result, VidCliError};

use crate::cdp::{CdpCookieProvider, filter_cookies_for_domains};
use crate::js::QuickJsRunner;
use crate::media::MediaEngine;
use crate::platform::{
    BilibiliExtractor, DownloadTempGuard, RdlpBridge, RdlpClientParams, cookie_domains,
    detect_platform, info_to_media_info, select_audio_candidates, supports_cookie_retry,
};
use crate::subtitle::fetch_subtitles_from_info;
use rdlp::download::DownloadOptions;
use rdlp::info::Info;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Once};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

static DL_TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Idempotently installs the `ring` rustls `CryptoProvider` before any `reqwest::Client` is built.
pub fn install_crypto_provider() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

#[derive(Clone)]
pub struct VidCli {
    inner: Arc<VidCliInner>,
}

struct VidCliInner {
    cookie_source: CookieSource,
    cdp: Option<CdpCookieProvider>,
    rdlp_params: RdlpClientParams,
    temp_dir: Option<PathBuf>,
    js_timeout: Duration,
    js_memory_limit: usize,
    media: Arc<MediaEngine>,
    bilibili: BilibiliExtractor,
}

const _: fn() = || {
    fn assert_clone_send_sync<T: Clone + Send + Sync>() {}
    assert_clone_send_sync::<VidCli>();
};

impl VidCliBuilder {
    pub fn build(self) -> Result<VidCli> {
        install_crypto_provider();

        let cdp = match &self.cookie_source {
            CookieSource::Cdp(cfg) => Some(CdpCookieProvider::new(cfg.clone())?),
            CookieSource::Manual(_) | CookieSource::None => None,
        };

        let bilibili = match self.bilibili_api_base {
            Some(base) => BilibiliExtractor::with_api_base(base),
            None => BilibiliExtractor::new(),
        };

        let media = Arc::new(MediaEngine::new());
        let rdlp_params = RdlpClientParams {
            proxy: self.proxy,
            user_agent: self.user_agent,
            timeout: self.timeout,
            concurrency: self.concurrency,
            max_concurrency: self.max_concurrency,
            retries: self.retries,
            host_overrides: self.host_overrides,
        };

        Ok(VidCli {
            inner: Arc::new(VidCliInner {
                cookie_source: self.cookie_source,
                cdp,
                rdlp_params,
                temp_dir: self.temp_dir,
                js_timeout: self.js_timeout,
                js_memory_limit: self.js_memory_limit,
                media,
                bilibili,
            }),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SubtitleAuthMode {
    /// Ignore `need_login_subtitle` (`inspect`, `inspect_all`, `fetch_audio`).
    Ignore,
    /// Treat `need_login_subtitle` as `AuthRequired` and fail if it persists (`fetch_subtitles`).
    Strict,
    /// Treat `need_login_subtitle` as a 1-shot retry trigger, then warn & continue (`fetch_for_asr`).
    WarnAndContinue,
}

impl VidCli {
    pub fn builder() -> VidCliBuilder {
        VidCliBuilder::default()
    }

    pub fn new() -> Result<Self> {
        Self::builder().build()
    }

    pub async fn inspect(&self, url: &str) -> Result<MediaInfo> {
        let platform = detect_platform(url)?;
        let (_client, entries, _) = self
            .extract_with_auth_retry(platform, url, None, false, SubtitleAuthMode::Ignore)
            .await?;
        let (info, total) = select_entry(entries, None)?;
        Ok(info_to_media_info(platform, &info, total))
    }

    pub async fn inspect_all(&self, url: &str) -> Result<Vec<MediaInfo>> {
        let platform = detect_platform(url)?;
        let (_client, entries, _) = self
            .extract_with_auth_retry(platform, url, None, true, SubtitleAuthMode::Ignore)
            .await?;
        if entries.is_empty() {
            return Err(VidCliError::Download(
                "extractor returned no media entries".into(),
            ));
        }
        let total = entries.len();
        Ok(entries
            .iter()
            .enumerate()
            .map(|(idx, info)| {
                let mut mi = info_to_media_info(platform, info, total);
                if !info.extra.contains_key("entry_index") {
                    mi.entry_index = idx;
                }
                mi
            })
            .collect())
    }

    pub async fn fetch_subtitles(
        &self,
        url: &str,
        opts: &SubtitleOptions,
    ) -> Result<Vec<SubtitleTrack>> {
        let platform = detect_platform(url)?;
        let (client, entries, _) = self
            .extract_with_auth_retry(platform, url, None, false, SubtitleAuthMode::Strict)
            .await?;
        let (info, _) = select_entry(entries, None)?;
        if info.subtitles.is_empty()
            && info.automatic_captions.is_empty()
            && let Some(err_msg) = info.extra.get("subtitle_fetch_error").and_then(Value::as_str)
        {
            return Err(VidCliError::Subtitle(err_msg.to_string()));
        }
        let stem = default_file_stem(&info);
        let default_dir = opts
            .output_dir
            .as_deref()
            .or_else(|| opts.save_format.map(|_| Path::new(".")));
        fetch_subtitles_from_info(&client, &info, opts, default_dir, &stem).await
    }

    pub async fn fetch_audio(&self, url: &str, req: &AudioRequest) -> Result<AudioOutput> {
        let platform = detect_platform(url)?;
        let (client, entries, _) = self
            .extract_with_auth_retry(
                platform,
                url,
                req.item_index,
                false,
                SubtitleAuthMode::Ignore,
            )
            .await?;
        let (info, _) = select_entry(entries, req.item_index)?;
        self.download_and_process_audio(&client, platform, &info, req)
            .await
    }

    pub async fn fetch_for_asr(&self, url: &str, req: &AsrRequest) -> Result<AsrBundle> {
        let platform = detect_platform(url)?;
        let (client, entries, need_login_sub_warn) = self
            .extract_with_auth_retry(
                platform,
                url,
                req.audio.item_index,
                false,
                SubtitleAuthMode::WarnAndContinue,
            )
            .await?;
        let (info, total) = select_entry(entries, req.audio.item_index)?;
        let media_info = info_to_media_info(platform, &info, total);

        let mut warnings = Vec::new();
        if need_login_sub_warn {
            warnings.push(format!(
                "[{platform}] subtitles require login cookies; proceeding without platform subtitles"
            ));
        }
        if let Some(err_msg) = info.extra.get("subtitle_fetch_error").and_then(Value::as_str) {
            warnings.push(format!("[{platform}] subtitle API failed: {err_msg}"));
        }

        let stem = default_file_stem(&info);
        let sub_dir = req
            .subtitles
            .output_dir
            .as_deref()
            .or(Some(req.audio.output_dir.as_path()));
        let subtitles =
            match fetch_subtitles_from_info(&client, &info, &req.subtitles, sub_dir, &stem).await {
                Ok(tracks) => tracks,
                Err(VidCliError::Io(io_err)) => return Err(VidCliError::Io(io_err)),
                Err(err) => {
                    warnings.push(format!("subtitle fetch failed: {err}"));
                    Vec::new()
                }
            };

        let should_download_audio = match req.audio_policy {
            AsrAudioPolicy::Always => true,
            AsrAudioPolicy::SkipIfSubtitlesFound => subtitles.is_empty(),
            AsrAudioPolicy::SkipIfManualSubtitlesFound => {
                !subtitles.iter().any(|t| t.kind == SubtitleKind::Manual)
            }
        };

        let audio = if should_download_audio {
            Some(
                self.download_and_process_audio(&client, platform, &info, &req.audio)
                    .await?,
            )
        } else {
            None
        };

        Ok(AsrBundle {
            info: media_info,
            audio,
            subtitles,
            warnings,
        })
    }

    pub fn probe_audio(&self, path: impl AsRef<Path>) -> Result<AudioProbeInfo> {
        self.inner.media.probe_audio(path.as_ref())
    }

    pub fn transcode_audio(
        &self,
        input: impl AsRef<Path>,
        output: impl AsRef<Path>,
        target: &AudioFormatSpec,
    ) -> Result<AudioTranscodeReport> {
        self.inner
            .media
            .transcode_audio(input.as_ref(), output.as_ref(), target)
    }

    pub async fn check_cdp(&self) -> Result<CdpStatus> {
        let Some(cdp) = &self.inner.cdp else {
            return Err(VidCliError::CdpConnect {
                endpoint: None,
                message: "CDP cookie source is not enabled".into(),
            });
        };
        cdp.check().await
    }

    pub async fn refresh_cookies(&self, platform: Platform) -> Result<usize> {
        let Some(cdp) = &self.inner.cdp else {
            return Err(VidCliError::CdpConnect {
                endpoint: None,
                message: "CDP cookie source is not enabled".into(),
            });
        };
        cdp.invalidate(platform);
        let cookies = cdp
            .refresh_cookies(platform, cookie_domains(platform))
            .await?;
        Ok(cookies.len())
    }

    async fn resolve_cookies(&self, platform: Platform) -> Result<Vec<BrowserCookie>> {
        match &self.inner.cookie_source {
            CookieSource::Cdp(cfg) => {
                let cdp = self
                    .inner
                    .cdp
                    .as_ref()
                    .expect("CDP provider initialized for CookieSource::Cdp");
                match cdp.get_cookies(platform, cookie_domains(platform)).await {
                    Ok(cookies) => Ok(cookies),
                    Err(_) if cfg.allow_anonymous_fallback => Ok(Vec::new()),
                    Err(err) => Err(err),
                }
            }
            CookieSource::Manual(cookies) => {
                let now_unix = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_secs_f64())
                    .unwrap_or(0.0);
                Ok(filter_cookies_for_domains(
                    cookies,
                    cookie_domains(platform),
                    now_unix,
                ))
            }
            CookieSource::None => Ok(Vec::new()),
        }
    }

    fn allow_anonymous_fallback(&self) -> bool {
        matches!(
            &self.inner.cookie_source,
            CookieSource::Cdp(cfg) if cfg.allow_anonymous_fallback
        )
    }

    fn can_retry_cdp(&self, platform: Platform) -> bool {
        self.inner.cdp.is_some() && supports_cookie_retry(platform)
    }

    fn build_platform_client(
        &self,
        platform: Platform,
        cookies: &[BrowserCookie],
        js_runner: Option<Arc<QuickJsRunner>>,
    ) -> Result<rdlp::Client> {
        RdlpBridge::build_client(&self.inner.rdlp_params, platform, cookies, js_runner)
    }

    async fn run_extract_once(
        &self,
        platform: Platform,
        url: &str,
        cookies: &[BrowserCookie],
        item_index: Option<usize>,
        all_pages: bool,
    ) -> Result<(rdlp::Client, Vec<Info>)> {
        let js_runner = (platform == Platform::YouTube)
            .then(|| Arc::new(QuickJsRunner::new(self.inner.js_timeout, self.inner.js_memory_limit)));
        let client = self.build_platform_client(platform, cookies, js_runner.clone())?;
        let entries = RdlpBridge::extract_entries(
            &client,
            platform,
            url,
            &self.inner.bilibili,
            item_index,
            all_pages,
            js_runner.as_deref(),
        )
        .await?;
        Ok((client, entries))
    }

    /// Runs extraction with 1-shot CDP cookie refresh on `AuthRequired` (or `need_login_subtitle`
    /// when `sub_mode != Ignore`). Returns `(client, entries, need_login_subtitle_warning)`.
    async fn extract_with_auth_retry(
        &self,
        platform: Platform,
        url: &str,
        item_index: Option<usize>,
        all_pages: bool,
        sub_mode: SubtitleAuthMode,
    ) -> Result<(rdlp::Client, Vec<Info>, bool)> {
        let cookies = self.resolve_cookies(platform).await?;
        let first = self
            .run_extract_once(platform, url, &cookies, item_index, all_pages)
            .await;

        match first {
            Ok((client, entries)) => {
                if sub_mode == SubtitleAuthMode::Ignore
                    || !entries_need_login_subtitle(&entries, item_index)
                {
                    return Ok((client, entries, false));
                }

                if self.can_retry_cdp(platform) {
                    let cdp = self.inner.cdp.as_ref().unwrap();
                    cdp.invalidate(platform);
                    match cdp
                        .refresh_cookies(platform, cookie_domains(platform))
                        .await
                    {
                        Ok(fresh_cookies) => {
                            let (fresh_client, fresh_entries) = self
                                .run_extract_once(
                                    platform,
                                    url,
                                    &fresh_cookies,
                                    item_index,
                                    all_pages,
                                )
                                .await?;
                            if entries_need_login_subtitle(&fresh_entries, item_index) {
                                return match sub_mode {
                                    SubtitleAuthMode::Strict => {
                                        Err(need_login_subtitle_error(platform))
                                    }
                                    SubtitleAuthMode::WarnAndContinue => {
                                        Ok((fresh_client, fresh_entries, true))
                                    }
                                    SubtitleAuthMode::Ignore => unreachable!(),
                                };
                            }
                            return Ok((fresh_client, fresh_entries, false));
                        }
                        Err(cdp_err) => {
                            if self.allow_anonymous_fallback() {
                                return match sub_mode {
                                    SubtitleAuthMode::Strict => {
                                        Err(need_login_subtitle_error(platform))
                                    }
                                    SubtitleAuthMode::WarnAndContinue => {
                                        Ok((client, entries, true))
                                    }
                                    SubtitleAuthMode::Ignore => unreachable!(),
                                };
                            }
                            return Err(cdp_err);
                        }
                    }
                }

                match sub_mode {
                    SubtitleAuthMode::Strict => Err(need_login_subtitle_error(platform)),
                    SubtitleAuthMode::WarnAndContinue => Ok((client, entries, true)),
                    SubtitleAuthMode::Ignore => unreachable!(),
                }
            }
            Err(orig_err @ VidCliError::AuthRequired { .. }) if self.can_retry_cdp(platform) => {
                let cdp = self.inner.cdp.as_ref().unwrap();
                cdp.invalidate(platform);
                let fresh_cookies = match cdp
                    .refresh_cookies(platform, cookie_domains(platform))
                    .await
                {
                    Ok(c) => c,
                    Err(cdp_err) => {
                        return Err(if self.allow_anonymous_fallback() {
                            orig_err
                        } else {
                            cdp_err
                        });
                    }
                };
                let (fresh_client, fresh_entries) = self
                    .run_extract_once(platform, url, &fresh_cookies, item_index, all_pages)
                    .await?;
                if sub_mode != SubtitleAuthMode::Ignore
                    && entries_need_login_subtitle(&fresh_entries, item_index)
                {
                    return match sub_mode {
                        SubtitleAuthMode::Strict => Err(need_login_subtitle_error(platform)),
                        SubtitleAuthMode::WarnAndContinue => {
                            Ok((fresh_client, fresh_entries, true))
                        }
                        SubtitleAuthMode::Ignore => unreachable!(),
                    };
                }
                Ok((fresh_client, fresh_entries, false))
            }
            Err(err) => Err(err),
        }
    }

    async fn download_and_process_audio(
        &self,
        client: &rdlp::Client,
        platform: Platform,
        info: &Info,
        req: &AudioRequest,
    ) -> Result<AudioOutput> {
        let candidates = select_audio_candidates(platform, info)?;

        if let Some(explicit_path) = &req.output_path
            && !req.overwrite
            && explicit_path.exists()
        {
            return Err(VidCliError::Io(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                format!("output file already exists: {}", explicit_path.display()),
            )));
        }

        let temp_base = self
            .inner
            .temp_dir
            .clone()
            .unwrap_or_else(std::env::temp_dir);
        std::fs::create_dir_all(&temp_base)?;

        let dl_opts = DownloadOptions {
            overwrite: true,
            progress: req.on_progress.clone(),
            on_event: req.on_event.clone(),
            ..Default::default()
        };

        let stem = default_file_stem(info);
        let mut last_err: Option<VidCliError> = None;

        for (attempt, candidate) in candidates.iter().enumerate() {
            let seq = DL_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let ext = if candidate.is_hls() {
                "bin".to_string()
            } else {
                sanitize_extension(candidate.ext())
            };
            let temp_path = temp_base.join(format!(
                "vidcli_dl_{}_{}_{}.{}",
                std::process::id(),
                seq,
                attempt,
                ext
            ));
            let guard = DownloadTempGuard::new(temp_path);

            let is_ts =
                match RdlpBridge::download_candidate(client, candidate, guard.path(), &dl_opts)
                    .await
                {
                    Ok(is_ts) => is_ts,
                    Err(err) => {
                        last_err = Some(err);
                        drop(guard);
                        continue;
                    }
                };

            let media = Arc::clone(&self.inner.media);
            let in_path = guard.path().to_path_buf();
            let output_path = req.output_path.clone();
            let output_dir = req.output_dir.clone();
            let format_spec = req.format.clone();
            let overwrite = req.overwrite;
            let format_id = candidate.format_id.clone();
            let stem_clone = stem.clone();

            let process_res = tokio::task::spawn_blocking(move || -> Result<AudioOutput> {
                let in_probe = media.probe_audio(&in_path)?;

                let final_path = match output_path {
                    Some(p) => p,
                    None => {
                        let out_ext = MediaEngine::default_extension(&format_spec, &in_probe);
                        output_dir.join(format!("{stem_clone}.{out_ext}"))
                    }
                };

                if !overwrite && final_path.exists() {
                    return Err(VidCliError::Io(std::io::Error::new(
                        std::io::ErrorKind::AlreadyExists,
                        format!("output file already exists: {}", final_path.display()),
                    )));
                }

                if let Some(parent) = final_path.parent()
                    && !parent.as_os_str().is_empty()
                {
                    std::fs::create_dir_all(parent)?;
                }

                let report = match format_spec {
                    AudioFormatSpec::Original => {
                        media.extract_original_with_overwrite(&in_path, &final_path, is_ts, overwrite)?
                    }
                    ref spec => {
                        media.transcode_audio_with_overwrite(&in_path, &final_path, spec, overwrite)?
                    }
                };

                let out_probe = media.probe_audio(&final_path)?;
                Ok(AudioOutput {
                    path: final_path,
                    format_id,
                    probe: out_probe,
                    file_size: report.file_size,
                    stream_copied: report.stream_copied,
                })
            })
            .await
            .map_err(|e| VidCliError::Media(format!("media task panicked: {e}")))?;

            drop(guard);

            match process_res {
                Ok(output) => return Ok(output),
                Err(err @ VidCliError::NoAudioStream(_)) => {
                    last_err = Some(err);
                    continue;
                }
                Err(err) => return Err(err),
            }
        }

        Err(last_err.unwrap_or_else(|| {
            VidCliError::NoAudioStream(format!(
                "all audio candidates failed for {platform} item {}",
                info.id
            ))
        }))
    }
}

fn select_entry(mut entries: Vec<Info>, item_index: Option<usize>) -> Result<(Info, usize)> {
    if entries.is_empty() {
        return Err(VidCliError::Download(
            "extractor returned no media entries".into(),
        ));
    }
    let total = entries.len();
    if total == 1 {
        return Ok((entries.remove(0), 1));
    }
    let idx = item_index.unwrap_or(0);
    if idx >= total {
        return Err(VidCliError::InvalidUrl(format!(
            "item_index {idx} out of range (total entries: {total})"
        )));
    }
    let mut info = entries.swap_remove(idx);
    info.extra
        .entry("entry_index".to_string())
        .or_insert_with(|| Value::from(idx as u64));
    Ok((info, total))
}

fn has_need_login_subtitle(info: &Info) -> bool {
    info.subtitles.is_empty()
        && info.automatic_captions.is_empty()
        && info.extra.get("need_login_subtitle") == Some(&Value::Bool(true))
}

fn entries_need_login_subtitle(entries: &[Info], item_index: Option<usize>) -> bool {
    let target = if entries.len() == 1 {
        entries.first()
    } else {
        entries.get(item_index.unwrap_or(0))
    };
    target.is_some_and(has_need_login_subtitle)
}

fn need_login_subtitle_error(platform: Platform) -> VidCliError {
    let hint = match platform {
        Platform::Bilibili => {
            "Sign in to bilibili.com in Chrome so CDP can provide fresh SESSDATA cookies for CC/AI subtitles."
        }
        _ => "Sign in to the platform in Chrome so CDP can provide fresh cookies.",
    };
    VidCliError::AuthRequired {
        platform,
        message: "subtitles require login cookies".into(),
        hint: hint.into(),
    }
}

fn default_file_stem(info: &Info) -> String {
    let title = sanitize_filename_component(&info.title, 80);
    let title = if title.is_empty() {
        "media".to_string()
    } else {
        title
    };
    let id = sanitize_filename_component(&info.id, 48);
    if id.is_empty() {
        title
    } else {
        format!("{title} [{id}]")
    }
}

fn sanitize_filename_component(raw: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut prev_space = false;
    for ch in raw.chars() {
        let mapped = match ch {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if c.is_control() => ' ',
            c => c,
        };
        if mapped.is_whitespace() {
            if !prev_space && !out.is_empty() {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(mapped);
            prev_space = false;
        }
        if out.chars().count() >= max_chars {
            break;
        }
    }
    out.trim().trim_end_matches('.').trim().to_string()
}

fn sanitize_extension(raw: &str) -> String {
    let clean: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(8)
        .collect();
    if clean.is_empty() {
        "bin".to_string()
    } else {
        clean.to_ascii_lowercase()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rdlp::info::Format;
    use rff_core::{AudioFrame, CodecId, Error as RffError, Frame, Packet, Rational, SampleFormat};
    use rff_format::Stream;
    use std::f64::consts::TAU;
    use std::fs::File;
    use std::sync::atomic::AtomicUsize;
    use tempfile::tempdir;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn dummy_h264_packets(stream_index: usize) -> Vec<Packet> {
        let sps: &[u8] = &[0x67, 0x42, 0x00, 0x1E, 0xAB];
        let pps: &[u8] = &[0x68, 0xCE, 0x38, 0x80];
        let slice: &[u8] = &[0x65, 0x88, 0x84, 0x21];
        let mut key = Vec::new();
        for nal in [sps, pps, slice] {
            key.extend_from_slice(&[0, 0, 0, 1]);
            key.extend_from_slice(nal);
        }
        let p = vec![0, 0, 0, 1, 0x41, 0x9A, 0x00, 0x10];
        [key, p]
            .into_iter()
            .enumerate()
            .map(|(i, data)| {
                let mut pkt = Packet::from_data(stream_index, data);
                pkt.pts = Some(i as i64);
                pkt.dts = pkt.pts;
                pkt.duration = 1;
                pkt.time_base = Rational::new(1, 25);
                pkt.flags.keyframe = i == 0;
                pkt
            })
            .collect()
    }

    fn build_video_only_mp4(engine: &MediaEngine, path: &Path) {
        let file = File::create(path).unwrap();
        let mut muxer = engine
            .formats
            .open_muxer_seekable("mp4", Box::new(file))
            .unwrap();
        let mut v = Stream::new(0, CodecId::H264);
        v.width = 16;
        v.height = 16;
        v.time_base = Rational::new(1, 25);
        muxer.write_header(&[v]).unwrap();
        for pkt in dummy_h264_packets(0) {
            muxer.write_packet(&pkt).unwrap();
        }
        muxer.write_trailer().unwrap();
    }

    fn build_muxed_video_aac_mp4(engine: &MediaEngine, path: &Path) {
        let sr = 48_000u32;
        let ch = 2u16;
        let num_samples = sr as usize;
        let mut pcm_bytes = Vec::with_capacity(num_samples * ch as usize * 4);
        for i in 0..num_samples {
            let s = (TAU * 440.0 * i as f64 / f64::from(sr)).sin() as f32 * 0.5;
            for _ in 0..ch {
                pcm_bytes.extend_from_slice(&s.to_le_bytes());
            }
        }
        let mut enc = engine.codecs.find_encoder(CodecId::Aac).unwrap();
        let frame = Frame::Audio(AudioFrame {
            sample_rate: sr,
            channels: ch,
            format: SampleFormat::F32,
            planes: vec![pcm_bytes],
            samples: num_samples,
            pts: Some(0),
        });
        enc.send_frame(&frame).unwrap();
        enc.flush();

        let mut raw_aac = Vec::new();
        let mut next_pts = 0i64;
        loop {
            match enc.receive_packet() {
                Ok(pkt) => {
                    let pts = pkt.pts.unwrap_or(next_pts);
                    next_pts = pts + 1024;
                    raw_aac.push((pts, pkt.data));
                }
                Err(RffError::Eof | RffError::Again) => break,
                Err(e) => panic!("aac encode failed: {e}"),
            }
        }

        let file = File::create(path).unwrap();
        let mut muxer = engine
            .formats
            .open_muxer_seekable("mp4", Box::new(file))
            .unwrap();
        let mut v = Stream::new(0, CodecId::H264);
        v.width = 16;
        v.height = 16;
        v.time_base = Rational::new(1, 25);

        let mut a = Stream::new(1, CodecId::Aac);
        a.sample_rate = sr;
        a.channels = ch;
        a.time_base = Rational::new(1, sr as i32);
        a.extradata = rff_format::aac::audio_specific_config(sr, ch);

        muxer.write_header(&[v, a]).unwrap();
        for pkt in dummy_h264_packets(0) {
            muxer.write_packet(&pkt).unwrap();
        }
        for (pts, data) in raw_aac {
            let mut pkt = Packet::from_data(1, data);
            pkt.pts = Some(pts);
            pkt.dts = Some(pts);
            pkt.duration = 1024;
            pkt.time_base = Rational::new(1, sr as i32);
            pkt.flags.keyframe = true;
            muxer.write_packet(&pkt).unwrap();
        }
        muxer.write_trailer().unwrap();
    }

    async fn spawn_binary_server(
        silent_bytes: Arc<Vec<u8>>,
        muxed_bytes: Arc<Vec<u8>>,
        silent_hits: Arc<AtomicUsize>,
        muxed_hits: Arc<AtomicUsize>,
    ) -> std::net::SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let silent_bytes = Arc::clone(&silent_bytes);
                let muxed_bytes = Arc::clone(&muxed_bytes);
                let silent_hits = Arc::clone(&silent_hits);
                let muxed_hits = Arc::clone(&muxed_hits);
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let Ok(n) = stream.read(&mut buf).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let mut first_line = req.lines().next().unwrap_or("").split_whitespace();
                    let method = first_line.next().unwrap_or("GET");
                    let path = first_line.next().unwrap_or("/");

                    let body: Option<&[u8]> = match path {
                        "/silent.mp4" => {
                            if method == "GET" {
                                silent_hits.fetch_add(1, Ordering::SeqCst);
                            }
                            Some(silent_bytes.as_slice())
                        }
                        "/muxed.mp4" => {
                            if method == "GET" {
                                muxed_hits.fetch_add(1, Ordering::SeqCst);
                            }
                            Some(muxed_bytes.as_slice())
                        }
                        _ => None,
                    };

                    if let Some(data) = body {
                        let header = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nAccept-Ranges: none\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            data.len()
                        );
                        let _ = stream.write_all(header.as_bytes()).await;
                        if method != "HEAD" {
                            let _ = stream.write_all(data).await;
                        }
                    } else {
                        let _ = stream
                            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                            .await;
                    }
                    let _ = stream.shutdown().await;
                });
            }
        });
        addr
    }

    #[tokio::test]
    async fn test_douyin_silent_first_candidate_falls_back_to_next() {
        let dir = tempdir().unwrap();
        let temp_dir = dir.path().join("tmp");
        let out_dir = dir.path().join("out");
        std::fs::create_dir_all(&temp_dir).unwrap();
        std::fs::create_dir_all(&out_dir).unwrap();

        let engine = MediaEngine::new();
        let silent_src = dir.path().join("silent_src.mp4");
        let muxed_src = dir.path().join("muxed_src.mp4");
        build_video_only_mp4(&engine, &silent_src);
        build_muxed_video_aac_mp4(&engine, &muxed_src);

        let silent_bytes = Arc::new(std::fs::read(&silent_src).unwrap());
        let muxed_bytes = Arc::new(std::fs::read(&muxed_src).unwrap());
        let silent_hits = Arc::new(AtomicUsize::new(0));
        let muxed_hits = Arc::new(AtomicUsize::new(0));
        let addr = spawn_binary_server(
            Arc::clone(&silent_bytes),
            Arc::clone(&muxed_bytes),
            Arc::clone(&silent_hits),
            Arc::clone(&muxed_hits),
        )
        .await;

        let vidcli = VidCli::builder()
            .cookie_source(CookieSource::None)
            .temp_dir(&temp_dir)
            .retries(1)
            .build()
            .unwrap();

        let info = Info {
            id: "7123456789".into(),
            title: "Douyin: Silent First / Test?".into(),
            duration: Some(1.0),
            formats: vec![
                Format {
                    format_id: "540p-silent".into(),
                    url: format!("http://{addr}/silent.mp4"),
                    ext: Some("mp4".into()),
                    vcodec: Some("h264".into()),
                    acodec: Some("aac".into()), // Douyin metadata often claims audio even on silent streams
                    filesize: Some(silent_bytes.len() as u64),
                    ..Default::default()
                },
                Format {
                    format_id: "720p-muxed".into(),
                    url: format!("http://{addr}/muxed.mp4"),
                    ext: Some("mp4".into()),
                    vcodec: Some("h264".into()),
                    acodec: Some("aac".into()),
                    filesize: Some((muxed_bytes.len() + 10_000) as u64),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };

        let client = vidcli
            .build_platform_client(Platform::Douyin, &[], None)
            .unwrap();
        let req = AudioRequest {
            output_dir: out_dir.clone(),
            output_path: None,
            format: AudioFormatSpec::AsrWav16kMono,
            item_index: None,
            overwrite: true,
            on_progress: None,
            on_event: None,
        };

        let out = vidcli
            .download_and_process_audio(&client, Platform::Douyin, &info, &req)
            .await
            .unwrap();

        assert_eq!(out.format_id, "720p-muxed");
        assert!(silent_hits.load(Ordering::SeqCst) >= 1, "candidate 1 must be attempted first");
        assert!(muxed_hits.load(Ordering::SeqCst) >= 1, "candidate 2 must be attempted after candidate 1 lacks audio");
        assert!(!out.stream_copied);
        assert_eq!(out.probe.sample_rate, 16_000);
        assert_eq!(out.probe.channels, 1);
        assert_eq!(out.probe.codec, "pcm");
        assert!(out.path.exists());
        assert_eq!(out.path.extension().and_then(|e| e.to_str()), Some("wav"));

        // Verify zero temp or .ctrl files remain in temp_dir or out_dir.
        let temp_leftovers: Vec<_> = std::fs::read_dir(&temp_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .collect();
        assert!(
            temp_leftovers.is_empty(),
            "expected zero leftovers in temp_dir, found: {temp_leftovers:?}"
        );
        let out_entries: Vec<_> = std::fs::read_dir(&out_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(out_entries.len(), 1, "expected only the final wav in out_dir, found: {out_entries:?}");
    }
}
