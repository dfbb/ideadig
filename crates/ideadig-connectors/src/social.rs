use crate::RawFeedItem;
use crate::adapters::materialize_tier1_adapters;
use crate::error::ConnectorError;
use crate::media::{
    MediaLocalizer, format_twitter_tweet_markdown, infer_platform_from_url, zhihu_html_to_markdown,
};
use crate::rss::{FULL_TEXT_MIN_CHARS, parse_feed_bytes, strip_html};
use crate::video::{
    AudioTranscriber, LocalAsrFallbackConfig, OpenRouterAsrConfig, OpenRouterTranscriber,
    build_default_vidcli, enrich_youtube_items_with_subtitles, format_subtitle_cues_markdown,
    youtube_subtitle_options,
};
use chrono::{DateTime, Datelike, NaiveDate, NaiveDateTime, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock};
use std::time::{Duration, Instant};
use url::Url;
use vidcli::{AsrAudioPolicy, AsrRequest, AudioCodec, AudioContainer, AudioFormatSpec, AudioRequest, VidCli};
pub use webcli::{DitingBinarySource, DitingUpdateReport};

use webcli::{
    AccessPolicy, AuthLoginOptions, AuthLoginResult, AuthStatusMode, AuthStatusOptions,
    AuthStatusRow, BridgeStatus, BrowserConnectKind, Comment, CommentsQuery, CommentsTarget,
    ContentDetail, ContentKind, FsPolicy, ReadTarget, SearchItem, SearchQuery, WebCli,
    WebCliError, WindowMode,
};

pub const MAX_BOOKMARKS_PER_PLATFORM: usize = 500;
pub const BOOKMARK_EARLY_STOP_CONSECUTIVE_SEEN: usize = 5;
pub const ACTIVE_SEARCH_MAX_AGE_DAYS: i64 = 30;
pub const ACTIVE_SEARCH_SUBSEQUENT_MAX_AGE_DAYS: i64 = 3;
const HTTP_TIMEOUT_SECS: u64 = 60;
const BRIDGE_CONNECT_TIMEOUT_SECS: u64 = 12;
const AUTH_STATUS_TIMEOUT_SECS: u64 = 12;
static YT_ASR_TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempFileCleanupGuard(PathBuf);

impl TempFileCleanupGuard {
    fn new(path: PathBuf) -> Self {
        Self(path)
    }
}

impl Drop for TempFileCleanupGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn reset_vidcli_temp_dir(dir: &Path) {
    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::create_dir_all(dir);
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BookmarkSyncReport {
    pub platform: String,
    pub items: Vec<RawFeedItem>,
    pub skipped_unsupported: usize,
    pub truncated_at_cap: bool,
    #[serde(default)]
    pub remote_total: Option<usize>,
    #[serde(default)]
    pub seen_only_ids: Vec<String>,
}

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

pub fn clamp_bookmark_limit(max_items: usize) -> usize {
    max_items.min(MAX_BOOKMARKS_PER_PLATFORM)
}

/// Filters out already-seen bookmarks, early-stopping on 5 consecutive seen `external_id`s,
/// and enforces the hard cap. Returns `(items, truncated_at_cap)`.
pub fn apply_bookmark_early_stop(
    raw_items: Vec<RawFeedItem>,
    seen_ids: &HashSet<String>,
    cap: usize,
) -> (Vec<RawFeedItem>, bool) {
    let effective_cap = clamp_bookmark_limit(cap);
    if effective_cap == 0 {
        return (Vec::new(), !raw_items.is_empty());
    }

    let mut collected = Vec::with_capacity(raw_items.len().min(effective_cap));
    let mut local_seen = HashSet::new();
    let mut consecutive_seen = 0usize;
    let mut truncated_at_cap = false;

    for item in raw_items {
        if seen_ids.contains(&item.external_id) {
            consecutive_seen += 1;
            if consecutive_seen >= BOOKMARK_EARLY_STOP_CONSECUTIVE_SEEN {
                break;
            }
            continue;
        }
        consecutive_seen = 0;
        if !local_seen.insert(item.external_id.clone()) {
            continue;
        }
        if collected.len() >= effective_cap {
            truncated_at_cap = true;
            break;
        }
        collected.push(item);
    }

    if collected.len() >= effective_cap && effective_cap == MAX_BOOKMARKS_PER_PLATFORM {
        truncated_at_cap = true;
    }

    (collected, truncated_at_cap)
}

/// Applies independent early-stop per sub-stream (e.g. favorites + likes), deduplicates by
/// `external_id`, orders newest-first by ISO-8601 `published_at`, and clamps to `cap <= 500`.
pub fn merge_bookmark_streams(
    streams: Vec<Vec<RawFeedItem>>,
    seen_ids: &HashSet<String>,
    cap: usize,
) -> (Vec<RawFeedItem>, bool) {
    let (merged, truncated, _) = merge_bookmark_streams_with_overflow(streams, seen_ids, cap);
    (merged, truncated)
}

fn merge_bookmark_streams_with_overflow(
    streams: Vec<Vec<RawFeedItem>>,
    seen_ids: &HashSet<String>,
    cap: usize,
) -> (Vec<RawFeedItem>, bool, Vec<String>) {
    let effective_cap = clamp_bookmark_limit(cap);
    if effective_cap == 0 {
        let non_empty = streams.iter().any(|s| !s.is_empty());
        return (Vec::new(), non_empty, Vec::new());
    }

    let mut merged = Vec::new();
    let mut local_seen = HashSet::new();
    let mut any_truncated = false;

    for stream in streams {
        let (filtered, truncated) = apply_bookmark_early_stop(stream, seen_ids, effective_cap);
        any_truncated |= truncated;
        for item in filtered {
            if local_seen.insert(item.external_id.clone()) {
                merged.push(item);
            }
        }
    }

    merged.sort_by(|a, b| {
        let ka = iso_sort_key(a.published_at.as_deref());
        let kb = iso_sort_key(b.published_at.as_deref());
        kb.cmp(ka)
    });

    let mut overflow_ids = Vec::new();
    if merged.len() > effective_cap {
        any_truncated = true;
        overflow_ids = merged[effective_cap..]
            .iter()
            .map(|item| item.external_id.clone())
            .filter(|id| !id.is_empty())
            .collect();
        merged.truncate(effective_cap);
    }
    if merged.len() >= effective_cap && effective_cap == MAX_BOOKMARKS_PER_PLATFORM {
        any_truncated = true;
    }

    (merged, any_truncated, overflow_ids)
}

fn iso_sort_key(ts: Option<&str>) -> &str {
    match ts {
        Some(s) if is_iso8601_prefix(s) => s,
        _ => "",
    }
}

fn is_iso8601_prefix(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() >= 10
        && bytes[0..4].iter().all(u8::is_ascii_digit)
        && bytes[4] == b'-'
        && bytes[5..7].iter().all(u8::is_ascii_digit)
        && bytes[7] == b'-'
        && bytes[8..10].iter().all(u8::is_ascii_digit)
}

pub(crate) fn normalize_timestamp(raw: Option<String>) -> Option<String> {
    let trimmed = raw?.trim().to_string();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(&trimmed) {
        return Some(dt.with_timezone(&Utc).to_rfc3339());
    }
    if let Ok(dt) = DateTime::parse_from_str(&trimmed, "%a %b %d %H:%M:%S %z %Y") {
        return Some(dt.with_timezone(&Utc).to_rfc3339());
    }
    if let Ok(dt) = DateTime::parse_from_rfc2822(&trimmed) {
        return Some(dt.with_timezone(&Utc).to_rfc3339());
    }
    if let Some(dt) = parse_numeric_epoch_timestamp(&trimmed) {
        return Some(dt.to_rfc3339());
    }
    Some(trimmed)
}

fn parse_numeric_epoch_timestamp(trimmed: &str) -> Option<DateTime<Utc>> {
    let val: f64 = trimmed.parse().ok()?;
    if !val.is_finite() || val <= 0.0 {
        return None;
    }
    if (9e8..1e11).contains(&val) {
        let secs = val.trunc() as i64;
        let nanos = ((val.fract() * 1e9).round() as u32).min(999_999_999);
        return DateTime::from_timestamp(secs, nanos);
    }
    if (1e12..1e15).contains(&val) {
        let ms = val.trunc() as i64;
        return DateTime::from_timestamp_millis(ms);
    }
    None
}

/// Parses platform-diverse `published_at` strings (RFC 3339, Twitter `%a %b %d %H:%M:%S %z %Y`,
/// RFC 2822, integer/float Unix seconds or ms, `YYYY-MM-DD`, English relative strings such as
/// YouTube `"3d ago"` / `"4w ago"` / `"1mo ago"` / `"LIVE"`, and Chinese relative/partial dates
/// such as `"15分钟前"` / `"5天前"` / `"今天 14:20"` / `"12月15日 10:00"`).
pub fn parse_published_timestamp(raw: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return Some(dt.with_timezone(&Utc));
    }
    if let Ok(dt) = DateTime::parse_from_str(trimmed, "%a %b %d %H:%M:%S %z %Y") {
        return Some(dt.with_timezone(&Utc));
    }
    if let Ok(dt) = DateTime::parse_from_rfc2822(trimmed) {
        return Some(dt.with_timezone(&Utc));
    }
    if let Some(dt) = parse_numeric_epoch_timestamp(trimmed) {
        return Some(dt);
    }

    for fmt in [
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%d %H:%M",
        "%Y/%m/%d %H:%M:%S",
        "%Y/%m/%d %H:%M",
        "%Y年%m月%d日 %H:%M:%S",
        "%Y年%m月%d日 %H:%M",
    ] {
        if let Ok(ndt) = NaiveDateTime::parse_from_str(trimmed, fmt) {
            return Some(Utc.from_utc_datetime(&ndt));
        }
    }
    for fmt in ["%Y-%m-%d", "%Y/%m/%d", "%Y年%m月%d日"] {
        if let Ok(nd) = NaiveDate::parse_from_str(trimmed, fmt)
            && let Some(ndt) = nd.and_hms_opt(0, 0, 0)
        {
            return Some(Utc.from_utc_datetime(&ndt));
        }
    }

    let lower = trimmed
        .to_ascii_lowercase()
        .trim_start_matches("streamed ")
        .trim_start_matches("premiered ")
        .trim_start_matches("published ")
        .trim_start_matches("updated ")
        .trim()
        .to_string();

    if matches!(
        lower.as_str(),
        "live" | "live now" | "just now" | "moment ago" | "moments ago" | "刚刚" | "直播" | "直播中"
    ) || lower.starts_with("premieres")
    {
        return Some(now);
    }
    if lower == "yesterday" || lower.starts_with("昨天") {
        return Some(now - chrono::Duration::days(1));
    }
    if lower.starts_with("今天") {
        return Some(now);
    }
    if lower.starts_with("前天") {
        return Some(now - chrono::Duration::days(2));
    }
    if lower == "半年前" {
        return Some(now - chrono::Duration::days(182));
    }

