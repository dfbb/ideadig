//! Social media MD5 image localization and rich-text/HTML-to-Markdown conversion.

use crate::error::ConnectorError;
use md5::{Digest, Md5};
use regex::{Captures, Regex};
use reqwest::header::{ACCEPT, CONTENT_LENGTH, CONTENT_TYPE, REFERER};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock};
use std::time::Duration;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use url::Url;

pub const MEDIA_DOWNLOAD_TIMEOUT_SECS: u64 = 20;
pub const MAX_IMAGE_BYTES: usize = 25 * 1024 * 1024;
pub const MAX_IMAGE_CONCURRENCY: usize = 6;

const BROWSER_USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/134.0.0.0 Safari/537.36";

static TMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(1);

#[derive(Clone)]
pub struct MediaLocalizer {
    http: reqwest::Client,
    cache: Arc<RwLock<HashMap<String, String>>>,
}

impl MediaLocalizer {
    pub fn new() -> Result<Self, ConnectorError> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(MEDIA_DOWNLOAD_TIMEOUT_SECS))
            .user_agent(BROWSER_USER_AGENT)
            .build()?;
        Ok(Self {
            http,
            cache: Arc::new(RwLock::new(HashMap::new())),
        })
    }

    pub fn fallback_default() -> Self {
        Self::new().unwrap_or_else(|_| Self {
            http: reqwest::Client::new(),
            cache: Arc::new(RwLock::new(HashMap::new())),
        })
    }

    /// Downloads `url` (with anti-hotlink `Referer` & browser UA), computes lowercase
    /// 32-char hex MD5 of the image bytes, writes atomically to `<media_dir>/<md5>.<ext>`,
    /// and returns `Some("media/<md5>.<ext>")`. Returns `None` on skip or download error.
    pub async fn localize_image(
        &self,
        url: &str,
        platform: &str,
        media_dir: &Path,
    ) -> Option<String> {
        let trimmed = url.trim();
        if should_skip_image_url(trimmed) {
            return None;
        }

        // Check in-memory cache and re-verify the file still exists in the active `media_dir`
        // so switching `media_dir` at runtime works cleanly.
        if let Some(cached) = self.cached_if_present(trimmed, media_dir) {
            return Some(cached);
        }

        let (bytes, content_type) = self.download_image_bytes(trimmed, platform).await?;
        let hash = md5_hex(&bytes);
        let ext = detect_image_extension(&bytes, content_type.as_deref(), trimmed);
        let filename = format!("{hash}.{ext}");
        let dest_path = media_dir.join(&filename);

        if !dest_path.is_file()
            && let Err(err) = write_file_atomic(media_dir, &dest_path, &bytes)
        {
            tracing::warn!(error = %err, url = trimmed, "failed to persist localized image");
            return None;
        }

        let rel_path = format!("media/{filename}");
        if let Ok(mut guard) = self.cache.write() {
            guard.insert(trimmed.to_string(), rel_path.clone());
        }
        Some(rel_path)
    }

    /// Rewrites all remote image URLs in `markdown` to `media/<md5>.<ext>` when `media_dir`
    /// is configured, and appends any structured `extra_images` `(alt, url)` not already inline.
    /// Failed downloads gracefully retain their original remote URL.
    pub async fn localize_markdown_images(
        &self,
        markdown: &str,
        extra_images: &[(String, String)],
        platform: &str,
        media_dir: Option<&Path>,
    ) -> String {
        let mut content = markdown.to_string();

        // Append any structured attachment images not already inline in the Markdown.
        let mut appended = Vec::new();
        for (alt, raw_url) in extra_images {
            let url = raw_url.trim();
            if should_skip_image_url(url) {
                continue;
            }
            if content.contains(url) {
                continue;
            }
            let safe_alt = alt.replace(']', "");
            appended.push(format!("![{safe_alt}]({url})"));
        }
        if !appended.is_empty() {
            if !content.trim().is_empty() {
                content.push_str("\n\n");
            }
            content.push_str(&appended.join("\n\n"));
        }

        let Some(dir) = media_dir else {
            return content;
        };

        let remote_urls = extract_markdown_remote_image_urls(&content);
        if remote_urls.is_empty() {
            return content;
        }

        let localized_map = self
            .download_many_bounded(&remote_urls, platform, dir)
            .await;
        if localized_map.is_empty() {
            return content;
        }

        rewrite_markdown_image_urls(&content, &localized_map)
    }

    fn cached_if_present(&self, url: &str, media_dir: &Path) -> Option<String> {
        let cached = self.cache.read().ok()?.get(url).cloned()?;
        let filename = cached.strip_prefix("media/")?;
        if media_dir.join(filename).is_file() {
            Some(cached)
        } else {
            None
        }
    }

    async fn download_many_bounded(
        &self,
        urls: &[String],
        platform: &str,
        media_dir: &Path,
    ) -> HashMap<String, String> {
        let semaphore = Arc::new(Semaphore::new(MAX_IMAGE_CONCURRENCY));
        let mut join_set = JoinSet::new();
        let dir_owned: PathBuf = media_dir.to_path_buf();
        let platform_owned = platform.to_string();

        for url in urls {
            let permit = match Arc::clone(&semaphore).acquire_owned().await {
                Ok(p) => p,
                Err(_) => break,
            };
            let localizer = self.clone();
            let url_owned = url.clone();
            let dir = dir_owned.clone();
            let plat = platform_owned.clone();
            join_set.spawn(async move {
                let _permit = permit;
                let res = localizer.localize_image(&url_owned, &plat, &dir).await;
                (url_owned, res)
            });
        }

        let mut map = HashMap::new();
        while let Some(joined) = join_set.join_next().await {
            if let Ok((url, Some(rel_path))) = joined {
                map.insert(url, rel_path);
            }
        }
        map
    }

    async fn download_image_bytes(&self, url: &str, platform: &str) -> Option<(Vec<u8>, Option<String>)> {
        let mut req = self
            .http
            .get(url)
            .header(ACCEPT, "image/avif,image/webp,image/apng,image/*,*/*;q=0.8");
        if let Some(referer) = referer_for_image(url, platform) {
            req = req.header(REFERER, referer);
        }

        let mut resp = match req.send().await {
            Ok(r) => r,
            Err(err) => {
                tracing::debug!(error = %err, url, "image download request failed");
                return None;
            }
        };

        if !resp.status().is_success() {
            tracing::debug!(status = %resp.status(), url, "image download non-2xx");
            return None;
        }

        let content_type = resp
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);

        if let Some(ref ct) = content_type {
            let mime = ct.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
            if mime.starts_with("text/html")
                || mime == "application/json"
                || mime == "text/plain"
            {
                tracing::debug!(content_type = %ct, url, "skipping non-image response");
                return None;
            }
        }

        if let Some(len) = resp
            .headers()
            .get(CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<usize>().ok())
            && len > MAX_IMAGE_BYTES
        {
            tracing::debug!(len, url, "skipping oversized image");
            return None;
        }

        let mut bytes = Vec::new();
        loop {
            match resp.chunk().await {
                Ok(Some(chunk)) => {
                    if bytes.len().saturating_add(chunk.len()) > MAX_IMAGE_BYTES {
                        tracing::debug!(url, "image stream exceeded 25MB cap");
                        return None;
                    }
                    bytes.extend_from_slice(&chunk);
                }
                Ok(None) => break,
                Err(err) => {
                    tracing::debug!(error = %err, url, "image stream read failed");
                    return None;
                }
            }
        }

        if bytes.is_empty() {
            return None;
        }

        Some((bytes, content_type))
    }
}

