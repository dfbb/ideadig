use crate::facade::types::{Comment, ContentDetail, ContentKind, Metrics, SearchItem, SearchItemKind};
use serde_json::{Map, Value};

/// Converts HTML markup to Markdown via `htmd`, falling back to raw HTML on error.
pub fn html_to_markdown(html: &str) -> String {
    htmd::convert(html).unwrap_or_else(|_| html.to_string())
}

/// Extracts numeric `id` / `idstr` from a `weibo/post` result (either key-value row array
/// `[{ "field": "id", "value": "501234567890" }, ...]` or a JSON object `{ "id": "..." }`).
pub fn extract_weibo_numeric_id(data: &Value) -> Option<String> {
    match data {
        Value::Array(rows) => {
            for row in rows {
                let Some(obj) = row.as_object() else {
                    continue;
                };
                let field = obj.get("field").and_then(Value::as_str).unwrap_or_default();
                if field == "id" || field == "idstr" {
                    if let Some(val) = value_as_nonempty_string(obj.get("value")) {
                        return Some(val);
                    }
                }
            }
            None
        }
        Value::Object(obj) => value_as_nonempty_string(obj.get("id"))
            .or_else(|| value_as_nonempty_string(obj.get("idstr"))),
        _ => None,
    }
}

pub fn normalize_search_items(
    site: &str,
    default_kind: SearchItemKind,
    data: &Value,
) -> Vec<SearchItem> {
    let rows: Vec<&Value> = match data {
        Value::Array(arr) => arr.iter().collect(),
        Value::Object(_) => vec![data],
        _ => return Vec::new(),
    };

    rows.into_iter()
        .filter_map(|row| row.as_object().map(|obj| normalize_search_item(site, default_kind, obj, row)))
        .collect()
}

fn normalize_search_item(
    site: &str,
    default_kind: SearchItemKind,
    obj: &Map<String, Value>,
    raw: &Value,
) -> SearchItem {
    let url = first_str(obj, &["url", "note_url", "link", "share_url"]);
    let kind = refine_search_kind(site, default_kind, obj, url.as_deref());

    let id = first_str(
        obj,
        &[
            "id",
            "bvid",
            "video_id",
            "aweme_id",
            "postId",
            "post_id",
            "note_id",
            "uri",
            "handle",
            "username",
        ],
    );

    // CRITICAL (Review Focus #2): preserve FULL signed URL (e.g. XHS/Rednote ?xsec_token=...)
    // verbatim in `locator`, falling back to uri / id / handle only when URL is absent.
    let locator = url
        .clone()
        .or_else(|| first_str(obj, &["uri", "id", "bvid", "video_id", "aweme_id", "handle", "username"]))
        .unwrap_or_default();

    let title = first_str(
        obj,
        &["title", "name", "question", "desc", "text", "word", "handle", "username"],
    );
    let snippet = first_str(
        obj,
        &[
            "snippet",
            "summary",
            "abstract",
            "selftext",
            "description",
            "desc",
            "content",
            "text",
            "bio",
        ],
    );
    let author = first_str(
        obj,
        &["author", "channel", "username", "handle", "member", "screen_name"],
    );
    let published_at = first_str(
        obj,
        &[
            "published_at",
            "published",
            "publish_time",
            "created_at",
            "created_utc",
            "created",
            "time",
            "date",
            "year",
        ],
    );

    let metrics = extract_metrics(obj);
    let media = extract_media(obj);

    SearchItem {
        site: site.to_string(),
        id,
        locator,
        kind,
        title,
        snippet,
        author,
        url,
        published_at,
        metrics,
        media,
        raw: raw.clone(),
    }
}

fn refine_search_kind(
    site: &str,
    default_kind: SearchItemKind,
    obj: &Map<String, Value>,
    url: Option<&str>,
) -> SearchItemKind {
    if matches!(site, "bluesky" | "instagram") {
        return SearchItemKind::User;
    }
    if let Some(u) = url {
        if site == "zhihu" && u.contains("zhuanlan.zhihu.com") {
            return SearchItemKind::Article;
        }
    }
    if let Some(t) = first_str(obj, &["type"]) {
        match t.to_ascii_lowercase().as_str() {
            "article" | "zhuanlan" => return SearchItemKind::Article,
            "video" => return SearchItemKind::Video,
            "user" | "account" | "people" => return SearchItemKind::User,
            "topic" | "question" | "movie" | "book" | "music" => return SearchItemKind::Topic,
            "post" | "answer" | "note" => return SearchItemKind::Post,
            _ => {}
        }
    }
    default_kind
}