    static RE_EN_REL: OnceLock<regex::Regex> = OnceLock::new();
    let re_en = RE_EN_REL.get_or_init(|| {
        regex::Regex::new(
            r"^(?:about\s+|an?\s+|(\d+)\s*)(s|sec|secs|second|seconds|m|min|mins|minute|minutes|h|hr|hrs|hour|hours|d|day|days|w|wk|wks|week|weeks|mo|mos|month|months|y|yr|yrs|year|years)\s*ago$",
        )
        .unwrap()
    });
    if let Some(cap) = re_en.captures(&lower) {
        let n: i64 = cap
            .get(1)
            .and_then(|m| m.as_str().parse().ok())
            .unwrap_or(1);
        let unit = cap.get(2).map_or("", |m| m.as_str());
        let delta = match unit {
            "s" | "sec" | "secs" | "second" | "seconds" => chrono::Duration::seconds(n),
            "m" | "min" | "mins" | "minute" | "minutes" => chrono::Duration::minutes(n),
            "h" | "hr" | "hrs" | "hour" | "hours" => chrono::Duration::hours(n),
            "d" | "day" | "days" => chrono::Duration::days(n),
            "w" | "wk" | "wks" | "week" | "weeks" => chrono::Duration::days(n * 7),
            // YouTube switches from "4w ago" (28d) to "1mo ago" at >= 30 days.
            "mo" | "mos" | "month" | "months" => chrono::Duration::days(n * 31),
            "y" | "yr" | "yrs" | "year" | "years" => chrono::Duration::days(n * 365),
            _ => return None,
        };
        return Some(now - delta);
    }

    static RE_ZH_REL: OnceLock<regex::Regex> = OnceLock::new();
    let re_zh = RE_ZH_REL.get_or_init(|| {
        regex::Regex::new(r"^(\d+)\s*(秒|分钟|分|小时|天|日|周|星期|个月|月|年)前$").unwrap()
    });
    if let Some(cap) = re_zh.captures(&lower) {
        let n: i64 = cap.get(1)?.as_str().parse().ok()?;
        let unit = cap.get(2).map_or("", |m| m.as_str());
        let delta = match unit {
            "秒" => chrono::Duration::seconds(n),
            "分钟" | "分" => chrono::Duration::minutes(n),
            "小时" => chrono::Duration::hours(n),
            "天" | "日" => chrono::Duration::days(n),
            "周" | "星期" => chrono::Duration::days(n * 7),
            "个月" | "月" => chrono::Duration::days(n * 31),
            "年" => chrono::Duration::days(n * 365),
            _ => return None,
        };
        return Some(now - delta);
    }

    // Current-year partial dates common in Weibo ("12月15日 10:00" or "12-15 10:00")
    static RE_PARTIAL_MD: OnceLock<regex::Regex> = OnceLock::new();
    let re_md = RE_PARTIAL_MD.get_or_init(|| {
        regex::Regex::new(r"^(\d{1,2})(?:月|-)(\d{1,2})日?(?:\s+(\d{1,2}):(\d{2}))?$").unwrap()
    });
    if let Some(cap) = re_md.captures(trimmed) {
        let month: u32 = cap.get(1)?.as_str().parse().ok()?;
        let day: u32 = cap.get(2)?.as_str().parse().ok()?;
        let hour: u32 = cap
            .get(3)
            .and_then(|m| m.as_str().parse().ok())
            .unwrap_or(0);
        let minute: u32 = cap
            .get(4)
            .and_then(|m| m.as_str().parse().ok())
            .unwrap_or(0);
        let mut year = now.year();
        let mut nd = NaiveDate::from_ymd_opt(year, month, day)?;
        let mut dt = Utc.from_utc_datetime(&nd.and_hms_opt(hour, minute, 0)?);
        if (dt - now).num_days() > 2 {
            year -= 1;
            nd = NaiveDate::from_ymd_opt(year, month, day)?;
            dt = Utc.from_utc_datetime(&nd.and_hms_opt(hour, minute, 0)?);
        }
        return Some(dt);
    }

    None
}

/// Returns `true` iff `published_at` parses to a valid timestamp within the last `max_days` days.
pub fn is_published_within_days(
    published_at: Option<&str>,
    now: DateTime<Utc>,
    max_days: i64,
) -> bool {
    let Some(raw) = published_at else {
        return false;
    };
    let Some(dt) = parse_published_timestamp(raw, now) else {
        return false;
    };
    let age_secs = (now - dt).num_seconds();
    age_secs >= -172_800 && age_secs <= max_days.max(1) * 86_400
}

/// Appends `since:YYYY-MM-DD` to a Twitter search query (parenthesizing queries containing `OR`)
/// unless the query already specifies an explicit `since:` operator.
pub fn apply_twitter_since_operator(query: &str, cutoff_ymd: &str) -> String {
    let trimmed = query.trim();
    if trimmed.is_empty() || trimmed.to_ascii_lowercase().contains("since:") {
        return trimmed.to_string();
    }
    let has_or = trimmed
        .split_whitespace()
        .any(|tok| tok.eq_ignore_ascii_case("OR"));
    if has_or && !(trimmed.starts_with('(') && trimmed.ends_with(')')) {
        format!("({trimmed}) since:{cutoff_ymd}")
    } else {
        format!("{trimmed} since:{cutoff_ymd}")
    }
}

/// Computes normalized cross-variant deduplication keys for an item across active search, RSS,
/// and bookmarks (matching Twitter status IDs across `/i/status/` vs `/<user>/status/`, YouTube
/// video IDs across `watch?v=` vs `youtu.be` vs `/shorts/`, arXiv base paper IDs stripping `vN`,
/// Reddit post IDs, platform external IDs, and canonical URLs).
pub fn active_search_item_keys(platform: &str, external_id: &str, url: &str) -> Vec<String> {
    let norm_plat = normalize_platform(platform);
    let mut keys = Vec::with_capacity(4);
    let ext = external_id.trim();
    if !ext.is_empty() && !norm_plat.is_empty() {
        keys.push(format!("ext:{norm_plat}:{ext}"));
    }

    if let Some(tid) = extract_twitter_status_id(url).or_else(|| {
        (norm_plat == "twitter" && !ext.is_empty() && ext.chars().all(|c| c.is_ascii_digit()))
            .then(|| ext.to_string())
    }) {
        keys.push(format!("tw:{tid}"));
    }

    if let Some(yid) = extract_youtube_video_id_for_key(url).or_else(|| {
        (norm_plat == "youtube"
            && ext.len() == 11
            && ext
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'))
        .then(|| ext.to_string())
    }) {
        keys.push(format!("yt:{yid}"));
    }

    if let Some(aid) = extract_arxiv_base_id_for_key(url)
        .or_else(|| (norm_plat == "arxiv").then(|| extract_arxiv_base_id_for_key(ext)).flatten())
    {
        keys.push(format!("arxiv:{aid}"));
    }

    if let Some(rid) = extract_reddit_post_id_for_key(url) {
        keys.push(format!("rd:{rid}"));
    }

    let norm_url = normalize_search_url_key(url);
    if !norm_url.is_empty() {
        keys.push(format!("url:{norm_url}"));
    }

    keys
}

fn extract_youtube_video_id_for_key(raw_url: &str) -> Option<String> {
    let parsed = Url::parse(raw_url.trim()).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    if host == "youtu.be" || host.ends_with(".youtu.be") {
        let seg = parsed.path_segments()?.next()?.trim();
        return (!seg.is_empty()).then(|| seg.to_string());
    }
    if host == "youtube.com" || host.ends_with(".youtube.com") {
        for (k, v) in parsed.query_pairs() {
            if k == "v" && !v.trim().is_empty() {
                return Some(v.trim().to_string());
            }
        }
        let segs: Vec<&str> = parsed.path_segments()?.collect();
        if segs.len() >= 2 && matches!(segs[0], "shorts" | "embed" | "live") && !segs[1].is_empty()
        {
            return Some(segs[1].to_string());
        }
    }
    None
}

fn extract_arxiv_base_id_for_key(input: &str) -> Option<String> {
    static RE_ARXIV_ID: OnceLock<regex::Regex> = OnceLock::new();
    let re = RE_ARXIV_ID.get_or_init(|| {
        regex::Regex::new(r"(?i)(?:arxiv\.org/(?:abs|pdf|html)/|^)(\d{4}\.\d{4,5})(?:v\d+)?(?:\.pdf)?(?:[?#]|$)")
            .unwrap()
    });
    re.captures(input.trim())
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
}

fn extract_reddit_post_id_for_key(raw_url: &str) -> Option<String> {
    let parsed = Url::parse(raw_url.trim()).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    if host != "reddit.com" && !host.ends_with(".reddit.com") {
        return None;
    }
    let segs: Vec<&str> = parsed.path_segments()?.collect();
    for window in segs.windows(2) {
        if window[0] == "comments" && !window[1].is_empty() {
            return Some(window[1].to_ascii_lowercase());
        }
    }
    None
}

fn normalize_search_url_key(raw_url: &str) -> String {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let Ok(mut parsed) = Url::parse(trimmed) else {
        return trimmed.trim_end_matches('/').to_string();
    };
    parsed.set_fragment(None);
    if let Some(host) = parsed.host_str().map(|h| h.to_ascii_lowercase())
        && (host == "twitter.com" || host == "www.twitter.com" || host == "www.x.com")
    {
        let _ = parsed.set_host(Some("x.com"));
    }
    let kept: Vec<(String, String)> = parsed
        .query_pairs()
        .filter(|(k, _)| {
            let lower = k.to_ascii_lowercase();
            !lower.starts_with("utm_")
                && !matches!(
                    lower.as_str(),
                    "fbclid" | "gclid" | "spm" | "ref" | "mc_cid" | "mc_eid"
                )
        })
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    if kept.is_empty() {
        parsed.set_query(None);
    } else {
        let mut sorted = kept;
        sorted.sort();
        let mut ser = url::form_urlencoded::Serializer::new(String::new());
        for (k, v) in sorted {
            ser.append_pair(&k, &v);
        }
        let enc = ser.finish();
        parsed.set_query(Some(&enc));
    }
    parsed.to_string().trim_end_matches('/').to_string()
}

/// Active search filtering criteria (strict recency window + already-fetched deduplication).
#[derive(Debug, Clone)]
pub struct ActiveSearchFilter<'a> {
    pub now: DateTime<Utc>,
    pub max_age_days: i64,
    pub seen_external_ids: &'a HashSet<String>,
    pub seen_lookup_keys: &'a HashSet<String>,
}

impl<'a> ActiveSearchFilter<'a> {
    pub fn new(
        now: DateTime<Utc>,
        max_age_days: i64,
        seen_external_ids: &'a HashSet<String>,
        seen_lookup_keys: &'a HashSet<String>,
    ) -> Self {
        Self {
            now,
            max_age_days: max_age_days.max(1),
            seen_external_ids,
            seen_lookup_keys,
        }
    }
}