fn write_file_atomic(media_dir: &Path, dest_path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    std::fs::create_dir_all(media_dir)?;
    let seq = TMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let file_stem = dest_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("img");
    let tmp_path = media_dir.join(format!(".tmp-{file_stem}-{pid}-{seq}"));
    if let Err(err) = std::fs::write(&tmp_path, bytes) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err);
    }
    match std::fs::rename(&tmp_path, dest_path) {
        Ok(()) => Ok(()),
        Err(err) => {
            let _ = std::fs::remove_file(&tmp_path);
            if dest_path.is_file() {
                Ok(())
            } else {
                Err(err)
            }
        }
    }
}

/// Computes lowercase 32-character hex MD5 digest of `bytes`.
pub fn md5_hex(bytes: &[u8]) -> String {
    let mut hasher = Md5::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

/// Detects canonical image extension (`jpg`, `png`, `gif`, `webp`, `avif`, `svg`, `bmp`)
/// from magic bytes -> `Content-Type` -> URL query/pathname -> fallback `jpg`.
pub fn detect_image_extension(bytes: &[u8], content_type: Option<&str>, url: &str) -> &'static str {
    // 1. Magic bytes
    if bytes.len() >= 3 && bytes[0..3] == [0xFF, 0xD8, 0xFF] {
        return "jpg";
    }
    if bytes.len() >= 8 && bytes[0..8] == [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A] {
        return "png";
    }
    if bytes.len() >= 6 && (&bytes[0..6] == b"GIF87a" || &bytes[0..6] == b"GIF89a") {
        return "gif";
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return "webp";
    }
    if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" {
        let brand = &bytes[8..12];
        if brand == b"avif" || brand == b"avis" {
            return "avif";
        }
        let probe_len = bytes.len().min(32);
        if bytes[8..probe_len].windows(4).any(|w| w == b"avif" || w == b"avis") {
            return "avif";
        }
    }
    if bytes.len() >= 2 && &bytes[0..2] == b"BM" {
        return "bmp";
    }
    let prefix_len = bytes.len().min(512);
    if let Ok(head) = std::str::from_utf8(&bytes[..prefix_len]) {
        let trimmed = head.trim_start_matches('\u{feff}').trim_start();
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("<svg") || (lower.starts_with("<?xml") && lower.contains("<svg")) {
            return "svg";
        }
    }

    // 2. Content-Type header
    if let Some(ct) = content_type {
        let mime = ct.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
        if let Some(ext) = ext_from_mime(&mime) {
            return ext;
        }
    }

    // 3. URL query (`?format=png`) and pathname extension
    if let Ok(parsed) = Url::parse(url) {
        for (k, v) in parsed.query_pairs() {
            if k.eq_ignore_ascii_case("format")
                && let Some(ext) = normalize_ext_token(&v)
            {
                return ext;
            }
        }
        if let Some(seg) = parsed.path_segments().and_then(|mut s| s.next_back())
            && let Some((_, raw_ext)) = seg.rsplit_once('.')
            && let Some(ext) = normalize_ext_token(raw_ext)
        {
            return ext;
        }
    }

    // 4. Fallback
    "jpg"
}

fn ext_from_mime(mime: &str) -> Option<&'static str> {
    match mime {
        "image/jpeg" | "image/jpg" | "image/pjpeg" => Some("jpg"),
        "image/png" | "image/x-png" => Some("png"),
        "image/gif" => Some("gif"),
        "image/webp" => Some("webp"),
        "image/avif" => Some("avif"),
        "image/svg+xml" => Some("svg"),
        "image/bmp" | "image/x-ms-bmp" => Some("bmp"),
        _ => None,
    }
}

fn normalize_ext_token(token: &str) -> Option<&'static str> {
    match token.trim().to_ascii_lowercase().as_str() {
        "jpg" | "jpeg" | "jfif" => Some("jpg"),
        "png" => Some("png"),
        "gif" => Some("gif"),
        "webp" => Some("webp"),
        "avif" => Some("avif"),
        "svg" => Some("svg"),
        "bmp" => Some("bmp"),
        _ => None,
    }
}

/// Returns the anti-hotlink `Referer` header appropriate for `url` and `platform`.
pub fn referer_for_image(url: &str, platform: &str) -> Option<&'static str> {
    if let Ok(parsed) = Url::parse(url)
        && let Some(host) = parsed.host_str()
    {
        let h = host.to_ascii_lowercase();
        if host_matches(&h, "sinaimg.cn")
            || host_matches(&h, "weibo.com")
            || host_matches(&h, "weibo.cn")
        {
            return Some("https://weibo.com/");
        }
        if host_matches(&h, "zhimg.com") || host_matches(&h, "zhihu.com") {
            return Some("https://www.zhihu.com/");
        }
        if host_matches(&h, "twimg.com")
            || host_matches(&h, "x.com")
            || host_matches(&h, "twitter.com")
        {
            return Some("https://x.com/");
        }
    }

    match platform.trim().to_ascii_lowercase().as_str() {
        "weibo" => Some("https://weibo.com/"),
        "zhihu" => Some("https://www.zhihu.com/"),
        "twitter" | "x" => Some("https://x.com/"),
        _ => None,
    }
}

/// Returns true if `url` should not be downloaded/localized (data URIs, Weibo emoji icons,
/// author avatars, non-HTTP(S) links, or already-localized `media/` paths).
pub fn should_skip_image_url(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty()
        || trimmed.starts_with("data:")
        || trimmed.starts_with("media/")
        || (!trimmed.starts_with("http://") && !trimmed.starts_with("https://"))
    {
        return true;
    }

    let Ok(parsed) = Url::parse(trimmed) else {
        return true;
    };
    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
    let path = parsed.path().to_ascii_lowercase();

    // Weibo emoji & expression icons
    if host_matches(&host, "face.t.sinajs.cn")
        || path.contains("/appstyle/expression/")
        || path.contains("/m/emoticon/")
        || path.contains("/emface/")
    {
        return true;
    }

    // Author avatars & UI icons across Twitter / Weibo / Zhihu
    if host_matches(&host, "twimg.com")
        && (path.contains("/profile_images/")
            || path.contains("/profile_banners/")
            || path.contains("/emoji/")
            || path.contains("/sticky/"))
    {
        return true;
    }
    if (host.starts_with("tva") || host.starts_with("tvax"))
        && host_matches(&host, "sinaimg.cn")
        && (path.contains("/crop.") || path.contains("default_avatar"))
    {
        return true;
    }
    if host_matches(&host, "static.zhihu.com") && path.contains("/assets/") {
        return true;
    }
    if path.ends_with(".mp4") || path.ends_with(".m3u8") {
        return true;
    }

    false
}

