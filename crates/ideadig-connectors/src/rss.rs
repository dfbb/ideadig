use crate::RawFeedItem;
use crate::error::ConnectorError;
use reqwest::StatusCode;
use reqwest::header::{ETAG, IF_MODIFIED_SINCE, IF_NONE_MATCH, LAST_MODIFIED};
use serde::{Deserialize, Serialize};
use std::time::Duration;

pub const DEFAULT_RSS_TIMEOUT_SECS: u64 = 60;
pub const DEFAULT_RSS_CONNECT_TIMEOUT_SECS: u64 = 15;
pub const FULL_TEXT_MIN_CHARS: usize = 300;
pub const MAX_INLINE_RSS_YOUTUBE_SUBTITLE_ITEMS: usize = 15;
pub const MAX_RSS_ENTRY_AGE_DAYS: i64 = 30;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RssFetchResult {
    pub items: Vec<RawFeedItem>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub not_modified: bool,
}

#[derive(Clone)]
pub struct RssConnector {
    client: reqwest::Client,
    vidcli: vidcli::VidCli,
}

impl RssConnector {
    pub fn new() -> Result<Self, ConnectorError> {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(DEFAULT_RSS_CONNECT_TIMEOUT_SECS))
            .timeout(Duration::from_secs(DEFAULT_RSS_TIMEOUT_SECS))
            .user_agent("IdeaDig/0.1 (+https://ideadig.local)")
            .build()?;
        let vidcli = crate::video::build_default_vidcli(None)?;
        Ok(Self { client, vidcli })
    }

    pub async fn fetch_feed(
        &self,
        url: &str,
        etag: Option<&str>,
        last_modified: Option<&str>,
    ) -> Result<RssFetchResult, ConnectorError> {
        let mut req = self.client.get(url);
        if let Some(tag) = etag.filter(|s| !s.trim().is_empty()) {
            req = req.header(IF_NONE_MATCH, tag);
        }
        if let Some(lm) = last_modified.filter(|s| !s.trim().is_empty()) {
            req = req.header(IF_MODIFIED_SINCE, lm);
        }

        let resp = req.send().await?;
        let resp_etag = resp
            .headers()
            .get(ETAG)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let resp_last_modified = resp
            .headers()
            .get(LAST_MODIFIED)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);

        if resp.status() == StatusCode::NOT_MODIFIED {
            return Ok(RssFetchResult {
                items: Vec::new(),
                etag: resp_etag.or_else(|| etag.map(str::to_string)),
                last_modified: resp_last_modified.or_else(|| last_modified.map(str::to_string)),
                not_modified: true,
            });
        }

        if !resp.status().is_success() {
            return Err(ConnectorError::HttpStatus {
                url: url.to_string(),
                status: resp.status().as_u16(),
            });
        }

        let bytes = resp.bytes().await?;
        let items = parse_feed_bytes(&bytes, url, "rss")?;
        let mut items = filter_recent_rss_items(items, chrono::Utc::now(), MAX_RSS_ENTRY_AGE_DAYS);
        crate::arxiv::enrich_arxiv_items_with_html(
            &self.client,
            &mut items,
            Some(crate::arxiv::MAX_INLINE_RSS_ARXIV_HTML_ITEMS),
        )
        .await;
        crate::video::enrich_youtube_items_with_subtitles(
            &self.vidcli,
            &mut items,
            Some(MAX_INLINE_RSS_YOUTUBE_SUBTITLE_ITEMS),
        )
        .await;

        Ok(RssFetchResult {
            items,
            etag: resp_etag,
            last_modified: resp_last_modified,
            not_modified: false,
        })
    }
}

/// Drops RSS entries whose `published_at` is strictly older than `max_age_days` before `now`.
/// Entries without a parseable `published_at` timestamp are preserved.
pub fn filter_recent_rss_items(
    items: Vec<RawFeedItem>,
    now: chrono::DateTime<chrono::Utc>,
    max_age_days: i64,
) -> Vec<RawFeedItem> {
    let max_age_secs = max_age_days.max(1) * 86_400;
    items
        .into_iter()
        .filter(|item| {
            let Some(raw) = item.published_at.as_deref() else {
                return true;
            };
            let Some(dt) = crate::social::parse_published_timestamp(raw, now) else {
                return true;
            };
            (now - dt).num_seconds() <= max_age_secs
        })
        .collect()
}

