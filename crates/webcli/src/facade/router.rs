use crate::catalog::CatalogSnapshot;
use crate::config::{CallRequest, ProfileSelection};
use crate::error::WebCliError;
use crate::facade::types::{
    CommentsQuery, CommentsTarget, ContentKind, ReadTarget, SearchItemKind, SearchQuery,
};
use regex::Regex;
use serde_json::{Map, Value};
use std::sync::OnceLock;
use url::Url;

#[derive(Debug, Clone)]
pub struct RoutedSearch {
    pub site: String,
    pub default_kind: SearchItemKind,
    pub request: CallRequest,
}

#[derive(Debug, Clone)]
pub struct RoutedRead {
    pub site: String,
    pub fallback_id: Option<String>,
    pub fallback_url: Option<String>,
    pub kind: ContentKind,
    pub request: CallRequest,
}

#[derive(Debug, Clone)]
pub enum RoutedComments {
    Direct {
        site: String,
        target_id: String,
        request: CallRequest,
    },
    /// Weibo URL or non-numeric mblogid must first call `weibo/post("id")` to obtain
    /// numeric `idstr`, then call `weibo/comments("id")`.
    WeiboResolveThenComments {
        mblogid: String,
        post_request: CallRequest,
        limit: Option<u32>,
        profile: Option<ProfileSelection>,
        extra: Map<String, Value>,
    },
}

fn host_matches(host: &str, domain: &str) -> bool {
    host == domain || host.ends_with(&format!(".{domain}"))
}

pub fn detect_site_from_url(url: &Url) -> Option<&'static str> {
    let host = url.host_str()?.to_ascii_lowercase();
    if host_matches(&host, "xiaohongshu.com") || host_matches(&host, "xhslink.com") {
        Some("xiaohongshu")
    } else if host_matches(&host, "rednote.com") {
        Some("rednote")
    } else if host_matches(&host, "zhihu.com") {
        Some("zhihu")
    } else if host_matches(&host, "bilibili.com") || host_matches(&host, "b23.tv") {
        Some("bilibili")
    } else if host_matches(&host, "x.com") || host_matches(&host, "twitter.com") {
        Some("twitter")
    } else if host_matches(&host, "reddit.com") || host_matches(&host, "redd.it") {
        Some("reddit")
    } else if host_matches(&host, "weibo.com")
        || host_matches(&host, "m.weibo.cn")
        || host_matches(&host, "weibo.cn")
    {
        Some("weibo")
    } else if host_matches(&host, "douyin.com") || host_matches(&host, "iesdouyin.com") {
        Some("douyin")
    } else if host_matches(&host, "youtube.com") || host_matches(&host, "youtu.be") {
        Some("youtube")
    } else if host_matches(&host, "news.ycombinator.com") {
        Some("hackernews")
    } else if host_matches(&host, "v2ex.com") {
        Some("v2ex")
    } else if host_matches(&host, "bsky.app") {
        Some("bluesky")
    } else if host_matches(&host, "douban.com") {
        Some("douban")
    } else if host_matches(&host, "mp.weixin.qq.com") {
        Some("weixin")
    } else if host_matches(&host, "instagram.com") {
        Some("instagram")
    } else if host_matches(&host, "tiktok.com") {
        Some("tiktok")
    } else {
        None
    }
}