/// Infers canonical platform name from URL domain when caller passes an empty platform.
pub fn infer_platform_from_url(raw_url: &str) -> Option<&'static str> {
    let parsed = Url::parse(raw_url).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    if host_matches(&host, "weibo.com") || host_matches(&host, "weibo.cn") {
        Some("weibo")
    } else if host_matches(&host, "zhihu.com") {
        Some("zhihu")
    } else if host_matches(&host, "x.com") || host_matches(&host, "twitter.com") {
        Some("twitter")
    } else if host_matches(&host, "youtube.com") || host_matches(&host, "youtu.be") {
        Some("youtube")
    } else {
        None
    }
}

fn host_matches(host: &str, domain: &str) -> bool {
    host == domain || host.ends_with(&format!(".{domain}"))
}

// ── Markdown Image Extraction & Rewriting ────────────────────────────────────

fn re_md_image() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"!\[([^\]]*)\]\((<?)(https?://[^)\s>"]+)(>?)(\s+"[^"]*")?\)"#).unwrap()
    })
}

fn re_html_img() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?is)<img\b([^>]*)/?>").unwrap())
}

fn extract_markdown_remote_image_urls(markdown: &str) -> Vec<String> {
    let mut urls = Vec::new();
    let mut seen = HashSet::new();

    for cap in re_md_image().captures_iter(markdown) {
        if let Some(m) = cap.get(3) {
            let u = m.as_str().trim();
            if !should_skip_image_url(u) && seen.insert(u.to_string()) {
                urls.push(u.to_string());
            }
        }
    }

    for cap in re_html_img().captures_iter(markdown) {
        if let Some(attrs) = cap.get(1)
            && let Some(src) = extract_html_attr(attrs.as_str(), "src")
        {
            let u = src.trim();
            if !should_skip_image_url(u) && seen.insert(u.to_string()) {
                urls.push(u.to_string());
            }
        }
    }

    urls
}

fn rewrite_markdown_image_urls(markdown: &str, map: &HashMap<String, String>) -> String {
    let step1 = re_md_image().replace_all(markdown, |cap: &Captures| {
        let alt = cap.get(1).map_or("", |m| m.as_str());
        let url = cap.get(3).map_or("", |m| m.as_str()).trim();
        let title = cap.get(5).map_or("", |m| m.as_str());
        if let Some(local) = map.get(url) {
            format!("![{alt}]({local}{title})")
        } else {
            cap.get(0).map_or_else(String::new, |m| m.as_str().to_string())
        }
    });

    re_html_img()
        .replace_all(&step1, |cap: &Captures| {
            let full = cap.get(0).map_or("", |m| m.as_str());
            let attrs = cap.get(1).map_or("", |m| m.as_str());
            if let Some(src) = extract_html_attr(attrs, "src")
                && let Some(local) = map.get(src.trim())
            {
                let alt = extract_html_attr(attrs, "alt").unwrap_or_default();
                let safe_alt = alt.replace(']', "");
                return format!("![{safe_alt}]({local})");
            }
            full.to_string()
        })
        .into_owned()
}

// ── Zhihu Rich HTML -> Clean Markdown ────────────────────────────────────────

fn re_noscript() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?is)<noscript\b[^>]*>.*?</noscript>").unwrap())
}

fn re_script() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?is)<script\b[^>]*>.*?</script>").unwrap())
}

fn re_style() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?is)<style\b[^>]*>.*?</style>").unwrap())
}

fn re_anchor_open() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?is)<a\b([^>]*)>").unwrap())
}

fn re_figcaption() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?is)<figcaption\b[^>]*>(.*?)</figcaption>").unwrap())
}

fn re_multi_blank() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\n(?:[ \t]*\n){2,}").unwrap())
}

fn re_malformed_open_tag() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)<\s+(/?(?:img|a|p|div|section|article|br|hr|ul|ol|li|blockquote|pre|code|span|strong|em|b|i|h[1-6]|table|thead|tbody|tr|th|td|figure|figcaption)\b)")
            .unwrap()
    })
}

pub(crate) fn resolve_against_base(raw_url: &str, base_url: Option<&str>) -> Option<String> {
    let decoded = decode_html_entities(raw_url);
    let trimmed = decoded.trim();
    if trimmed.is_empty()
        || trimmed.starts_with("data:")
        || trimmed.to_ascii_lowercase().starts_with("javascript:")
    {
        return None;
    }
    if trimmed.starts_with("http://")
        || trimmed.starts_with("https://")
        || trimmed.starts_with("mailto:")
    {
        return Some(trimmed.to_string());
    }
    if trimmed.starts_with("//") {
        return Some(format!("https:{trimmed}"));
    }
    if let Some(base) = base_url
        && let Ok(parsed_base) = Url::parse(base)
        && let Ok(joined) = parsed_base.join(trimmed)
        && matches!(joined.scheme(), "http" | "https")
    {
        return Some(joined.to_string());
    }
    None
}

/// Converts RSS/Atom entry HTML (or plain text) into clean, readable Markdown.
/// Preserves paragraphs, `<section>`/`<div>` blocks (common in WeChat2RSS and Twitter RSS),
/// `<br>` line breaks, headings, lists, blockquotes, fenced code blocks, tables, resolved
/// links, and lazy-loaded images (`data-original` / `data-actualsrc` / `data-src` / `src`).
pub fn rss_html_to_markdown(
    raw_html: &str,
    base_url: Option<&str>,
    preserve_single_line_breaks: bool,
) -> String {
    let trimmed = raw_html.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    let fixed_tags = re_malformed_open_tag().replace_all(trimmed, "<$1");

    if !fixed_tags.contains('<') || !fixed_tags.contains('>') {
        let decoded = decode_html_entities(&fixed_tags)
            .replace("\r\n", "\n")
            .replace('\r', "\n");
        if preserve_single_line_breaks {
            return format_paragraphs_with_hard_breaks(&decoded);
        }
        return re_multi_blank()
            .replace_all(&decoded, "\n\n")
            .trim()
            .to_string();
    }

    let s = re_noscript().replace_all(&fixed_tags, "");
    let s = re_script().replace_all(&s, "");
    let s = re_style().replace_all(&s, "");

    let s = re_html_img()
        .replace_all(&s, |cap: &Captures| {
            let attrs = cap.get(1).map_or("", |m| m.as_str());
            let width = extract_html_attr(attrs, "width").unwrap_or_default();
            let height = extract_html_attr(attrs, "height").unwrap_or_default();
            if width == "1" || height == "1" || width == "0" || height == "0" {
                return String::new();
            }

            let resolved = ["data-original", "data-actualsrc", "data-src", "src"]
                .into_iter()
                .find_map(|attr| {
                    extract_html_attr(attrs, attr)
                        .and_then(|u| resolve_against_base(&u, base_url))
                })
                .filter(|u| !should_skip_image_url(u));

            let alt = extract_html_attr(attrs, "alt").unwrap_or_default();
            match resolved {
                Some(url) => format!(
                    "<img src=\"{}\" alt=\"{}\">",
                    escape_html_attr(&url),
                    escape_html_attr(&alt)
                ),
                None => String::new(),
            }
        })
        .into_owned();

    let s = re_figcaption()
        .replace_all(&s, |cap: &Captures| {
            let inner = cap.get(1).map_or("", |m| m.as_str()).trim();
            if inner.is_empty() {
                String::new()
            } else {
                format!("<p><em>{inner}</em></p>")
            }
        })
        .into_owned();

    let s = re_anchor_open()
        .replace_all(&s, |cap: &Captures| {
            let full = cap.get(0).map_or("", |m| m.as_str());
            let attrs = cap.get(1).map_or("", |m| m.as_str());
            let Some(href) = extract_html_attr(attrs, "href") else {
                return full.to_string();
            };
            if let Some(resolved) = resolve_against_base(&href, base_url) {
                format!("<a href=\"{}\">", escape_html_attr(&resolved))
            } else {
                "<a>".to_string()
            }
        })
        .into_owned();

    let converter = htmd::HtmlToMarkdown::builder()
        .skip_tags(vec![
            "head", "script", "style", "noscript", "iframe", "object", "embed", "svg",
        ])
        .add_handler(
            vec!["div", "section", "article"],
            |handlers: &dyn htmd::element_handler::Handlers, element: &htmd::Element<'_>| {
                let content = handlers
                    .walk_children(element.node, element.context)
                    .content;
                let inner = content.trim_matches(['\n', '\r']);
                if inner.trim().is_empty() {
                    Some(String::new().into())
                } else {
                    Some(format!("\n\n{inner}\n\n").into())
                }
            },
        )
        .build();

    let md = converter.convert(&s).unwrap_or_else(|_| strip_tags_preserve_lines(&s));
    let normalized = md.replace("\r\n", "\n").replace('\r', "\n");
    let cleaned = re_multi_blank().replace_all(&normalized, "\n\n");
    cleaned.trim().to_string()
}

