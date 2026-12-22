//! XiaoHongShu / RedNote video notes (port of yt-dlp `XiaoHongShuIE`).
//!
//! One page request: `window.__INITIAL_STATE__` -> `note.noteDetailMap[id].note`.
//! `xhslink.com` short links are followed and the final page is reused.
//! Notes need a valid `xsec_token` in the URL (share links have one); outside
//! mainland China xiaohongshu.com redirects to rednote.com, which shows a
//! 404 page (error_code 300031) for missing/expired tokens.

use crate::client::Client;
use crate::error::{Error, Result};
use crate::info::{Extracted, Format, Info, Thumbnail};
use crate::utils::{Pick, og_search, parse_json_prefix, title_from_text};
use regex_lite::Regex;
use serde_json::Value;
use std::sync::LazyLock;

const KEY: &str = "XiaoHongShu";
const MOBILE_UA: &str =
    "Mozilla/5.0 (iPhone; CPU iPhone OS 17_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.0 Mobile/15E148 Safari/604.1";

crate::extractor!(
    IE,
    "XiaoHongShu",
    r"^https?://(?:(?:www\.)?(?:xiaohongshu|rednote)\.com/(?:explore|discovery/item)/(?P<id>[\da-f]+)|xhslink\.com/)",
    extract
);

static ID_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:xiaohongshu|rednote)\.com/(?:explore|discovery/item)/([\da-f]+)").unwrap());

fn is_blocked_url(url: &str) -> bool {
    url.contains("/404") || url.contains("/login") || url.contains("/website-login/")
}

fn extract_note_from_state<'a>(state: &'a Value, id: &str) -> Option<&'a Value> {
    if let Some(note) = state
        .pointer(&format!("/note/noteDetailMap/{id}/note"))
        .filter(|n| n.as_object().is_some_and(|o| !o.is_empty()))
    {
        return Some(note);
    }
    state
        .pointer("/noteData/data/noteData")
        .filter(|n| n.as_object().is_some_and(|o| !o.is_empty()))
        .filter(|n| n.str_at("/noteId").is_none_or(|nid| nid.is_empty() || nid == id))
}

async fn fetch_xhs_page(c: &Client, url: &str, mobile: bool) -> Result<(String, String)> {
    let mut req = c.get(url);
    if mobile {
        req = req
            .header("User-Agent", MOBILE_UA)
            .header("Accept", "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8");
    }
    let resp = c.send(req).await?;
    let final_url = resp.url().to_string();
    let webpage = resp.text().await?;
    Ok((final_url, webpage))
}

fn parse_xhs_page(url: &str, final_url: &str, webpage: &str) -> Result<(String, Value)> {
    if is_blocked_url(final_url) {
        let msg = crate::utils::query_param(final_url, "error_msg").unwrap_or_default();
        return Err(Error::login(
            KEY,
            format!(
                "note not viewable anonymously ({}{msg}); use a share link with a fresh xsec_token, or cookies",
                if final_url.contains("/404") { "site returned 404 " } else { "redirected to login " }
            ),
        ));
    }
    let id = crate::extractor::match_url(&IE, url)
        .and_then(|m| m.name("id").map(|x| x.as_str().to_string()))
        .or_else(|| ID_RE.captures(final_url).map(|m| m[1].to_string()))
        .ok_or_else(|| Error::extract(KEY, format!("unable to extract note id from {final_url}")))?;

    let state = initial_state(webpage).ok_or_else(|| Error::extract(KEY, "unable to extract initial state"))?;
    let note = extract_note_from_state(&state, &id)
        .ok_or_else(|| Error::login(KEY, "note data missing (deleted, or xsec_token missing/expired)"))?;
    Ok((id, note.clone()))
}

