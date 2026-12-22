pub mod bilibili;
pub mod rdlp_bridge;
#[cfg(test)]
mod tests;

pub use bilibili::BilibiliExtractor;
#[cfg(test)]
pub use bilibili::BilibiliTarget;
pub use rdlp_bridge::{DownloadTempGuard, RdlpBridge, RdlpClientParams};

use crate::config::{MediaInfo, Platform, StreamSummary, SubtitleKind, SubtitleSummary};
use crate::error::{Result, VidCliError};
use rdlp::info::{Format, Info};
use serde_json::Value;
use std::cmp::Ordering;
use url::Url;

/// Routes a URL to one of the 5 supported platforms.
/// Malformed URLs return [`VidCliError::InvalidUrl`]; all other websites return [`VidCliError::UnsupportedSite`].
pub fn detect_platform(raw_url: &str) -> Result<Platform> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return Err(VidCliError::InvalidUrl(raw_url.to_string()));
    }
    let parsed = Url::parse(trimmed).map_err(|_| VidCliError::InvalidUrl(raw_url.to_string()))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(VidCliError::InvalidUrl(raw_url.to_string()));
    }
    let host = parsed
        .host_str()
        .map(str::to_ascii_lowercase)
        .ok_or_else(|| VidCliError::InvalidUrl(raw_url.to_string()))?;
    let path = parsed.path();
    let has_path_segment = !path.trim_matches('/').is_empty();

    // YouTube
    if (host == "youtu.be" && has_path_segment)
        || (matches!(
            host.as_str(),
            "youtube.com"
                | "www.youtube.com"
                | "m.youtube.com"
                | "music.youtube.com"
                | "youtube-nocookie.com"
                | "www.youtube-nocookie.com"
        ) && (path == "/watch"
            || path.starts_with("/shorts/")
            || path.starts_with("/embed/")
            || path.starts_with("/live/")
            || path.starts_with("/v/")
            || path.starts_with("/e/")))
    {
        return Ok(Platform::YouTube);
    }

    // Bilibili
    if (matches!(host.as_str(), "b23.tv" | "www.b23.tv" | "bili2233.cn") && has_path_segment)
        || (matches!(host.as_str(), "bilibili.com" | "www.bilibili.com" | "m.bilibili.com")
            && path.starts_with("/video/"))
    {
        return Ok(Platform::Bilibili);
    }

    // Douyin
    if (host == "v.douyin.com" && has_path_segment)
        || (matches!(host.as_str(), "douyin.com" | "www.douyin.com")
            && (path.starts_with("/video/") || path.starts_with("/note/")))
        || (matches!(host.as_str(), "iesdouyin.com" | "www.iesdouyin.com")
            && (path.starts_with("/share/video/") || path.starts_with("/share/note/")))
    {
        return Ok(Platform::Douyin);
    }

    // XiaoHongShu / RedNote
    if (host == "xhslink.com" && has_path_segment)
        || (matches!(
            host.as_str(),
            "xiaohongshu.com" | "www.xiaohongshu.com" | "rednote.com" | "www.rednote.com"
        ) && (path.starts_with("/explore/") || path.starts_with("/discovery/item/")))
    {
        return Ok(Platform::XiaoHongShu);
    }

    // Twitter / X
    if matches!(
        host.as_str(),
        "x.com"
            | "www.x.com"
            | "m.x.com"
            | "mobile.x.com"
            | "twitter.com"
            | "www.twitter.com"
            | "m.twitter.com"
            | "mobile.twitter.com"
            | "fixupx.com"
            | "www.fixupx.com"
            | "fxtwitter.com"
            | "www.fxtwitter.com"
            | "vxtwitter.com"
            | "www.vxtwitter.com"
    ) && (path.contains("/status/") || path.contains("/statuses/"))
    {
        return Ok(Platform::Twitter);
    }

    Err(VidCliError::UnsupportedSite(raw_url.to_string()))
}

/// Strict per-platform cookie domain whitelist.
pub fn cookie_domains(platform: Platform) -> &'static [&'static str] {
    match platform {
        Platform::YouTube => &["youtube.com", "google.com"],
        Platform::Bilibili => &["bilibili.com"],
        Platform::Douyin => &["douyin.com", "iesdouyin.com"],
        Platform::XiaoHongShu => &["xiaohongshu.com"],
        Platform::Twitter => &["x.com", "twitter.com"],
    }
}

/// Whether an `AuthRequired` error should trigger a 1-shot CDP cookie refresh and retry.
/// YouTube returns `false` because `rdlp` does not implement `SAPISIDHASH` login auth.
pub fn supports_cookie_retry(platform: Platform) -> bool {
    !matches!(platform, Platform::YouTube)
}