fn strip_tags_preserve_lines(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut in_tag = false;
    for ch in html.chars() {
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
    format_paragraphs_with_hard_breaks(&decode_html_entities(&out))
}

fn re_html_entity_dec() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"&#(\d+);").unwrap())
}

fn re_html_entity_hex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)&#x([0-9a-f]+);").unwrap())
}

pub fn decode_html_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_string();
    }
    let dec = re_html_entity_dec().replace_all(input, |cap: &Captures| {
        cap.get(1)
            .and_then(|m| m.as_str().parse::<u32>().ok())
            .and_then(char::from_u32)
            .map(|c| c.to_string())
            .unwrap_or_else(|| cap[0].to_string())
    });
    let hex_dec = re_html_entity_hex().replace_all(&dec, |cap: &Captures| {
        cap.get(1)
            .and_then(|m| u32::from_str_radix(m.as_str(), 16).ok())
            .and_then(char::from_u32)
            .map(|c| c.to_string())
            .unwrap_or_else(|| cap[0].to_string())
    });
    hex_dec
        .replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn escape_html_attr(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Extracts an HTML attribute by exact case-insensitive name (avoiding partial suffix matches
/// like matching `data-src` when looking for `src`).
pub(crate) fn extract_html_attr(attrs: &str, name: &str) -> Option<String> {
    let bytes = attrs.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    while i < len {
        // Skip whitespace
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= len {
            break;
        }
        let key_start = i;
        while i < len && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' && bytes[i] != b'/' && bytes[i] != b'>' {
            i += 1;
        }
        let key = &attrs[key_start..i];
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < len && bytes[i] == b'=' {
            i += 1;
            while i < len && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i >= len {
                break;
            }
            let (val, next_i) = if bytes[i] == b'"' || bytes[i] == b'\'' {
                let quote = bytes[i];
                i += 1;
                let v_start = i;
                while i < len && bytes[i] != quote {
                    i += 1;
                }
                let v = &attrs[v_start..i];
                if i < len {
                    i += 1;
                }
                (v, i)
            } else {
                let v_start = i;
                while i < len && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' {
                    i += 1;
                }
                (&attrs[v_start..i], i)
            };
            i = next_i;
            if key.eq_ignore_ascii_case(name) {
                return Some(decode_html_entities(val).trim().to_string());
            }
        } else {
            // Boolean attribute without value
            if i < len && (bytes[i] == b'/' || bytes[i] == b'>') {
                i += 1;
            }
        }
    }
    None
}

pub fn unwrap_zhihu_redirect(raw_url: &str) -> String {
    let decoded = decode_html_entities(raw_url);
    let trimmed = decoded.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let normalized = if trimmed.starts_with("//") {
        format!("https:{trimmed}")
    } else {
        trimmed.to_string()
    };
    if let Ok(parsed) = Url::parse(&normalized)
        && parsed
            .host_str()
            .is_some_and(|h| h.eq_ignore_ascii_case("link.zhihu.com"))
    {
        for (k, v) in parsed.query_pairs() {
            if k == "target" {
                let target = v.trim();
                if target.starts_with("http://") || target.starts_with("https://") {
                    return target.to_string();
                }
            }
        }
    }
    normalized
}

fn normalize_zhihu_img_url(raw: &str) -> Option<String> {
    let decoded = decode_html_entities(raw);
    let trimmed = decoded.trim();
    if trimmed.is_empty() || trimmed.starts_with("data:") {
        return None;
    }
    let full = if trimmed.starts_with("//") {
        format!("https:{trimmed}")
    } else {
        trimmed.to_string()
    };
    if full.starts_with("http://") || full.starts_with("https://") {
        Some(full)
    } else {
        None
    }
}

/// Replaces balanced `<span ... class="...ztext-math..." ... data-tex="...">...</span>`
/// (including nested child spans) with placeholder tokens stored in `math_tokens`.
fn replace_zhihu_math_spans(html: &str, math_tokens: &mut Vec<(String, String)>) -> String {
    let mut out = String::with_capacity(html.len());
    let lower = html.to_ascii_lowercase();
    let mut pos = 0;

    while let Some(rel) = lower[pos..].find("<span") {
        let start = pos + rel;
        let after_tag_name = start + 5;
        if after_tag_name < html.len() {
            let next_byte = html.as_bytes()[after_tag_name];
            if !next_byte.is_ascii_whitespace() && next_byte != b'>' && next_byte != b'/' {
                out.push_str(&html[pos..after_tag_name]);
                pos = after_tag_name;
                continue;
            }
        }
        let Some(gt_rel) = html[start..].find('>') else {
            break;
        };
        let open_end = start + gt_rel + 1;
        let attrs = &html[after_tag_name..start + gt_rel];
        let is_math = extract_html_attr(attrs, "data-tex").is_some()
            && extract_html_attr(attrs, "class")
                .is_none_or(|c| c.to_ascii_lowercase().contains("ztext-math") || c.is_empty());

        if !is_math {
            out.push_str(&html[pos..open_end]);
            pos = open_end;
            continue;
        }

        let tex_raw = extract_html_attr(attrs, "data-tex").unwrap_or_default();
        // Walk forward tracking nested <span> / </span> depth
        let mut depth = 1usize;
        let mut scan = open_end;
        let mut close_end = open_end;
        while depth > 0 && scan < html.len() {
            let next_open = lower[scan..].find("<span").map(|o| scan + o);
            let next_close = lower[scan..].find("</span").map(|o| scan + o);
            match (next_open, next_close) {
                (Some(o), Some(c)) if o < c => {
                    let after = o + 5;
                    let is_real = after < html.len()
                        && matches!(html.as_bytes()[after], b' ' | b'\t' | b'\n' | b'\r' | b'>' | b'/');
                    if is_real {
                        depth += 1;
                    }
                    scan = after;
                }
                (_, Some(c)) => {
                    depth -= 1;
                    if let Some(end_gt) = html[c..].find('>') {
                        scan = c + end_gt + 1;
                        close_end = scan;
                    } else {
                        scan = html.len();
                        close_end = html.len();
                    }
                }
                _ => {
                    close_end = html.len();
                    break;
                }
            }
        }

        out.push_str(&html[pos..start]);
        let tex = tex_raw.trim();
        if !tex.is_empty() {
            let idx = math_tokens.len();
            let token = format!("IDEADIGMATHTOKEN{idx}END");
            let is_display = tex.ends_with("\\\\");
            let clean_tex = if is_display {
                tex.trim_end_matches("\\\\").trim()
            } else {
                tex
            };
            let rendered = if is_display {
                format!("$$\n{clean_tex}\n$$")
            } else {
                format!("${clean_tex}$")
            };
            math_tokens.push((token.clone(), rendered));
            if is_display {
                out.push_str(&format!("<p>{token}</p>"));
            } else {
                out.push_str(&token);
            }
        }
        pos = close_end;
    }

    out.push_str(&html[pos..]);
    out
}