pub fn route_search(
    query: &SearchQuery,
    catalog: &CatalogSnapshot,
) -> Result<RoutedSearch, WebCliError> {
    let site = query.site.trim().to_ascii_lowercase();
    if site.is_empty() {
        return Err(WebCliError::Argument(
            "search site must not be empty".to_string(),
        ));
    }
    if query.keyword.trim().is_empty() {
        return Err(WebCliError::Argument(
            "search keyword must not be empty".to_string(),
        ));
    }

    let mut args = query.extra.clone();

    let (keyword_key, supports_sort, default_kind) = match site.as_str() {
        "xiaohongshu" | "rednote" => ("query", true, SearchItemKind::Post),
        "zhihu" => ("query", false, SearchItemKind::Post),
        "bilibili" => ("query", false, SearchItemKind::Video),
        "twitter" => ("query", false, SearchItemKind::Post),
        "reddit" => ("query", true, SearchItemKind::Post),
        "weibo" => ("keyword", false, SearchItemKind::Post),
        "douyin" => ("query", false, SearchItemKind::Video),
        "youtube" => ("query", true, SearchItemKind::Video),
        "hackernews" => ("query", true, SearchItemKind::Post),
        "bluesky" => ("query", false, SearchItemKind::User),
        "douban" => ("keyword", false, SearchItemKind::Topic),
        "weixin" => ("query", false, SearchItemKind::Article),
        "instagram" => ("query", false, SearchItemKind::User),
        "tiktok" => ("query", false, SearchItemKind::Video),
        "v2ex" => {
            return Err(WebCliError::UnsupportedCapability {
                site,
                command: "search".to_string(),
                reason: "v2ex has no search adapter; use call(\"v2ex\", \"hot\" | \"latest\")"
                    .to_string(),
            });
        }
        _ => {
            let Some(spec) = catalog.resolve_command(&site, "search") else {
                return Err(WebCliError::UnsupportedCapability {
                    site,
                    command: "search".to_string(),
                    reason: "site does not expose a search command".to_string(),
                });
            };
            let kw_key = spec
                .args
                .iter()
                .find(|a| a.positional || a.required)
                .map(|a| a.name.clone())
                .unwrap_or_else(|| "query".to_string());
            let has_limit = spec.args.iter().any(|a| a.name == "limit");
            let has_sort = spec.args.iter().any(|a| a.name == "sort");
            args.insert(kw_key, Value::String(query.keyword.clone()));
            if let Some(limit) = query.limit {
                if has_limit {
                    args.insert("limit".to_string(), Value::from(limit));
                }
            }
            if let Some(ref sort) = query.sort {
                if has_sort {
                    args.insert("sort".to_string(), Value::String(sort.clone()));
                }
            }
            let mut req = CallRequest::new(&site, "search", Value::Object(args));
            req.profile = query.profile.clone();
            return Ok(RoutedSearch {
                site,
                default_kind: SearchItemKind::Unknown,
                request: req,
            });
        }
    };

    args.insert(keyword_key.to_string(), Value::String(query.keyword.clone()));
    if let Some(limit) = query.limit {
        args.insert("limit".to_string(), Value::from(limit));
    }
    if supports_sort {
        if let Some(ref sort) = query.sort {
            args.insert("sort".to_string(), Value::String(sort.clone()));
        }
    }

    let mut req = CallRequest::new(&site, "search", Value::Object(args));
    req.profile = query.profile.clone();

    Ok(RoutedSearch {
        site,
        default_kind,
        request: req,
    })
}

pub fn route_read(
    target: &ReadTarget,
    catalog: &CatalogSnapshot,
) -> Result<RoutedRead, WebCliError> {
    match target {
        ReadTarget::Url { url, profile } => {
            let raw_url = url.trim();
            if raw_url.is_empty() {
                return Err(WebCliError::Argument("read url must not be empty".to_string()));
            }
            if raw_url.starts_with("at://") {
                return route_read_for_site(
                    "bluesky",
                    raw_url,
                    Some(ContentKind::Thread),
                    profile.clone(),
                    Map::new(),
                    catalog,
                );
            }
            let parsed = Url::parse(raw_url)
                .map_err(|e| WebCliError::Argument(format!("invalid read url '{raw_url}': {e}")))?;
            match detect_site_from_url(&parsed) {
                Some("instagram") | Some("tiktok") | None => {
                    Ok(generic_web_read(raw_url, profile.clone()))
                }
                Some(site) => {
                    route_read_url_for_site(site, raw_url, &parsed, profile.clone(), Map::new())
                }
            }
        }
        ReadTarget::Id {
            site,
            id,
            kind,
            profile,
            extra,
        } => {
            let site_lc = site.trim().to_ascii_lowercase();
            let raw_id = id.trim();
            if site_lc.is_empty() || raw_id.is_empty() {
                return Err(WebCliError::Argument(
                    "read site and id must not be empty".to_string(),
                ));
            }
            route_read_for_site(
                &site_lc,
                raw_id,
                *kind,
                profile.clone(),
                extra.clone(),
                catalog,
            )
        }
    }
}

fn generic_web_read(raw_url: &str, profile: Option<ProfileSelection>) -> RoutedRead {
    let mut args = Map::new();
    args.insert("url".to_string(), Value::String(raw_url.to_string()));
    args.insert("stdout".to_string(), Value::Bool(true));
    let mut req = CallRequest::new("web", "read", Value::Object(args));
    req.profile = profile;
    req.capture_article_in_memory = true;
    RoutedRead {
        site: "web".to_string(),
        fallback_id: None,
        fallback_url: Some(raw_url.to_string()),
        kind: ContentKind::Web,
        request: req,
    }
}

