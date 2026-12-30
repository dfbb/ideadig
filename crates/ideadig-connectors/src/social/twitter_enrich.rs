//! URL-titled Twitter/X item detection, t.co resolution, and linked webpage enrichment.

use std::collections::HashSet;
use std::sync::OnceLock;

use serde_json::{Map, Value, json};
use url::Url;
use webcli::ReadTarget;

use super::hydrate::{extract_twitter_article_markdown, extract_twitter_status_id};
use super::search::is_youtube_url;
use super::{SocialConnector, extract_rows, value_as_string};
use crate::RawFeedItem;
use crate::media::infer_platform_from_url;
use crate::rss::strip_html;

pub(super) fn extract_twitter_explicit_article_title(row: &Map<String, Value>) -> Option<String> {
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

pub(super) fn extract_twitter_card_title(row: &Map<String, Value>) -> Option<String> {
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

pub(super) fn title_from_text(text: &str, author: Option<&str>, fallback_url: &str) -> String {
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