/// Normalizes Zhihu rich HTML and converts it to clean Markdown via `htmd`.
/// Preserves headings, bold/italic, lists, blockquotes, fenced code blocks, tables, `<hr>`,
/// `<figure>`/`<figcaption>`, math formulas (`$tex$` / `$$tex$$`), unwrapped `link.zhihu.com`
/// links, and lazy-loaded images (`data-original` > `data-actualsrc` > `data-default-watermark-src` > `data-src`).
pub fn zhihu_html_to_markdown(raw_html: &str) -> String {
    let trimmed = raw_html.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    // If plain text without HTML tags, preserve paragraphs cleanly.
    if !trimmed.contains('<') || !trimmed.contains('>') {
        return re_multi_blank()
            .replace_all(&decode_html_entities(trimmed).replace("\r\n", "\n"), "\n\n")
            .trim()
            .to_string();
    }

    // 1. Remove duplicate <noscript> blocks and non-content tags
    let s = re_noscript().replace_all(trimmed, "");
    let s = re_script().replace_all(&s, "");
    let s = re_style().replace_all(&s, "");

    // 2. Replace Zhihu math spans with safe tokens before htmd conversion
    let mut math_tokens: Vec<(String, String)> = Vec::new();
    let s = replace_zhihu_math_spans(&s, &mut math_tokens);

    // 3. Normalize <img> tags (promote lazy attributes, convert eeimg math imgs)
    let s = re_html_img()
        .replace_all(&s, |cap: &Captures| {
            let attrs = cap.get(1).map_or("", |m| m.as_str());
            let cls = extract_html_attr(attrs, "class")
                .unwrap_or_default()
                .to_ascii_lowercase();
            let eeimg = extract_html_attr(attrs, "eeimg");
            let data_tex = extract_html_attr(attrs, "data-tex");
            let alt = extract_html_attr(attrs, "alt").unwrap_or_default();

            if data_tex.is_some() || eeimg.is_some() || cls.contains("ztext-math") {
                let tex = data_tex.unwrap_or(alt);
                let tex = tex.trim();
                if !tex.is_empty() {
                    let idx = math_tokens.len();
                    let token = format!("IDEADIGMATHTOKEN{idx}END");
                    let is_display = tex.ends_with("\\\\");
                    let clean_tex = if is_display {
                        tex.trim_end_matches("\\\\").trim()
                    } else {
                        tex
                    };
                    let rendered = if is_display {
                        format!("$$\n{clean_tex}\n$$")
                    } else {
                        format!("${clean_tex}$")
                    };
                    math_tokens.push((token.clone(), rendered));
                    return if is_display {
                        format!("<p>{token}</p>")
                    } else {
                        token
                    };
                }
                return String::new();
            }

            let resolved = extract_html_attr(attrs, "data-original")
                .and_then(|u| normalize_zhihu_img_url(&u))
                .or_else(|| {
                    extract_html_attr(attrs, "data-actualsrc")
                        .and_then(|u| normalize_zhihu_img_url(&u))
                })
                .or_else(|| {
                    extract_html_attr(attrs, "data-default-watermark-src")
                        .and_then(|u| normalize_zhihu_img_url(&u))
                })
                .or_else(|| {
                    extract_html_attr(attrs, "data-src").and_then(|u| normalize_zhihu_img_url(&u))
                })
                .or_else(|| {
                    extract_html_attr(attrs, "src").and_then(|u| normalize_zhihu_img_url(&u))
                });

            match resolved {
                Some(url) => format!(
                    "<img src=\"{}\" alt=\"{}\">",
                    escape_html_attr(&url),
                    escape_html_attr(&alt)
                ),
                None => String::new(),
            }
        })
        .into_owned();

    // 4. Preserve <figcaption> cleanly as italic caption paragraphs
    let s = re_figcaption()
        .replace_all(&s, |cap: &Captures| {
            let inner = cap.get(1).map_or("", |m| m.as_str()).trim();
            if inner.is_empty() {
                String::new()
            } else {
                format!("<p><em>{inner}</em></p>")
            }
        })
        .into_owned();

    // 5. Unwrap https://link.zhihu.com/?target=... links
    let s = re_anchor_open()
        .replace_all(&s, |cap: &Captures| {
            let full = cap.get(0).map_or("", |m| m.as_str());
            let attrs = cap.get(1).map_or("", |m| m.as_str());
            let Some(href) = extract_html_attr(attrs, "href") else {
                return full.to_string();
            };
            let unwrapped = unwrap_zhihu_redirect(&href);
            if unwrapped.is_empty() || unwrapped == href {
                return full.to_string();
            }
            format!("<a href=\"{}\">", escape_html_attr(&unwrapped))
        })
        .into_owned();

    // 6. Convert cleaned HTML to Markdown via htmd
    let mut md = htmd::convert(&s).unwrap_or(s);

    // 7. Restore raw LaTeX math tokens
    for (token, rendered) in math_tokens {
        md = md.replace(&token, &rendered);
    }

    let normalized = md.replace("\r\n", "\n");
    let cleaned = re_multi_blank().replace_all(&normalized, "\n\n");
    cleaned.trim().to_string()
}

// ── Typography & Twitter / X Markdown Formatting ─────────────────────────────

fn parse_fence_marker(trimmed: &str) -> Option<(char, usize)> {
    let first = trimmed.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let len = trimmed.chars().take_while(|&c| c == first).count();
    (len >= 3).then_some((first, len))
}