fn route_read_url_for_site(
    site: &str,
    raw_url: &str,
    parsed: &Url,
    profile: Option<ProfileSelection>,
    mut extra: Map<String, Value>,
) -> Result<RoutedRead, WebCliError> {
    match site {
        // CRITICAL (Review Focus #2): forward FULL signed URL with xsec_token verbatim!
        "xiaohongshu" | "rednote" => {
            extra.insert("note-id".to_string(), Value::String(raw_url.to_string()));
            let mut req = CallRequest::new(site, "note", Value::Object(extra));
            req.profile = profile;
            Ok(RoutedRead {
                site: site.to_string(),
                fallback_id: extract_xhs_note_id(parsed),
                fallback_url: Some(raw_url.to_string()),
                kind: ContentKind::Note,
                request: req,
            })
        }
        "zhihu" => {
            let host = parsed.host_str().unwrap_or_default().to_ascii_lowercase();
            let path = parsed.path();
            if host_matches(&host, "zhuanlan.zhihu.com") || path.starts_with("/p/") {
                extra.insert("url".to_string(), Value::String(raw_url.to_string()));
                let mut req = CallRequest::new("zhihu", "download", Value::Object(extra));
                req.profile = profile;
                req.capture_article_in_memory = true;
                return Ok(RoutedRead {
                    site: "zhihu".to_string(),
                    fallback_id: extract_zhihu_column_id(path),
                    fallback_url: Some(raw_url.to_string()),
                    kind: ContentKind::Article,
                    request: req,
                });
            }
            if let Some(answer_id) = extract_zhihu_answer_id(path) {
                extra.insert("id".to_string(), Value::String(answer_id.clone()));
                let mut req = CallRequest::new("zhihu", "answer-detail", Value::Object(extra));
                req.profile = profile;
                return Ok(RoutedRead {
                    site: "zhihu".to_string(),
                    fallback_id: Some(answer_id),
                    fallback_url: Some(raw_url.to_string()),
                    kind: ContentKind::Answer,
                    request: req,
                });
            }
            if let Some(qid) = extract_zhihu_question_id(path) {
                extra.insert("id".to_string(), Value::String(qid.clone()));
                let mut req = CallRequest::new("zhihu", "question", Value::Object(extra));
                req.profile = profile;
                return Ok(RoutedRead {
                    site: "zhihu".to_string(),
                    fallback_id: Some(qid),
                    fallback_url: Some(raw_url.to_string()),
                    kind: ContentKind::Question,
                    request: req,
                });
            }
            Ok(generic_web_read(raw_url, profile))
        }
        "weixin" => {
            extra.insert("url".to_string(), Value::String(raw_url.to_string()));
            let mut req = CallRequest::new("weixin", "download", Value::Object(extra));
            req.profile = profile;
            req.capture_article_in_memory = true;
            Ok(RoutedRead {
                site: "weixin".to_string(),
                fallback_id: None,
                fallback_url: Some(raw_url.to_string()),
                kind: ContentKind::Article,
                request: req,
            })
        }
        "weibo" => {
            let mblogid = extract_weibo_id(parsed).ok_or_else(|| {
                WebCliError::Argument(format!("could not extract weibo post id from '{raw_url}'"))
            })?;
            extra.insert("id".to_string(), Value::String(mblogid.clone()));
            let mut req = CallRequest::new("weibo", "post", Value::Object(extra));
            req.profile = profile;
            Ok(RoutedRead {
                site: "weibo".to_string(),
                fallback_id: Some(mblogid),
                fallback_url: Some(raw_url.to_string()),
                kind: ContentKind::Post,
                request: req,
            })
        }
        "bilibili" => {
            let bvid = extract_bilibili_bvid(raw_url).unwrap_or_else(|| raw_url.to_string());
            extra.insert("bvid".to_string(), Value::String(bvid.clone()));
            let mut req = CallRequest::new("bilibili", "video", Value::Object(extra));
            req.profile = profile;
            Ok(RoutedRead {
                site: "bilibili".to_string(),
                fallback_id: Some(bvid),
                fallback_url: Some(raw_url.to_string()),
                kind: ContentKind::Video,
                request: req,
            })
        }
        "twitter" => {
            let is_article = parsed.path().contains("/article/");
            let cmd = if is_article { "article" } else { "thread" };
            let kind = if is_article {
                ContentKind::Article
            } else {
                ContentKind::Thread
            };
            extra.insert("tweet-id".to_string(), Value::String(raw_url.to_string()));
            let mut req = CallRequest::new("twitter", cmd, Value::Object(extra));
            req.profile = profile;
            Ok(RoutedRead {
                site: "twitter".to_string(),
                fallback_id: extract_twitter_id(parsed),
                fallback_url: Some(raw_url.to_string()),
                kind,
                request: req,
            })
        }
        "reddit" => {
            extra.insert("post-id".to_string(), Value::String(raw_url.to_string()));
            let mut req = CallRequest::new("reddit", "read", Value::Object(extra));
            req.profile = profile;
            Ok(RoutedRead {
                site: "reddit".to_string(),
                fallback_id: extract_reddit_post_id(parsed),
                fallback_url: Some(raw_url.to_string()),
                kind: ContentKind::Post,
                request: req,
            })
        }
        "douyin" => {
            extra.insert("target".to_string(), Value::String(raw_url.to_string()));
            let mut req = CallRequest::new("douyin", "detail", Value::Object(extra));
            req.profile = profile;
            Ok(RoutedRead {
                site: "douyin".to_string(),
                fallback_id: extract_trailing_numeric_segment(parsed),
                fallback_url: Some(raw_url.to_string()),
                kind: ContentKind::Video,
                request: req,
            })
        }
        "youtube" => {
            extra.insert("url".to_string(), Value::String(raw_url.to_string()));
            let mut req = CallRequest::new("youtube", "video", Value::Object(extra));
            req.profile = profile;
            Ok(RoutedRead {
                site: "youtube".to_string(),
                fallback_id: extract_youtube_video_id(parsed),
                fallback_url: Some(raw_url.to_string()),
                kind: ContentKind::Video,
                request: req,
            })
        }
        "hackernews" => {
            let item_id = extract_hn_item_id(parsed).ok_or_else(|| {
                WebCliError::Argument(format!(
                    "could not extract hackernews item id from '{raw_url}'"
                ))
            })?;
            extra.insert("id".to_string(), Value::String(item_id.clone()));
            let mut req = CallRequest::new("hackernews", "read", Value::Object(extra));
            req.profile = profile;
            Ok(RoutedRead {
                site: "hackernews".to_string(),
                fallback_id: Some(item_id),
                fallback_url: Some(raw_url.to_string()),
                kind: ContentKind::Post,
                request: req,
            })
        }
        "v2ex" => {
            let topic_id = extract_v2ex_topic_id(parsed).ok_or_else(|| {
                WebCliError::Argument(format!("could not extract v2ex topic id from '{raw_url}'"))
            })?;
            extra.insert("id".to_string(), Value::String(topic_id.clone()));
            let mut req = CallRequest::new("v2ex", "topic", Value::Object(extra));
            req.profile = profile;
            Ok(RoutedRead {
                site: "v2ex".to_string(),
                fallback_id: Some(topic_id),
                fallback_url: Some(raw_url.to_string()),
                kind: ContentKind::Topic,
                request: req,
            })
        }
        "bluesky" => {
            let at_uri = convert_bluesky_url_to_at_uri(parsed).ok_or_else(|| {
                WebCliError::Argument(format!(
                    "could not convert bluesky post url '{raw_url}' to at:// URI"
                ))
            })?;
            extra.insert("uri".to_string(), Value::String(at_uri.clone()));
            let mut req = CallRequest::new("bluesky", "thread", Value::Object(extra));
            req.profile = profile;
            Ok(RoutedRead {
                site: "bluesky".to_string(),
                fallback_id: Some(at_uri),
                fallback_url: Some(raw_url.to_string()),
                kind: ContentKind::Thread,
                request: req,
            })
        }
        "douban" => {
            let subject_id = extract_douban_subject_id(parsed).ok_or_else(|| {
                WebCliError::Argument(format!(
                    "could not extract douban subject id from '{raw_url}'"
                ))
            })?;
            extra.insert("id".to_string(), Value::String(subject_id.clone()));
            if let Some(host) = parsed.host_str() {
                if host.starts_with("book.") && !extra.contains_key("type") {
                    extra.insert("type".to_string(), Value::String("book".to_string()));
                }
            }
            let mut req = CallRequest::new("douban", "subject", Value::Object(extra));
            req.profile = profile;
            Ok(RoutedRead {
                site: "douban".to_string(),
                fallback_id: Some(subject_id),
                fallback_url: Some(raw_url.to_string()),
                kind: ContentKind::Subject,
                request: req,
            })
        }
        _ => Ok(generic_web_read(raw_url, profile)),
    }
}

