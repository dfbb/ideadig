use crate::config::Platform;
use crate::error::{Result, VidCliError};
use md5::{Digest, Md5};
use rdlp::Client;
use rdlp::info::{Extracted, Format, Info, Playlist, Subtitle};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use url::Url;

const DEFAULT_API_BASE: &str = "https://api.bilibili.com";
const BILIBILI_REFERER: &str = "https://www.bilibili.com/";
const WBI_CACHE_TTL: Duration = Duration::from_secs(3600);
const MAX_REDIRECT_HOPS: usize = 5;

const MIXIN_KEY_ENC_TAB: [usize; 64] = [
    46, 47, 18, 2, 53, 8, 23, 32, 15, 50, 10, 31, 58, 3, 45, 35, 27, 43, 5, 49, 33, 9, 42, 19, 29,
    28, 14, 39, 12, 38, 41, 13, 37, 48, 7, 16, 24, 55, 40, 61, 26, 17, 0, 1, 60, 51, 30, 4, 22, 25,
    54, 21, 56, 59, 6, 63, 57, 62, 11, 36, 20, 34, 44, 52,
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BilibiliTarget {
    Bvid { bvid: String, page: Option<usize> },
    Aid { aid: u64, page: Option<usize> },
    ShortLink(String),
}

#[derive(Clone)]
pub struct BilibiliExtractor {
    api_base: String,
    wbi_cache: Arc<RwLock<Option<(Instant, String)>>>,
}

impl Default for BilibiliExtractor {
    fn default() -> Self {
        Self::new()
    }
}

impl BilibiliExtractor {
    pub fn new() -> Self {
        Self::with_api_base(DEFAULT_API_BASE)
    }

    pub fn with_api_base(api_base: impl Into<String>) -> Self {
        Self {
            api_base: api_base.into().trim_end_matches('/').to_string(),
            wbi_cache: Arc::new(RwLock::new(None)),
        }
    }

    /// Parses a Bilibili URL or bare BV/av ID into a [`BilibiliTarget`].
    /// Preserves the exact Base58 case of BV IDs while normalizing only the `BV` prefix.
    pub fn parse_bilibili_url(input: &str) -> Result<BilibiliTarget> {
        parse_bilibili_url_impl(input)
    }

    /// Computes the 32-character WBI `mixin_key` from `/x/web-interface/nav`'s `img_url` and `sub_url`.
    pub fn compute_mixin_key(img_url: &str, sub_url: &str) -> Result<String> {
        compute_mixin_key_impl(img_url, sub_url)
    }

    /// Signs WBI query parameters: sorts keys ASCII, strips `[!'()*]`, percent-encodes spaces as `%20`,
    /// appends `wts`, and computes MD5 `w_rid`.
    pub fn sign_wbi_params(params: &[(&str, String)], mixin_key: &str, wts: u64) -> String {
        sign_wbi_params_impl(params, mixin_key, wts)
    }

    pub async fn extract(
        &self,
        client: &Client,
        url: &str,
        item_index: Option<usize>,
        all_pages: bool,
    ) -> Result<Extracted> {
        let target = match Self::parse_bilibili_url(url)? {
            BilibiliTarget::ShortLink(short_url) => {
                let resolved = self.resolve_short_link(client, &short_url).await?;
                Self::parse_bilibili_url(&resolved)?
            }
            other => other,
        };

        let (view_params, explicit_page) = match target {
            BilibiliTarget::Bvid { bvid, page } => (vec![("bvid", bvid)], page),
            BilibiliTarget::Aid { aid, page } => (vec![("aid", aid.to_string())], page),
            BilibiliTarget::ShortLink(_) => {
                return Err(VidCliError::InvalidUrl(format!(
                    "short link did not resolve to a Bilibili video: {url}"
                )));
            }
        };

        let view_json = self
            .api_get_json(client, "/x/web-interface/view", &view_params)
            .await?;
        let view_data = require_ok_data(&view_json, "view")?;

        let bvid = view_data
            .get("bvid")
            .and_then(Value::as_str)
            .map(canonical_bvid)
            .or_else(|| {
                view_params
                    .iter()
                    .find(|(k, _)| *k == "bvid")
                    .map(|(_, v)| v.clone())
            })
            .unwrap_or_else(|| {
                view_data
                    .get("aid")
                    .and_then(Value::as_u64)
                    .map(|a| format!("av{a}"))
                    .unwrap_or_default()
            });
        let aid = view_data.get("aid").and_then(Value::as_u64);
        let base_title = view_data
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("Bilibili video")
            .to_string();
        let uploader = view_data
            .pointer("/owner/name")
            .and_then(Value::as_str)
            .map(str::to_string);
        let total_duration = view_data.get("duration").and_then(as_f64);
        let paid_kind = detect_paid_kind(view_data);

        let pages = parse_pages(view_data, total_duration)?;
        let total_pages = pages.len();

        let selected_indices: Vec<usize> = if let Some(p) = explicit_page {
            let idx = pages
                .iter()
                .position(|pg| pg.page == p)
                .ok_or_else(|| {
                    VidCliError::InvalidUrl(format!(
                        "Bilibili page ?p={p} out of range (video has {total_pages} pages)"
                    ))
                })?;
            vec![idx]
        } else if all_pages && total_pages > 1 {
            (0..total_pages).collect()
        } else {
            let idx = item_index.unwrap_or(0);
            if idx >= total_pages {
                return Err(VidCliError::InvalidUrl(format!(
                    "Bilibili item_index {idx} out of range (video has {total_pages} pages)"
                )));
            }
            vec![idx]
        };

        let mut entries = Vec::with_capacity(selected_indices.len());
        for idx in selected_indices {
            let pg = &pages[idx];
            let info = self
                .build_page_info(
                    client,
                    &bvid,
                    aid,
                    &base_title,
                    uploader.as_deref(),
                    pg,
                    idx,
                    total_pages,
                    explicit_page.is_some(),
                    paid_kind,
                )
                .await?;
            entries.push(info);
        }

        if entries.len() == 1 {
            Ok(Extracted::Video(entries.remove(0)))
        } else {
            Ok(Extracted::Playlist(Playlist {
                id: bvid.clone(),
                title: Some(base_title),
                entries,
                webpage_url: Some(format!("https://www.bilibili.com/video/{bvid}")),
                extractor: Some("bilibili".into()),
                extractor_key: Some("Bilibili".into()),
            }))
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn build_page_info(
        &self,
        client: &Client,
        bvid: &str,
        aid: Option<u64>,
        base_title: &str,
        uploader: Option<&str>,
        pg: &BiliPage,
        entry_index: usize,
        total_entries: usize,
        explicit_page: bool,
        paid_kind: Option<&'static str>,
    ) -> Result<Info> {
        let mut play_params = Vec::with_capacity(4);
        if bvid.starts_with("BV") {
            play_params.push(("bvid", bvid.to_string()));
        } else if let Some(a) = aid {
            play_params.push(("avid", a.to_string()));
        }
        play_params.push(("cid", pg.cid.to_string()));
        play_params.push(("fnval", "4048".to_string()));
        play_params.push(("fourk", "1".to_string()));

        let play_json = self
            .wbi_get_json(client, "/x/player/wbi/playurl", &play_params)
            .await?;
        let play_code = play_json.get("code").and_then(Value::as_i64).unwrap_or(-1);
        if play_code == -10403
            && let Some(kind) = paid_kind
        {
            return Err(VidCliError::PaidContent {
                platform: Platform::Bilibili,
                kind: kind.to_string(),
                message: play_json
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("paid content requires subscription or purchase")
                    .to_string(),
            });
        }
        let play_data = require_ok_data(&play_json, "playurl")?;

        let is_preview = play_data.get("is_preview").and_then(as_truthy) == Some(true);
        if is_preview && let Some(kind) = paid_kind {
            return Err(VidCliError::PaidContent {
                platform: Platform::Bilibili,
                kind: kind.to_string(),
                message: format!(
                    "Bilibili returned preview-only stream for paid video ({kind}); account lacks access"
                ),
            });
        }

        let formats = parse_playurl_formats(play_data, paid_kind)?;

        // Fetch CC / AI subtitles from /x/player/wbi/v2
        let mut v2_params = Vec::with_capacity(2);
        if bvid.starts_with("BV") {
            v2_params.push(("bvid", bvid.to_string()));
        } else if let Some(a) = aid {
            v2_params.push(("aid", a.to_string()));
        }
        v2_params.push(("cid", pg.cid.to_string()));

        let mut manual_subs: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
        let mut auto_subs: BTreeMap<String, Vec<Subtitle>> = BTreeMap::new();
        let mut need_login_subtitle = false;
        let mut subtitle_fetch_error: Option<String> = None;

        match self
            .wbi_get_json(client, "/x/player/wbi/v2", &v2_params)
            .await
        {
            Ok(v2_json) => {
                let v2_code = v2_json.get("code").and_then(Value::as_i64).unwrap_or(-1);
                if v2_code == -101 {
                    need_login_subtitle = true;
                } else if v2_code == 0 {
                    if let Some(v2_data) = v2_json.get("data") {
                        parse_v2_subtitles(
                            v2_data,
                            &mut manual_subs,
                            &mut auto_subs,
                            &mut need_login_subtitle,
                        );
                    } else {
                        subtitle_fetch_error =
                            Some("Bilibili /x/player/wbi/v2 returned empty data".to_string());
                    }
                } else {
                    let msg = v2_json
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown error");
                    subtitle_fetch_error =
                        Some(format!("Bilibili /x/player/wbi/v2 error {v2_code}: {msg}"));
                }
            }
            Err(err) => {
                subtitle_fetch_error = Some(format!("Bilibili /x/player/wbi/v2 failed: {err}"));
            }
        }

        let title = if total_entries > 1 && !pg.part.is_empty() && pg.part != base_title {
            format!("{base_title} - P{} {}", pg.page, pg.part)
        } else {
            base_title.to_string()
        };
        let id = if total_entries > 1 {
            format!("{bvid}_p{}", pg.page)
        } else {
            bvid.to_string()
        };
        let webpage_url = if pg.page > 1 || explicit_page {
            format!("https://www.bilibili.com/video/{bvid}?p={}", pg.page)
        } else {
            format!("https://www.bilibili.com/video/{bvid}")
        };

        let mut http_headers = BTreeMap::new();
        http_headers.insert("Referer".to_string(), BILIBILI_REFERER.to_string());

        let mut extra = BTreeMap::new();
        extra.insert("total_entries".to_string(), Value::from(total_entries as u64));
        extra.insert("entry_index".to_string(), Value::from(entry_index as u64));
        extra.insert("cid".to_string(), Value::from(pg.cid));
        if need_login_subtitle && manual_subs.is_empty() && auto_subs.is_empty() {
            extra.insert("need_login_subtitle".to_string(), Value::Bool(true));
        }
        if let Some(err_msg) = subtitle_fetch_error {
            extra.insert("subtitle_fetch_error".to_string(), Value::String(err_msg));
        }

        Ok(Info {
            id,
            title,
            formats,
            uploader: uploader.map(str::to_string),
            duration: pg.duration,
            is_live: Some(false),
            webpage_url: Some(webpage_url),
            extractor: Some("bilibili".to_string()),
            extractor_key: Some("Bilibili".to_string()),
            subtitles: manual_subs,
            automatic_captions: auto_subs,
            http_headers,
            extra,
            ..Default::default()
        })
    }

    pub(crate) async fn resolve_short_link(&self, client: &Client, url: &str) -> Result<String> {
        crate::install_crypto_provider();
        let opts = client.options();
        let mut builder = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(opts.user_agent.clone())
            .timeout(opts.timeout);
        if let Some(p) = &opts.proxy {
            let proxy = reqwest::Proxy::all(rdlp::client::proxy_url(p)).map_err(|e| {
                VidCliError::Network {
                    status: None,
                    message: e.to_string(),
                }
            })?;
            builder = builder.proxy(proxy);
        }
        for (host, addr) in &opts.host_overrides {
            builder = builder.resolve(host, *addr);
        }
        let redirect_client = builder.build().map_err(|e| VidCliError::Network {
            status: None,
            message: e.to_string(),
        })?;

        let mut current =
            Url::parse(url).map_err(|_| VidCliError::InvalidUrl(url.to_string()))?;
        validate_bilibili_hop(&current)?;

        for _ in 0..MAX_REDIRECT_HOPS {
            let resp = redirect_client
                .get(current.clone())
                .send()
                .await
                .map_err(|e| VidCliError::Network {
                    status: e.status().map(|s| s.as_u16()),
                    message: e.to_string(),
                })?;

            let status = resp.status();
            if status.is_redirection() {
                let loc = resp
                    .headers()
                    .get(reqwest::header::LOCATION)
                    .and_then(|v| v.to_str().ok())
                    .ok_or_else(|| {
                        VidCliError::InvalidUrl(format!(
                            "missing Location header on redirect from {current}"
                        ))
                    })?;
                let next = current.join(loc).map_err(|_| {
                    VidCliError::InvalidUrl(format!("invalid redirect Location: {loc}"))
                })?;
                validate_bilibili_hop(&next)?;

                if matches!(
                    Self::parse_bilibili_url(next.as_str()),
                    Ok(BilibiliTarget::Bvid { .. } | BilibiliTarget::Aid { .. })
                ) {
                    return Ok(next.to_string());
                }
                current = next;
                continue;
            }

            if status.is_success() {
                if matches!(
                    Self::parse_bilibili_url(current.as_str()),
                    Ok(BilibiliTarget::Bvid { .. } | BilibiliTarget::Aid { .. })
                ) {
                    return Ok(current.to_string());
                }
                return Err(VidCliError::InvalidUrl(format!(
                    "short link did not redirect to a Bilibili video: {current}"
                )));
            }

            return Err(VidCliError::Network {
                status: Some(status.as_u16()),
                message: format!("HTTP {} resolving short link {current}", status.as_u16()),
            });
        }

        Err(VidCliError::InvalidUrl(format!(
            "exceeded {MAX_REDIRECT_HOPS} redirects resolving Bilibili short link: {url}"
        )))
    }

    async fn get_mixin_key(&self, client: &Client, force_refresh: bool) -> Result<String> {
        if !force_refresh
            && let Ok(guard) = self.wbi_cache.read()
            && let Some((ts, key)) = guard.as_ref()
            && ts.elapsed() < WBI_CACHE_TTL
        {
            return Ok(key.clone());
        }

        let nav_url = format!("{}/x/web-interface/nav", self.api_base);
        let nav: Value = self.fetch_json(client, &nav_url).await?;
        let img_url = nav
            .pointer("/data/wbi_img/img_url")
            .and_then(Value::as_str)
            .unwrap_or("");
        let sub_url = nav
            .pointer("/data/wbi_img/sub_url")
            .and_then(Value::as_str)
            .unwrap_or("");
        let key = Self::compute_mixin_key(img_url, sub_url)?;

        if let Ok(mut guard) = self.wbi_cache.write() {
            *guard = Some((Instant::now(), key.clone()));
        }
        Ok(key)
    }

    async fn api_get_json(
        &self,
        client: &Client,
        path: &str,
        params: &[(&str, String)],
    ) -> Result<Value> {
        let query = {
            let mut qs = url::form_urlencoded::Serializer::new(String::new());
            for (k, v) in params {
                qs.append_pair(k, v);
            }
            qs.finish().replace('+', "%20")
        };
        let url = if query.is_empty() {
            format!("{}{}", self.api_base, path)
        } else {
            format!("{}{}?{}", self.api_base, path, query)
        };
        self.fetch_json(client, &url).await
    }

    async fn wbi_get_json(
        &self,
        client: &Client,
        path: &str,
        params: &[(&str, String)],
    ) -> Result<Value> {
        let mixin_key = self.get_mixin_key(client, false).await?;
        let signed = Self::sign_wbi_params(params, &mixin_key, now_unix_secs());
        let url = format!("{}{}?{}", self.api_base, path, signed);
        let json = self.fetch_json(client, &url).await?;

        let code = json.get("code").and_then(Value::as_i64);
        if matches!(code, Some(-403 | -352)) {
            let fresh_key = self.get_mixin_key(client, true).await?;
            let retry_signed = Self::sign_wbi_params(params, &fresh_key, now_unix_secs());
            let retry_url = format!("{}{}?{}", self.api_base, path, retry_signed);
            return self.fetch_json(client, &retry_url).await;
        }
        Ok(json)
    }

    async fn fetch_json(&self, client: &Client, url: &str) -> Result<Value> {
        let req = client.get(url).header("Referer", BILIBILI_REFERER);
        let resp = req.send().await.map_err(|e| VidCliError::Network {
            status: e.status().map(|s| s.as_u16()),
            message: e.to_string(),
        })?;
        let status = resp.status();
        if !status.is_success() {
            return Err(VidCliError::Network {
                status: Some(status.as_u16()),
                message: format!("HTTP {} for {url}", status.as_u16()),
            });
        }
        let bytes = resp.bytes().await.map_err(|e| VidCliError::Network {
            status: e.status().map(|s| s.as_u16()),
            message: e.to_string(),
        })?;
        serde_json::from_slice(&bytes).map_err(|e| {
            VidCliError::Download(format!("invalid Bilibili JSON response from {url}: {e}"))
        })
    }
}

fn parse_bilibili_url_impl(input: &str) -> Result<BilibiliTarget> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(VidCliError::InvalidUrl(input.to_string()));
    }

    // Bare ID support (e.g. `bv1AbCdEfGhIj`, `av170001?p=2`)
    if !trimmed.contains("://") {
        let (id_part, query_part) = match trimmed.split_once('?') {
            Some((id, q)) => (id.trim_end_matches('/'), Some(q)),
            None => (trimmed.trim_end_matches('/'), None),
        };
        let page = parse_page_query(query_part)?;
        if let Some(target) = parse_video_id(id_part, page) {
            return Ok(target);
        }
        return Err(VidCliError::InvalidUrl(input.to_string()));
    }

    let parsed = Url::parse(trimmed).map_err(|_| VidCliError::InvalidUrl(input.to_string()))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(VidCliError::InvalidUrl(input.to_string()));
    }
    let host = parsed
        .host_str()
        .map(str::to_ascii_lowercase)
        .ok_or_else(|| VidCliError::InvalidUrl(input.to_string()))?;

    if matches!(host.as_str(), "b23.tv" | "www.b23.tv" | "bili2233.cn") {
        if parsed.path().trim_matches('/').is_empty() {
            return Err(VidCliError::InvalidUrl(input.to_string()));
        }
        return Ok(BilibiliTarget::ShortLink(trimmed.to_string()));
    }

    if !matches!(
        host.as_str(),
        "bilibili.com" | "www.bilibili.com" | "m.bilibili.com"
    ) {
        return Err(VidCliError::InvalidUrl(input.to_string()));
    }

    let page = parse_page_query(parsed.query())?;
    let mut segs = parsed.path().split('/').filter(|s| !s.is_empty());
    let first = segs.next();
    let second = segs.next();
    if first == Some("video")
        && let Some(id_seg) = second
        && let Some(target) = parse_video_id(id_seg, page)
    {
        return Ok(target);
    }

    Err(VidCliError::InvalidUrl(input.to_string()))
}