fn is_closing_fence_marker(trimmed: &str, ch: char, min_len: usize) -> bool {
    let count = trimmed.chars().take_while(|&c| c == ch).count();
    count >= min_len && trimmed[count * ch.len_utf8()..].trim().is_empty()
}

fn is_thematic_break_line(trimmed: &str) -> bool {
    let unquoted = trimmed.trim_start_matches('>').trim();
    if unquoted.len() < 3 {
        return false;
    }
    let mut marker: Option<char> = None;
    let mut count = 0usize;
    for ch in unquoted.chars() {
        if ch == ' ' || ch == '\t' {
            continue;
        }
        if matches!(ch, '-' | '*' | '_') && marker.is_none_or(|m| m == ch) {
            marker = Some(ch);
            count += 1;
        } else {
            return false;
        }
    }
    count >= 3
}

fn is_markdown_list_item_start(trimmed: &str) -> bool {
    let unquoted = trimmed.trim_start_matches('>').trim_start();
    if unquoted.starts_with("- ") || unquoted.starts_with("* ") || unquoted.starts_with("+ ") {
        return true;
    }
    let digits = unquoted.chars().take_while(|c| c.is_ascii_digit()).count();
    if digits > 0 {
        let rest = &unquoted[digits..];
        if rest.starts_with(". ") || rest.starts_with(") ") {
            return true;
        }
    }
    false
}

fn should_skip_hard_break_between(curr: &str, next: &str) -> bool {
    let c = curr.trim();
    let n = next.trim();
    if c.is_empty() || n.is_empty() {
        return true;
    }
    let c_unq = c.trim_start_matches('>').trim();
    let n_unq = n.trim_start_matches('>').trim();
    if c_unq.is_empty() || n_unq.is_empty() {
        return true;
    }
    if c_unq.starts_with('#') || n_unq.starts_with('#') {
        return true;
    }
    if c_unq.starts_with('|') || n_unq.starts_with('|') {
        return true;
    }
    if is_thematic_break_line(c) || is_thematic_break_line(n) {
        return true;
    }
    if parse_fence_marker(n_unq).is_some() {
        return true;
    }
    if is_markdown_list_item_start(n) {
        return true;
    }
    false
}

/// Preserves blank-line paragraphs (`\n\n`) and turns single `\n` line breaks inside
/// prose / social-media paragraphs (including emoji bullet lines) into CommonMark hard
/// line breaks (`  \n`), while leaving fenced code blocks, tables, headings, and list
/// item boundaries intact.
pub fn format_paragraphs_with_hard_breaks(raw: &str) -> String {
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    if normalized.trim().is_empty() {
        return String::new();
    }

    let mut cleaned_lines: Vec<(String, bool)> = Vec::new();
    let mut fence: Option<(char, usize)> = None;
    let mut blank_run = 0usize;

    for raw_line in normalized.split('\n') {
        let trimmed = raw_line.trim();
        let unquoted = trimmed.trim_start_matches('>').trim();
        if let Some((fch, flen)) = fence {
            cleaned_lines.push((raw_line.to_string(), true));
            if is_closing_fence_marker(unquoted, fch, flen) {
                fence = None;
            }
            continue;
        }

        if let Some(open) = parse_fence_marker(unquoted) {
            blank_run = 0;
            fence = Some(open);
            cleaned_lines.push((raw_line.trim_end_matches([' ', '\t']).to_string(), true));
            continue;
        }

        let rtrimmed = raw_line.trim_end_matches([' ', '\t']);
        if rtrimmed.trim().is_empty() {
            blank_run += 1;
            if blank_run == 1 && !cleaned_lines.is_empty() {
                cleaned_lines.push((String::new(), false));
            }
        } else {
            blank_run = 0;
            cleaned_lines.push((rtrimmed.to_string(), false));
        }
    }

    while cleaned_lines
        .last()
        .is_some_and(|(line, in_fence)| !*in_fence && line.is_empty())
    {
        cleaned_lines.pop();
    }

    let mut out = String::with_capacity(normalized.len() + 32);
    for idx in 0..cleaned_lines.len() {
        if idx > 0 {
            out.push('\n');
        }
        let (ref curr, in_fence) = cleaned_lines[idx];
        out.push_str(curr);
        if !in_fence
            && let Some((next, next_in_fence)) = cleaned_lines.get(idx + 1)
            && !*next_in_fence
            && !should_skip_hard_break_between(curr, next)
        {
            out.push_str("  ");
        }
    }
    out
}

/// Applies Twitter `note_tweet` `richtext_tags` (`Bold`, `Italic`) using UTF-16 code-unit
/// indices (`from_index..to_index`). Handles overlapping Bold + Italic cleanly.
pub fn apply_twitter_richtext_tags(text: &str, tags: &[Value]) -> String {
    apply_twitter_richtext_and_inline_media(text, tags, &[]).0
}