fn route_read_for_site(
    site: &str,
    raw_id: &str,
    kind: Option<ContentKind>,
    profile: Option<ProfileSelection>,
    mut extra: Map<String, Value>,
    catalog: &CatalogSnapshot,
) -> Result<RoutedRead, WebCliError> {
    // If the opaque locator/id is an HTTP(S) URL, reuse URL routing (preserving query params)
    if raw_id.starts_with("http://") || raw_id.starts_with("https://") {
        let parsed = Url::parse(raw_id)
            .map_err(|e| WebCliError::Argument(format!("invalid url locator '{raw_id}': {e}")))?;
        return route_read_url_for_site(site, raw_id, &parsed, profile, extra);
    }

    match site {
        "xiaohongshu" | "rednote" => {
            extra.insert("note-id".to_string(), Value::String(raw_id.to_string()));
            let mut req = CallRequest::new(site, "note", Value::Object(extra));
            req.profile = profile;
            Ok(RoutedRead {
                site: site.to_string(),
                fallback_id: Some(raw_id.to_string()),
                fallback_url: None,
                kind: ContentKind::Note,
                request: req,
            })
        }
        "zhihu" => match kind {
            Some(ContentKind::Article) => {
                let url = format!("https://zhuanlan.zhihu.com/p/{raw_id}");
                extra.insert("url".to_string(), Value::String(url.clone()));
                let mut req = CallRequest::new("zhihu", "download", Value::Object(extra));
                req.profile = profile;
                req.capture_article_in_memory = true;
                Ok(RoutedRead {
                    site: "zhihu".to_string(),
                    fallback_id: Some(raw_id.to_string()),
                    fallback_url: Some(url),
                    kind: ContentKind::Article,
                    request: req,
                })
            }
            Some(ContentKind::Answer) => {
                extra.insert("id".to_string(), Value::String(raw_id.to_string()));
                let mut req = CallRequest::new("zhihu", "answer-detail", Value::Object(extra));
                req.profile = profile;
                Ok(RoutedRead {
                    site: "zhihu".to_string(),
                    fallback_id: Some(raw_id.to_string()),
                    fallback_url: None,
                    kind: ContentKind::Answer,
                    request: req,
                })
            }
            _ => {
                extra.insert("id".to_string(), Value::String(raw_id.to_string()));
                let mut req = CallRequest::new("zhihu", "question", Value::Object(extra));
                req.profile = profile;
                Ok(RoutedRead {
                    site: "zhihu".to_string(),
                    fallback_id: Some(raw_id.to_string()),
                    fallback_url: None,
                    kind: ContentKind::Question,
                    request: req,
                })
            }
        },
        "weixin" => {
            extra.insert("url".to_string(), Value::String(raw_id.to_string()));
            let mut req = CallRequest::new("weixin", "download", Value::Object(extra));
            req.profile = profile;
            req.capture_article_in_memory = true;
            Ok(RoutedRead {
                site: "weixin".to_string(),
                fallback_id: Some(raw_id.to_string()),
                fallback_url: Some(raw_id.to_string()),
                kind: ContentKind::Article,
                request: req,
            })
        }
        "weibo" => {
            extra.insert("id".to_string(), Value::String(raw_id.to_string()));
            let mut req = CallRequest::new("weibo", "post", Value::Object(extra));
            req.profile = profile;
            Ok(RoutedRead {
                site: "weibo".to_string(),
                fallback_id: Some(raw_id.to_string()),
                fallback_url: None,
                kind: ContentKind::Post,
                request: req,
            })
        }
        "bilibili" => {
            extra.insert("bvid".to_string(), Value::String(raw_id.to_string()));
            let mut req = CallRequest::new("bilibili", "video", Value::Object(extra));
            req.profile = profile;
            Ok(RoutedRead {
                site: "bilibili".to_string(),
                fallback_id: Some(raw_id.to_string()),
                fallback_url: None,
                kind: ContentKind::Video,
                request: req,
            })
        }
        "twitter" => {
            let (cmd, resolved_kind) = if kind == Some(ContentKind::Article) {
                ("article", ContentKind::Article)
            } else {
                ("thread", ContentKind::Thread)
            };
            extra.insert("tweet-id".to_string(), Value::String(raw_id.to_string()));
            let mut req = CallRequest::new("twitter", cmd, Value::Object(extra));
            req.profile = profile;
            Ok(RoutedRead {
                site: "twitter".to_string(),
                fallback_id: Some(raw_id.to_string()),
                fallback_url: None,
                kind: resolved_kind,
                request: req,
            })
        }
        "reddit" => {
            extra.insert("post-id".to_string(), Value::String(raw_id.to_string()));
            let mut req = CallRequest::new("reddit", "read", Value::Object(extra));
            req.profile = profile;
            Ok(RoutedRead {
                site: "reddit".to_string(),
                fallback_id: Some(raw_id.to_string()),
                fallback_url: None,
                kind: ContentKind::Post,
                request: req,
            })
        }
        "douyin" => {
            extra.insert("target".to_string(), Value::String(raw_id.to_string()));
            let mut req = CallRequest::new("douyin", "detail", Value::Object(extra));
            req.profile = profile;
            Ok(RoutedRead {
                site: "douyin".to_string(),
                fallback_id: Some(raw_id.to_string()),
                fallback_url: None,
                kind: ContentKind::Video,
                request: req,
            })
        }
        "youtube" => {
            let url = format!("https://www.youtube.com/watch?v={raw_id}");
            extra.insert("url".to_string(), Value::String(url.clone()));
            let mut req = CallRequest::new("youtube", "video", Value::Object(extra));
            req.profile = profile;
            Ok(RoutedRead {
                site: "youtube".to_string(),
                fallback_id: Some(raw_id.to_string()),
                fallback_url: Some(url),
                kind: ContentKind::Video,
                request: req,
            })
        }
        "hackernews" => {
            extra.insert("id".to_string(), Value::String(raw_id.to_string()));
            let mut req = CallRequest::new("hackernews", "read", Value::Object(extra));
            req.profile = profile;
            Ok(RoutedRead {
                site: "hackernews".to_string(),
                fallback_id: Some(raw_id.to_string()),
                fallback_url: None,
                kind: ContentKind::Post,
                request: req,
            })
        }
        "v2ex" => {
            extra.insert("id".to_string(), Value::String(raw_id.to_string()));
            let mut req = CallRequest::new("v2ex", "topic", Value::Object(extra));
            req.profile = profile;
            Ok(RoutedRead {
                site: "v2ex".to_string(),
                fallback_id: Some(raw_id.to_string()),
                fallback_url: None,
                kind: ContentKind::Topic,
                request: req,
            })
        }
        "bluesky" => {
            extra.insert("uri".to_string(), Value::String(raw_id.to_string()));
            let mut req = CallRequest::new("bluesky", "thread", Value::Object(extra));
            req.profile = profile;
            Ok(RoutedRead {
                site: "bluesky".to_string(),
                fallback_id: Some(raw_id.to_string()),
                fallback_url: None,
                kind: ContentKind::Thread,
                request: req,
            })
        }
        "douban" => {
            extra.insert("id".to_string(), Value::String(raw_id.to_string()));
            let mut req = CallRequest::new("douban", "subject", Value::Object(extra));
            req.profile = profile;
            Ok(RoutedRead {
                site: "douban".to_string(),
                fallback_id: Some(raw_id.to_string()),
                fallback_url: None,
                kind: ContentKind::Subject,
                request: req,
            })
        }
        _ => {
            for candidate in ["read", "detail", "post", "note", "topic", "video", "article"] {
                if let Some(spec) = catalog.resolve_command(site, candidate) {
                    let key = spec
                        .args
                        .iter()
                        .find(|a| a.positional || a.required)
                        .map(|a| a.name.clone())
                        .unwrap_or_else(|| "id".to_string());
                    extra.insert(key, Value::String(raw_id.to_string()));
                    let mut req = CallRequest::new(site, candidate, Value::Object(extra));
                    req.profile = profile;
                    return Ok(RoutedRead {
                        site: site.to_string(),
                        fallback_id: Some(raw_id.to_string()),
                        fallback_url: None,
                        kind: kind.unwrap_or(ContentKind::Post),
                        request: req,
                    });
                }
            }
            Err(WebCliError::UnsupportedCapability {
                site: site.to_string(),
                command: "read".to_string(),
                reason: "site does not expose a facade read adapter".to_string(),
            })
        }
    }
}