fn parse_video_id(seg: &str, page: Option<usize>) -> Option<BilibiliTarget> {
    let bytes = seg.as_bytes();
    if bytes.len() >= 12
        && bytes[0].eq_ignore_ascii_case(&b'b')
        && bytes[1].eq_ignore_ascii_case(&b'v')
        && bytes[2..].iter().all(u8::is_ascii_alphanumeric)
    {
        return Some(BilibiliTarget::Bvid {
            bvid: canonical_bvid(seg),
            page,
        });
    }
    if bytes.len() >= 3
        && bytes[0].eq_ignore_ascii_case(&b'a')
        && bytes[1].eq_ignore_ascii_case(&b'v')
        && bytes[2..].iter().all(u8::is_ascii_digit)
        && let Ok(aid) = seg[2..].parse::<u64>()
        && aid > 0
    {
        return Some(BilibiliTarget::Aid { aid, page });
    }
    None
}

fn canonical_bvid(id: &str) -> String {
    if id.len() >= 2 && id.as_bytes()[0..2].eq_ignore_ascii_case(b"bv") {
        format!("BV{}", &id[2..])
    } else {
        id.to_string()
    }
}

fn parse_page_query(query: Option<&str>) -> Result<Option<usize>> {
    let Some(q) = query else {
        return Ok(None);
    };
    for (k, v) in url::form_urlencoded::parse(q.as_bytes()) {
        if k == "p" {
            let trimmed = v.trim();
            if trimmed.is_empty() {
                return Err(VidCliError::InvalidUrl(format!("invalid Bilibili ?p={v}")));
            }
            let n = trimmed
                .parse::<usize>()
                .ok()
                .filter(|&n| n >= 1)
                .ok_or_else(|| VidCliError::InvalidUrl(format!("invalid Bilibili ?p={v}")))?;
            return Ok(Some(n));
        }
    }
    Ok(None)
}