fn retain_recent_unseen_search_items(
    items: &mut Vec<RawFeedItem>,
    platform: &str,
    filter: &ActiveSearchFilter<'_>,
) {
    let mut batch_keys: HashSet<String> = HashSet::new();
    items.retain(|item| {
        if !is_published_within_days(
            item.published_at.as_deref(),
            filter.now,
            filter.max_age_days,
        ) {
            return false;
        }
        let ext = item.external_id.trim();
        if !ext.is_empty() && filter.seen_external_ids.contains(ext) {
            return false;
        }
        let keys = active_search_item_keys(platform, &item.external_id, &item.url);
        if keys
            .iter()
            .any(|k| filter.seen_lookup_keys.contains(k) || batch_keys.contains(k))
        {
            return false;
        }
        batch_keys.extend(keys);
        true
    });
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

    pub async fn search_platform(
        &self,
        platform: &str,
        query: &str,
        limit: usize,
    ) -> Result<Vec<RawFeedItem>, ConnectorError> {
        let empty_ids = HashSet::new();
        let empty_keys = HashSet::new();
        let filter = ActiveSearchFilter::new(
            Utc::now(),
            ACTIVE_SEARCH_MAX_AGE_DAYS,
            &empty_ids,
            &empty_keys,
        );
        self.search_platform_with_filter(platform, query, limit, &filter)
            .await
    }

    pub async fn search_platform_with_filter(
        &self,
        platform: &str,
        query: &str,
        limit: usize,
        filter: &ActiveSearchFilter<'_>,
    ) -> Result<Vec<RawFeedItem>, ConnectorError> {
        let normalized = normalize_platform(platform);
        let effective_limit = limit.clamp(1, 100);

        match normalized.as_str() {
            "hackernews" => match self
                .search_hn_algolia_with_filter(query, effective_limit, filter)
                .await
            {
                Ok(items) => Ok(items),
                Err(err) => {
                    tracing::warn!(error = %err, "HN Algolia direct API failed; falling back to webcli");
                    self.search_via_webcli_with_filter("hackernews", query, effective_limit, filter)
                        .await
                }
            },
            "arxiv" => match self
                .search_arxiv_atom_with_filter(query, effective_limit, filter)
                .await
            {
                Ok(items) => Ok(items),
                Err(err) => {
                    tracing::warn!(error = %err, "arXiv Atom direct API failed; falling back to webcli");
                    self.search_via_webcli_with_filter("arxiv", query, effective_limit, filter)
                        .await
                }
            },
            site => {
                self.search_via_webcli_with_filter(site, query, effective_limit, filter)
                    .await
            }
        }
    }

    pub async fn sync_bookmarks(
        &self,
        platform: &str,
        max_items: usize,
        seen_ids: &HashSet<String>,
    ) -> Result<BookmarkSyncReport, ConnectorError> {
        let normalized = normalize_platform(platform);
        let cap = clamp_bookmark_limit(max_items);
        let requested_over_cap = max_items > MAX_BOOKMARKS_PER_PLATFORM;

        if cap == 0 {
            return Ok(BookmarkSyncReport {
                platform: normalized,
                items: Vec::new(),
                skipped_unsupported: 0,
                truncated_at_cap: requested_over_cap,
                remote_total: None,
                seen_only_ids: Vec::new(),
            });
        }

        let mut seen_vec: Vec<&str> = seen_ids
            .iter()
            .map(String::as_str)
            .filter(|s| !s.trim().is_empty())
            .collect();
        seen_vec.sort_unstable();

        let (mut items, skipped_unsupported, early_truncated, raw_count, remote_total, seen_only_ids) =
            match normalized.as_str() {
                "twitter" => {
                    let (streams, remote_total) =
                        self.fetch_twitter_bookmarks_and_likes(cap, &seen_vec).await?;
                    let raw_count: usize = streams.iter().map(Vec::len).sum();
                    let (items, trunc, overflow) =
                        merge_bookmark_streams_with_overflow(streams, seen_ids, cap);
                    (items, 0, trunc, raw_count, remote_total, overflow)
                }
                "weibo" => {
                    let (streams, remote_total) =
                        self.fetch_weibo_favorites_and_likes(cap, &seen_vec).await?;
                    let raw_count: usize = streams.iter().map(Vec::len).sum();
                    let (items, trunc, overflow) =
                        merge_bookmark_streams_with_overflow(streams, seen_ids, cap);
                    (items, 0, trunc, raw_count, remote_total, overflow)
                }
                "reddit" => {
                    let (raw, remote_total) = self.fetch_reddit_saved(cap, &seen_vec).await?;
                    let raw_count = raw.len();
                    let (items, trunc) = apply_bookmark_early_stop(raw, seen_ids, cap);
                    (items, 0, trunc, raw_count, remote_total, Vec::new())
                }
                "zhihu" => {
                    let (items, skipped, trunc, raw_count, remote_total, overflow) =
                        self.fetch_zhihu_bookmarks(cap, seen_ids, &seen_vec).await?;
                    (items, skipped, trunc, raw_count, remote_total, overflow)
                }
                other => {
                    return Err(ConnectorError::Unsupported(format!(
                        "bookmark sync is not supported for platform '{other}'"
                    )));
                }
            };

        if is_media_localized_platform(&normalized) {
            self.localize_items_media(&mut items, &normalized).await;
        }
        if normalized == "twitter" {
            self.enrich_url_titled_twitter_items(&mut items, true).await;
        }

        let truncated_at_cap =
            early_truncated || (requested_over_cap && (raw_count >= cap || items.len() >= cap));

        Ok(BookmarkSyncReport {
            platform: normalized,
            items,
            skipped_unsupported,
            truncated_at_cap,
            remote_total,
            seen_only_ids,
        })
    }

    pub async fn hydrate_full_text(
        &self,
        url: &str,
        platform: &str,
    ) -> Result<String, ConnectorError> {
        let normalized = {
            let p = normalize_platform(platform);
            if p.is_empty() {
                infer_platform_from_url(url).unwrap_or_default().to_string()
            } else {
                p
            }
        };

        if normalized == "youtube" || is_youtube_url(url) {
            return self.hydrate_youtube_text(url).await;
        }

        if normalized == "arxiv" || crate::arxiv::is_arxiv_url(url) {
            return Ok(
                crate::arxiv::fetch_arxiv_html_markdown_with_mode(&self.http, url, true)
                    .await?
                    .unwrap_or_default(),
            );
        }

        let detail = self
            .webcli
            .read(ReadTarget::Url {
                url: url.to_string(),
                profile: None,
            })
            .await?;

        match normalized.as_str() {
            "twitter" => self.hydrate_twitter_detail(url, &detail).await,
            "zhihu" => self.hydrate_zhihu_detail(&detail).await,
            "weibo" => self.hydrate_weibo_detail(&detail).await,
            _ => {
                if !detail.markdown.trim().is_empty() {
                    Ok(detail.markdown)
                } else {
                    Ok(crate::media::format_paragraphs_with_hard_breaks(
                        &detail.plain_text,
                    ))
                }
            }
        }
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

    async fn hydrate_weibo_detail(&self, detail: &ContentDetail) -> Result<String, ConnectorError> {
        let base = if !detail.markdown.trim().is_empty() {
            detail.markdown.clone()
        } else {
            detail.plain_text.clone()
        };
        let extra = labeled_images(&detail.media);
        Ok(self.localize_markdown(&base, &extra, "weibo").await)
    }

    async fn hydrate_zhihu_detail(&self, detail: &ContentDetail) -> Result<String, ConnectorError> {
        let (markdown, extra_urls) = match detail.source_kind {
            ContentKind::Question => {
                if let Some(rows) = detail.raw.as_array() {
                    let mut parts = Vec::new();
                    for row in rows {
                        let Some(obj) = row.as_object() else {
                            continue;
                        };
                        let author = value_as_string(obj.get("author")).unwrap_or_default();
                        let raw_body = value_as_string(obj.get("html"))
                            .filter(|s| !s.trim().is_empty())
                            .or_else(|| value_as_string(obj.get("content")))
                            .unwrap_or_default();
                        let mut body = zhihu_html_to_markdown(&raw_body);
                        let row_imgs = extract_string_list(obj.get("images"));
                        append_missing_images(&mut body, &row_imgs);
                        if !author.is_empty() && !body.is_empty() {
                            parts.push(format!("### {author}\n\n{body}"));
                        } else if !body.is_empty() {
                            parts.push(body);
                        }
                    }
                    let joined = parts.join("\n\n---\n\n");
                    if !joined.is_empty() {
                        (joined, Vec::new())
                    } else {
                        (detail.markdown.clone(), detail.media.clone())
                    }
                } else {
                    (detail.markdown.clone(), detail.media.clone())
                }
            }
            ContentKind::Answer => {
                let first_obj = detail
                    .raw
                    .as_object()
                    .or_else(|| detail.raw.as_array().and_then(|a| a.first()).and_then(Value::as_object));
                if let Some(obj) = first_obj {
                    let raw_body = value_as_string(obj.get("html"))
                        .filter(|s| !s.trim().is_empty())
                        .or_else(|| value_as_string(obj.get("content")))
                        .unwrap_or_default();
                    let body = if !raw_body.trim().is_empty() {
                        zhihu_html_to_markdown(&raw_body)
                    } else if !detail.markdown.trim().is_empty() {
                        detail.markdown.clone()
                    } else {
                        detail.plain_text.clone()
                    };
                    let mut imgs = extract_string_list(obj.get("images"));
                    for m in &detail.media {
                        if !imgs.contains(m) {
                            imgs.push(m.clone());
                        }
                    }
                    (body, imgs)
                } else {
                    (detail.markdown.clone(), detail.media.clone())
                }
            }
            _ => {
                let raw_html = detail.raw.as_object().and_then(|obj| {
                    value_as_string(obj.get("html"))
                        .or_else(|| value_as_string(obj.get("raw_html")))
                        .or_else(|| value_as_string(obj.get("body_html")))
                });
                let body = if !detail.markdown.trim().is_empty() {
                    if looks_like_html_markup(&detail.markdown) {
                        zhihu_html_to_markdown(&detail.markdown)
                    } else {
                        detail.markdown.clone()
                    }
                } else if let Some(html) = raw_html {
                    zhihu_html_to_markdown(&html)
                } else {
                    zhihu_html_to_markdown(&detail.plain_text)
                };
                (body, detail.media.clone())
            }
        };

        let extra = labeled_images(&extra_urls);
        Ok(self.localize_markdown(&markdown, &extra, "zhihu").await)
    }

    async fn hydrate_twitter_detail(
        &self,
        url: &str,
        detail: &ContentDetail,
    ) -> Result<String, ConnectorError> {
        // Direct X Article read (`/i/article/...`)
        if detail.source_kind == ContentKind::Article {
            let mut body = if !detail.markdown.trim().is_empty() {
                detail.markdown.clone()
            } else {
                detail.plain_text.clone()
            };
            if let Some(title) = detail.title.as_deref().map(str::trim).filter(|t| !t.is_empty())
                && !body.starts_with('#')
            {
                body = format!("# {title}\n\n{body}");
            }
            let extra = labeled_images(&detail.media);
            return Ok(self.localize_markdown(&body, &extra, "twitter").await);
        }

        // Tweet status URL -> `twitter/thread` returned array of tweets in `detail.raw`
        let rows: Vec<&Map<String, Value>> = detail
            .raw
            .as_array()
            .map(|arr| arr.iter().filter_map(Value::as_object).collect())
            .unwrap_or_default();

        if !rows.is_empty() {
            let focal_id = extract_twitter_status_id(url);
            let focal_idx = focal_id
                .as_deref()
                .and_then(|fid| {
                    rows.iter()
                        .position(|r| value_as_string(r.get("id")).as_deref() == Some(fid))
                })
                .unwrap_or(0);
            let focal = rows[focal_idx];

            // Upgrade to `twitter/article` when the tweet carries an X Article
            if tweet_looks_like_x_article(focal)
                && let Ok(art_res) = self
                    .webcli
                    .call("twitter", "article", json!({ "tweet-id": url }))
                    .await
                && let Some(article_md) = extract_twitter_article_markdown(&art_res.data)
            {
                return Ok(self.localize_markdown(&article_md, &[], "twitter").await);
            }

            // Stitch same-author self-reply thread (`\n\n---\n\n`)
            let thread_tweets = select_same_author_thread(&rows, focal_idx);
            let formatted_parts: Vec<String> = thread_tweets
                .into_iter()
                .map(format_twitter_tweet_markdown)
                .filter(|s| !s.trim().is_empty())
                .collect();
            if !formatted_parts.is_empty() {
                let stitched = formatted_parts.join("\n\n---\n\n");
                return Ok(self.localize_markdown(&stitched, &[], "twitter").await);
            }
        }

        let fallback = if !detail.markdown.trim().is_empty() {
            detail.markdown.clone()
        } else {
            detail.plain_text.clone()
        };
        let extra = labeled_images(&detail.media);
        Ok(self.localize_markdown(&fallback, &extra, "twitter").await)
    }

    async fn search_via_webcli_with_filter(
        &self,
        site: &str,
        query: &str,
        limit: usize,
        filter: &ActiveSearchFilter<'_>,
    ) -> Result<Vec<RawFeedItem>, ConnectorError> {
        let cutoff_dt = filter.now - chrono::Duration::days(filter.max_age_days);
        let cutoff_ymd = cutoff_dt.format("%Y-%m-%d").to_string();
        let now_ymd = filter.now.format("%Y-%m-%d").to_string();

        let effective_query = if site == "twitter" {
            apply_twitter_since_operator(query, &cutoff_ymd)
        } else {
            query.to_string()
        };

        let mut sq = SearchQuery::new(site, &effective_query);
        sq.limit = Some(limit.min(u32::MAX as usize) as u32);

        match site {
            "reddit" => {
                let time = if filter.max_age_days <= 1 {
                    "day"
                } else if filter.max_age_days <= 7 {
                    "week"
                } else if filter.max_age_days <= 31 {
                    "month"
                } else {
                    "year"
                };
                sq.extra.insert("time".to_string(), json!(time));
            }
            "youtube" => {
                let upload = if filter.max_age_days <= 1 {
                    "today"
                } else if filter.max_age_days <= 7 {
                    "week"
                } else if filter.max_age_days <= 31 {
                    "month"
                } else {
                    "year"
                };
                sq.extra.insert("upload".to_string(), json!(upload));
            }
            "zhihu" => {
                let time_interval = if filter.max_age_days <= 1 {
                    "a_day"
                } else if filter.max_age_days <= 7 {
                    "a_week"
                } else if filter.max_age_days <= 31 {
                    "a_month"
                } else if filter.max_age_days <= 92 {
                    "three_months"
                } else if filter.max_age_days <= 183 {
                    "half_a_year"
                } else {
                    "a_year"
                };
                sq.extra
                    .insert("time_interval".to_string(), json!(time_interval));
            }
            "weibo" => {
                sq.extra.insert(
                    "timescope".to_string(),
                    json!(format!("custom:{cutoff_ymd}:{now_ymd}")),
                );
            }
            _ => {}
        }

        if matches!(site, "twitter" | "zhihu" | "weibo") && !filter.seen_external_ids.is_empty() {
            let mut seen_vec: Vec<&str> = filter
                .seen_external_ids
                .iter()
                .map(String::as_str)
                .filter(|s| !s.trim().is_empty())
                .collect();
            seen_vec.sort_unstable();
            sq.extra.insert("seen_ids".to_string(), json!(seen_vec));
        }

        match self.webcli.search(sq).await {
            Ok(res) => {
                let mut items: Vec<RawFeedItem> = res
                    .items
                    .into_iter()
                    .filter(|item| {
                        if site != "youtube" {
                            return true;
                        }
                        let dur = item
                            .raw
                            .get("duration")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        if matches!(dur, "CHANNEL" | "PLAYLIST") {
                            return false;
                        }
                        let u = item.url.as_deref().unwrap_or(&item.locator);
                        !u.contains("/channel/") && !u.contains("/playlist?") && !u.contains("/@")
                    })
                    .map(|item| map_search_item(site, item))
                    .collect();

                // Filter out out-of-window (> max_age_days) and already-fetched posts BEFORE heavy HTML/subtitle/media fetches.
                retain_recent_unseen_search_items(&mut items, site, filter);

                if items.is_empty() {
                    return Ok(items);
                }

                if site == "arxiv" {
                    crate::arxiv::enrich_arxiv_items_with_html(&self.http, &mut items, None).await;
                } else if site == "youtube" {
                    enrich_youtube_items_with_subtitles(&self.vidcli, &mut items, None).await;
                } else if is_media_localized_platform(site) {
                    self.localize_items_media(&mut items, site).await;
                    if site == "twitter" {
                        self.enrich_url_titled_twitter_items(&mut items, true).await;
                    }
                }
                Ok(items)
            }
            Err(WebCliError::EmptyResult { .. }) => Ok(Vec::new()),
            Err(err) => Err(err.into()),
        }
    }

    async fn search_hn_algolia_with_filter(
        &self,
        query: &str,
        limit: usize,
        filter: &ActiveSearchFilter<'_>,
    ) -> Result<Vec<RawFeedItem>, ConnectorError> {
        let cutoff_unix = (filter.now - chrono::Duration::days(filter.max_age_days))
            .timestamp()
            .max(0);
        let mut url = Url::parse("https://hn.algolia.com/api/v1/search_by_date")
            .map_err(|e| ConnectorError::Other(e.to_string()))?;
        url.query_pairs_mut()
            .append_pair("query", query)
            .append_pair("tags", "story")
            .append_pair("numericFilters", &format!("created_at_i>{cutoff_unix}"))
            .append_pair("hitsPerPage", &limit.to_string());

        let resp = self.http.get(url.as_str()).send().await?;
        if !resp.status().is_success() {
            return Err(ConnectorError::HttpStatus {
                url: url.to_string(),
                status: resp.status().as_u16(),
            });
        }

        let payload: Value = resp.json().await?;
        let hits = payload
            .get("hits")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();

        let mut items = Vec::with_capacity(hits.len());
        for hit in hits {
            let object_id = value_as_string(hit.get("objectID")).unwrap_or_default();
            if object_id.is_empty() {
                continue;
            }
            let title = value_as_string(hit.get("title"))
                .or_else(|| value_as_string(hit.get("story_title")))
                .unwrap_or_else(|| format!("HN #{object_id}"));
            let item_url = value_as_string(hit.get("url"))
                .filter(|u| !u.is_empty())
                .unwrap_or_else(|| format!("https://news.ycombinator.com/item?id={object_id}"));
            let author = value_as_string(hit.get("author")).filter(|a| !a.is_empty());
            let published_at = normalize_timestamp(value_as_string(hit.get("created_at")));
            let raw_story = value_as_string(hit.get("story_text")).unwrap_or_default();
            let plain_story = strip_html(&raw_story);
            let needs_full_text = plain_story.chars().count() < FULL_TEXT_MIN_CHARS;
            let formatted_story =
                crate::media::rss_html_to_markdown(&raw_story, Some(&item_url), true);
            let content = if formatted_story.is_empty() {
                plain_story
            } else {
                formatted_story
            };

            items.push(RawFeedItem {
                external_id: object_id,
                url: item_url,
                title,
                author,
                platform: "hackernews".to_string(),
                published_at,
                content,
                is_bookmark: false,
                needs_full_text,
            });
        }

        retain_recent_unseen_search_items(&mut items, "hackernews", filter);
        Ok(items)
    }

    async fn search_arxiv_atom_with_filter(
        &self,
        query: &str,
        limit: usize,
        filter: &ActiveSearchFilter<'_>,
    ) -> Result<Vec<RawFeedItem>, ConnectorError> {
        self.search_arxiv_atom_from_endpoint_with_filter(
            "https://export.arxiv.org/api/query",
            query,
            limit,
            filter,
        )
        .await
    }

    pub async fn search_arxiv_atom_from_endpoint(
        &self,
        api_endpoint: &str,
        query: &str,
        limit: usize,
    ) -> Result<Vec<RawFeedItem>, ConnectorError> {
        let empty_ids = HashSet::new();
        let empty_keys = HashSet::new();
        let filter = ActiveSearchFilter::new(
            Utc::now(),
            ACTIVE_SEARCH_MAX_AGE_DAYS,
            &empty_ids,
            &empty_keys,
        );
        self.search_arxiv_atom_from_endpoint_with_filter(api_endpoint, query, limit, &filter)
            .await
    }

    pub async fn search_arxiv_atom_from_endpoint_with_filter(
        &self,
        api_endpoint: &str,
        query: &str,
        limit: usize,
        filter: &ActiveSearchFilter<'_>,
    ) -> Result<Vec<RawFeedItem>, ConnectorError> {
        let cutoff_arxiv = (filter.now - chrono::Duration::days(filter.max_age_days))
            .format("%Y%m%d0000")
            .to_string();
        let end_arxiv = (filter.now + chrono::Duration::days(1))
            .format("%Y%m%d2359")
            .to_string();
        let search_query = format!(
            "(all:{}) AND submittedDate:[{cutoff_arxiv} TO {end_arxiv}]",
            query.trim()
        );
        let mut url =
            Url::parse(api_endpoint).map_err(|e| ConnectorError::Other(e.to_string()))?;
        url.query_pairs_mut()
            .append_pair("search_query", &search_query)
            .append_pair("start", "0")
            .append_pair("max_results", &limit.to_string())
            .append_pair("sortBy", "submittedDate")
            .append_pair("sortOrder", "descending");

        let resp = self.http.get(url.as_str()).send().await?;
        if !resp.status().is_success() {
            return Err(ConnectorError::HttpStatus {
                url: url.to_string(),
                status: resp.status().as_u16(),
            });
        }

        let bytes = resp.bytes().await?;
        let mut items = parse_feed_bytes(&bytes, url.as_str(), "arxiv")?;
        retain_recent_unseen_search_items(&mut items, "arxiv", filter);
        if !items.is_empty() {
            crate::arxiv::enrich_arxiv_items_with_html(&self.http, &mut items, None).await;
        }
        Ok(items)
    }

    async fn fetch_twitter_bookmarks_and_likes(
        &self,
        cap: usize,
        seen_ids: &[&str],
    ) -> Result<(Vec<Vec<RawFeedItem>>, Option<usize>), ConnectorError> {
        let bm_res = self.fetch_twitter_stream("bookmarks", cap, seen_ids).await;
        if let Err(ref err) = bm_res
            && Self::is_bridge_unavailable_error(err)
        {
            return Err(bm_res.unwrap_err());
        }
        let likes_res = self.fetch_twitter_stream("likes", cap, seen_ids).await;
        combine_dual_streams("twitter/bookmarks", bm_res, "twitter/likes", likes_res)
    }

    async fn fetch_twitter_stream(
        &self,
        command: &str,
        cap: usize,
        seen_ids: &[&str],
    ) -> Result<(Vec<RawFeedItem>, Option<usize>), ConnectorError> {
        let call_args = if seen_ids.is_empty() {
            json!({ "limit": cap })
        } else {
            json!({ "limit": cap, "seen_ids": seen_ids })
        };
        let res = match self.webcli.call("twitter", command, call_args).await {
            Ok(res) => res,
            Err(WebCliError::EmptyResult { .. }) => return Ok((Vec::new(), Some(0))),
            Err(err) => return Err(err.into()),
        };

        let rows = extract_rows(&res.data);
        let remote_total = extract_remote_total(&res.data, &rows);
        let mut items = Vec::with_capacity(rows.len());
        for row in rows {
            let url = value_as_string(row.get("url")).unwrap_or_default();
            let external_id = value_as_string(row.get("id"))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| url.clone());
            if external_id.is_empty() && url.is_empty() {
                continue;
            }
            let content = format_twitter_tweet_markdown(row);
            let author = value_as_string(row.get("author"))
                .or_else(|| value_as_string(row.get("name")))
                .filter(|s| !s.is_empty());
            let explicit_article_title = extract_twitter_explicit_article_title(row);
            let mut title = explicit_article_title
                .unwrap_or_else(|| title_from_text(&content, author.as_deref(), &url));
            let was_url_title = is_bare_url_title(&title);
            if was_url_title
                && let Some(card_title) = extract_twitter_card_title(row)
            {
                title = card_title;
            }
            let published_at = normalize_timestamp(value_as_string(row.get("created_at")));
            let has_article = row
                .get("has_article")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let has_article_md = row
                .get("article_markdown")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty());
            let needs_full_text = was_url_title
                || (has_article && !has_article_md)
                || content.chars().count() < FULL_TEXT_MIN_CHARS;

            items.push(RawFeedItem {
                external_id,
                url,
                title,
                author,
                platform: "twitter".to_string(),
                published_at,
                content,
                is_bookmark: true,
                needs_full_text,
            });
        }
        Ok((items, remote_total))
    }

    async fn fetch_weibo_favorites_and_likes(
        &self,
        cap: usize,
        seen_ids: &[&str],
    ) -> Result<(Vec<Vec<RawFeedItem>>, Option<usize>), ConnectorError> {
        let likes_res = self.fetch_weibo_stream("likes", cap, seen_ids).await;
        if let Err(ref err) = likes_res
            && Self::is_bridge_unavailable_error(err)
        {
            return Err(likes_res.unwrap_err());
        }
        let fav_res = self.fetch_weibo_stream("favorites", cap, seen_ids).await;
        combine_dual_streams("weibo/likes", likes_res, "weibo/favorites", fav_res)
    }

    async fn fetch_weibo_stream(
        &self,
        command: &str,
        cap: usize,
        seen_ids: &[&str],
    ) -> Result<(Vec<RawFeedItem>, Option<usize>), ConnectorError> {
        let call_args = if seen_ids.is_empty() {
            json!({ "limit": cap })
        } else {
            json!({ "limit": cap, "seen_ids": seen_ids })
        };
        let res = match self.webcli.call("weibo", command, call_args).await {
            Ok(res) => res,
            Err(WebCliError::EmptyResult { .. }) => return Ok((Vec::new(), Some(0))),
            Err(err) => return Err(err.into()),
        };

        let rows = extract_rows(&res.data);
        let remote_total = extract_remote_total(&res.data, &rows);
        let mut items = Vec::with_capacity(rows.len());
        for row in rows {
            let url = value_as_string(row.get("url")).unwrap_or_default();
            let external_id = value_as_string(row.get("id"))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| url.clone());
            if external_id.is_empty() && url.is_empty() {
                continue;
            }
            let mut content = value_as_string(row.get("content"))
                .filter(|s| !s.trim().is_empty())
                .or_else(|| value_as_string(row.get("text")))
                .unwrap_or_default();
            let extra_imgs = extract_string_list(row.get("images"));
            append_missing_images(&mut content, &extra_imgs);

            let author = value_as_string(row.get("author")).filter(|s| !s.is_empty());
            let title = title_from_text(&content, author.as_deref(), &url);
            let published_at = normalize_timestamp(
                value_as_string(row.get("time"))
                    .or_else(|| value_as_string(row.get("created_at"))),
            );
            let needs_full_text = content.chars().count() < FULL_TEXT_MIN_CHARS;

            items.push(RawFeedItem {
                external_id,
                url,
                title,
                author,
                platform: "weibo".to_string(),
                published_at,
                content,
                is_bookmark: true,
                needs_full_text,
            });
        }
        Ok((items, remote_total))
    }

    async fn fetch_reddit_saved(
        &self,
        cap: usize,
        seen_ids: &[&str],
    ) -> Result<(Vec<RawFeedItem>, Option<usize>), ConnectorError> {
        let call_args = if seen_ids.is_empty() {
            json!({ "limit": cap })
        } else {
            json!({ "limit": cap, "seen_ids": seen_ids })
        };
        let res = match self.webcli.call("reddit", "saved", call_args).await {
            Ok(res) => res,
            Err(WebCliError::EmptyResult { .. }) => return Ok((Vec::new(), Some(0))),
            Err(err) => return Err(err.into()),
        };

        let rows = extract_rows(&res.data);
        let remote_total = extract_remote_total(&res.data, &rows);
        let mut items = Vec::with_capacity(rows.len());
        for row in rows {
            let url = value_as_string(row.get("url")).unwrap_or_default();
            let external_id = value_as_string(row.get("id"))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| url.clone());
            if external_id.is_empty() && url.is_empty() {
                continue;
            }
            let title = value_as_string(row.get("title"))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| url.clone());
            let author = value_as_string(row.get("author")).filter(|s| !s.is_empty());
            let selftext = value_as_string(row.get("selftext")).unwrap_or_default();
            let content = if selftext.trim().is_empty() {
                title.clone()
            } else {
                selftext.clone()
            };
            let published_at = row
                .get("created_utc")
                .and_then(Value::as_f64)
                .and_then(|ts| DateTime::from_timestamp(ts as i64, 0))
                .map(|dt| dt.to_rfc3339());
            let needs_full_text = selftext.chars().count() < FULL_TEXT_MIN_CHARS;

            items.push(RawFeedItem {
                external_id,
                url,
                title,
                author,
                platform: "reddit".to_string(),
                published_at,
                content,
                is_bookmark: true,
                needs_full_text,
            });
        }
        Ok((items, remote_total))
    }

    async fn fetch_zhihu_bookmarks(
        &self,
        cap: usize,
        seen_ids: &HashSet<String>,
        seen_vec: &[&str],
    ) -> Result<
        (
            Vec<RawFeedItem>,
            usize,
            bool,
            usize,
            Option<usize>,
            Vec<String>,
        ),
        ConnectorError,
    > {
        let collections_res = match self
            .webcli
            .call("zhihu", "collections", json!({ "limit": 50 }))
            .await
        {
            Ok(res) => res,
            Err(WebCliError::EmptyResult { .. }) => {
                return Ok((Vec::new(), 0, false, 0, Some(0), Vec::new()));
            }
            Err(err) => return Err(err.into()),
        };

        let collection_rows = extract_rows(&collections_res.data);
        let mut collection_entries: Vec<(String, Option<usize>)> = Vec::new();
        for row in collection_rows {
            let item_count = row
                .get("item_count")
                .or_else(|| row.get("answer_count"))
                .and_then(value_as_usize);
            if let Some(cid) = value_as_string(row.get("collection_id"))
                .or_else(|| value_as_string(row.get("id")))
                .filter(|s| !s.is_empty())
            {
                collection_entries.push((cid, item_count));
            }
        }
        let mut total_item_count = 0usize;
        let mut all_collections_counted = !collection_entries.is_empty();

        let mut collected = Vec::new();
        let mut local_seen = HashSet::new();
        let mut seen_only_ids = Vec::new();
        let mut skipped_unsupported = 0usize;
        let mut any_truncated = false;
        let mut raw_count = 0usize;

        for (cid, known_count) in collection_entries {
            let remaining = cap.saturating_sub(collected.len());
            if remaining == 0 {
                any_truncated = true;
                if let Some(n) = known_count {
                    total_item_count = total_item_count.saturating_add(n);
                } else {
                    all_collections_counted = false;
                }
                // On initial sync when earlier collections hit `cap`, seed the top 5 external IDs
                // of overflow collections so future incremental runs early-stop on them instead of
                // scraping old overflow items as "new" bookmarks.
                if seen_ids.is_empty()
                    && let Ok(peek_res) = self
                        .webcli
                        .call(
                            "zhihu",
                            "collection",
                            json!({
                                "id": cid,
                                "offset": 0,
                                "limit": BOOKMARK_EARLY_STOP_CONSECUTIVE_SEEN,
                            }),
                        )
                        .await
                {
                    for row in extract_rows(&peek_res.data)
                        .into_iter()
                        .take(BOOKMARK_EARLY_STOP_CONSECUTIVE_SEEN)
                    {
                        if let Some(ext_id) = value_as_string(row.get("id"))
                            .filter(|s| !s.is_empty())
                            .or_else(|| value_as_string(row.get("url")).filter(|s| !s.is_empty()))
                        {
                            seen_only_ids.push(ext_id);
                        }
                    }
                }
                continue;
            }
            let call_args = if seen_vec.is_empty() {
                json!({ "id": cid, "offset": 0, "limit": remaining })
            } else {
                json!({ "id": cid, "offset": 0, "limit": remaining, "seen_ids": seen_vec })
            };
            let res = match self.webcli.call("zhihu", "collection", call_args).await {
                Ok(res) => res,
                Err(WebCliError::EmptyResult { .. }) => {
                    if let Some(n) = known_count {
                        total_item_count = total_item_count.saturating_add(n);
                    }
                    continue;
                }
                Err(err) => return Err(err.into()),
            };

            skipped_unsupported += parse_skipped_unsupported(&res.warnings, &res.data);

            let rows = extract_rows(&res.data);
            if let Some(n) = known_count.or_else(|| extract_remote_total(&res.data, &rows)) {
                total_item_count = total_item_count.saturating_add(n);
            } else {
                all_collections_counted = false;
            }

            let mut col_items = Vec::new();
            for row in rows {
                let url = value_as_string(row.get("url")).unwrap_or_default();
                let external_id = value_as_string(row.get("id"))
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| url.clone());
                if external_id.is_empty() && url.is_empty() {
                    continue;
                }
                let title = value_as_string(row.get("title"))
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| url.clone());
                let author = value_as_string(row.get("author")).filter(|s| !s.is_empty());
                let raw_body = value_as_string(row.get("content_html"))
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| {
                        value_as_string(row.get("content")).filter(|s| !s.trim().is_empty())
                    })
                    .or_else(|| value_as_string(row.get("excerpt")))
                    .unwrap_or_default();
                let mut content = zhihu_html_to_markdown(&raw_body);
                let extra_imgs = extract_string_list(row.get("images"));
                append_missing_images(&mut content, &extra_imgs);

                let published_at = normalize_timestamp(value_as_string(row.get("created_at")));
                let needs_full_text = content.chars().count() < FULL_TEXT_MIN_CHARS;

                col_items.push(RawFeedItem {
                    external_id,
                    url,
                    title,
                    author,
                    platform: "zhihu".to_string(),
                    published_at,
                    content,
                    is_bookmark: true,
                    needs_full_text,
                });
            }
            raw_count += col_items.len();
            let (filtered, col_truncated) =
                apply_bookmark_early_stop(col_items, seen_ids, remaining);
            any_truncated |= col_truncated;
            for item in filtered {
                if local_seen.insert(item.external_id.clone()) {
                    collected.push(item);
                    if collected.len() >= cap {
                        break;
                    }
                }
            }
        }

        if collected.len() >= cap && cap == MAX_BOOKMARKS_PER_PLATFORM {
            any_truncated = true;
        }

        let remote_total = all_collections_counted.then_some(total_item_count);

        Ok((
            collected,
            skipped_unsupported,
            any_truncated,
            raw_count,
            remote_total,
            seen_only_ids,
        ))
    }

    async fn hydrate_youtube_text(&self, url: &str) -> Result<String, ConnectorError> {
        let seq = YT_ASR_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let _ = std::fs::create_dir_all(&self.vidcli_temp_dir);
        let tmp_mp3_path =
            self.vidcli_temp_dir
                .join(format!("yt_asr_{}_{}.mp3", std::process::id(), seq));
        let _cleanup_guard = TempFileCleanupGuard::new(tmp_mp3_path.clone());

        let req = AsrRequest {
            audio: AudioRequest {
                output_dir: self.vidcli_temp_dir.clone(),
                output_path: Some(tmp_mp3_path),
                format: AudioFormatSpec::Custom {
                    codec: AudioCodec::Mp3,
                    container: AudioContainer::Mp3,
                    sample_rate: Some(16_000),
                    channels: Some(1),
                    bitrate_kbps: Some(32),
                },
                item_index: None,
                overwrite: true,
                on_progress: None,
                on_event: None,
            },
            subtitles: youtube_subtitle_options(),
            audio_policy: AsrAudioPolicy::SkipIfSubtitlesFound,
        };

        match self.vidcli.fetch_for_asr(url, &req).await {
            Ok(bundle) => {
                if let Some(md) = bundle
                    .subtitles
                    .iter()
                    .find(|t| !t.cues.is_empty())
                    .map(|t| format_subtitle_cues_markdown(&t.cues))
                    .filter(|s| !s.trim().is_empty())
                {
                    return Ok(md);
                }

                if let Some(audio) = bundle.audio {
                    let _audio_guard = TempFileCleanupGuard::new(audio.path.clone());
                    let ext_cfg = self.asr_config().filter(|c| {
                        c.api_key
                            .as_deref()
                            .map(str::trim)
                            .is_some_and(|k| !k.is_empty())
                    });
                    let local_cfg = self.local_asr_config().filter(|c| {
                        !c.base_url.trim().is_empty() && !c.model.trim().is_empty()
                    });
                    let base_cfg = match (ext_cfg, local_cfg.as_ref()) {
                        (Some(ext), _) => ext,
                        (None, Some(local)) => OpenRouterAsrConfig {
                            base_url: local.base_url.clone(),
                            model: local.model.clone(),
                            api_key: None,
                        },
                        (None, None) => {
                            tracing::warn!(
                                url,
                                "YouTube video has no subtitles and neither local nor external ASR is configured"
                            );
                            return Err(ConnectorError::InvalidInput(
                                "该 YouTube 视频无现成字幕，请先在「设置 -> 模型设置」配置本地或外部 ASR 服务"
                                    .to_string(),
                            ));
                        }
                    };
                    let transcriber =
                        OpenRouterTranscriber::new(base_cfg)?.with_local_primary(local_cfg);
                    return transcriber.transcribe(&audio.path).await;
                }

                self.hydrate_youtube_via_webcli(url).await
            }
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    url,
                    "vidcli fetch_for_asr failed; falling back to WebCLI youtube/transcript"
                );
                self.hydrate_youtube_via_webcli(url).await
            }
        }
    }

    async fn hydrate_youtube_via_webcli(&self, url: &str) -> Result<String, ConnectorError> {
        match self
            .webcli
            .call(
                "youtube",
                "transcript",
                json!({ "url": url, "mode": "grouped" }),
            )
            .await
        {
            Ok(res) => {
                let transcript = extract_youtube_transcript_text(&res.data);
                if !transcript.trim().is_empty() {
                    return Ok(transcript);
                }
                Err(ConnectorError::Other(
                    "未能获取该 YouTube 视频的字幕或音频转写内容".to_string(),
                ))
            }
            Err(WebCliError::EmptyResult { .. }) => Err(ConnectorError::Other(
                "未能获取该 YouTube 视频的字幕或音频转写内容".to_string(),
            )),
            Err(err) => Err(err.into()),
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

fn extract_twitter_status_id(url: &str) -> Option<String> {
    let parsed = Url::parse(url).ok()?;
    let segs: Vec<&str> = parsed.path_segments()?.collect();
    for window in segs.windows(2) {
        if window[0] == "status" && window[1].chars().all(|c| c.is_ascii_digit()) && !window[1].is_empty() {
            return Some(window[1].to_string());
        }
    }
    None
}

fn tweet_looks_like_x_article(tweet: &Map<String, Value>) -> bool {
    if tweet
        .get("has_article")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return true;
    }
    if tweet.get("article_preview").is_some_and(Value::is_object) {
        return true;
    }
    if let Some(card_url) = tweet
        .get("card")
        .and_then(Value::as_object)
        .and_then(|c| c.get("url"))
        .and_then(Value::as_str)
        && card_url.contains("/i/article/")
    {
        return true;
    }
    if let Some(text) = tweet.get("text").and_then(Value::as_str) {
        let trimmed = text.trim();
        if trimmed.contains("/i/article/") {
            return true;
        }
        // Tweets wrapping an X Article often have only a bare `https://t.co/...` URL in legacy full_text
        if trimmed.starts_with("https://t.co/")
            && !trimmed.contains(char::is_whitespace)
            && !tweet
                .get("has_media")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            && tweet.get("quoted_tweet").is_none_or(Value::is_null)
        {
            return true;
        }
    }
    false
}

fn extract_twitter_article_markdown(data: &Value) -> Option<String> {
    let obj = data
        .as_object()
        .or_else(|| data.as_array().and_then(|arr| arr.first()).and_then(Value::as_object))?;
    let content = value_as_string(obj.get("content"))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())?;
    let title = value_as_string(obj.get("title"))
        .map(|s| s.trim().to_string())
        .filter(|t| !t.is_empty() && t != "(Untitled)" && t != "(Note Tweet)");
    if let Some(t) = title
        && !content.starts_with('#')
    {
        Some(format!("# {t}\n\n{content}"))
    } else {
        Some(content)
    }
}