pub fn route_comments(
    query: &CommentsQuery,
    catalog: &CatalogSnapshot,
) -> Result<RoutedComments, WebCliError> {
    let (site, raw_input, parsed_url) = match &query.target {
        CommentsTarget::Url { url } => {
            let trimmed = url.trim();
            if trimmed.is_empty() {
                return Err(WebCliError::Argument(
                    "comments url must not be empty".to_string(),
                ));
            }
            if trimmed.starts_with("at://") {
                ("bluesky".to_string(), trimmed.to_string(), None)
            } else {
                let parsed = Url::parse(trimmed).map_err(|e| {
                    WebCliError::Argument(format!("invalid comments url '{trimmed}': {e}"))
                })?;
                let detected = detect_site_from_url(&parsed).ok_or_else(|| {
                    WebCliError::UnsupportedCapability {
                        site: parsed.host_str().unwrap_or("unknown").to_string(),
                        command: "comments".to_string(),
                        reason: "unrecognized site URL for comments".to_string(),
                    }
                })?;
                (detected.to_string(), trimmed.to_string(), Some(parsed))
            }
        }
        CommentsTarget::Id { site, id } => {
            let s = site.trim().to_ascii_lowercase();
            let raw = id.trim();
            if s.is_empty() || raw.is_empty() {
                return Err(WebCliError::Argument(
                    "comments site and id must not be empty".to_string(),
                ));
            }
            let parsed = if raw.starts_with("http://") || raw.starts_with("https://") {
                Url::parse(raw).ok()
            } else {
                None
            };
            (s, raw.to_string(), parsed)
        }
    };

    let mut args = query.extra.clone();
    if let Some(limit) = query.limit {
        args.insert("limit".to_string(), Value::from(limit));
    }

    match site.as_str() {
        // CRITICAL (Review Focus #2): pass FULL signed URL with xsec_token verbatim!
        "xiaohongshu" | "rednote" => {
            args.insert("note-id".to_string(), Value::String(raw_input.clone()));
            if let Some(with_replies) = query.with_replies {
                args.insert("with-replies".to_string(), Value::Bool(with_replies));
            }
            let mut req = CallRequest::new(&site, "comments", Value::Object(args));
            req.profile = query.profile.clone();
            Ok(RoutedComments::Direct {
                site,
                target_id: raw_input,
                request: req,
            })
        }
        "zhihu" => {
            let answer_id = if let Some(ref url) = parsed_url {
                extract_zhihu_answer_id(url.path()).ok_or_else(|| {
                    WebCliError::Argument(format!(
                        "zhihu comments requires an answer URL or answer id (got '{raw_input}')"
                    ))
                })?
            } else {
                raw_input.clone()
            };
            args.insert("id".to_string(), Value::String(answer_id.clone()));
            let mut req = CallRequest::new("zhihu", "answer-comments", Value::Object(args));
            req.profile = query.profile.clone();
            Ok(RoutedComments::Direct {
                site,
                target_id: answer_id,
                request: req,
            })
        }
        "bilibili" => {
            let bvid = extract_bilibili_bvid(&raw_input).unwrap_or_else(|| raw_input.clone());
            args.insert("bvid".to_string(), Value::String(bvid.clone()));
            let mut req = CallRequest::new("bilibili", "comments", Value::Object(args));
            req.profile = query.profile.clone();
            Ok(RoutedComments::Direct {
                site,
                target_id: bvid,
                request: req,
            })
        }
        "twitter" => {
            args.insert("tweet-id".to_string(), Value::String(raw_input.clone()));
            let mut req = CallRequest::new("twitter", "thread", Value::Object(args));
            req.profile = query.profile.clone();
            Ok(RoutedComments::Direct {
                site,
                target_id: raw_input,
                request: req,
            })
        }
        "reddit" => {
            args.insert("post-id".to_string(), Value::String(raw_input.clone()));
            let mut req = CallRequest::new("reddit", "read", Value::Object(args));
            req.profile = query.profile.clone();
            Ok(RoutedComments::Direct {
                site,
                target_id: raw_input,
                request: req,
            })
        }
        "weibo" => {
            let candidate = if let Some(ref url) = parsed_url {
                extract_weibo_id(url).ok_or_else(|| {
                    WebCliError::Argument(format!(
                        "could not extract weibo post id from '{raw_input}'"
                    ))
                })?
            } else {
                raw_input.clone()
            };
            if is_numeric_id(&candidate) {
                args.insert("id".to_string(), Value::String(candidate.clone()));
                let mut req = CallRequest::new("weibo", "comments", Value::Object(args));
                req.profile = query.profile.clone();
                Ok(RoutedComments::Direct {
                    site,
                    target_id: candidate,
                    request: req,
                })
            } else {
                // Non-numeric mblogid -> resolve via weibo/post("id") first!
                let mut post_args = Map::new();
                post_args.insert("id".to_string(), Value::String(candidate.clone()));
                let mut post_request = CallRequest::new("weibo", "post", Value::Object(post_args));
                post_request.profile = query.profile.clone();
                Ok(RoutedComments::WeiboResolveThenComments {
                    mblogid: candidate,
                    post_request,
                    limit: query.limit,
                    profile: query.profile.clone(),
                    extra: query.extra.clone(),
                })
            }
        }
        "youtube" => {
            let url = if parsed_url.is_some() {
                raw_input.clone()
            } else {
                format!("https://www.youtube.com/watch?v={raw_input}")
            };
            args.insert("url".to_string(), Value::String(url.clone()));
            let mut req = CallRequest::new("youtube", "comments", Value::Object(args));
            req.profile = query.profile.clone();
            Ok(RoutedComments::Direct {
                site,
                target_id: url,
                request: req,
            })
        }
        "hackernews" => {
            let item_id = if let Some(ref url) = parsed_url {
                extract_hn_item_id(url).ok_or_else(|| {
                    WebCliError::Argument(format!(
                        "could not extract hackernews item id from '{raw_input}'"
                    ))
                })?
            } else {
                raw_input.clone()
            };
            args.insert("id".to_string(), Value::String(item_id.clone()));
            let mut req = CallRequest::new("hackernews", "read", Value::Object(args));
            req.profile = query.profile.clone();
            Ok(RoutedComments::Direct {
                site,
                target_id: item_id,
                request: req,
            })
        }
        "v2ex" => {
            let topic_id = if let Some(ref url) = parsed_url {
                extract_v2ex_topic_id(url).ok_or_else(|| {
                    WebCliError::Argument(format!(
                        "could not extract v2ex topic id from '{raw_input}'"
                    ))
                })?
            } else {
                raw_input.clone()
            };
            args.insert("id".to_string(), Value::String(topic_id.clone()));
            let mut req = CallRequest::new("v2ex", "replies", Value::Object(args));
            req.profile = query.profile.clone();
            Ok(RoutedComments::Direct {
                site,
                target_id: topic_id,
                request: req,
            })
        }
        "douyin" => Err(WebCliError::UnsupportedCapability {
            site,
            command: "comments".to_string(),
            reason: "douyin does not expose a standalone comments adapter".to_string(),
        }),
        "bluesky" => Err(WebCliError::UnsupportedCapability {
            site,
            command: "comments".to_string(),
            reason: "bluesky thread adapter returns only root post without replies".to_string(),
        }),
        "douban" => Err(WebCliError::UnsupportedCapability {
            site,
            command: "comments".to_string(),
            reason: "douban does not expose subject comments (reviews is personal user reviews)"
                .to_string(),
        }),
        "weixin" => Err(WebCliError::UnsupportedCapability {
            site,
            command: "comments".to_string(),
            reason: "weixin does not expose a comments adapter".to_string(),
        }),
        _ => {
            for candidate in ["comments", "replies"] {
                if let Some(spec) = catalog.resolve_command(&site, candidate) {
                    let key = spec
                        .args
                        .iter()
                        .find(|a| a.positional || a.required)
                        .map(|a| a.name.clone())
                        .unwrap_or_else(|| "id".to_string());
                    args.insert(key, Value::String(raw_input.clone()));
                    let mut req = CallRequest::new(&site, candidate, Value::Object(args));
                    req.profile = query.profile.clone();
                    return Ok(RoutedComments::Direct {
                        site,
                        target_id: raw_input,
                        request: req,
                    });
                }
            }
            Err(WebCliError::UnsupportedCapability {
                site,
                command: "comments".to_string(),
                reason: "site does not expose a comments/replies adapter".to_string(),
            })
        }
    }
}