fn compute_mixin_key_impl(img_url: &str, sub_url: &str) -> Result<String> {
    let img_key = extract_wbi_stem(img_url);
    let sub_key = extract_wbi_stem(sub_url);
    if img_key.is_empty() || sub_key.is_empty() {
        return Err(VidCliError::Download(
            "missing WBI img_url/sub_url key in Bilibili nav response".into(),
        ));
    }
    let raw: Vec<char> = format!("{img_key}{sub_key}").chars().collect();
    let mixin: String = MIXIN_KEY_ENC_TAB
        .iter()
        .filter_map(|&idx| raw.get(idx))
        .take(32)
        .collect();
    if mixin.len() < 32 {
        return Err(VidCliError::Download(
            "WBI key material shorter than 32 characters".into(),
        ));
    }
    Ok(mixin)
}

fn extract_wbi_stem(url: &str) -> &str {
    let file = url.rsplit('/').next().unwrap_or("");
    file.split('.').next().unwrap_or("")
}

fn sign_wbi_params_impl(params: &[(&str, String)], mixin_key: &str, wts: u64) -> String {
    let mut sorted: BTreeMap<&str, String> = BTreeMap::new();
    for (k, v) in params {
        sorted.insert(k, strip_wbi_chars(v));
    }
    sorted.insert("wts", wts.to_string());

    let mut ser = url::form_urlencoded::Serializer::new(String::new());
    for (k, v) in &sorted {
        ser.append_pair(k, v);
    }
    let query = ser.finish().replace('+', "%20");

    let mut hasher = Md5::new();
    hasher.update(query.as_bytes());
    hasher.update(mixin_key.as_bytes());
    let digest = hasher.finalize();
    let w_rid: String = digest.iter().map(|b| format!("{b:02x}")).collect();

    format!("{query}&w_rid={w_rid}")
}