fn emit_styled_segment(out: &mut String, segment: &str, bold: bool, italic: bool) {
    if !bold && !italic {
        out.push_str(segment);
        return;
    }
    let marker = match (bold, italic) {
        (true, true) => "***",
        (true, false) => "**",
        (false, true) => "*",
        (false, false) => "",
    };
    let parts: Vec<&str> = segment.split('\n').collect();
    for (pi, part) in parts.iter().enumerate() {
        if pi > 0 {
            out.push('\n');
        }
        let leading_len = part.len() - part.trim_start().len();
        let trailing_len = part.len() - part.trim_end().len();
        let core = part.trim();
        if core.is_empty() {
            out.push_str(part);
        } else {
            if leading_len == 0
                && core.chars().next().is_some_and(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
                && out.chars().next_back().is_some_and(|prev| {
                    matches!(prev, '.' | '!' | '?' | ':' | ';') || prev.is_ascii_alphanumeric()
                })
            {
                out.push(' ');
            }
            out.push_str(&part[..leading_len]);
            out.push_str(marker);
            out.push_str(core);
            out.push_str(marker);
            out.push_str(&part[part.len() - trailing_len..]);
        }
    }
}

/// Applies both `note_tweet` `richtext_tags` and `inline_media` placements using exact UTF-16
/// code-unit offsets into `text`. Returns `(formatted_text, inlined_urls, inlined_photo_count)`.
fn apply_twitter_richtext_and_inline_media(
    text: &str,
    tags: &[Value],
    inline_media: &[Value],
) -> (String, HashSet<String>, usize) {
    if text.is_empty() || (tags.is_empty() && inline_media.is_empty()) {
        return (text.to_string(), HashSet::new(), 0);
    }

    let utf16: Vec<u16> = text.encode_utf16().collect();
    let n = utf16.len();
    let mut bold = vec![false; n];
    let mut italic = vec![false; n];
    let mut any_richtext = false;

    for tag in tags {
        let Some(obj) = tag.as_object() else {
            continue;
        };
        let Some(from) = obj.get("from_index").and_then(Value::as_u64).map(|v| v as usize) else {
            continue;
        };
        let Some(to) = obj.get("to_index").and_then(Value::as_u64).map(|v| v as usize) else {
            continue;
        };
        if from >= to || from >= n {
            continue;
        }
        let end = to.min(n);
        let Some(types) = obj.get("richtext_types").and_then(Value::as_array) else {
            continue;
        };
        for t in types.iter().filter_map(Value::as_str) {
            match t.to_ascii_lowercase().as_str() {
                "bold" => {
                    for slot in &mut bold[from..end] {
                        *slot = true;
                    }
                    any_richtext = true;
                }
                "italic" => {
                    for slot in &mut italic[from..end] {
                        *slot = true;
                    }
                    any_richtext = true;
                }
                _ => {}
            }
        }
    }

    // Group resolved inline_media by clamped UTF-16 offset (avoid splitting surrogate pairs)
    let mut inline_at: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    let mut inlined_urls: HashSet<String> = HashSet::new();
    let mut photo_idx = 0usize;

    for im in inline_media {
        let Some(obj) = im.as_object() else {
            continue;
        };
        let Some(raw_idx) = obj.get("index").and_then(Value::as_u64) else {
            continue;
        };
        let Some(img_url) = obj
            .get("url")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|u| !u.is_empty() && !is_twitter_video_url(u))
        else {
            continue;
        };
        if !inlined_urls.insert(img_url.to_string()) {
            continue;
        }
        let mut pos = (raw_idx as usize).min(n);
        if pos < n && (0xDC00..=0xDFFF).contains(&utf16[pos]) {
            pos += 1;
        }
        let is_video = obj.get("is_video").and_then(Value::as_bool).unwrap_or(false);
        let md = if is_video {
            format!("![视频封面]({img_url})")
        } else {
            photo_idx += 1;
            format!("![图片 {photo_idx}]({img_url})")
        };
        inline_at.entry(pos).or_default().push(md);
    }

    if !any_richtext && inline_at.is_empty() {
        return (text.to_string(), inlined_urls, photo_idx);
    }

    let mut out = String::with_capacity(text.len() + inline_at.len() * 64 + 32);
    let mut i = 0;
    while i < n {
        if let Some(imgs) = inline_at.get(&i) {
            if !out.is_empty() && !out.ends_with("\n\n") {
                out.push_str("\n\n");
            }
            out.push_str(&imgs.join("\n\n"));
            out.push_str("\n\n");
        }

        let b = bold[i];
        let it = italic[i];
        let start = i;
        let next_inline = inline_at.range((i + 1)..).next().map(|(&k, _)| k).unwrap_or(n);
        i += 1;
        while i < next_inline && bold[i] == b && italic[i] == it {
            i += 1;
        }
        if i < n && (0xDC00..=0xDFFF).contains(&utf16[i]) {
            i += 1;
        }
        let segment = String::from_utf16_lossy(&utf16[start..i]);
        if !b
            && !it
            && out.ends_with('*')
            && segment.chars().next().is_some_and(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
        {
            out.push(' ');
        }
        emit_styled_segment(&mut out, &segment, b, it);
    }

    if let Some(imgs) = inline_at.get(&n) {
        if !out.is_empty() && !out.ends_with("\n\n") {
            out.push_str("\n\n");
        }
        out.push_str(&imgs.join("\n\n"));
    }

    (out, inlined_urls, photo_idx)
}

fn is_twitter_video_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.contains("video.twimg.com")
        || lower.contains("/ext_tw_video/")
        || lower.contains("/amplify_video/")
        || lower.contains("/tweet_video/")
        || lower.contains(".mp4")
}

fn format_twitter_text_core(
    row: &Map<String, Value>,
    quoted_url: Option<&str>,
    quoted_id: Option<&str>,
) -> (String, HashSet<String>, usize) {
    let raw_text = row
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if raw_text.trim().is_empty() {
        return (String::new(), HashSet::new(), 0);
    }

    // 1. Apply Note Tweet richtext Bold/Italic and inline_media at exact UTF-16 offsets
    let richtext_tags = row
        .get("richtext_tags")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let inline_media = row
        .get("inline_media")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let (styled, inlined_urls, inlined_photo_count) =
        apply_twitter_richtext_and_inline_media(raw_text, richtext_tags, inline_media);

    // 2. Unescape HTML entities (&amp;, &lt;, &gt;, etc.)
    let mut text = decode_html_entities(&styled);

    // 3. Strip trailing/embedded media t.co links
    if let Some(media_urls) = row.get("media_entity_urls").and_then(Value::as_array) {
        for m in media_urls.iter().filter_map(Value::as_str) {
            if !m.trim().is_empty() {
                text = text.replace(m.trim(), "");
            }
        }
    }

    // 4. Expand t.co URLs via entities_urls (stripping links that duplicate the embedded quoted tweet)
    if let Some(entities) = row.get("entities_urls").and_then(Value::as_array) {
        for ent in entities {
            let Some(obj) = ent.as_object() else {
                continue;
            };
            let short = obj.get("url").and_then(Value::as_str).unwrap_or("").trim();
            if short.is_empty() || !text.contains(short) {
                continue;
            }
            let expanded = obj
                .get("expanded_url")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let display = obj
                .get("display_url")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();

            let is_redundant_quote = !expanded.is_empty()
                && (quoted_url.is_some_and(|q| expanded.eq_ignore_ascii_case(q))
                    || quoted_id.is_some_and(|qid| expanded.contains(&format!("/status/{qid}"))));
            if is_redundant_quote {
                text = text.replace(short, "");
                continue;
            }

            if !expanded.is_empty() {
                let label = if !display.is_empty() { display } else { expanded };
                let safe_label = label.replace('[', "\\[").replace(']', "\\]");
                text = text.replace(short, &format!("[{safe_label}]({expanded})"));
            }
        }
    }

    (
        format_paragraphs_with_hard_breaks(&text),
        inlined_urls,
        inlined_photo_count,
    )
}

fn collect_twitter_media_markdown(
    row: &Map<String, Value>,
    already_inlined: &HashSet<String>,
    initial_photo_idx: usize,
) -> Vec<String> {
    let media_urls: Vec<String> = row
        .get("media_urls")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(|s| s.trim().to_string())
                .collect()
        })
        .unwrap_or_default();
    let media_posters: Vec<String> = row
        .get("media_posters")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(|s| s.trim().to_string())
                .collect()
        })
        .unwrap_or_default();
    let media_durations: Vec<u64> = row
        .get("media_durations")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().map(|v| v.as_u64().unwrap_or(0)).collect())
        .unwrap_or_default();

    let count = media_urls.len().max(media_posters.len());
    let mut lines = Vec::new();
    let mut seen = already_inlined.clone();
    let mut photo_idx = initial_photo_idx;

    for i in 0..count {
        let url = media_urls.get(i).map(String::as_str).unwrap_or("");
        let poster = media_posters.get(i).map(String::as_str).unwrap_or("");
        let duration = media_durations.get(i).copied().unwrap_or(0);
        let is_video = duration > 0 || is_twitter_video_url(url);

        if is_video {
            if !poster.is_empty() && !is_twitter_video_url(poster) && seen.insert(poster.to_string()) {
                lines.push(format!("![视频封面]({poster})"));
            }
        } else {
            let img_url = if !url.is_empty() { url } else { poster };
            if !img_url.is_empty() && !is_twitter_video_url(img_url) && seen.insert(img_url.to_string()) {
                photo_idx += 1;
                lines.push(format!("![图片 {photo_idx}]({img_url})"));
            }
        }
    }

    // Fallback for any resolved inline_media entries lacking a valid index
    if let Some(inline_media) = row.get("inline_media").and_then(Value::as_array) {
        for im in inline_media {
            if let Some(img_url) = im.get("url").and_then(Value::as_str).map(str::trim)
                && !img_url.is_empty()
                && !is_twitter_video_url(img_url)
                && seen.insert(img_url.to_string())
            {
                let is_video = im.get("is_video").and_then(Value::as_bool).unwrap_or(false);
                if is_video {
                    lines.push(format!("![视频封面]({img_url})"));
                } else {
                    photo_idx += 1;
                    lines.push(format!("![图片 {photo_idx}]({img_url})"));
                }
            }
        }
    }

    lines
}