pub fn is_numeric_id(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_digit())
}

/// Converts `https://bsky.app/profile/<actor>/post/<rkey>` -> `at://<actor>/app.bsky.feed.post/<rkey>`.
pub fn convert_bluesky_url_to_at_uri(url: &Url) -> Option<String> {
    let segs: Vec<&str> = url.path_segments()?.filter(|s| !s.is_empty()).collect();
    if segs.len() >= 4 && segs[0] == "profile" && segs[2] == "post" {
        return Some(format!("at://{}/app.bsky.feed.post/{}", segs[1], segs[3]));
    }
    None
}

pub fn extract_weibo_id(url: &Url) -> Option<String> {
    let segs: Vec<&str> = url.path_segments()?.filter(|s| !s.is_empty()).collect();
    // Typical patterns:
    //   https://weibo.com/<uid>/<mblogid>
    //   https://m.weibo.cn/detail/<id>
    //   https://m.weibo.cn/status/<mblogid_or_id>
    let last = segs.last()?.trim();
    if last.is_empty() {
        None
    } else {
        Some(last.to_string())
    }
}

pub fn extract_bilibili_bvid(input: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"\b(BV[0-9A-Za-z]{10}|av\d+)\b").expect("valid regex"));
    re.captures(input)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
}

fn extract_xhs_note_id(url: &Url) -> Option<String> {
    let segs: Vec<&str> = url.path_segments()?.filter(|s| !s.is_empty()).collect();
    segs.last().map(|s| (*s).to_string())
}