fn strip_wbi_chars(val: &str) -> String {
    val.chars()
        .filter(|c| !matches!(c, '!' | '\'' | '(' | ')' | '*'))
        .collect()
}

fn validate_bilibili_hop(url: &Url) -> Result<()> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err(VidCliError::InvalidUrl(format!(
            "disallowed redirect scheme in Bilibili short link: {}",
            url.scheme()
        )));
    }
    let host = url
        .host_str()
        .map(str::to_ascii_lowercase)
        .ok_or_else(|| VidCliError::InvalidUrl(format!("redirect URL missing host: {url}")))?;
    if !is_allowed_bilibili_host(&host) {
        return Err(VidCliError::InvalidUrl(format!(
            "disallowed redirect host while resolving b23.tv: {host}"
        )));
    }
    Ok(())
}

fn is_allowed_bilibili_host(host: &str) -> bool {
    const ALLOWED: &[&str] = &["bilibili.com", "b23.tv", "bili2233.cn"];
    ALLOWED
        .iter()
        .any(|&root| host == root || host.ends_with(&format!(".{root}")))
}

struct BiliPage {
    cid: u64,
    page: usize,
    part: String,
    duration: Option<f64>,
}

fn parse_pages(view_data: &Value, fallback_duration: Option<f64>) -> Result<Vec<BiliPage>> {
    if let Some(arr) = view_data.get("pages").and_then(Value::as_array)
        && !arr.is_empty()
    {
        let mut pages = Vec::with_capacity(arr.len());
        for (i, entry) in arr.iter().enumerate() {
            let cid = entry
                .get("cid")
                .and_then(as_u64)
                .filter(|&c| c > 0)
                .ok_or_else(|| {
                    VidCliError::Download("Bilibili view API page entry missing valid cid".into())
                })?;
            let page = entry
                .get("page")
                .and_then(as_u64)
                .map(|p| p as usize)
                .filter(|&p| p >= 1)
                .unwrap_or(i + 1);
            let part = entry
                .get("part")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let duration = entry.get("duration").and_then(as_f64).or(fallback_duration);
            pages.push(BiliPage {
                cid,
                page,
                part,
                duration,
            });
        }
        return Ok(pages);
    }

    let cid = view_data
        .get("cid")
        .and_then(as_u64)
        .filter(|&c| c > 0)
        .ok_or_else(|| VidCliError::Download("Bilibili view API response missing cid".into()))?;
    Ok(vec![BiliPage {
        cid,
        page: 1,
        part: String::new(),
        duration: fallback_duration,
    }])
}

