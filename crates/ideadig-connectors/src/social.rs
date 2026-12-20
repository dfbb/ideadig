use crate::RawFeedItem;
use crate::adapters::materialize_tier1_adapters;
use crate::error::ConnectorError;
use crate::rss::{FULL_TEXT_MIN_CHARS, parse_feed_bytes, strip_html};
use chrono::DateTime;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Duration;
use url::Url;
use webcli::{
    AccessPolicy, AuthLoginOptions, AuthLoginResult, AuthStatusMode, AuthStatusOptions,
    AuthStatusRow, BridgeStatus, Comment, CommentsQuery, CommentsTarget, FsPolicy, ReadTarget,
    SearchItem, SearchQuery, WebCli, WebCliError, WindowMode,
};

pub const MAX_BOOKMARKS_PER_PLATFORM: usize = 500;
pub const BOOKMARK_EARLY_STOP_CONSECUTIVE_SEEN: usize = 5;
const HTTP_TIMEOUT_SECS: u64 = 60;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BookmarkSyncReport {
    pub platform: String,
    pub items: Vec<RawFeedItem>,
    pub skipped_unsupported: usize,
    pub truncated_at_cap: bool,
}

#[derive(Clone)]
pub struct SocialConnector {
    webcli: WebCli,
    http: reqwest::Client,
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

impl SocialConnector {
    pub fn new(state_dir: PathBuf, adapters_dir: PathBuf) -> Result<Self, ConnectorError> {
        materialize_tier1_adapters(&adapters_dir)?;
        let webcli = WebCli::builder()
            .access_policy(AccessPolicy::ReadOnly)
            .window_mode(WindowMode::Background)
            .fs_policy(FsPolicy::NoDiskIo)
            .state_dir(state_dir)
            .external_adapters_dir(adapters_dir)
            .build()?;

        let http = build_http_client()?;
        Ok(Self { webcli, http })
    }

    pub fn with_webcli(webcli: WebCli) -> Self {
        let http = build_http_client().unwrap_or_else(|_| reqwest::Client::new());
        Self { webcli, http }
    }

