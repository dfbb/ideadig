use crate::RawFeedItem;
use crate::error::ConnectorError;
use reqwest::StatusCode;
use reqwest::header::{ETAG, IF_MODIFIED_SINCE, IF_NONE_MATCH, LAST_MODIFIED};
use serde::{Deserialize, Serialize};
use std::time::Duration;

pub const DEFAULT_RSS_TIMEOUT_SECS: u64 = 60;
pub const FULL_TEXT_MIN_CHARS: usize = 300;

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
}

impl RssConnector {
    pub fn new() -> Result<Self, ConnectorError> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(DEFAULT_RSS_TIMEOUT_SECS))
            .user_agent("IdeaDig/0.1 (+https://ideadig.local)")
            .build()?;
        Ok(Self { client })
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

        Ok(RssFetchResult {
            items,
            etag: resp_etag,
            last_modified: resp_last_modified,
            not_modified: false,
        })
    }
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

        let published_at = entry
            .published
            .or(entry.updated)
            .map(|dt| dt.timestamp().to_string());

        let raw_content = entry
            .content
            .as_ref()
            .and_then(|c| c.body.as_deref())
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                entry
                    .summary
                    .as_ref()
                    .map(|s| s.content.as_str())
                    .filter(|s| !s.trim().is_empty())
            })
            .unwrap_or("");

        let content = strip_html(raw_content);
        let needs_full_text = content.chars().count() < FULL_TEXT_MIN_CHARS;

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

    let decoded = out
        .replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&amp;", "&");

    decoded.split_whitespace().collect::<Vec<_>>().join(" ")
}
