//! Bookmark stream sync, early-stop pagination, and dual-stream merging.

use std::collections::HashSet;

use chrono::DateTime;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use webcli::WebCliError;

use super::filter_time::{iso_sort_key, normalize_timestamp};
use super::twitter_enrich::{
    extract_twitter_card_title, extract_twitter_explicit_article_title, is_bare_url_title,
    title_from_text,
};
use super::{
    SocialConnector, append_missing_images, extract_rows, extract_string_list,
    is_media_localized_platform, normalize_platform, value_as_string,
};
use crate::RawFeedItem;
use crate::error::ConnectorError;
use crate::media::{format_twitter_tweet_markdown, zhihu_html_to_markdown};
use crate::rss::FULL_TEXT_MIN_CHARS;

pub const MAX_BOOKMARKS_PER_PLATFORM: usize = 500;
pub const BOOKMARK_EARLY_STOP_CONSECUTIVE_SEEN: usize = 5;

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


impl SocialConnector {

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