fn select_same_author_thread<'a>(
    rows: &[&'a Map<String, Value>],
    focal_idx: usize,
) -> Vec<&'a Map<String, Value>> {
    let focal = rows[focal_idx];
    let focal_author = value_as_string(focal.get("author"))
        .unwrap_or_default()
        .to_ascii_lowercase();
    if focal_author.is_empty() {
        return vec![focal];
    }

    // Walk backward to include earlier self-thread ancestors if present in the conversation
    let mut ancestors: Vec<&'a Map<String, Value>> = Vec::new();
    let mut cursor = focal;
    let mut visited_ids: HashSet<String> = HashSet::new();
    if let Some(id) = value_as_string(focal.get("id")) {
        visited_ids.insert(id);
    }
    while let Some(parent_id) = value_as_string(cursor.get("in_reply_to")) {
        let Some(parent) = rows.iter().copied().find(|r| {
            value_as_string(r.get("id")).as_deref() == Some(parent_id.as_str())
                && value_as_string(r.get("author"))
                    .unwrap_or_default()
                    .eq_ignore_ascii_case(&focal_author)
        }) else {
            break;
        };
        if !visited_ids.insert(parent_id) {
            break;
        }
        ancestors.push(parent);
        cursor = parent;
    }
    ancestors.reverse();

    let mut chain = ancestors;
    chain.push(focal);

    let mut chain_ids: HashSet<String> = chain
        .iter()
        .filter_map(|r| value_as_string(r.get("id")))
        .collect();

    // Walk forward through subsequent tweets in the thread for self-replies by the same author
    for &row in &rows[focal_idx + 1..] {
        let author = value_as_string(row.get("author")).unwrap_or_default();
        if !author.eq_ignore_ascii_case(&focal_author) {
            continue;
        }
        let row_id = value_as_string(row.get("id"));
        if row_id.as_ref().is_some_and(|id| chain_ids.contains(id)) {
            continue;
        }
        let reply_to = value_as_string(row.get("in_reply_to"));
        let continues_chain = match reply_to.as_deref() {
            Some(parent) => chain_ids.contains(parent),
            None => true,
        };
        if continues_chain {
            chain.push(row);
            if let Some(id) = row_id {
                chain_ids.insert(id);
            }
        }
    }

    chain
}