fn detect_paid_kind(view_data: &Value) -> Option<&'static str> {
    let rights = view_data.get("rights");
    if rights.and_then(|r| r.get("pay")).and_then(as_truthy) == Some(true) {
        Some("vip")
    } else if rights.and_then(|r| r.get("ugc_pay")).and_then(as_truthy) == Some(true)
        || rights.and_then(|r| r.get("arc_pay")).and_then(as_truthy) == Some(true)
    {
        Some("ugc_pay")
    } else if view_data
        .get("is_upower_exclusive")
        .and_then(as_truthy)
        == Some(true)
    {
        Some("upower")
    } else {
        None
    }
}

fn parse_playurl_formats(
    play_data: &Value,
    paid_kind: Option<&'static str>,
) -> Result<Vec<Format>> {
    let mut formats = Vec::new();
    let mut base_headers = BTreeMap::new();
    base_headers.insert("Referer".to_string(), BILIBILI_REFERER.to_string());

    // 1. Prefer data.dash.audio[] sorted highest bitrate first.
    if let Some(audio_arr) = play_data.pointer("/dash/audio").and_then(Value::as_array)
        && !audio_arr.is_empty()
    {
        let mut items: Vec<&Value> = audio_arr.iter().collect();
        items.sort_by(|a, b| {
            let bw_a = a.get("bandwidth").and_then(as_u64).unwrap_or(0);
            let bw_b = b.get("bandwidth").and_then(as_u64).unwrap_or(0);
            bw_b.cmp(&bw_a)
        });
        for item in items {
            let id = item
                .get("id")
                .and_then(as_u64)
                .map(|n| n.to_string())
                .unwrap_or_else(|| "audio".to_string());
            let abr = item
                .get("bandwidth")
                .and_then(as_f64)
                .filter(|&b| b > 0.0)
                .map(|b| b / 1000.0);
            let acodec = item
                .get("codecs")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| Some("aac".to_string()));
            let urls = collect_stream_urls(item);
            for (idx, u) in urls.into_iter().enumerate() {
                let format_id = if idx == 0 {
                    format!("dash-audio-{id}")
                } else {
                    format!("dash-audio-{id}-backup{}", idx - 1)
                };
                formats.push(Format {
                    format_id,
                    url: u,
                    ext: Some("m4a".to_string()),
                    vcodec: Some("none".to_string()),
                    acodec: acodec.clone(),
                    abr,
                    tbr: abr,
                    http_headers: base_headers.clone(),
                    ..Default::default()
                });
            }
        }
    }

    // 2. Fallback to data.dash.flac.audio ONLY when dash.audio produced no candidates.
    if formats.is_empty()
        && let Some(flac_audio) = play_data
            .pointer("/dash/flac/audio")
            .filter(|v| v.is_object())
    {
        let abr = flac_audio
            .get("bandwidth")
            .and_then(as_f64)
            .filter(|&b| b > 0.0)
            .map(|b| b / 1000.0);
        let acodec = flac_audio
            .get("codecs")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| Some("flac".to_string()));
        let urls = collect_stream_urls(flac_audio);
        for (idx, u) in urls.into_iter().enumerate() {
            let format_id = if idx == 0 {
                "dash-flac".to_string()
            } else {
                format!("dash-flac-backup{}", idx - 1)
            };
            formats.push(Format {
                format_id,
                url: u,
                // Bilibili Hi-Res dash.flac.audio is an fMP4 container, not raw .flac.
                ext: Some("m4a".to_string()),
                vcodec: Some("none".to_string()),
                acodec: acodec.clone(),
                abr,
                tbr: abr,
                http_headers: base_headers.clone(),
                ..Default::default()
            });
        }
    }

    // 3. Fallback to data.durl ONLY when durl.len() == 1 (reject multi-segment durl).
    if formats.is_empty()
        && let Some(durl) = play_data.get("durl").and_then(Value::as_array)
        && !durl.is_empty()
    {
        if durl.len() > 1 {
            return Err(VidCliError::Download(format!(
                "Bilibili playurl returned multi-segment durl ({} segments), refusing partial download",
                durl.len()
            )));
        }
        let seg = &durl[0];
        let filesize = seg.get("size").and_then(as_u64);
        let mut urls = Vec::new();
        if let Some(u) = seg.get("url").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            urls.push(u.to_string());
        }
        if let Some(backups) = seg.get("backup_url").and_then(Value::as_array) {
            for b in backups.iter().filter_map(Value::as_str) {
                if !b.is_empty() && !urls.iter().any(|existing| existing == b) {
                    urls.push(b.to_string());
                }
            }
        }
        for (idx, u) in urls.into_iter().enumerate() {
            let ext = if u.contains(".flv") { "flv" } else { "mp4" };
            let format_id = if idx == 0 {
                "durl-0".to_string()
            } else {
                format!("durl-0-backup{}", idx - 1)
            };
            formats.push(Format {
                format_id,
                url: u,
                ext: Some(ext.to_string()),
                vcodec: Some("avc1".to_string()),
                acodec: Some("aac".to_string()),
                filesize,
                http_headers: base_headers.clone(),
                ..Default::default()
            });
        }
    }

    if formats.is_empty() {
        if let Some(kind) = paid_kind {
            return Err(VidCliError::PaidContent {
                platform: Platform::Bilibili,
                kind: kind.to_string(),
                message: format!("no playable stream for paid Bilibili video ({kind})"),
            });
        }
        return Err(VidCliError::NoAudioStream(
            "Bilibili playurl returned no playable audio streams".into(),
        ));
    }

    for (idx, f) in formats.iter_mut().enumerate() {
        f.preference = Some(10_000 - idx as i64);
    }
    Ok(formats)
}

