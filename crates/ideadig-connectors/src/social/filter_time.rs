//! Timestamp parsing, recency filtering, and active-search deduplication keys.

use std::collections::HashSet;
use std::sync::OnceLock;

use chrono::{DateTime, Datelike, NaiveDate, NaiveDateTime, TimeZone, Utc};
use url::Url;

use super::hydrate::extract_twitter_status_id;
use super::normalize_platform;
use crate::RawFeedItem;

pub const ACTIVE_SEARCH_MAX_AGE_DAYS: i64 = 30;
pub const ACTIVE_SEARCH_SUBSEQUENT_MAX_AGE_DAYS: i64 = 3;

pub(super) fn iso_sort_key(ts: Option<&str>) -> &str {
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

pub(super) fn retain_recent_unseen_search_items(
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