fn extract_zhihu_column_id(path: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"/p/(\d+)").expect("valid regex"));
    re.captures(path)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
}

fn extract_zhihu_answer_id(path: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"/answer/(\d+)").expect("valid regex"));
    re.captures(path)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
}

fn extract_zhihu_question_id(path: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"/question/(\d+)").expect("valid regex"));
    re.captures(path)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
}

fn extract_twitter_id(url: &Url) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"/(?:status|article)/(\d+)").expect("valid regex"));
    re.captures(url.path())
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
}

fn extract_reddit_post_id(url: &Url) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"/comments/([A-Za-z0-9]+)").expect("valid regex"));
    re.captures(url.path())
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
}

fn extract_youtube_video_id(url: &Url) -> Option<String> {
    if let Some((_, v)) = url.query_pairs().find(|(k, _)| k == "v") {
        if !v.is_empty() {
            return Some(v.into_owned());
        }
    }
    let segs: Vec<&str> = url.path_segments()?.filter(|s| !s.is_empty()).collect();
    if url.host_str().is_some_and(|h| host_matches(h, "youtu.be")) {
        return segs.first().map(|s| (*s).to_string());
    }
    if segs.len() >= 2 && matches!(segs[0], "shorts" | "embed" | "live") {
        return Some(segs[1].to_string());
    }
    None
}

fn extract_hn_item_id(url: &Url) -> Option<String> {
    url.query_pairs()
        .find(|(k, _)| k == "id")
        .map(|(_, v)| v.into_owned())
        .filter(|v| !v.is_empty())
}

fn extract_v2ex_topic_id(url: &Url) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"/t/(\d+)").expect("valid regex"));
    re.captures(url.path())
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
}

fn extract_douban_subject_id(url: &Url) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"/subject/(\d+)").expect("valid regex"));
    re.captures(url.path())
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
}

fn extract_trailing_numeric_segment(url: &Url) -> Option<String> {
    url.path_segments()?
        .filter(|s| !s.is_empty())
        .rfind(|s| is_numeric_id(s))
        .map(String::from)
}