pub fn normalize_content_detail(
    site: &str,
    fallback_id: Option<String>,
    fallback_url: Option<String>,
    source_kind: ContentKind,
    data: &Value,
) -> ContentDetail {
    // Shape 1: [{ "field": ..., "value": ... }, ...] (xhs/note, weibo/post, bilibili/video, youtube/video)
    if let Some(kv_map) = try_as_field_value_map(data) {
        return build_detail_from_map(site, fallback_id, fallback_url, source_kind, &kv_map, vec![], data);
    }

    // Shape 2: Object (zhihu/answer-detail, zhihu/download, weixin/download, web/read, douyin/detail, v2ex/topic, douban/subject, twitter/article)
    if let Some(obj) = data.as_object() {
        return build_detail_from_map(site, fallback_id, fallback_url, source_kind, obj, vec![], data);
    }

    // Shape 3: Array of objects (reddit/read, hackernews/read, twitter/thread, zhihu/question, bluesky/thread)
    if let Some(rows) = data.as_array() {
        if rows.is_empty() {
            return ContentDetail {
                site: site.to_string(),
                id: fallback_id,
                title: None,
                author: None,
                url: fallback_url,
                published_at: None,
                markdown: String::new(),
                plain_text: String::new(),
                media: Vec::new(),
                metrics: Metrics::default(),
                comments_preview: Vec::new(),
                source_kind,
                raw: data.clone(),
            };
        }

        if site == "zhihu" && source_kind == ContentKind::Question {
            let mut md_parts = Vec::new();
            for row in rows {
                if let Some(obj) = row.as_object() {
                    let author = first_str(obj, &["author"]).unwrap_or_default();
                    let body = first_str(obj, &["content", "text"]).unwrap_or_default();
                    if !author.is_empty() {
                        md_parts.push(format!("### {author}\n\n{body}"));
                    } else if !body.is_empty() {
                        md_parts.push(body);
                    }
                }
            }
            let markdown = md_parts.join("\n\n---\n\n");
            let first = rows[0].as_object();
            let mut detail = build_detail_from_map(
                site,
                fallback_id,
                fallback_url,
                source_kind,
                first.unwrap_or(&Map::new()),
                Vec::new(),
                data,
            );
            if !markdown.is_empty() {
                detail.markdown = markdown.clone();
                detail.plain_text = markdown;
            }
            return detail;
        }

        let first = rows[0].as_object();
        let preview = if rows.len() > 1 {
            normalize_comment_slice(&rows[1..])
        } else {
            Vec::new()
        };
        if let Some(obj) = first {
            return build_detail_from_map(
                site,
                fallback_id,
                fallback_url,
                source_kind,
                obj,
                preview,
                data,
            );
        }
    }

    // Fallback primitive string (e.g. raw markdown or HTML returned directly)
    let raw_str = data.as_str().unwrap_or_default();
    let markdown = if looks_like_html(raw_str) {
        html_to_markdown(raw_str)
    } else {
        raw_str.to_string()
    };
    ContentDetail {
        site: site.to_string(),
        id: fallback_id,
        title: None,
        author: None,
        url: fallback_url,
        published_at: None,
        plain_text: markdown.clone(),
        markdown,
        media: Vec::new(),
        metrics: Metrics::default(),
        comments_preview: Vec::new(),
        source_kind,
        raw: data.clone(),
    }
}