fn collect_stream_urls(item: &Value) -> Vec<String> {
    let mut urls = Vec::new();
    for key in ["baseUrl", "base_url"] {
        if let Some(u) = item
            .get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            && !urls.iter().any(|e| e == u)
        {
            urls.push(u.to_string());
        }
    }
    for key in ["backupUrl", "backup_url"] {
        if let Some(arr) = item.get(key).and_then(Value::as_array) {
            for u in arr.iter().filter_map(Value::as_str).filter(|s| !s.is_empty()) {
                if !urls.iter().any(|e| e == u) {
                    urls.push(u.to_string());
                }
            }
        }
    }
    urls
}

fn parse_v2_subtitles(
    v2_data: &Value,
    manual: &mut BTreeMap<String, Vec<Subtitle>>,
    auto: &mut BTreeMap<String, Vec<Subtitle>>,
    need_login_subtitle: &mut bool,
) {
    if v2_data
        .get("need_login_subtitle")
        .and_then(Value::as_bool)
        == Some(true)
    {
        *need_login_subtitle = true;
    }

    let Some(list) = v2_data
        .pointer("/subtitle/subtitles")
        .and_then(Value::as_array)
    else {
        return;
    };

    for track in list {
        let Some(lan) = track
            .get("lan")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let Some(raw_url) = track
            .get("subtitle_url")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let url = if let Some(rest) = raw_url.strip_prefix("//") {
            format!("https://{rest}")
        } else {
            raw_url.to_string()
        };
        let name = track
            .get("lan_doc")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let ai_type = track.get("ai_type").and_then(Value::as_i64).unwrap_or(0);
        let is_ai = ai_type > 0 || lan.to_ascii_lowercase().starts_with("ai-");

        let sub = Subtitle {
            url,
            ext: Some("json".to_string()),
            name,
        };
        if is_ai {
            auto.entry(lan.to_string()).or_default().push(sub);
        } else {
            manual.entry(lan.to_string()).or_default().push(sub);
        }
    }
}