/// Returns ordered audio-first format candidates to attempt sequentially.
pub fn select_audio_candidates(platform: Platform, info: &Info) -> Result<Vec<Format>> {
    let candidates = match platform {
        Platform::YouTube => select_youtube_candidates(info),
        Platform::Twitter => select_twitter_candidates(info),
        Platform::Douyin => select_douyin_candidates(info),
        Platform::XiaoHongShu => select_xhs_candidates(info),
        Platform::Bilibili => select_bilibili_candidates(info),
    };

    if candidates.is_empty() {
        return Err(VidCliError::NoAudioStream(format!(
            "no playable audio candidates found for {platform} item {}",
            info.id
        )));
    }
    Ok(candidates)
}

fn select_youtube_candidates(info: &Info) -> Vec<Format> {
    let valid: Vec<Format> = info
        .formats
        .iter()
        .filter(|f| !f.url.is_empty() && f.has_audio() && !is_damaged(f))
        .cloned()
        .collect();

    let mut audio_only: Vec<Format> = valid.iter().filter(|f| !f.has_video()).cloned().collect();
    // Best audio first (reverse of rdlp's worst -> best comparator).
    audio_only.sort_by(|a, b| rdlp::format::compare(b, a));

    let mut muxed: Vec<Format> = valid.into_iter().filter(Format::has_video).collect();
    muxed.sort_by(|a, b| cmp_smallest(a, b, info.duration));

    audio_only.extend(muxed);
    audio_only
}

fn select_twitter_candidates(info: &Info) -> Vec<Format> {
    let valid: Vec<Format> = info
        .formats
        .iter()
        .filter(|f| !f.url.is_empty() && f.has_audio())
        .cloned()
        .collect();

    let mut audio_only: Vec<Format> = valid.iter().filter(|f| !f.has_video()).cloned().collect();
    audio_only.sort_by(|a, b| rdlp::format::compare(b, a));

    let mut muxed: Vec<Format> = valid.into_iter().filter(Format::has_video).collect();
    muxed.sort_by(|a, b| {
        let a_tier = u8::from(a.is_hls() || a.ext() != "mp4");
        let b_tier = u8::from(b.is_hls() || b.ext() != "mp4");
        a_tier
            .cmp(&b_tier)
            .then_with(|| cmp_smallest(a, b, info.duration))
    });

    audio_only.extend(muxed);
    audio_only
}

fn select_douyin_candidates(info: &Info) -> Vec<Format> {
    let mut candidates: Vec<Format> = info
        .formats
        .iter()
        .filter(|f| {
            if f.url.is_empty() || !f.has_audio() {
                return false;
            }
            if is_douyin_excluded(f) {
                return false;
            }
            true
        })
        .cloned()
        .collect();

    candidates.sort_by(|a, b| cmp_smallest(a, b, info.duration));
    candidates
}

fn select_xhs_candidates(info: &Info) -> Vec<Format> {
    let mut candidates: Vec<Format> = info
        .formats
        .iter()
        .filter(|f| !f.url.is_empty() && f.has_audio())
        .cloned()
        .collect();

    candidates.sort_by(|a, b| {
        let a_ext = u8::from(!a.ext().eq_ignore_ascii_case("mp4"));
        let b_ext = u8::from(!b.ext().eq_ignore_ascii_case("mp4"));
        let a_backup = u8::from(a.format_id.contains("-backup"));
        let b_backup = u8::from(b.format_id.contains("-backup"));
        a_ext
            .cmp(&b_ext)
            .then_with(|| cmp_smallest(a, b, info.duration))
            .then_with(|| a_backup.cmp(&b_backup))
            .then_with(|| a.format_id.cmp(&b.format_id))
    });
    candidates
}

fn select_bilibili_candidates(info: &Info) -> Vec<Format> {
    let mut candidates: Vec<Format> = info
        .formats
        .iter()
        .filter(|f| !f.url.is_empty() && f.has_audio())
        .cloned()
        .collect();

    if candidates.iter().any(|f| f.preference.is_some()) {
        candidates.sort_by(|a, b| b.preference.unwrap_or(i64::MIN).cmp(&a.preference.unwrap_or(i64::MIN)));
        return candidates;
    }

    let mut audio_only: Vec<Format> = candidates.iter().filter(|f| !f.has_video()).cloned().collect();
    audio_only.sort_by(|a, b| {
        let abr_a = a.abr.or(a.tbr).unwrap_or(-1.0);
        let abr_b = b.abr.or(b.tbr).unwrap_or(-1.0);
        abr_b.partial_cmp(&abr_a).unwrap_or(Ordering::Equal)
    });

    let mut muxed: Vec<Format> = candidates.into_iter().filter(Format::has_video).collect();
    muxed.sort_by(|a, b| cmp_smallest(a, b, info.duration));

    audio_only.extend(muxed);
    audio_only
}