fn build_detail_from_map(
    site: &str,
    fallback_id: Option<String>,
    fallback_url: Option<String>,
    source_kind: ContentKind,
    obj: &Map<String, Value>,
    comments_preview: Vec<Comment>,
    raw: &Value,
) -> ContentDetail {
    let id = first_str(obj, &["id", "idstr", "aweme_id", "bvid", "note_id", "uri"]).or(fallback_id);
    let title = first_str(obj, &["title", "question_title", "subject", "name"]);
    let author = first_str(
        obj,
        &["author", "member", "channel", "username", "screen_name", "handle", "authors"],
    );
    let url = first_str(obj, &["url", "share_url", "canonical_url"]).or(fallback_url);
    let published_at = first_str(
        obj,
        &[
            "published_at",
            "publish_time",
            "publishDate",
            "created_at",
            "created",
            "time",
            "date",
            "year",
        ],
    );

    let raw_html = first_str(obj, &["html", "raw_html", "body_html"]);
    let explicit_md = first_str(obj, &["markdown"]);
    let body_text = first_str(
        obj,
        &["content", "text", "desc", "description", "summary", "body"],
    );

    let markdown = if let Some(md) = explicit_md {
        md
    } else if let Some(html) = raw_html {
        html_to_markdown(&html)
    } else if let Some(ref body) = body_text {
        if looks_like_html(body) {
            html_to_markdown(body)
        } else {
            body.clone()
        }
    } else {
        String::new()
    };

    let plain_text = first_str(obj, &["plain_text", "text", "desc", "summary"])
        .unwrap_or_else(|| markdown.clone());

    let metrics = extract_metrics(obj);
    let media = extract_media(obj);

    ContentDetail {
        site: site.to_string(),
        id,
        title,
        author,
        url,
        published_at,
        markdown,
        plain_text,
        media,
        metrics,
        comments_preview,
        source_kind,
        raw: raw.clone(),
    }
}

pub fn normalize_comments(site: &str, data: &Value) -> Vec<Comment> {
    let Some(rows) = data.as_array() else {
        return Vec::new();
    };
    if rows.is_empty() {
        return Vec::new();
    }

    match site {
        "reddit" | "hackernews" => {
            let filtered: Vec<&Value> = rows
                .iter()
                .filter(|row| {
                    let Some(obj) = row.as_object() else {
                        return false;
                    };
                    let row_type = obj
                        .get("type")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_ascii_lowercase();
                    if matches!(row_type.as_str(), "post" | "story" | "op" | "title") {
                        return false;
                    }
                    // Skip placeholder rows like "[+5 more replies]" with empty author
                    let author = first_str(obj, &["author"]).unwrap_or_default();
                    let text = first_str(obj, &["text", "content", "body"]).unwrap_or_default();
                    !(author.is_empty() && text.trim_start().starts_with("[+"))
                })
                .collect();
            filtered
                .into_iter()
                .filter_map(|v| v.as_object().map(|o| normalize_comment_obj(o, v)))
                .collect()
        }
        "twitter" => {
            // Index 0 in twitter/thread is the focal tweet; subsequent entries are replies.
            if rows.len() <= 1 {
                Vec::new()
            } else {
                normalize_comment_slice(&rows[1..])
            }
        }
        _ => normalize_comment_slice(rows),
    }
}

fn normalize_comment_slice(rows: &[Value]) -> Vec<Comment> {
    rows.iter()
        .filter_map(|v| v.as_object().map(|o| normalize_comment_obj(o, v)))
        .collect()
}

fn normalize_comment_obj(obj: &Map<String, Value>, raw: &Value) -> Comment {
    let id = first_str(obj, &["id", "rpid", "comment_id", "floor", "rank"]);
    let parent_id = first_str(obj, &["parent_id", "in_reply_to", "reply_to"]);
    let author = first_str(obj, &["author", "username", "user", "member"]);
    let content = first_str(obj, &["content", "text", "body", "message"]).unwrap_or_default();
    let published_at = first_str(obj, &["created_at", "time", "published_at", "date"]);
    // Preserve negative scores/likes (e.g. Reddit downvoted comments)!
    let likes = first_i64(obj, &["likes", "score", "votes", "digg"]);
    let replies_count = first_u64(obj, &["replies_count", "replies"]);
    let replies = obj
        .get("replies")
        .and_then(Value::as_array)
        .map(|arr| normalize_comment_slice(arr))
        .unwrap_or_default();

    Comment {
        id,
        parent_id,
        author,
        content,
        published_at,
        likes,
        replies_count,
        replies,
        raw: raw.clone(),
    }
}