pub(crate) fn parse_feed_bytes(
    bytes: &[u8],
    feed_url: &str,
    platform: &str,
) -> Result<Vec<RawFeedItem>, ConnectorError> {
    let feed = feed_rs::parser::parse(bytes).map_err(|err| ConnectorError::FeedParse {
        url: feed_url.to_string(),
        message: err.to_string(),
    })?;

    let feed_author = feed
        .title
        .as_ref()
        .map(|t| strip_html(&t.content))
        .filter(|s| !s.is_empty());

    let mut items = Vec::with_capacity(feed.entries.len());
    for entry in feed.entries {
        let entry_url = entry
            .links
            .iter()
            .find(|l| !l.href.trim().is_empty())
            .map(|l| l.href.trim().to_string())
            .or_else(|| {
                if entry.id.starts_with("http://") || entry.id.starts_with("https://") {
                    Some(entry.id.trim().to_string())
                } else {
                    None
                }
            })
            .unwrap_or_else(|| feed_url.to_string());

        let external_id = if !entry.id.trim().is_empty() {
            entry.id.trim().to_string()
        } else {
            entry_url.clone()
        };

        let title = entry
            .title
            .as_ref()
            .map(|t| strip_html(&t.content))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| entry_url.clone());

        let author = entry
            .authors
            .iter()
            .find_map(|a| {
                a.name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            })
            .or_else(|| feed_author.clone());

        let published_at = entry.published.or(entry.updated).map(|dt| {
            chrono::DateTime::from_timestamp(dt.timestamp().as_second(), 0)
                .map(|c| c.to_rfc3339())
                .unwrap_or_else(|| dt.timestamp().to_string())
        });

        let content_body = entry
            .content
            .as_ref()
            .and_then(|c| c.body.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let summary_body = entry
            .summary
            .as_ref()
            .map(|s| s.content.trim())
            .filter(|s| !s.is_empty());
        let media_description = if content_body.is_none() && summary_body.is_none() {
            entry.media.iter().find_map(|m| {
                m.description
                    .as_ref()
                    .map(|d| d.content.trim())
                    .filter(|s| !s.is_empty())
            })
        } else {
            None
        };

        let raw_content = match (content_body, summary_body) {
            (Some(c), Some(s)) => {
                let c_chars = strip_html(c).chars().count();
                if c_chars < FULL_TEXT_MIN_CHARS && strip_html(s).chars().count() > c_chars {
                    s
                } else {
                    c
                }
            }
            (Some(c), None) => c,
            (None, Some(s)) => s,
            (None, None) => media_description.unwrap_or(""),
        };

        let plain_content = strip_html(raw_content);
        let needs_full_text = crate::social::is_youtube_url(&entry_url)
            || plain_content.chars().count() < FULL_TEXT_MIN_CHARS;
        let preserve_hard_breaks = !platform.eq_ignore_ascii_case("arxiv");
        let formatted_content =
            crate::media::rss_html_to_markdown(raw_content, Some(&entry_url), preserve_hard_breaks);
        let content = if formatted_content.is_empty() {
            plain_content
        } else {
            formatted_content
        };

        items.push(RawFeedItem {
            external_id,
            url: entry_url,
            title,
            author,
            platform: platform.to_string(),
            published_at,
            content,
            is_bookmark: false,
            needs_full_text,
        });
    }

    Ok(items)
}

pub(crate) fn strip_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_tag = false;
    for ch in input.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => {
                if in_tag {
                    in_tag = false;
                    out.push(' ');
                }
            }
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }

    let decoded = crate::media::decode_html_entities(&out);
    decoded.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_youtube_atom_extracts_media_description_and_sets_needs_full_text() {
        let long_desc = "In this deep-dive talk we walk through pure-Rust audio extraction, MPEG Layer III frame boundaries, and multilingual semantic retrieval across long-form technical videos. ".repeat(3);
        assert!(long_desc.chars().count() > FULL_TEXT_MIN_CHARS);

        let xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns:yt="http://www.youtube.com/xml/schemas/2015"
      xmlns:media="http://search.yahoo.com/mrss/"
      xmlns="http://www.w3.org/2005/Atom">
  <title>Systems Channel</title>
  <entry>
    <id>yt:video:abc123XYZ00</id>
    <title>Deep Dive into Rust Audio</title>
    <link rel="alternate" href="https://www.youtube.com/watch?v=abc123XYZ00"/>
    <author><name>Systems Channel</name></author>
    <published>2026-12-20T10:00:00+00:00</published>
    <media:group>
      <media:title>Deep Dive into Rust Audio</media:title>
      <media:content url="https://www.youtube.com/v/abc123XYZ00?version=3" type="application/x-shockwave-flash" width="640" height="390"/>
      <media:thumbnail url="https://i1.ytimg.com/vi/abc123XYZ00/hqdefault.jpg" width="480" height="360"/>
      <media:description>{long_desc}</media:description>
    </media:group>
  </entry>
</feed>"#
        );

        let items = parse_feed_bytes(
            xml.as_bytes(),
            "https://www.youtube.com/feeds/videos.xml?channel_id=UC123",
            "rss",
        )
        .expect("parse YouTube Atom feed");

        assert_eq!(items.len(), 1);
        let item = &items[0];
        assert_eq!(item.title, "Deep Dive into Rust Audio");
        assert_eq!(item.url, "https://www.youtube.com/watch?v=abc123XYZ00");
        assert!(
            item.content.contains("pure-Rust audio extraction"),
            "expected media:description fallback, got: {}",
            item.content
        );
        assert!(
            item.needs_full_text,
            "YouTube RSS items must unconditionally set needs_full_text = true until subtitles are fetched"
        );
    }

    #[test]
    fn test_filter_recent_rss_items_drops_entries_older_than_30_days() {
        use chrono::{Duration, TimeZone, Utc};

        let now = Utc.with_ymd_and_hms(2026, 12, 25, 12, 0, 0).unwrap();
        let make_item = |id: &str, published_at: Option<String>| RawFeedItem {
            external_id: id.to_string(),
            url: format!("https://example.com/{id}"),
            title: id.to_string(),
            author: None,
            platform: "rss".to_string(),
            published_at,
            content: "body".to_string(),
            is_bookmark: false,
            needs_full_text: false,
        };

        let items = vec![
            make_item("recent-5d", Some((now - Duration::days(5)).to_rfc3339())),
            make_item("boundary-30d", Some((now - Duration::days(30)).to_rfc3339())),
            make_item(
                "expired-30d-1s",
                Some((now - Duration::days(30) - Duration::seconds(1)).to_rfc3339()),
            ),
            make_item("expired-90d", Some((now - Duration::days(90)).to_rfc3339())),
            make_item("missing-date", None),
            make_item("future-2h", Some((now + Duration::hours(2)).to_rfc3339())),
        ];

        let kept = filter_recent_rss_items(items, now, MAX_RSS_ENTRY_AGE_DAYS);
        let ids: Vec<&str> = kept.iter().map(|i| i.external_id.as_str()).collect();
        assert_eq!(ids, vec!["recent-5d", "boundary-30d", "missing-date", "future-2h"]);
    }
}