fn value_as_usize(val: &Value) -> Option<usize> {
    if let Some(u) = val.as_u64() {
        return usize::try_from(u).ok();
    }
    if let Some(i) = val.as_i64()
        && i >= 0
    {
        return usize::try_from(i).ok();
    }
    val.as_str()?.trim().parse::<usize>().ok()
}

fn extract_remote_total(data: &Value, rows: &[&Map<String, Value>]) -> Option<usize> {
    rows.iter()
        .find_map(|row| row.get("remote_total").and_then(value_as_usize))
        .or_else(|| data.get("remote_total").and_then(value_as_usize))
}

fn combine_dual_streams(
    first_label: &str,
    first: Result<(Vec<RawFeedItem>, Option<usize>), ConnectorError>,
    second_label: &str,
    second: Result<(Vec<RawFeedItem>, Option<usize>), ConnectorError>,
) -> Result<(Vec<Vec<RawFeedItem>>, Option<usize>), ConnectorError> {
    match (first, second) {
        (Ok((a, ta)), Ok((b, tb))) => {
            let total = match (ta, tb) {
                (Some(x), Some(y)) => Some(x.saturating_add(y)),
                (Some(x), None) => Some(x.saturating_add(b.len())),
                (None, Some(y)) => Some(a.len().saturating_add(y)),
                (None, None) => None,
            };
            Ok((vec![a, b], total))
        }
        (Ok((a, ta)), Err(err)) => {
            tracing::warn!(error = %err, "{second_label} failed; keeping {first_label} items");
            Ok((vec![a], ta))
        }
        (Err(err), Ok((b, tb))) => {
            tracing::warn!(error = %err, "{first_label} failed; keeping {second_label} items");
            Ok((vec![b], tb))
        }
        (Err(err_a), Err(_err_b)) => Err(err_a),
    }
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

pub fn is_youtube_url(raw_url: &str) -> bool {
    Url::parse(raw_url.trim())
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()))
        .is_some_and(|h| {
            h == "youtube.com"
                || h.ends_with(".youtube.com")
                || h == "youtu.be"
                || h.ends_with(".youtu.be")
        })
}