    pub fn webcli(&self) -> &WebCli {
        &self.webcli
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
            },
        }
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
            ..Default::default()
        };
        Ok(self.webcli.auth_status(opts).await?)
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
        let normalized = normalize_platform(platform);
        let effective_limit = limit.clamp(1, 100);

        match normalized.as_str() {
            "hackernews" => match self.search_hn_algolia(query, effective_limit).await {
                Ok(items) => Ok(items),
                Err(err) => {
                    tracing::warn!(error = %err, "HN Algolia direct API failed; falling back to webcli");
                    self.search_via_webcli("hackernews", query, effective_limit)
                        .await
                }
            },
            "arxiv" => match self.search_arxiv_atom(query, effective_limit).await {
                Ok(items) => Ok(items),
                Err(err) => {
                    tracing::warn!(error = %err, "arXiv Atom direct API failed; falling back to webcli");
                    self.search_via_webcli("arxiv", query, effective_limit)
                        .await
                }
            },
            site => self.search_via_webcli(site, query, effective_limit).await,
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
            });
        }

        let (raw_items, skipped_unsupported) = match normalized.as_str() {
            "twitter" => (self.fetch_twitter_bookmarks(cap).await?, 0),
            "weibo" => (self.fetch_weibo_favorites(cap).await?, 0),
            "reddit" => (self.fetch_reddit_saved(cap).await?, 0),
            "zhihu" => self.fetch_zhihu_bookmarks(cap, seen_ids).await?,
            other => {
                return Err(ConnectorError::Unsupported(format!(
                    "bookmark sync is not supported for platform '{other}'"
                )));
            }
        };

        let raw_count = raw_items.len();
        let (items, early_truncated) = apply_bookmark_early_stop(raw_items, seen_ids, cap);
        let truncated_at_cap =
            early_truncated || (requested_over_cap && (raw_count >= cap || items.len() >= cap));

        Ok(BookmarkSyncReport {
            platform: normalized,
            items,
            skipped_unsupported,
            truncated_at_cap,
        })
    }

    pub async fn hydrate_full_text(
        &self,
        url: &str,
        platform: &str,
    ) -> Result<String, ConnectorError> {
        let normalized = normalize_platform(platform);
        if normalized == "youtube" || is_youtube_url(url) {
            return self.hydrate_youtube_text(url).await;
        }

        let detail = self
            .webcli
            .read(ReadTarget::Url {
                url: url.to_string(),
                profile: None,
            })
            .await?;

        if !detail.markdown.trim().is_empty() {
            Ok(detail.markdown)
        } else {
            Ok(detail.plain_text)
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

    async fn search_via_webcli(
        &self,
        site: &str,
        query: &str,
        limit: usize,
    ) -> Result<Vec<RawFeedItem>, ConnectorError> {
        let mut sq = SearchQuery::new(site, query);
        sq.limit = Some(limit.min(u32::MAX as usize) as u32);

        match self.webcli.search(sq).await {
            Ok(res) => Ok(res
                .items
                .into_iter()
                .map(|item| map_search_item(site, item))
                .collect()),
            Err(WebCliError::EmptyResult { .. }) => Ok(Vec::new()),
            Err(err) => Err(err.into()),
        }
    }

    async fn search_hn_algolia(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<RawFeedItem>, ConnectorError> {
        let mut url = Url::parse("https://hn.algolia.com/api/v1/search_by_date")
            .map_err(|e| ConnectorError::Other(e.to_string()))?;
        url.query_pairs_mut()
            .append_pair("query", query)
            .append_pair("tags", "story")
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
            let published_at = value_as_string(hit.get("created_at")).filter(|t| !t.is_empty());
            let content = value_as_string(hit.get("story_text"))
                .map(|s| strip_html(&s))
                .unwrap_or_default();
            let needs_full_text = content.chars().count() < FULL_TEXT_MIN_CHARS;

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

        Ok(items)
    }

    async fn search_arxiv_atom(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<RawFeedItem>, ConnectorError> {
        let mut url = Url::parse("https://export.arxiv.org/api/query")
            .map_err(|e| ConnectorError::Other(e.to_string()))?;
        url.query_pairs_mut()
            .append_pair("search_query", &format!("all:{query}"))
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
        for item in &mut items {
            // arXiv Atom feeds already carry full paper abstracts; PDF parsing is on-demand.
            item.needs_full_text = false;
        }
        Ok(items)
    }

    async fn fetch_twitter_bookmarks(&self, cap: usize) -> Result<Vec<RawFeedItem>, ConnectorError> {
        let res = match self
            .webcli
            .call("twitter", "bookmarks", json!({ "limit": cap }))
            .await
        {
            Ok(res) => res,
            Err(WebCliError::EmptyResult { .. }) => return Ok(Vec::new()),
            Err(err) => return Err(err.into()),
        };

        let rows = extract_rows(&res.data);
        let mut items = Vec::with_capacity(rows.len());
        for row in rows {
            let url = value_as_string(row.get("url")).unwrap_or_default();
            let external_id = value_as_string(row.get("id"))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| url.clone());
            if external_id.is_empty() && url.is_empty() {
                continue;
            }
            let content = value_as_string(row.get("text")).unwrap_or_default();
            let author = value_as_string(row.get("author"))
                .or_else(|| value_as_string(row.get("name")))
                .filter(|s| !s.is_empty());
            let title = title_from_text(&content, author.as_deref(), &url);
            let published_at = value_as_string(row.get("created_at")).filter(|s| !s.is_empty());
            let needs_full_text = content.chars().count() < FULL_TEXT_MIN_CHARS;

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
        Ok(items)
    }

    async fn fetch_weibo_favorites(&self, cap: usize) -> Result<Vec<RawFeedItem>, ConnectorError> {
        let res = match self
            .webcli
            .call("weibo", "favorites", json!({ "limit": cap }))
            .await
        {
            Ok(res) => res,
            Err(WebCliError::EmptyResult { .. }) => return Ok(Vec::new()),
            Err(err) => return Err(err.into()),
        };

        let rows = extract_rows(&res.data);
        let mut items = Vec::with_capacity(rows.len());
        for row in rows {
            let url = value_as_string(row.get("url")).unwrap_or_default();
            let external_id = value_as_string(row.get("id"))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| url.clone());
            if external_id.is_empty() && url.is_empty() {
                continue;
            }
            let content = value_as_string(row.get("text")).unwrap_or_default();
            let author = value_as_string(row.get("author")).filter(|s| !s.is_empty());
            let title = title_from_text(&content, author.as_deref(), &url);
            let published_at = value_as_string(row.get("time"))
                .or_else(|| value_as_string(row.get("created_at")))
                .filter(|s| !s.is_empty());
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
        Ok(items)
    }

    async fn fetch_reddit_saved(&self, cap: usize) -> Result<Vec<RawFeedItem>, ConnectorError> {
        let res = match self
            .webcli
            .call("reddit", "saved", json!({ "limit": cap }))
            .await
        {
            Ok(res) => res,
            Err(WebCliError::EmptyResult { .. }) => return Ok(Vec::new()),
            Err(err) => return Err(err.into()),
        };

        let rows = extract_rows(&res.data);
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
        Ok(items)
    }

    async fn fetch_zhihu_bookmarks(
        &self,
        cap: usize,
        seen_ids: &HashSet<String>,
    ) -> Result<(Vec<RawFeedItem>, usize), ConnectorError> {
        let collections_res = match self
            .webcli
            .call("zhihu", "collections", json!({ "limit": 50 }))
            .await
        {
            Ok(res) => res,
            Err(WebCliError::EmptyResult { .. }) => return Ok((Vec::new(), 0)),
            Err(err) => return Err(err.into()),
        };

        let collection_ids: Vec<String> = extract_rows(&collections_res.data)
            .into_iter()
            .filter_map(|row| {
                value_as_string(row.get("collection_id"))
                    .or_else(|| value_as_string(row.get("id")))
                    .filter(|s| !s.is_empty())
            })
            .collect();

        let mut all_items = Vec::new();
        let mut skipped_unsupported = 0usize;
        let mut consecutive_seen = 0usize;

        for cid in collection_ids {
            if all_items.len() >= cap {
                break;
            }
            let remaining = cap.saturating_sub(all_items.len());
            let res = match self
                .webcli
                .call(
                    "zhihu",
                    "collection",
                    json!({ "id": cid, "offset": 0, "limit": remaining }),
                )
                .await
            {
                Ok(res) => res,
                Err(WebCliError::EmptyResult { .. }) => continue,
                Err(err) => return Err(err.into()),
            };

            skipped_unsupported += parse_skipped_unsupported(&res.warnings, &res.data);

            for row in extract_rows(&res.data) {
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
                let content = value_as_string(row.get("content"))
                    .filter(|s| !s.trim().is_empty())
                    .or_else(|| value_as_string(row.get("excerpt")))
                    .unwrap_or_default();
                let needs_full_text = content.chars().count() < FULL_TEXT_MIN_CHARS;

                if seen_ids.contains(&external_id) {
                    consecutive_seen += 1;
                } else {
                    consecutive_seen = 0;
                }

                all_items.push(RawFeedItem {
                    external_id,
                    url,
                    title,
                    author,
                    platform: "zhihu".to_string(),
                    published_at: None,
                    content,
                    is_bookmark: true,
                    needs_full_text,
                });

                if consecutive_seen >= BOOKMARK_EARLY_STOP_CONSECUTIVE_SEEN
                    || all_items.len() >= cap
                {
                    break;
                }
            }

            if consecutive_seen >= BOOKMARK_EARLY_STOP_CONSECUTIVE_SEEN {
                break;
            }
        }

        Ok((all_items, skipped_unsupported))
    }

    async fn hydrate_youtube_text(&self, url: &str) -> Result<String, ConnectorError> {
        let mut sections = Vec::new();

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
                if !transcript.is_empty() {
                    sections.push(transcript);
                }
            }
            Err(WebCliError::EmptyResult { .. }) => {}
            Err(err) => {
                tracing::debug!(error = %err, url, "youtube/transcript unavailable; falling back to youtube/video metadata");
            }
        }

        if sections.is_empty() {
            let meta_res = self
                .webcli
                .call("youtube", "video", json!({ "url": url }))
                .await?;
            let meta_text = extract_youtube_video_text(&meta_res.data);
            if !meta_text.is_empty() {
                sections.push(meta_text);
            }
        }

        Ok(sections.join("\n\n"))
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

fn is_youtube_url(raw: &str) -> bool {
    Url::parse(raw)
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
    let content = item.snippet.unwrap_or_default();
    let title = item
        .title
        .filter(|t| !t.trim().is_empty())
        .unwrap_or_else(|| title_from_text(&content, item.author.as_deref(), &url));
    let needs_full_text =
        platform == "youtube" || content.chars().count() < FULL_TEXT_MIN_CHARS;

    RawFeedItem {
        external_id,
        url,
        title,
        author: item.author,
        platform: platform.to_string(),
        published_at: item.published_at,
        content,
        is_bookmark: false,
        needs_full_text,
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

fn title_from_text(text: &str, author: Option<&str>, fallback_url: &str) -> String {
    let first_line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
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

fn extract_youtube_video_text(data: &Value) -> String {
    let mut title = String::new();
    let mut channel = String::new();
    let mut description = String::new();

    for row in extract_rows(data) {
        let Some(field) = row.get("field").and_then(Value::as_str) else {
            continue;
        };
        let val = value_as_string(row.get("value")).unwrap_or_default();
        match field {
            "title" => title = val,
            "channel" => channel = val,
            "description" => description = val,
            _ => {}
        }
    }

    let mut parts = Vec::new();
    if !title.is_empty() {
        parts.push(title);
    }
    if !channel.is_empty() {
        parts.push(format!("Channel: {channel}"));
    }
    if !description.is_empty() {
        parts.push(description);
    }
    parts.join("\n\n")
}