fn require_ok_data<'a>(payload: &'a Value, label: &str) -> Result<&'a Value> {
    let code = payload
        .get("code")
        .and_then(Value::as_i64)
        .ok_or_else(|| {
            VidCliError::Download(format!("Bilibili {label} API returned malformed JSON"))
        })?;
    if code == 0 {
        return payload.get("data").ok_or_else(|| {
            VidCliError::Download(format!("Bilibili {label} API missing data field"))
        });
    }
    let message = payload
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("unknown error")
        .to_string();
    if matches!(code, -101 | -111 | -403) {
        return Err(VidCliError::AuthRequired {
            platform: Platform::Bilibili,
            message: format!("Bilibili {label} API error ({code}): {message}"),
            hint: "Log in to bilibili.com in Chrome so CDP can provide fresh SESSDATA cookies."
                .to_string(),
        });
    }
    Err(VidCliError::Download(format!(
        "Bilibili {label} API error ({code}): {message}"
    )))
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn as_truthy(v: &Value) -> Option<bool> {
    match v {
        Value::Bool(b) => Some(*b),
        Value::Number(n) => Some(n.as_i64().unwrap_or(0) != 0),
        _ => None,
    }
}

fn as_u64(v: &Value) -> Option<u64> {
    match v {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn as_f64(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}