fn format_as_blockquote(header: Option<&str>, body: &str, media_lines: &[String]) -> String {
    let mut out = Vec::new();
    let clean_body = body.trim();
    match (header, clean_body.is_empty()) {
        (Some(hdr), false) => {
            let mut body_lines = clean_body.split('\n');
            if let Some(first) = body_lines.next() {
                out.push(format!("> {hdr}{first}"));
            }
            for line in body_lines {
                if line.is_empty() {
                    out.push(">".to_string());
                } else {
                    out.push(format!("> {line}"));
                }
            }
        }
        (Some(hdr), true) => {
            out.push(format!("> {}", hdr.trim_end_matches('：').trim_end_matches(':')));
        }
        (None, false) => {
            for line in clean_body.split('\n') {
                if line.is_empty() {
                    out.push(">".to_string());
                } else {
                    out.push(format!("> {line}"));
                }
            }
        }
        (None, true) => {}
    }

    for media in media_lines {
        if !out.is_empty() {
            out.push(">".to_string());
        }
        out.push(format!("> {media}"));
    }

    out.join("\n")
}

/// Formats a Twitter/X tweet JSON object (from `bookmarks`, `likes`, `search`, or `thread`)
/// into rich Markdown preserving paragraphs, hard breaks, richtext bold/italic, expanded `t.co`
/// links, photo/video-poster attachments, X Article preview, quoted tweet blockquote + images,
/// and non-redundant link cards.
pub fn format_twitter_tweet_markdown(row: &Map<String, Value>) -> String {
    let quoted = row.get("quoted_tweet").and_then(Value::as_object);
    let quoted_url = quoted.and_then(|q| q.get("url").and_then(Value::as_str));
    let quoted_id = quoted.and_then(|q| q.get("id").and_then(Value::as_str));

    let (body, inlined_urls, inlined_photo_count) =
        format_twitter_text_core(row, quoted_url, quoted_id);
    let media_lines = collect_twitter_media_markdown(row, &inlined_urls, inlined_photo_count);
    let mut sections = Vec::new();

    let article_obj = row.get("article_preview").and_then(Value::as_object);
    let article_md = row
        .get("article_markdown")
        .and_then(Value::as_str)
        .or_else(|| article_obj.and_then(|a| a.get("markdown")).and_then(Value::as_str))
        .unwrap_or("")
        .trim();
    let article_title = row
        .get("article_title")
        .and_then(Value::as_str)
        .or_else(|| article_obj.and_then(|a| a.get("title")).and_then(Value::as_str))
        .unwrap_or("")
        .trim();

    let body_is_article_stub = !article_md.is_empty()
        && (body.is_empty()
            || (!body.contains(char::is_whitespace) && body.starts_with("http"))
            || body.trim() == article_title);

    if !body.is_empty() && !body_is_article_stub {
        sections.push(body.clone());
    }

    for media in media_lines {
        if !body.contains(&media) && !article_md.contains(&media) {
            sections.push(media);
        }
    }

    // X Article full Markdown or preview (when post carries an embedded X Article)
    if !article_md.is_empty() || article_obj.is_some() {
        let art_cover = article_obj
            .and_then(|a| a.get("cover_image_url"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let art_preview = article_obj
            .and_then(|a| a.get("preview_text"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();

        let mut art_parts = Vec::new();
        if !article_title.is_empty()
            && article_title != "(Untitled)"
            && !article_md.starts_with("# ")
        {
            art_parts.push(format!("### {article_title}"));
        }
        if !art_cover.is_empty() && !article_md.contains(art_cover) {
            art_parts.push(format!("![文章封面]({art_cover})"));
        }
        if !article_md.is_empty() {
            art_parts.push(format_paragraphs_with_hard_breaks(article_md));
        } else if !art_preview.is_empty() {
            art_parts.push(format_paragraphs_with_hard_breaks(art_preview));
        }
        if !art_parts.is_empty() {
            sections.push(art_parts.join("\n\n"));
        }
    }

    // Quoted tweet as Markdown blockquote with its own images kept inside the blockquote
    if let Some(qt) = quoted {
        let qt_author = qt.get("author").and_then(Value::as_str).unwrap_or("").trim();
        let (qt_body, qt_inlined_urls, qt_inlined_photos) =
            format_twitter_text_core(qt, None, None);
        let qt_media = collect_twitter_media_markdown(qt, &qt_inlined_urls, qt_inlined_photos);
        let hdr = if !qt_author.is_empty() {
            Some(format!("**@{qt_author}**："))
        } else {
            None
        };
        let block = format_as_blockquote(hdr.as_deref(), &qt_body, &qt_media);
        if !block.is_empty() {
            sections.push(block);
        }
    }

    // Non-redundant link card preview
    if let Some(card) = row.get("card").and_then(Value::as_object) {
        let card_url = card.get("url").and_then(Value::as_str).unwrap_or("").trim();
        let card_title = card.get("title").and_then(Value::as_str).unwrap_or("").trim();
        let card_desc = card
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let card_img = card
            .get("image_url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();

        let redundant_with_article = row
            .get("has_article")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            || card_url.contains("/i/article/");
        let redundant_with_quote = !card_url.is_empty()
            && quoted_url.is_some_and(|q| card_url.eq_ignore_ascii_case(q));

        if !redundant_with_article
            && !redundant_with_quote
            && (!card_title.is_empty() || !card_desc.is_empty() || !card_img.is_empty())
        {
            let mut card_lines = Vec::new();
            if !card_title.is_empty() && !card_url.is_empty() {
                let safe = card_title.replace('[', "\\[").replace(']', "\\]");
                card_lines.push(format!("> **[{safe}]({card_url})**"));
            } else if !card_title.is_empty() {
                card_lines.push(format!("> **{card_title}**"));
            } else if !card_url.is_empty() {
                card_lines.push(format!("> {card_url}"));
            }
            if !card_desc.is_empty() {
                card_lines.push(format!("> {}", decode_html_entities(card_desc).replace('\n', " ")));
            }
            if !card_img.is_empty() && !should_skip_image_url(card_img) {
                card_lines.push(">".to_string());
                card_lines.push(format!("> ![卡片封面]({card_img})"));
            }
            if !card_lines.is_empty() {
                sections.push(card_lines.join("\n"));
            }
        }
    }

    sections.join("\n\n")
}