fn map_search_item(platform: &str, item: SearchItem) -> RawFeedItem {
    let url = item.url.unwrap_or_else(|| item.locator.clone());
    let external_id = item.id.unwrap_or_else(|| url.clone());

    let content = match platform {
        "twitter" => item
            .raw
            .as_object()
            .map(format_twitter_tweet_markdown)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| item.snippet.unwrap_or_default()),
        "weibo" => {
            let mut body = item
                .raw
                .as_object()
                .and_then(|obj| value_as_string(obj.get("content")))
                .filter(|s| !s.trim().is_empty())
                .or(item.snippet)
                .unwrap_or_default();
            append_missing_images(&mut body, &item.media);
            body
        }
        "zhihu" => {
            let raw_body = item
                .raw
                .as_object()
                .and_then(|obj| value_as_string(obj.get("content")))
                .filter(|s| !s.trim().is_empty())
                .or(item.snippet)
                .unwrap_or_default();
            let mut body = zhihu_html_to_markdown(&raw_body);
            let mut imgs = item
                .raw
                .as_object()
                .map(|obj| extract_string_list(obj.get("images")))
                .unwrap_or_default();
            if let Some(thumb) = item
                .raw
                .as_object()
                .and_then(|obj| value_as_string(obj.get("thumbnail")))
                .filter(|s| !s.trim().is_empty())
                && !imgs.contains(&thumb)
            {
                imgs.push(thumb);
            }
            for m in &item.media {
                if !imgs.contains(m) {
                    imgs.push(m.clone());
                }
            }
            append_missing_images(&mut body, &imgs);
            body
        }
        _ => item.snippet.unwrap_or_default(),
    };

    let author = if platform == "zhihu" {
        item.author
            .map(|a| strip_inline_html_tags(&a))
            .filter(|a| !a.is_empty())
    } else {
        item.author
    };
    let raw_obj = item.raw.as_object();
    let mut twitter_was_url_title = false;
    let title = if platform == "twitter" {
        let mut t = raw_obj
            .and_then(extract_twitter_explicit_article_title)
            .unwrap_or_else(|| title_from_text(&content, author.as_deref(), &url));
        if is_bare_url_title(&t) {
            twitter_was_url_title = true;
            if let Some(card_title) = raw_obj.and_then(extract_twitter_card_title) {
                t = card_title;
            }
        }
        t
    } else {
        item.title
            .map(|t| {
                if platform == "zhihu" {
                    strip_inline_html_tags(&t)
                } else {
                    t
                }
            })
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| title_from_text(&content, author.as_deref(), &url))
    };
    let twitter_unhydrated_article = platform == "twitter"
        && raw_obj
            .and_then(|o| o.get("has_article"))
            .and_then(Value::as_bool)
            .unwrap_or(false)
        && !raw_obj
            .and_then(|o| o.get("article_markdown"))
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty());
    let needs_full_text = platform == "youtube"
        || twitter_was_url_title
        || twitter_unhydrated_article
        || content.chars().count() < FULL_TEXT_MIN_CHARS;
    let published_at = normalize_timestamp(item.published_at);

    RawFeedItem {
        external_id,
        url,
        title,
        author,
        platform: platform.to_string(),
        published_at,
        content,
        is_bookmark: false,
        needs_full_text,
    }
}