fn try_as_field_value_map(data: &Value) -> Option<Map<String, Value>> {
    let arr = data.as_array()?;
    if arr.is_empty() {
        return None;
    }
    let mut map = Map::new();
    for item in arr {
        let obj = item.as_object()?;
        if obj.len() > 3 || !obj.contains_key("field") || !obj.contains_key("value") {
            return None;
        }
        let key = obj.get("field")?.as_str()?.to_ascii_lowercase();
        let val = obj.get("value")?.clone();
        map.insert(key, val);
    }
    Some(map)
}

fn extract_metrics(obj: &Map<String, Value>) -> Metrics {
    Metrics {
        likes: first_u64(obj, &["likes", "digg", "digg_count", "attitudes_count"]),
        comments: first_u64(
            obj,
            &["comments", "comment", "comment_count", "replies", "replies_count", "answers"],
        ),
        collects: first_u64(
            obj,
            &["collects", "collect", "collect_count", "favorites", "saves", "bookmarks"],
        ),
        shares: first_u64(
            obj,
            &["shares", "share", "share_count", "retweets", "reposts"],
        ),
        views: first_u64(obj, &["views", "plays", "play", "play_count"]),
        score: first_f64(obj, &["score", "rating", "votes"]),
    }
}

fn extract_media(obj: &Map<String, Value>) -> Vec<String> {
    let mut urls = Vec::new();
    for key in ["media_urls", "gallery_urls", "images", "media"] {
        if let Some(arr) = obj.get(key).and_then(Value::as_array) {
            for item in arr {
                if let Some(s) = value_as_nonempty_string(Some(item)) {
                    if !urls.contains(&s) {
                        urls.push(s);
                    }
                }
            }
        }
    }
    for key in ["cover", "preview_image_url", "play_url", "thumbnail", "avatar_url"] {
        if let Some(s) = value_as_nonempty_string(obj.get(key)) {
            if !urls.contains(&s) {
                urls.push(s);
            }
        }
    }
    urls
}

fn first_str(obj: &Map<String, Value>, keys: &[&str]) -> Option<String> {
    for &k in keys {
        if let Some(s) = value_as_nonempty_string(obj.get(k)) {
            return Some(s);
        }
    }
    None
}

fn value_as_nonempty_string(val: Option<&Value>) -> Option<String> {
    match val? {
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() {
                None
            } else {
                Some(t.to_string())
            }
        }
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn first_u64(obj: &Map<String, Value>, keys: &[&str]) -> Option<u64> {
    for &k in keys {
        if let Some(v) = parse_u64(obj.get(k)) {
            return Some(v);
        }
    }
    None
}

fn first_i64(obj: &Map<String, Value>, keys: &[&str]) -> Option<i64> {
    for &k in keys {
        if let Some(v) = parse_i64(obj.get(k)) {
            return Some(v);
        }
    }
    None
}

fn first_f64(obj: &Map<String, Value>, keys: &[&str]) -> Option<f64> {
    for &k in keys {
        if let Some(v) = parse_f64(obj.get(k)) {
            return Some(v);
        }
    }
    None
}

fn parse_u64(val: Option<&Value>) -> Option<u64> {
    match val? {
        Value::Number(n) => n.as_u64().or_else(|| {
            n.as_i64().and_then(|i| u64::try_from(i).ok())
        }),
        Value::String(s) => s.trim().replace(',', "").parse::<u64>().ok(),
        _ => None,
    }
}

fn parse_i64(val: Option<&Value>) -> Option<i64> {
    match val? {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Value::String(s) => s.trim().replace(',', "").parse::<i64>().ok(),
        _ => None,
    }
}

fn parse_f64(val: Option<&Value>) -> Option<f64> {
    match val? {
        Value::Number(n) => n.as_f64().filter(|f| f.is_finite()),
        Value::String(s) => s
            .trim()
            .replace(',', "")
            .parse::<f64>()
            .ok()
            .filter(|f| f.is_finite()),
        _ => None,
    }
}

fn looks_like_html(s: &str) -> bool {
    let t = s.trim();
    t.starts_with('<') && t.contains('>') && (t.contains("</") || t.contains("<p") || t.contains("<div") || t.contains("<article"))
}
