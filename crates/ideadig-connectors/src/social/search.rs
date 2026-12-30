//! Active search orchestration across webcli adapters, HN Algolia, and arXiv Atom.

use std::collections::HashSet;

use chrono::Utc;
use serde_json::{Value, json};
use url::Url;
use webcli::{SearchItem, SearchQuery, WebCliError};

use super::filter_time::{
    ACTIVE_SEARCH_MAX_AGE_DAYS, ActiveSearchFilter, apply_twitter_since_operator,
    normalize_timestamp, retain_recent_unseen_search_items,
};
use super::twitter_enrich::{
    extract_twitter_card_title, extract_twitter_explicit_article_title, is_bare_url_title,
    title_from_text,
};
use super::{
    SocialConnector, append_missing_images, extract_string_list, is_media_localized_platform,
    normalize_platform, value_as_string,
};
use crate::RawFeedItem;
use crate::error::ConnectorError;
use crate::media::{format_twitter_tweet_markdown, zhihu_html_to_markdown};
use crate::rss::{FULL_TEXT_MIN_CHARS, parse_feed_bytes, strip_html};
use crate::video::enrich_youtube_items_with_subtitles;

impl SocialConnector {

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