fn strip_inline_html_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_tag = false;
    for ch in input.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => {
                if in_tag {
                    in_tag = false;
                }
            }
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    crate::media::decode_html_entities(&out).trim().to_owned()
}

fn extract_twitter_explicit_article_title(row: &Map<String, Value>) -> Option<String> {
    row.get("article_title")
        .and_then(Value::as_str)
        .or_else(|| {
            row.get("article_preview")
                .and_then(Value::as_object)
                .and_then(|a| a.get("title"))
                .and_then(Value::as_str)
        })
        .map(str::trim)
        .filter(|t| {
            !t.is_empty() && *t != "(Untitled)" && *t != "(Note Tweet)" && !is_bare_url_title(t)
        })
        .map(str::to_string)
}

fn extract_twitter_card_title(row: &Map<String, Value>) -> Option<String> {
    row.get("card")
        .and_then(Value::as_object)
        .and_then(|c| c.get("title"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|t| !t.is_empty() && !is_bare_url_title(t))
        .map(str::to_string)
}

/// Returns `true` when `title` is solely a single `http://` or `https://` URL with no whitespace.
pub fn is_bare_url_title(title: &str) -> bool {
    let trimmed = title.trim();
    (trimmed.starts_with("https://") || trimmed.starts_with("http://"))
        && !trimmed.chars().any(char::is_whitespace)
}

fn is_tco_url(raw_url: &str) -> bool {
    Url::parse(raw_url.trim())
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()))
        .is_some_and(|h| h == "t.co" || h.ends_with(".t.co"))
}

/// Identifies a Twitter/X item (either `platform == "twitter"` or an RSS entry wrapping an X status
/// or `t.co` link) whose current title is just a bare URL (such as `https://t.co/...`).
pub fn is_url_titled_twitter_item(platform: &str, url: &str, title: &str) -> bool {
    if !is_bare_url_title(title) {
        return false;
    }
    platform.trim().eq_ignore_ascii_case("twitter")
        || platform.trim().eq_ignore_ascii_case("x")
        || infer_platform_from_url(url) == Some("twitter")
        || is_tco_url(title)
}

fn is_xgo_or_twitter_boilerplate_line(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    if lower.contains("powered by xgo.ing") || lower == "xgo.ing" {
        return true;
    }
    // Pure engagement counter lines such as `💬18🔄7❤️33👀9147📊25`
    let has_cjk_or_alpha = line
        .chars()
        .any(|c| c.is_ascii_alphabetic() || ('\u{4e00}'..='\u{9fff}').contains(&c));
    !has_cjk_or_alpha && (line.contains('💬') || line.contains('🔄') || line.contains('❤'))
}

/// Extracts the first meaningful non-URL heading or text line from `markdown` to serve as an item's
/// human-readable title.
pub fn derive_non_url_title_from_markdown(markdown: &str) -> Option<String> {
    for raw_line in markdown.lines() {
        let cleaned = strip_markdown_inline_for_title(raw_line);
        if cleaned.is_empty()
            || is_bare_url_title(&cleaned)
            || cleaned.starts_with("x.com/i/article/")
            || cleaned.starts_with("twitter.com/i/article/")
            || is_xgo_or_twitter_boilerplate_line(&cleaned)
        {
            continue;
        }
        let char_count = cleaned.chars().count();
        let mut clipped: String = cleaned.chars().take(100).collect();
        if char_count > 100 {
            clipped.push_str("...");
        }
        return Some(clipped);
    }
    None
}

fn extract_first_candidate_link_from_markdown(markdown: &str) -> Option<String> {
    static RE_MD_LINK: OnceLock<regex::Regex> = OnceLock::new();
    let re = RE_MD_LINK
        .get_or_init(|| regex::Regex::new(r"\[[^\]]*\]\((https?://[^)\s]+)\)").unwrap());
    for cap in re.captures_iter(markdown) {
        let Some(m) = cap.get(1) else {
            continue;
        };
        let candidate = m.as_str().trim();
        let Ok(parsed) = Url::parse(candidate) else {
            continue;
        };
        let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
        if host == "xgo.ing"
            || host.ends_with(".xgo.ing")
            || host.ends_with("twimg.com")
        {
            continue;
        }
        return Some(candidate.to_string());
    }

    static RE_RAW_URL: OnceLock<regex::Regex> = OnceLock::new();
    let re_raw =
        RE_RAW_URL.get_or_init(|| regex::Regex::new(r"https?://[^\s<>)\]]+").unwrap());
    for m in re_raw.find_iter(markdown) {
        let candidate = m.as_str().trim_end_matches(['.', ',', ';']);
        let Ok(parsed) = Url::parse(candidate) else {
            continue;
        };
        let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
        if host == "xgo.ing"
            || host.ends_with(".xgo.ing")
            || host.ends_with("twimg.com")
        {
            continue;
        }
        return Some(candidate.to_string());
    }
    None
}

fn extract_html_page_title(html: &str) -> Option<String> {
    static RE_META_TITLE: OnceLock<regex::Regex> = OnceLock::new();
    static RE_TAG_TITLE: OnceLock<regex::Regex> = OnceLock::new();

    let re_meta = RE_META_TITLE.get_or_init(|| {
        regex::Regex::new(
            r#"(?is)<meta\b[^>]*?(?:property|name)\s*=\s*["'](?:og:title|twitter:title)["'][^>]*?content\s*=\s*["']([^"']+)["']|<meta\b[^>]*?content\s*=\s*["']([^"']+)["'][^>]*?(?:property|name)\s*=\s*["'](?:og:title|twitter:title)["']"#,
        )
        .unwrap()
    });
    if let Some(cap) = re_meta.captures(html)
        && let Some(raw) = cap.get(1).or_else(|| cap.get(2))
    {
        let decoded = strip_html(raw.as_str());
        if !decoded.is_empty() && !is_bare_url_title(&decoded) {
            return Some(decoded);
        }
    }

    let re_title =
        RE_TAG_TITLE.get_or_init(|| regex::Regex::new(r"(?is)<title\b[^>]*>(.*?)</title>").unwrap());
    if let Some(cap) = re_title.captures(html)
        && let Some(raw) = cap.get(1)
    {
        let decoded = strip_html(raw.as_str());
        if !decoded.is_empty() && !is_bare_url_title(&decoded) {
            return Some(decoded);
        }
    }
    None
}