async fn extract(c: &Client, url: &str) -> Result<Extracted> {
    c.debug(&format!("GET {url}"));
    let (final_url, mut webpage) = fetch_xhs_page(c, url, false).await?;
    let (id, note) = match parse_xhs_page(url, &final_url, &webpage) {
        Ok(ok) => ok,
        Err(first_err) => {
            c.debug(&format!("[{KEY}] desktop page failed ({first_err}); retrying with mobile UA"));
            match fetch_xhs_page(c, url, true).await {
                Ok((mob_url, mob_html)) => match parse_xhs_page(url, &mob_url, &mob_html) {
                    Ok(ok) => {
                        webpage = mob_html;
                        ok
                    }
                    Err(_) => return Err(first_err),
                },
                Err(_) => return Err(first_err),
            }
        }
    };

    let mut info = note_to_info(&note, &id);
    if info.title.is_empty() {
        info.title = og_search(&webpage, "og:title")
            .unwrap_or_else(|| title_from_text(info.description.as_deref().unwrap_or(""), &format!("xiaohongshu video #{id}")));
    }

    // original upload, if the CDN serves it (GET without reading the body, like yt-dlp)
    if let Some(key) = note.str_at("/video/consumer/originVideoKey") {
        let u = format!("https://sns-video-bd.xhscdn.com/{key}");
        match c.send(c.get(&u)).await {
            Ok(r) => {
                let ext = r
                    .headers()
                    .get("content-type")
                    .and_then(|v| v.to_str().ok())
                    .and_then(crate::utils::mimetype_to_ext)
                    .unwrap_or("mp4");
                info.formats.push(Format {
                    format_id: "direct".into(),
                    ext: Some(ext.into()),
                    filesize: r.content_length(),
                    url: r.url().to_string(),
                    quality: Some(1.0),
                    ..Default::default()
                });
            }
            Err(e) => c.debug(&format!("[{KEY}] original video not available: {e}")),
        }
    }
    if info.formats.is_empty() {
        return Err(Error::FormatNotAvailable("no video formats found (image-only note?)".into()));
    }
    Ok(Extracted::Video(info))
}

/// `window.__INITIAL_STATE__ = {...}` with JS `undefined` turned into `null`.
fn initial_state(html: &str) -> Option<Value> {
    let re = Regex::new(r"window\.__INITIAL_STATE__\s*=\s*").ok()?;
    let start = re.find(html)?.end();
    let rest = &html[start..];
    let end = crate::utils::json_prefix_end(rest)?;
    parse_json_prefix(&undefined_to_null(&rest[..end]))
}

/// Replace bare `undefined` (outside strings) with `null`.
fn undefined_to_null(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let (mut in_str, mut esc) = (false, false);
    let mut i = 0;
    let b = s.as_bytes();
    while i < b.len() {
        let ch = b[i];
        if in_str {
            if esc {
                esc = false;
            } else if ch == b'\\' {
                esc = true;
            } else if ch == b'"' {
                in_str = false;
            }
        } else if ch == b'"' {
            in_str = true;
        } else if s[i..].starts_with("undefined") && (i == 0 || !b[i - 1].is_ascii_alphanumeric()) {
            out.push_str("null");
            i += "undefined".len();
            continue;
        }
        // copy one UTF-8 char
        let len = s[i..].chars().next().map_or(1, char::len_utf8);
        out.push_str(&s[i..i + len]);
        i += len;
    }
    out
}