fn is_damaged(f: &Format) -> bool {
    f.format_note
        .as_deref()
        .is_some_and(|n| n.to_ascii_uppercase().contains("DAMAGED"))
}

fn is_douyin_excluded(f: &Format) -> bool {
    if f.format_note.as_deref().is_some_and(|n| {
        let lower = n.to_ascii_lowercase();
        lower == "music track" || lower.contains("music track") || lower.contains("unplayable")
    }) {
        return true;
    }
    if f.vcodec
        .as_deref()
        .is_some_and(|v| v.eq_ignore_ascii_case("bytevc2"))
    {
        return true;
    }
    if f.url.contains("/media-video-") || f.url.contains("-music-") {
        return true;
    }
    false
}

/// Strict weak ordering placing smallest bandwidth/filesize candidates first.
fn cmp_smallest(a: &Format, b: &Format, duration: Option<f64>) -> Ordering {
    size_key(a, duration)
        .cmp(&size_key(b, duration))
        .then_with(|| {
            a.tbr
                .or(a.abr)
                .unwrap_or(f64::MAX)
                .partial_cmp(&b.tbr.or(b.abr).unwrap_or(f64::MAX))
                .unwrap_or(Ordering::Equal)
        })
        .then_with(|| a.height.unwrap_or(u32::MAX).cmp(&b.height.unwrap_or(u32::MAX)))
}

fn size_key(f: &Format, duration: Option<f64>) -> (u8, u64) {
    if let Some(sz) = f.filesize.or(f.filesize_approx).filter(|&s| s > 0) {
        return (0, sz);
    }
    if let Some(tbr) = f.tbr.or(f.abr).filter(|&b| b > 0.0) {
        if let Some(dur) = duration.filter(|&d| d > 0.0) {
            return (0, (tbr * 1000.0 / 8.0 * dur) as u64);
        }
        return (1, (tbr * 1000.0) as u64);
    }
    if let Some(h) = f.height.filter(|&h| h > 0) {
        return (2, u64::from(h));
    }
    (3, u64::MAX)
}

/// Converts an `rdlp::info::Info` into the public [`MediaInfo`] summary.
pub fn info_to_media_info(platform: Platform, info: &Info, total_entries: usize) -> MediaInfo {
    let extra_total = info
        .extra
        .get("total_entries")
        .and_then(Value::as_u64)
        .map(|n| n as usize)
        .unwrap_or(0);
    let total_entries = total_entries.max(extra_total).max(1);
    let entry_index = info
        .extra
        .get("entry_index")
        .and_then(Value::as_u64)
        .map(|n| n as usize)
        .unwrap_or(0);

    let audio_streams = select_audio_candidates(platform, info)
        .unwrap_or_default()
        .into_iter()
        .map(|f| {
            let ext = f.ext().to_string();
            StreamSummary {
                format_id: f.format_id,
                ext,
                vcodec: f.vcodec,
                acodec: f.acodec,
                abr: f.abr,
                tbr: f.tbr,
                filesize: f.filesize.or(f.filesize_approx),
                format_note: f.format_note,
            }
        })
        .collect();

    let mut subtitles = Vec::new();
    for (lang, list) in &info.subtitles {
        subtitles.push(make_subtitle_summary(lang, list, SubtitleKind::Manual));
    }
    for (lang, list) in &info.automatic_captions {
        subtitles.push(make_subtitle_summary(lang, list, SubtitleKind::AutoGenerated));
    }

    MediaInfo {
        platform,
        id: info.id.clone(),
        title: info.title.clone(),
        uploader: info.uploader.clone().or_else(|| info.channel.clone()),
        duration_secs: info.duration,
        webpage_url: info.webpage_url.clone().unwrap_or_default(),
        total_entries,
        entry_index,
        is_live: info.is_live.unwrap_or(false),
        audio_streams,
        subtitles,
    }
}

fn make_subtitle_summary(
    lang: &str,
    list: &[rdlp::info::Subtitle],
    kind: SubtitleKind,
) -> SubtitleSummary {
    let mut formats = Vec::new();
    for s in list {
        if let Some(ext) = &s.ext
            && !formats.contains(ext)
        {
            formats.push(ext.clone());
        }
    }
    SubtitleSummary {
        language: lang.to_string(),
        name: list.iter().find_map(|s| s.name.clone()),
        kind,
        formats,
    }
}