fn extract_tco_html_redirect(html: &str) -> Option<String> {
    static RE_TCO_REFRESH: OnceLock<regex::Regex> = OnceLock::new();
    let re = RE_TCO_REFRESH.get_or_init(|| {
        regex::Regex::new(r#"(?is)URL=(https?://[^"'\s>]+)|<title>\s*(https?://[^<\s]+)\s*</title>"#)
            .unwrap()
    });
    let cap = re.captures(html)?;
    let target = cap.get(1).or_else(|| cap.get(2))?.as_str();
    let decoded = crate::media::decode_html_entities(target).trim().to_string();
    (!decoded.is_empty() && !is_tco_url(&decoded)).then_some(decoded)
}

impl SocialConnector {
    async fn resolve_tco_redirect_url(&self, raw_url: &str) -> Option<String> {
        let trimmed = raw_url.trim();
        if !is_tco_url(trimmed) {
            return Some(trimmed.to_string());
        }
        let resp = self.http.get(trimmed).send().await.ok()?;
        let final_url = resp.url().to_string();
        if !is_tco_url(&final_url) {
            return Some(final_url);
        }
        let bytes = resp.bytes().await.ok()?;
        let head = String::from_utf8_lossy(&bytes[..bytes.len().min(8192)]);
        extract_tco_html_redirect(&head)
    }

    async fn fetch_external_webpage_title_and_markdown(
        &self,
        target_url: &str,
        browser_ready: bool,
    ) -> Option<(Option<String>, String)> {
        const MAX_HTML_BYTES: usize = 2 * 1024 * 1024;
        if let Ok(mut resp) = self.http.get(target_url).send().await
            && resp.status().is_success()
        {
            let is_html = resp
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .is_none_or(|ct| {
                    let lower = ct.to_ascii_lowercase();
                    lower.contains("text/html")
                        || lower.contains("application/xhtml")
                        || lower.contains("text/plain")
                        || lower.contains("text/markdown")
                });
            if is_html {
                let mut buf = Vec::new();
                while let Ok(Some(chunk)) = resp.chunk().await {
                    let take = chunk.len().min(MAX_HTML_BYTES.saturating_sub(buf.len()));
                    buf.extend_from_slice(&chunk[..take]);
                    if buf.len() >= MAX_HTML_BYTES {
                        break;
                    }
                }
                if !buf.is_empty() {
                    let html = String::from_utf8_lossy(&buf);
                    let page_title = extract_html_page_title(&html);
                    let md = crate::media::rss_html_to_markdown(&html, Some(target_url), false);
                    if md.chars().count() >= 80 || (!browser_ready && !md.trim().is_empty()) {
                        return Some((page_title, md));
                    }
                }
            }
        }

        if browser_ready
            && let Ok(detail) = self
                .webcli
                .read(ReadTarget::Url {
                    url: target_url.to_string(),
                    profile: None,
                })
                .await
        {
            let body = if !detail.markdown.trim().is_empty() {
                detail.markdown
            } else {
                crate::media::format_paragraphs_with_hard_breaks(&detail.plain_text)
            };
            if !body.trim().is_empty() {
                let title = detail
                    .title
                    .as_deref()
                    .map(str::trim)
                    .filter(|t| !t.is_empty() && !is_bare_url_title(t))
                    .map(str::to_string)
                    .or_else(|| derive_non_url_title_from_markdown(&body));
                return Some((title, body));
            }
        }

        None
    }

    async fn resolve_linked_target_url(
        &self,
        target_url: &str,
        fallback_card_title: Option<&str>,
        browser_ready: bool,
    ) -> Option<(Option<String>, String)> {
        let resolved_url = if is_tco_url(target_url) {
            self.resolve_tco_redirect_url(target_url).await?
        } else {
            target_url.trim().to_string()
        };
        if resolved_url.is_empty() || is_tco_url(&resolved_url) {
            return None;
        }

        // X Article (`/i/article/<id>`)
        if resolved_url.contains("/i/article/") {
            if !browser_ready {
                return None;
            }
            let art_res = self
                .webcli
                .call("twitter", "article", json!({ "tweet-id": resolved_url }))
                .await
                .ok()?;
            let obj = art_res
                .data
                .as_array()
                .and_then(|a| a.first())
                .and_then(Value::as_object)
                .or_else(|| art_res.data.as_object())?;
            let raw_title = value_as_string(obj.get("title"))
                .map(|s| s.trim().to_string())
                .filter(|t| !t.is_empty() && t != "(Untitled)" && !is_bare_url_title(t));
            let md = extract_twitter_article_markdown(&art_res.data)?;
            let localized = self.localize_markdown(&md, &[], "twitter").await;
            let final_title = raw_title
                .or_else(|| derive_non_url_title_from_markdown(&localized))
                .or_else(|| fallback_card_title.map(str::to_string));
            return Some((final_title, localized));
        }

        // arXiv paper
        if crate::arxiv::is_arxiv_url(&resolved_url) {
            let md = crate::arxiv::fetch_arxiv_html_markdown_with_mode(&self.http, &resolved_url, true)
                .await
                .ok()??;
            if md.trim().is_empty() {
                return None;
            }
            let mut title = derive_non_url_title_from_markdown(&md);
            if title.is_none()
                && let Some((page_title, _)) = self
                    .fetch_external_webpage_title_and_markdown(&resolved_url, false)
                    .await
            {
                title = page_title;
            }
            return Some((
                title.or_else(|| fallback_card_title.map(str::to_string)),
                md,
            ));
        }

        // YouTube video
        if is_youtube_url(&resolved_url) {
            let page_meta = self
                .fetch_external_webpage_title_and_markdown(&resolved_url, false)
                .await;
            let yt_title = page_meta
                .and_then(|(t, _)| t)
                .map(|t| t.trim_end_matches(" - YouTube").trim().to_string())
                .filter(|t| !t.is_empty() && !is_bare_url_title(t))
                .or_else(|| fallback_card_title.map(str::to_string));
            if let Ok(transcript) = self.hydrate_youtube_text(&resolved_url).await
                && !transcript.trim().is_empty()
            {
                let body = if let Some(ref t) = yt_title
                    && !transcript.starts_with('#')
                {
                    format!("# {t}\n\n{transcript}")
                } else {
                    transcript
                };
                return Some((yt_title, body));
            }
            return yt_title.map(|t| (Some(t.clone()), t));
        }

        // Linked Twitter/X status URL
        if infer_platform_from_url(&resolved_url) == Some("twitter") {
            if !browser_ready {
                return None;
            }
            let hydrated = self.hydrate_full_text(&resolved_url, "twitter").await.ok()?;
            if hydrated.trim().is_empty() {
                return None;
            }
            let title = derive_non_url_title_from_markdown(&hydrated)
                .or_else(|| fallback_card_title.map(str::to_string));
            return Some((title, hydrated));
        }

        // External web page / article
        let (page_title, mut md) = self
            .fetch_external_webpage_title_and_markdown(&resolved_url, browser_ready)
            .await?;
        let final_title = page_title
            .filter(|t| !is_bare_url_title(t))
            .or_else(|| fallback_card_title.map(str::to_string))
            .or_else(|| derive_non_url_title_from_markdown(&md));
        if let Some(ref t) = final_title
            && !md.starts_with('#')
        {
            md = format!("# {t}\n\n{md}");
        }
        Some((final_title, md))
    }

    /// Resolves Twitter/X items whose titles are bare URLs (e.g. `https://t.co/...` from RSS
    /// `xgo.ing` feeds, Twitter search, or bookmarks) by fetching the X Article (`TweetResultByRestId`
    /// in batch on a single session) or the linked external webpage, replacing both `title` and
    /// `content` in-place. Returns the number of items enriched.
    pub async fn enrich_url_titled_twitter_items(
        &self,
        items: &mut [RawFeedItem],
        browser_ready: bool,
    ) -> usize {
        const TWITTER_ARTICLE_BATCH_SIZE: usize = 20;

        let target_indices: Vec<usize> = items
            .iter()
            .enumerate()
            .filter_map(|(idx, item)| {
                is_url_titled_twitter_item(&item.platform, &item.url, &item.title).then_some(idx)
            })
            .collect();
        if target_indices.is_empty() {
            return 0;
        }

        let mut enriched_count = 0usize;
        let mut fallback_links: std::collections::HashMap<usize, (Option<String>, Option<String>)> =
            std::collections::HashMap::new();
        let mut resolved_indices: HashSet<usize> = HashSet::new();

        if browser_ready {
            let mut status_pairs: Vec<(usize, String)> = Vec::new();
            for &idx in &target_indices {
                let item = &items[idx];
                if let Some(tid) = extract_twitter_status_id(&item.url).or_else(|| {
                    let ext = item.external_id.trim();
                    (!ext.is_empty() && ext.chars().all(|c| c.is_ascii_digit()))
                        .then(|| ext.to_string())
                }) {
                    status_pairs.push((idx, tid));
                }
            }

            for chunk in status_pairs.chunks(TWITTER_ARTICLE_BATCH_SIZE) {
                let ids: Vec<String> = chunk.iter().map(|(_, tid)| tid.clone()).collect();
                let Some(first_id) = ids.first().cloned() else {
                    continue;
                };
                let Ok(res) = self
                    .webcli
                    .call(
                        "twitter",
                        "article",
                        json!({
                            "tweet-id": first_id,
                            "tweet_ids": ids,
                        }),
                    )
                    .await
                else {
                    continue;
                };

                let mut by_tweet_id: std::collections::HashMap<String, &Map<String, Value>> =
                    std::collections::HashMap::new();
                for row in extract_rows(&res.data) {
                    if let Some(tid) = value_as_string(row.get("tweet_id"))
                        .or_else(|| {
                            value_as_string(row.get("url"))
                                .and_then(|u| extract_twitter_status_id(&u))
                        })
                        .filter(|s| !s.is_empty())
                    {
                        by_tweet_id.insert(tid, row);
                    }
                }

                for &(idx, ref tid) in chunk {
                    let Some(row) = by_tweet_id.get(tid).copied() else {
                        continue;
                    };
                    let has_article = row
                        .get("has_article")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let raw_title = value_as_string(row.get("title"))
                        .map(|s| s.trim().to_string())
                        .filter(|t| {
                            !t.is_empty()
                                && t != "(Untitled)"
                                && t != "(Note Tweet)"
                                && !is_bare_url_title(t)
                        });
                    let raw_content = value_as_string(row.get("content"))
                        .map(|s| s.trim().to_string())
                        .unwrap_or_default();

                    if has_article && !raw_content.is_empty() {
                        let mut body = raw_content;
                        if let Some(ref t) = raw_title
                            && !body.starts_with('#')
                        {
                            body = format!("# {t}\n\n{body}");
                        }
                        let localized = self.localize_markdown(&body, &[], "twitter").await;
                        let final_title = raw_title
                            .or_else(|| derive_non_url_title_from_markdown(&localized));
                        if let Some(t) = final_title {
                            items[idx].title = t;
                        }
                        items[idx].content = localized;
                        items[idx].needs_full_text = false;
                        resolved_indices.insert(idx);
                        enriched_count += 1;
                        continue;
                    }

                    // Extract expanded external URL or card link for non-X-Article link tweets
                    let expanded_from_entities = row
                        .get("expanded_urls")
                        .and_then(Value::as_array)
                        .and_then(|arr| {
                            arr.iter().find_map(|u| {
                                u.get("expanded_url")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty() && !is_tco_url(s))
                                    .map(str::to_string)
                            })
                        });
                    let card_url = row
                        .get("card")
                        .and_then(Value::as_object)
                        .and_then(|c| c.get("url"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    let card_title = extract_twitter_card_title(row).or(raw_title);

                    // If it was a long Note Tweet with no external URL, use the Note Tweet directly
                    if expanded_from_entities.is_none()
                        && card_url.is_none()
                        && !raw_content.is_empty()
                        && !is_bare_url_title(&raw_content)
                    {
                        if let Some(t) = card_title
                            .clone()
                            .or_else(|| derive_non_url_title_from_markdown(&raw_content))
                        {
                            items[idx].title = t;
                            items[idx].content =
                                self.localize_markdown(&raw_content, &[], "twitter").await;
                            items[idx].needs_full_text = false;
                            resolved_indices.insert(idx);
                            enriched_count += 1;
                            continue;
                        }
                    }

                    fallback_links.insert(
                        idx,
                        (expanded_from_entities.or(card_url), card_title),
                    );
                }
            }
        }

        for idx in target_indices {
            if resolved_indices.contains(&idx) {
                continue;
            }
            let (hint_url, hint_card_title) = fallback_links
                .remove(&idx)
                .unwrap_or((None, None));
            let candidate_link = hint_url
                .or_else(|| extract_first_candidate_link_from_markdown(&items[idx].content))
                .unwrap_or_else(|| items[idx].title.trim().to_string());
            if candidate_link.is_empty() {
                continue;
            }
            if let Some((resolved_title, resolved_md)) = self
                .resolve_linked_target_url(
                    &candidate_link,
                    hint_card_title.as_deref(),
                    browser_ready,
                )
                .await
            {
                let mut changed = false;
                if let Some(t) = resolved_title.filter(|t| !t.trim().is_empty() && !is_bare_url_title(t)) {
                    items[idx].title = t;
                    changed = true;
                }
                if !resolved_md.trim().is_empty() && !is_bare_url_title(&resolved_md) {
                    items[idx].content = resolved_md;
                    items[idx].needs_full_text = false;
                    changed = true;
                }
                if changed {
                    enriched_count += 1;
                }
            } else if let Some(card_t) = hint_card_title.filter(|t| !is_bare_url_title(t)) {
                items[idx].title = card_t;
                enriched_count += 1;
            }
        }

        enriched_count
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

fn strip_markdown_inline_for_title(line: &str) -> String {
    let trimmed = line.trim();
    if trimmed.starts_with("![") && trimmed.ends_with(')') {
        return String::new();
    }
    if trimmed == "---" || trimmed == "***" {
        return String::new();
    }
    let cleaned = trimmed
        .trim_start_matches(['>', '#', ' '])
        .replace("**", "")
        .replace("__", "");
    // Unwrap simple [label](url) -> label for cleaner titles
    let mut out = String::with_capacity(cleaned.len());
    let mut rest = cleaned.as_str();
    while let Some(open) = rest.find('[') {
        out.push_str(&rest[..open]);
        let after_open = &rest[open + 1..];
        if let Some(close) = after_open.find("](") {
            let label = &after_open[..close];
            let after_mid = &after_open[close + 2..];
            if let Some(end_paren) = after_mid.find(')') {
                out.push_str(label);
                rest = &after_mid[end_paren + 1..];
                continue;
            }
        }
        out.push('[');
        rest = after_open;
    }
    out.push_str(rest);
    out.trim().to_string()
}

fn title_from_text(text: &str, author: Option<&str>, fallback_url: &str) -> String {
    let first_line = text
        .lines()
        .map(strip_markdown_inline_for_title)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    if !first_line.is_empty() {
        let mut clipped: String = first_line.chars().take(80).collect();
        if first_line.chars().count() > 80 {
            clipped.push_str("...");
        }
        return clipped;
    }
    if let Some(author) = author.filter(|a| !a.trim().is_empty()) {
        return format!("{author} post");
    }
    fallback_url.to_string()
}

pub(crate) fn parse_skipped_unsupported(warnings: &[String], data: &Value) -> usize {
    let mut total = 0usize;

    for w in warnings {
        if let Some(idx) = w.find("skipped_unsupported=") {
            let rest = &w[idx + "skipped_unsupported=".len()..];
            let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(n) = digits.parse::<usize>() {
                total += n;
            }
        }
    }

    if total == 0
        && let Some(n) = data.get("skipped_unsupported").and_then(Value::as_u64)
    {
        total += n as usize;
    }

    total
}

fn extract_youtube_transcript_text(data: &Value) -> String {
    let rows = extract_rows(data);
    let mut lines = Vec::new();
    for row in rows {
        if let Some(chapter) = value_as_string(row.get("chapter")).filter(|s| !s.trim().is_empty())
        {
            lines.push(format!("## {chapter}"));
        }
        if let Some(text) = value_as_string(row.get("text")).filter(|s| !s.trim().is_empty()) {
            lines.push(text);
        }
    }
    lines.join("\n")
}