fn note_to_info(note: &Value, id: &str) -> Info {
    let mut info = Info {
        id: id.to_string(),
        title: note.str_at("/title").unwrap_or_default(),
        description: note.str_at("/desc"),
        tags: note.arr_at("/tagList").iter().filter_map(|t| t.str_at("/name")).collect(),
        uploader_id: note.str_at("/user/userId"),
        uploader: note.str_at("/user/nickname"),
        timestamp: note.f64_at("/time").map(|ms| (ms / 1000.0) as i64),
        ..Default::default()
    };
    if let Some(stream) = note.pointer("/video/media/stream").and_then(Value::as_object) {
        for (codec, items) in stream {
            for (i, s) in items.as_array().map(Vec::as_slice).unwrap_or(&[]).iter().enumerate() {
                let kbps = |k: &str| s.u64_at(k).map(|b| (b / 1000) as f64).filter(|b| *b > 0.0);
                let base = Format {
                    fps: s.f64_at("/fps").filter(|f| *f > 0.0),
                    width: s.u32_at("/width"),
                    height: s.u32_at("/height"),
                    vcodec: s.str_at("/videoCodec"),
                    acodec: s.str_at("/audioCodec"),
                    abr: kbps("/audioBitrate"),
                    vbr: kbps("/videoBitrate"),
                    tbr: kbps("/avgBitrate"),
                    audio_channels: s.u32_at("/audioChannels"),
                    filesize: s.u64_at("/size").filter(|n| *n > 0),
                    format_note: s.str_at("/qualityType"),
                    ..Default::default()
                };
                if info.duration.is_none() {
                    info.duration = s.f64_at("/duration").filter(|d| *d > 0.0).map(|ms| ms / 1000.0);
                }
                let fid = format!("{codec}-{}", s.str_at("/qualityType").unwrap_or_else(|| i.to_string()));
                // backups first: on equal quality the later (master) format wins
                for (n, u) in s.arr_at("/backupUrls").iter().filter_map(Value::as_str).enumerate() {
                    if u.starts_with("http") {
                        info.formats.push(Format { format_id: format!("{fid}-backup{n}"), url: u.to_string(), ..base.clone() });
                    }
                }
                if let Some(u) = s.str_at("/masterUrl").filter(|u| u.starts_with("http")) {
                    info.formats.push(Format { format_id: fid, url: u, ..base });
                }
            }
        }
    }
    for img in note.arr_at("/imageList") {
        for k in ["/urlDefault", "/urlPre"] {
            if let Some(u) = img.str_at(k).filter(|u| u.starts_with("http")) {
                info.thumbnails.push(Thumbnail { url: u, width: img.u32_at("/width"), height: img.u32_at("/height"), ..Default::default() });
            }
        }
    }
    info
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_state() {
        let html = r##"<script>window.__INITIAL_STATE__={"a":undefined,"s":"undefined x","note":{"noteDetailMap":{"abc1":{"note":{"title":"T","desc":"#a[话题]#","time":1700000000000,"tagList":[{"name":"a"}],"user":{"userId":"u1","nickname":"N"},
"imageList":[{"urlDefault":"https://i/d.jpg","urlPre":"https://i/p.jpg","width":1080,"height":1920}],
"video":{"media":{"stream":{"h264":[{"masterUrl":"https://v/a.mp4","backupUrls":["https://v2/a.mp4"],"width":1080,"height":1920,"fps":30,"videoCodec":"h264","audioCodec":"aac","avgBitrate":1500000,"size":123,"duration":101726,"qualityType":"HD"}],"h265":[],"av1":[]}}}}}}}}</script>"##;
        let state = initial_state(html).unwrap();
        assert!(state["a"].is_null());
        assert_eq!(state["s"], "undefined x");
        let note = state.pointer("/note/noteDetailMap/abc1/note").unwrap();
        let info = note_to_info(note, "abc1");
        assert_eq!(info.title, "T");
        assert_eq!(info.tags, vec!["a"]);
        assert_eq!(info.duration, Some(101.726));
        assert_eq!(info.timestamp, Some(1700000000));
        assert_eq!(info.formats.len(), 2);
        let f = &info.formats[1];
        assert_eq!((f.format_id.as_str(), f.tbr, f.height, f.vcodec.as_deref()), ("h264-HD", Some(1500.0), Some(1920), Some("h264")));
        assert_eq!(info.thumbnails.len(), 2);
    }

    #[test]
    fn urls() {
        assert!(crate::extractor::match_url(&IE, "https://xhslink.com/a/AbCd").is_some());
        let m = crate::extractor::match_url(&IE, "https://www.rednote.com/explore/6411cf99000000001300b6d9?xsec_token=x").unwrap();
        assert_eq!(&m["id"], "6411cf99000000001300b6d9");
    }

    #[test]
    fn vidcli_parse_mobile_note_data() {
        let html = r##"<script>window.__INITIAL_STATE__={"noteData":{"data":{"noteData":{"noteId":"abc1","title":"","desc":"demo","time":1700000000000,"video":{"media":{"stream":{"h265":[{"masterUrl":"http://v/h265.mp4","audioCodec":"aac","videoCodec":"hevc","size":1845731,"duration":12367,"qualityType":"HD"}]}}}}}}}</script>"##;
        let state = initial_state(html).unwrap();
        assert!(extract_note_from_state(&state, "wrong").is_none());
        let note = extract_note_from_state(&state, "abc1").expect("mobile noteData");
        let info = note_to_info(note, "abc1");
        assert_eq!(info.formats.len(), 1);
        assert_eq!(info.formats[0].format_id, "h265-HD");
        assert_eq!(info.formats[0].acodec.as_deref(), Some("aac"));
        assert!(is_blocked_url("https://www.xiaohongshu.com/website-login/captcha?x=1"));
    }
}
