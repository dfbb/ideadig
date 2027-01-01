#![recursion_limit = "512"]

use axum::Router;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::get;
use ideadig_connectors::{
    AudioTranscriber, ConnectorError, DEFAULT_OPENROUTER_ASR_MODEL, MAX_ASR_CHUNK_BYTES,
    MAX_ASR_CHUNKS, MAX_INLINE_RSS_YOUTUBE_SUBTITLE_ITEMS, MediaLocalizer, NoopVideoConnector,
    OpenRouterAsrConfig, RawFeedItem, RssConnector, SocialConnector, VideoConnector,
    apply_bookmark_early_stop, clamp_bookmark_limit, detect_image_extension,
    format_asr_transcript_markdown, format_twitter_tweet_markdown, infer_platform_from_url,
    is_youtube_url, materialize_tier1_adapters, md5_hex, parse_opml, referer_for_image,
    should_skip_image_url, zhihu_html_to_markdown,
};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use tempfile::TempDir;
use tokio::net::TcpListener;
use webcli::{
    AccessPolicy, AdapterOrigin, BridgeCommandRequest, BridgeCommandResponse, BrowserCommandBridge,
    FsPolicy, WebCli, WebCliError, WindowMode,
};

struct MockBridge {
    current_url: Mutex<String>,
}

impl MockBridge {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            current_url: Mutex::new(String::new()),
        })
    }
}

impl BrowserCommandBridge for MockBridge {
    fn send_command(
        &self,
        req: BridgeCommandRequest,
    ) -> Pin<Box<dyn Future<Output = Result<BridgeCommandResponse, WebCliError>> + Send>> {
        if req.action == "navigate" {
            if let Some(url) = req.payload.get("url").and_then(Value::as_str) {
                *self.current_url.lock().unwrap() = url.to_string();
            }
            return Box::pin(async {
                Ok(BridgeCommandResponse {
                    data: json!({ "timedOut": false }),
                    page: Some("page-1".to_string()),
                })
            });
        }

        let current_url = self.current_url.lock().unwrap().clone();
        let data = match req.action.as_str() {
            "tabs" => json!([{ "page": "page-1", "active": true, "url": current_url }]),
            "cookies" => {
                let url_arg = req.payload.get("url").and_then(Value::as_str).unwrap_or("");
                if url_arg.contains("x.com") || current_url.contains("x.com") {
                    json!([
                        { "name": "ct0", "value": "mock-ct0-token", "domain": ".x.com" },
                        { "name": "twid", "value": "u%3D200470872", "domain": ".x.com" }
                    ])
                } else {
                    json!([])
                }
            }
            "close-window" | "close-owned-tab" | "lease-release" => json!({ "ok": true }),
            "exec" => {
                let code = req
                    .payload
                    .get("code")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                dispatch_mock_eval(code, &current_url)
            }
            _ => json!({ "ok": true }),
        };

        Box::pin(async move {
            Ok(BridgeCommandResponse {
                data,
                page: Some("page-1".to_string()),
            })
        })
    }
}

fn extract_query_uint(code: &str, key: &str) -> Option<usize> {
    let idx = code.find(key)?;
    let rest = &code[idx + key.len()..];
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

fn dispatch_mock_eval(code: &str, current_url: &str) -> Value {
    if code.contains("waitForDomStable") || code.contains("navigator.webdriver") {
        return json!({ "timedOut": false });
    }
    if code.trim() == "window.location.href" || (code.contains("location.href") && code.len() < 80) {
        return json!(current_url);
    }

    // ── Twitter ──
    if code.contains("placeholder.json") && code.contains("operationName") {
        return Value::Null;
    }
    if code.contains("/UserByRestId?") {
        return json!({
            "data": {
                "user": {
                    "result": {
                        "__typename": "User",
                        "rest_id": "200470872",
                        "core": { "screen_name": "ideadig_tw" }
                    }
                }
            }
        });
    }
    if code.contains("/UserByScreenName?") {
        return json!({
            "data": {
                "user": {
                    "result": {
                        "__typename": "User",
                        "rest_id": "200470872"
                    }
                }
            }
        });
    }
    if code.contains("/Bookmarks?") {
        return json!({
            "data": {
                "bookmark_timeline_v2": {
                    "timeline": { "instructions": [] }
                }
            }
        });
    }
    if code.contains("/Likes?") {
        return json!({
            "data": {
                "user": {
                    "result": {
                        "__typename": "User",
                        "timeline": {
                            "timeline": {
                                "instructions": [{
                                    "entries": [
                                        {
                                            "entryId": "tweet-9001",
                                            "content": {
                                                "entryType": "TimelineTimelineItem",
                                                "itemContent": {
                                                    "tweet_results": {
                                                        "result": {
                                                            "__typename": "Tweet",
                                                            "rest_id": "2134081779761860756",
                                                            "core": {
                                                                "user_results": {
                                                                    "result": {
                                                                        "core": { "screen_name": "chlovelyn", "name": "曹板神" }
                                                                    }
                                                                }
                                                            },
                                                            "legacy": {
                                                                "full_text": "PTE-Tuning on Qwen3-8B via mmap virtual memory pages",
                                                                "favorite_count": 613,
                                                                "retweet_count": 92,
                                                                "created_at": "Sat Dec 19 00:22:00 +0000 2026"
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    ]
                                }]
                            }
                        }
                    }
                }
            }
        });
    }

    // ── Weibo ──
    if code.contains("__vue_app__") {
        return json!("123456");
    }
    if code.contains("/ajax/statuses/likelist") {
        let page = extract_query_uint(code, "&page=").unwrap_or(1);
        if page > 2 {
            return json!({ "ok": 1, "data": { "list": [] } });
        }
        let start = (page - 1) * 20;
        let items: Vec<Value> = (start..start + 20)
            .map(|i| {
                let n = i + 1;
                json!({
                    "idstr": format!("600000{n:04}"),
                    "mblogid": format!("Lk{n:04}"),
                    "text_raw": format!("Weibo liked post #{n} about AI systems and Rust"),
                    "created_at": "Sun Dec 20 09:00:00 +0800 2026",
                    "source": "<a href=\"#\">Weibo Web</a>",
                    "attitudes_count": n * 2,
                    "comments_count": 3,
                    "reposts_count": 1,
                    "user": {
                        "idstr": "88880002",
                        "screen_name": format!("weibo_liker_{n}")
                    }
                })
            })
            .collect();
        return json!({ "ok": 1, "data": { "list": items } });
    }
    if code.contains("/ajax/favorites/all_fav") {
        let page = extract_query_uint(code, "&page=").unwrap_or(1);
        if page > 6 {
            return json!({ "ok": 1, "data": [] });
        }
        let start = (page - 1) * 20;
        let items: Vec<Value> = (start..start + 20)
            .map(|i| {
                let n = i + 1;
                json!({
                    "idstr": format!("500000{n:04}"),
                    "mblogid": format!("Mb{n:04}"),
                    "text_raw": format!("Weibo favorite post #{n} discussing Rust and local-first tools"),
                    "created_at": "Sat Dec 19 10:00:00 +0800 2026",
                    "source": "<a href=\"#\">Weibo Web</a>",
                    "attitudes_count": n,
                    "comments_count": 2,
                    "reposts_count": 1,
                    "user": {
                        "idstr": "88880001",
                        "screen_name": format!("weibo_author_{n}")
                    }
                })
            })
            .collect();
        return json!({ "ok": 1, "data": items });
    }

    // ── Reddit ──
    if code.contains("/api/me.json") {
        return json!({
            "ok": true,
            "data": { "name": "ideadig_user" }
        });
    }
    if code.contains("/user/ideadig_user/saved.json") {
        if code.contains("after=t3_page2") {
            let children: Vec<Value> = (101..=150)
                .map(|n| {
                    json!({
                        "kind": "t3",
                        "data": {
                            "id": format!("rd{n:04}"),
                            "title": format!("Saved Reddit Post #{n}"),
                            "selftext": format!("Detailed body for saved Reddit post #{n}"),
                            "author": format!("redditor_{n}"),
                            "subreddit": "rust",
                            "subreddit_name_prefixed": "r/rust",
                            "score": n * 3,
                            "num_comments": 12,
                            "created_utc": 1766131200.0,
                            "permalink": format!("/r/rust/comments/rd{n:04}/saved_post_{n}/")
                        }
                    })
                })
                .collect();
            return json!({
                "ok": true,
                "data": {
                    "kind": "Listing",
                    "data": {
                        "after": Value::Null,
                        "children": children
                    }
                }
            });
        } else {
            let children: Vec<Value> = (1..=100)
                .map(|n| {
                    json!({
                        "kind": "t3",
                        "data": {
                            "id": format!("rd{n:04}"),
                            "title": format!("Saved Reddit Post #{n}"),
                            "selftext": format!("Detailed body for saved Reddit post #{n}"),
                            "author": format!("redditor_{n}"),
                            "subreddit": "rust",
                            "subreddit_name_prefixed": "r/rust",
                            "score": n * 3,
                            "num_comments": 12,
                            "created_utc": 1766131200.0,
                            "permalink": format!("/r/rust/comments/rd{n:04}/saved_post_{n}/")
                        }
                    })
                })
                .collect();
            return json!({
                "ok": true,
                "data": {
                    "kind": "Listing",
                    "data": {
                        "after": "t3_page2",
                        "children": children
                    }
                }
            });
        }
    }

    // ── Zhihu ──
    if code.contains("/api/v4/me?include=url_token") {
        return json!({ "url_token": "ideadig-tester" });
    }
    if code.contains("/api/v4/people/ideadig-tester/collections") {
        let mut col = json!({
            "id": 83283292,
            "title": "AI Systems",
            "description": "Core readings"
        });
        if code.contains("item_count") {
            col["item_count"] = json!(4);
        }
        return json!({
            "data": [col],
            "paging": { "is_end": true, "totals": 1 }
        });
    }
    if code.contains("/api/v4/collections/83283292/items") {
        return json!({
            "data": [
                {
                    "created": "2026-12-17T16:56:17+08:00",
                    "content": {
                        "type": "answer",
                        "id": 1001,
                        "question": { "id": 2001, "title": "如何看待本地优先知识库？" },
                        "content": "<p>本地优先强调数据主权和离线可用性。</p>",
                        "author": { "name": "知乎作者A" },
                        "voteup_count": 128,
                        "url": "https://www.zhihu.com/question/2001/answer/1001"
                    }
                },
                {
                    "content": {
                        "type": "zvideo",
                        "id": 9001,
                        "title": "不支持的视频收藏项"
                    }
                },
                {
                    "created": "2026-12-12T12:23:03+08:00",
                    "content": {
                        "type": "article",
                        "id": 1002,
                        "title": "Rust 嵌入式运行时架构实践",
                        "content": "<p>文章正文分析 Rust 桌面应用架构。</p>",
                        "author": { "name": "知乎作者B" },
                        "voteup_count": 256,
                        "url": "https://zhuanlan.zhihu.com/p/1002"
                    }
                },
                {
                    "content": {
                        "type": "course",
                        "id": 9002,
                        "title": "不支持的盐选课程"
                    }
                }
            ],
            "paging": { "is_end": true, "totals": 4 }
        });
    }

    json!({})
}

fn build_mock_webcli(adapters_dir: &Path) -> WebCli {
    WebCli::builder()
        .access_policy(AccessPolicy::ReadOnly)
        .window_mode(WindowMode::Background)
        .fs_policy(FsPolicy::NoDiskIo)
        .external_adapters_dir(adapters_dir)
        .js_pool_size(1)
        .build_with_transport(MockBridge::new())
        .expect("build mock webcli with external adapters")
}

#[test]
fn parses_real_rss_opml_119_feeds() {
    let opml_path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/data/rss.opml");
    let xml = std::fs::read_to_string(&opml_path).expect("read tests/data/rss.opml");
    let feeds = parse_opml(&xml).expect("parse real rss.opml");

    assert_eq!(feeds.len(), 119);
    for feed in &feeds {
        assert!(
            feed.xml_url.starts_with("http://") || feed.xml_url.starts_with("https://"),
            "unexpected xml_url: {}",
            feed.xml_url
        );
        assert!(!feed.title.trim().is_empty());
    }

    // Verify nested category folder extraction as well
    let nested = r#"<?xml version="1.0" encoding="UTF-8"?>
<opml version="2.0">
  <body>
    <outline text="Engineering">
      <outline text="Rust Blog" xmlUrl="https://blog.rust-lang.org/feed.xml" htmlUrl="https://blog.rust-lang.org" />
    </outline>
  </body>
</opml>"#;
    let nested_feeds = parse_opml(nested).expect("parse nested opml");
    assert_eq!(nested_feeds.len(), 1);
    assert_eq!(nested_feeds[0].category.as_deref(), Some("Engineering"));
}

#[test]
fn parse_opml_rejects_truncated_xml_at_eof() {
    let missing_closing_body_and_opml = r#"<?xml version="1.0" encoding="UTF-8"?>
<opml version="2.0">
  <body>
    <outline text="Feed A" xmlUrl="https://a.example.com/feed.xml" />
    <outline text="Feed B" xmlUrl="https://b.example.com/feed.xml" />"#;
    let err = parse_opml(missing_closing_body_and_opml)
        .expect_err("truncated OPML missing closing tags must fail");
    assert!(
        matches!(err, ideadig_connectors::ConnectorError::OpmlParse(_)),
        "expected OpmlParse error, got {err:?}"
    );

    let unclosed_folder = r#"<?xml version="1.0" encoding="UTF-8"?>
<opml version="2.0">
  <body>
    <outline title="Tech">
      <outline text="Feed C" xmlUrl="https://c.example.com/feed.xml" />
  </body>
</opml>"#;
    let err = parse_opml(unclosed_folder)
        .expect_err("truncated OPML with unclosed folder outline must fail");
    assert!(
        matches!(err, ideadig_connectors::ConnectorError::OpmlParse(_)),
        "expected OpmlParse error, got {err:?}"
    );
}

#[test]
fn parse_opml_emits_empty_xml_url_outline_for_invalid_counting() {
    let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<opml version="2.0">
  <body>
    <outline text="Folder">
      <outline title="Empty Attr" type="rss" xmlUrl="" />
      <outline title="Whitespace Attr" type="rss" xmlUrl="   " />
      <outline title="Valid" type="rss" xmlUrl="https://ok.example/feed.xml" />
    </outline>
    <outline text="Empty Start" xmlUrl="">
      <outline title="Nested Valid" xmlUrl="https://nested.example/feed.xml" />
    </outline>
  </body>
</opml>"#;
    let feeds = parse_opml(xml).expect("parse opml with empty xmlUrl");
    assert_eq!(feeds.len(), 5);
    assert_eq!(feeds[0].title, "Empty Attr");
    assert_eq!(feeds[0].xml_url, "");
    assert_eq!(feeds[0].category.as_deref(), Some("Folder"));
    assert_eq!(feeds[1].title, "Whitespace Attr");
    assert_eq!(feeds[1].xml_url, "");
    assert_eq!(feeds[2].xml_url, "https://ok.example/feed.xml");
    assert_eq!(feeds[3].title, "Empty Start");
    assert_eq!(feeds[3].xml_url, "");
    assert_eq!(feeds[4].xml_url, "https://nested.example/feed.xml");
    assert_eq!(feeds[4].category, None);
}

#[tokio::test]
async fn rss_connector_handles_atom_rss_and_304() {
    let long_body = "Long analytical article body ".repeat(20);
    let rss_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0">
  <channel>
    <title>IdeaDig Test RSS</title>
    <link>https://example.com</link>
    <description>Mock RSS Feed</description>
    <item>
      <guid>rss-item-short</guid>
      <title>Short Teaser</title>
      <link>https://example.com/posts/short</link>
      <description>&lt;p&gt;Brief teaser under 300 chars.&lt;/p&gt;</description>
      <pubDate>Sat, 19 Dec 2026 08:00:00 GMT</pubDate>
    </item>
    <item>
      <guid>rss-item-long</guid>
      <title>Full Essay</title>
      <link>https://example.com/posts/long</link>
      <description>{long_body}</description>
      <pubDate>Sat, 19 Dec 2026 09:00:00 GMT</pubDate>
    </item>
  </channel>
</rss>"#
    );

    let atom_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom">
  <title>IdeaDig Test Atom</title>
  <id>urn:uuid:ideadig-test-atom</id>
  <updated>2026-12-19T10:00:00Z</updated>
  <entry>
    <id>atom-entry-1</id>
    <title>Atom Paper Digest</title>
    <link href="https://example.com/atom/1" />
    <updated>2026-12-19T10:00:00Z</updated>
    <author><name>Alice</name></author>
    <summary>Short atom summary.</summary>
  </entry>
</feed>"#
        .to_string();

    let app = Router::new()
        .route(
            "/rss",
            get({
                let rss_xml = rss_xml.clone();
                move |headers: HeaderMap| {
                    let rss_xml = rss_xml.clone();
                    async move {
                        let inm = headers
                            .get(header::IF_NONE_MATCH)
                            .and_then(|v| v.to_str().ok());
                        if inm == Some("\"v1-etag\"") {
                            return (
                                StatusCode::NOT_MODIFIED,
                                [(header::ETAG, "\"v1-etag\"")],
                                String::new(),
                            )
                                .into_response();
                        }
                        (
                            StatusCode::OK,
                            [
                                (header::CONTENT_TYPE, "application/rss+xml; charset=utf-8"),
                                (header::ETAG, "\"v1-etag\""),
                                (header::LAST_MODIFIED, "Sat, 19 Dec 2026 09:00:00 GMT"),
                            ],
                            rss_xml,
                        )
                            .into_response()
                    }
                }
            }),
        )
        .route(
            "/atom",
            get(move || {
                let atom_xml = atom_xml.clone();
                async move {
                    (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "application/atom+xml; charset=utf-8")],
                        atom_xml,
                    )
                }
            }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let connector = RssConnector::new().expect("create RssConnector");

    // 1. Initial RSS fetch
    let rss_url = format!("http://{addr}/rss");
    let first = connector
        .fetch_feed(&rss_url, None, None)
        .await
        .expect("fetch mock rss");
    assert!(!first.not_modified);
    assert_eq!(first.etag.as_deref(), Some("\"v1-etag\""));
    assert_eq!(
        first.last_modified.as_deref(),
        Some("Sat, 19 Dec 2026 09:00:00 GMT")
    );
    assert_eq!(first.items.len(), 2);
    assert_eq!(first.items[0].title, "Short Teaser");
    assert!(first.items[0].needs_full_text);
    assert_eq!(first.items[1].title, "Full Essay");
    assert!(!first.items[1].needs_full_text);

    // 2. Conditional 304 fetch with ETag
    let second = connector
        .fetch_feed(&rss_url, first.etag.as_deref(), first.last_modified.as_deref())
        .await
        .expect("conditional 304 fetch");
    assert!(second.not_modified);
    assert!(second.items.is_empty());
    assert_eq!(second.etag.as_deref(), Some("\"v1-etag\""));

    // 3. Atom fetch
    let atom_url = format!("http://{addr}/atom");
    let atom = connector
        .fetch_feed(&atom_url, None, None)
        .await
        .expect("fetch mock atom");
    assert!(!atom.not_modified);
    assert_eq!(atom.items.len(), 1);
    assert_eq!(atom.items[0].title, "Atom Paper Digest");
    assert_eq!(atom.items[0].author.as_deref(), Some("Alice"));
    assert!(atom.items[0].needs_full_text);

    server.abort();
}

#[test]
fn materializes_tier1_override_adapters() {
    let tmp = TempDir::new().unwrap();
    let adapters_dir = tmp.path().join("adapters");

    let paths = materialize_tier1_adapters(&adapters_dir).expect("materialize Tier-1 adapters");
    assert_eq!(paths.len(), 18);
    for rel in [
        "weibo/format.js",
        "weibo/favorites.js",
        "weibo/likes.js",
        "weibo/post.js",
        "weibo/search.js",
        "reddit/saved.js",
        "zhihu/rich-html.js",
        "zhihu/collections.js",
        "zhihu/collection.js",
        "zhihu/answer-detail.js",
        "zhihu/question.js",
        "zhihu/search.js",
        "twitter/rich-tweet.js",
        "twitter/article.js",
        "twitter/bookmarks.js",
        "twitter/likes.js",
        "twitter/search.js",
        "twitter/thread.js",
    ] {
        assert!(adapters_dir.join(rel).is_file(), "missing materialized {rel}");
    }

    let webcli = build_mock_webcli(&adapters_dir);
    for (site, cmd) in [
        ("weibo", "favorites"),
        ("weibo", "likes"),
        ("weibo", "post"),
        ("weibo", "search"),
        ("reddit", "saved"),
        ("zhihu", "collections"),
        ("zhihu", "collection"),
        ("zhihu", "answer-detail"),
        ("zhihu", "question"),
        ("zhihu", "search"),
        ("twitter", "article"),
        ("twitter", "bookmarks"),
        ("twitter", "likes"),
        ("twitter", "search"),
        ("twitter", "thread"),
    ] {
        assert_eq!(
            webcli
                .command(site, cmd)
                .unwrap_or_else(|| panic!("missing command {site}/{cmd}"))
                .origin,
            AdapterOrigin::External,
            "expected External origin for {site}/{cmd}"
        );
    }
}

#[tokio::test]
async fn bookmark_cap_clamps_to_500_and_early_stops_on_5_seen() {
    assert_eq!(clamp_bookmark_limit(999), 500);
    assert_eq!(clamp_bookmark_limit(500), 500);
    assert_eq!(clamp_bookmark_limit(120), 120);

    // 12 items: indices 0..3 unseen, 3..8 seen (5 consecutive -> early stop), 8..12 unseen
    let sample_items: Vec<RawFeedItem> = (0..12)
        .map(|i| RawFeedItem {
            external_id: format!("bm-{i}"),
            url: format!("https://example.com/bm/{i}"),
            title: format!("Item {i}"),
            author: None,
            platform: "twitter".to_string(),
            published_at: None,
            content: "sample".to_string(),
            is_bookmark: true,
            needs_full_text: true,
        })
        .collect();
    let seen: HashSet<String> = (3..8).map(|i| format!("bm-{i}")).collect();
    let (filtered, truncated) = apply_bookmark_early_stop(sample_items, &seen, 999);
    assert!(!truncated);
    assert_eq!(
        filtered
            .iter()
            .map(|x| x.external_id.as_str())
            .collect::<Vec<_>>(),
        vec!["bm-0", "bm-1", "bm-2"]
    );

    // Zhihu override adapter skips unsupported item types and reports skipped_unsupported
    let tmp = TempDir::new().unwrap();
    let adapters_dir = tmp.path().join("adapters");
    materialize_tier1_adapters(&adapters_dir).unwrap();
    let webcli = build_mock_webcli(&adapters_dir);
    let connector = SocialConnector::with_webcli(webcli);

    let report = connector
        .sync_bookmarks("zhihu", 999, &HashSet::new())
        .await
        .expect("sync zhihu bookmarks with unsupported items");

    assert_eq!(report.platform, "zhihu");
    assert_eq!(report.items.len(), 2);
    assert_eq!(report.skipped_unsupported, 2);
    assert_eq!(report.remote_total, Some(4));
    assert!(report.items.iter().all(|item| item.is_bookmark));
    assert_eq!(
        report.items[0].url,
        "https://www.zhihu.com/question/2001/answer/1001"
    );
    assert_eq!(
        report.items[0].published_at.as_deref(),
        Some("2026-12-17T08:56:17+00:00")
    );
    assert_eq!(report.items[1].url, "https://zhuanlan.zhihu.com/p/1002");
    assert_eq!(
        report.items[1].published_at.as_deref(),
        Some("2026-12-12T04:23:03+00:00")
    );
}

#[tokio::test]
async fn weibo_and_reddit_override_adapters_paginate_past_50_and_100() {
    let tmp = TempDir::new().unwrap();
    let adapters_dir = tmp.path().join("adapters");
    materialize_tier1_adapters(&adapters_dir).unwrap();
    let webcli = build_mock_webcli(&adapters_dir);
    let connector = SocialConnector::with_webcli(webcli);

    // 1. Weibo: 40 likes (Dec 20) + 120 favorites (Dec 19) merged newest-first, capped at 120
    let weibo_report = connector
        .sync_bookmarks("weibo", 120, &HashSet::new())
        .await
        .expect("sync 120 weibo favorites + likes");
    assert_eq!(weibo_report.platform, "weibo");
    assert_eq!(weibo_report.items.len(), 120);
    assert!(weibo_report.items[0].url.starts_with("https://weibo.com/88880002/Lk"));
    assert_eq!(
        weibo_report.items[0].published_at.as_deref(),
        Some("2026-12-20T01:00:00+00:00")
    );
    let mut weibo_urls = HashSet::new();
    let mut weibo_ids = HashSet::new();
    let mut likes_count = 0usize;
    let mut favs_count = 0usize;
    for item in &weibo_report.items {
        assert!(item.is_bookmark);
        if item.url.starts_with("https://weibo.com/88880002/Lk") {
            likes_count += 1;
        } else if item.url.starts_with("https://weibo.com/88880001/Mb") {
            favs_count += 1;
        } else {
            panic!("unexpected weibo canonical url: {}", item.url);
        }
        assert!(!item.url.contains("/u/page/fav/"));
        assert!(weibo_urls.insert(item.url.clone()), "duplicate weibo url");
        assert!(
            weibo_ids.insert(item.external_id.clone()),
            "duplicate weibo id"
        );
    }
    assert_eq!(likes_count, 40);
    assert_eq!(favs_count, 80);

    // 1b. Independent early-stop: even if all favorites are already seen, unseen likes still sync
    let seen_favs: HashSet<String> = (1..=120).map(|n| format!("500000{n:04}")).collect();
    let weibo_likes_only = connector
        .sync_bookmarks("weibo", 120, &seen_favs)
        .await
        .expect("sync unseen weibo likes when favorites are already seen");
    assert_eq!(weibo_likes_only.items.len(), 40);
    assert!(
        weibo_likes_only
            .items
            .iter()
            .all(|i| i.external_id.starts_with("600000"))
    );

    // 1c. Twitter: empty bookmarks falls through to twitter/likes seamlessly
    let tw_report = connector
        .sync_bookmarks("twitter", 50, &HashSet::new())
        .await
        .expect("sync twitter bookmarks + likes");
    assert_eq!(tw_report.platform, "twitter");
    assert_eq!(tw_report.items.len(), 1);
    assert_eq!(tw_report.items[0].external_id, "2134081779761860756");
    assert_eq!(
        tw_report.items[0].published_at.as_deref(),
        Some("2026-12-19T00:22:00+00:00")
    );

    // 2. Reddit: 150 items across 2 cursor pages (>100), canonical URLs
    let reddit_report = connector
        .sync_bookmarks("reddit", 150, &HashSet::new())
        .await
        .expect("sync 150 reddit saved");
    assert_eq!(reddit_report.platform, "reddit");
    assert_eq!(reddit_report.items.len(), 150);
    let mut reddit_urls = HashSet::new();
    let mut reddit_ids = HashSet::new();
    for item in &reddit_report.items {
        assert!(item.is_bookmark);
        assert!(
            item.url.starts_with("https://www.reddit.com/r/rust/comments/"),
            "unexpected reddit canonical url: {}",
            item.url
        );
        assert!(reddit_urls.insert(item.url.clone()), "duplicate reddit url");
        assert!(
            reddit_ids.insert(item.external_id.clone()),
            "duplicate reddit id"
        );
    }

    // 3. Verify explicit limit caps pagination cleanly
    let reddit_capped = connector
        .sync_bookmarks("reddit", 115, &HashSet::new())
        .await
        .expect("sync capped reddit saved");
    assert_eq!(reddit_capped.items.len(), 115);

    // 4. Verify adapter-level seen_ids early-stop returns 0 duplicate items on re-sync
    let mut seen_all_weibo = seen_favs.clone();
    seen_all_weibo.extend((1..=40).map(|n| format!("600000{n:04}")));
    let weibo_repeat = connector
        .sync_bookmarks("weibo", 120, &seen_all_weibo)
        .await
        .expect("repeat sync weibo with all top items seen");
    assert!(weibo_repeat.items.is_empty(), "already-fetched weibo bookmarks must not be re-fetched");

    let reddit_repeat = connector
        .sync_bookmarks("reddit", 150, &reddit_ids)
        .await
        .expect("repeat sync reddit with all items seen");
    assert!(reddit_repeat.items.is_empty(), "already-fetched reddit bookmarks must not be re-fetched");
}

#[tokio::test]
async fn noop_video_connector_returns_v1_unsupported() {
    let noop = NoopVideoConnector;
    let video: &dyn VideoConnector = &noop;
    let transcriber: &dyn AudioTranscriber = &noop;

    assert!(matches!(
        video.fetch_metadata("https://example.com/video.mp4").await,
        Err(ConnectorError::NotSupportedInV1)
    ));
    assert!(matches!(
        video.fetch_transcript("https://example.com/video.mp4").await,
        Err(ConnectorError::NotSupportedInV1)
    ));
    assert!(matches!(
        transcriber.transcribe(Path::new("/tmp/sample.wav")).await,
        Err(ConnectorError::NotSupportedInV1)
    ));
}

#[test]
fn browser_platform_and_bridge_error_classification() {
    assert!(!SocialConnector::platform_requires_browser("hn"));
    assert!(!SocialConnector::platform_requires_browser("hackernews"));
    assert!(!SocialConnector::platform_requires_browser("arxiv"));
    assert!(SocialConnector::platform_requires_browser("twitter"));
    assert!(SocialConnector::platform_requires_browser("zhihu"));
    assert!(SocialConnector::platform_requires_browser("weibo"));
    assert!(SocialConnector::platform_requires_browser("reddit"));
    assert!(SocialConnector::platform_requires_browser("youtube"));

    let ext_err = ConnectorError::WebCli(webcli::WebCliError::BrowserConnect {
        kind: webcli::BrowserConnectKind::ExtensionNotConnected,
        message: "Extension not connected".to_owned(),
        hint: None,
    });
    assert!(SocialConnector::is_bridge_unavailable_error(&ext_err));

    let other_err = ConnectorError::Unsupported("not a bridge error".to_owned());
    assert!(!SocialConnector::is_bridge_unavailable_error(&other_err));
}

#[tokio::test]
#[ignore = "requires live mac-host Chrome with OpenCLI Browser Bridge connected"]
async fn live_chrome_social_bookmarks_smoke() {
    let tmp = TempDir::new().unwrap();
    let connector = SocialConnector::new(
        tmp.path().join("webcli-state"),
        tmp.path().join("adapters"),
    )
    .expect("create live SocialConnector");

    let bridge = connector
        .wait_for_bridge_connected(std::time::Duration::from_secs(3))
        .await;
    assert!(bridge.connected, "Chrome bridge not connected: {bridge:?}");

    for platform in ["twitter", "zhihu", "weibo", "reddit"] {
        let report = connector
            .sync_bookmarks(platform, 30, &HashSet::new())
            .await
            .unwrap_or_else(|e| panic!("live sync_bookmarks({platform}) failed: {e}"));
        let first_title = report
            .items
            .first()
            .map(|i| format!("{} | {} | {}", i.published_at.as_deref().unwrap_or("-"), i.title, i.url))
            .unwrap_or_else(|| "<empty>".to_owned());
        eprintln!(
            "[live-smoke] {platform}: count={}, skipped_unsupported={}, first={first_title}",
            report.items.len(),
            report.skipped_unsupported
        );
    }
}

#[tokio::test]
#[ignore = "requires live mac-host Chrome with OpenCLI Browser Bridge connected"]
async fn live_chrome_twitter_search_smoke() {
    let tmp = TempDir::new().unwrap();
    let connector = SocialConnector::new(
        tmp.path().join("webcli-state"),
        tmp.path().join("adapters"),
    )
    .expect("create live SocialConnector");

    let bridge = connector
        .wait_for_bridge_connected(std::time::Duration::from_secs(3))
        .await;
    assert!(bridge.connected, "Chrome bridge not connected: {bridge:?}");

    let query = "\"agent harness\" OR \"context engineering\" moat sandbox memory evals";
    let items = connector
        .search_platform("twitter", query, 15)
        .await
        .unwrap_or_else(|e| panic!("live twitter search failed: {e}"));
    assert!(!items.is_empty(), "expected non-empty live twitter search results");
    eprintln!(
        "[live-smoke] twitter search count={}, first={} | {}",
        items.len(),
        items[0].author.as_deref().unwrap_or("-"),
        items[0].url
    );
}


// ── Social Media Image MD5 Localization & Typography/Layout Conversion Tests ──

const SAMPLE_PNG_BYTES: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
    0x52, 0x01, 0x02, 0x03, 0x04,
];
const SAMPLE_JPG_BYTES: &[u8] = &[
    0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0x4A, 0x46, 0x49, 0x46, 0x00, 0x01, 0xAA, 0xBB, 0xCC,
    0xDD,
];
const SAMPLE_WEBP_BYTES: &[u8] = &[
    0x52, 0x49, 0x46, 0x46, 0x10, 0x00, 0x00, 0x00, 0x57, 0x45, 0x42, 0x50, 0x56, 0x50, 0x38,
    0x20, 0x11, 0x22, 0x33, 0x44,
];

type SeenReferers = Arc<Mutex<Vec<(String, Option<String>)>>>;

async fn spawn_mock_image_server() -> (String, SeenReferers, tokio::task::JoinHandle<()>) {
    let seen_referers: SeenReferers = Arc::new(Mutex::new(Vec::new()));

    let make_handler = {
        let seen = Arc::clone(&seen_referers);
        move |label: &'static str, content_type: &'static str, body: &'static [u8]| {
            let seen = Arc::clone(&seen);
            move |headers: HeaderMap| {
                let seen = Arc::clone(&seen);
                async move {
                    let referer = headers
                        .get(header::REFERER)
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_string);
                    seen.lock().unwrap().push((label.to_string(), referer));
                    (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, content_type)],
                        body.to_vec(),
                    )
                        .into_response()
                }
            }
        }
    };

    let app = Router::new()
        .route(
            "/weibo/pic1.png",
            get(make_handler("weibo-pic1", "image/png", SAMPLE_PNG_BYTES)),
        )
        .route(
            "/weibo/pic1-dup.png",
            get(make_handler("weibo-pic1-dup", "image/png", SAMPLE_PNG_BYTES)),
        )
        .route(
            "/weibo/pic2.jpg",
            get(make_handler("weibo-pic2", "image/jpeg", SAMPLE_JPG_BYTES)),
        )
        .route(
            "/weibo/rt.webp",
            get(make_handler("weibo-rt", "image/webp", SAMPLE_WEBP_BYTES)),
        )
        .route(
            "/zhihu/fig.png",
            get(make_handler("zhihu-fig", "image/png", SAMPLE_PNG_BYTES)),
        )
        .route(
            "/zhihu/pin.jpg",
            get(make_handler("zhihu-pin", "image/jpeg", SAMPLE_JPG_BYTES)),
        )
        .route(
            "/twitter/photo.jpg",
            get(make_handler("twitter-photo", "image/jpeg", SAMPLE_JPG_BYTES)),
        )
        .route(
            "/twitter/poster.png",
            get(make_handler("twitter-poster", "image/png", SAMPLE_PNG_BYTES)),
        )
        .route(
            "/twitter/quote.webp",
            get(make_handler("twitter-quote", "image/webp", SAMPLE_WEBP_BYTES)),
        )
        .route(
            "/broken.jpg",
            get(|| async { (StatusCode::NOT_FOUND, "not found").into_response() }),
        );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}"), seen_referers, handle)
}

#[tokio::test]
async fn local_mock_image_server_md5_referer_dedup_and_markdown_rewrite() {
    let (base_url, seen_referers, server) = spawn_mock_image_server().await;
    let tmp = TempDir::new().unwrap();
    let media_dir = tmp.path().join("media");
    let localizer = MediaLocalizer::new().expect("create MediaLocalizer");

    let png_md5 = md5_hex(SAMPLE_PNG_BYTES);
    let jpg_md5 = md5_hex(SAMPLE_JPG_BYTES);
    let webp_md5 = md5_hex(SAMPLE_WEBP_BYTES);
    assert_eq!(png_md5.len(), 32);
    assert!(png_md5.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
    assert_eq!(detect_image_extension(SAMPLE_PNG_BYTES, None, "http://x/a"), "png");
    assert_eq!(detect_image_extension(SAMPLE_JPG_BYTES, None, "http://x/a"), "jpg");
    assert_eq!(detect_image_extension(SAMPLE_WEBP_BYTES, None, "http://x/a"), "webp");
    assert_eq!(referer_for_image("https://wx1.sinaimg.cn/large/a.jpg", ""), Some("https://weibo.com/"));
    assert_eq!(referer_for_image("https://pic1.zhimg.com/v2-a.jpg", ""), Some("https://www.zhihu.com/"));
    assert_eq!(referer_for_image("https://pbs.twimg.com/media/a.jpg", ""), Some("https://x.com/"));
    assert!(should_skip_image_url("data:image/svg+xml;utf8,abc"));
    assert!(should_skip_image_url("https://face.t.sinajs.cn/t4/appstyle/expression/ext/normal/1.png"));
    assert!(should_skip_image_url("https://pbs.twimg.com/profile_images/123/avatar_400x400.jpg"));
    assert_eq!(infer_platform_from_url("https://weibo.com/123/Abc"), Some("weibo"));
    assert_eq!(infer_platform_from_url("https://www.zhihu.com/question/1/answer/2"), Some("zhihu"));
    assert_eq!(infer_platform_from_url("https://x.com/alice/status/123"), Some("twitter"));

    // 1. Weibo markdown with duplicate image bytes, blockquote image, and a 404 fallback image
    let weibo_md = format!(
        "正文第一行  \n正文第二行\n\n![图片 1]({base_url}/weibo/pic1.png)\n\n![图片 2]({base_url}/weibo/pic1-dup.png)\n\n![坏图]({base_url}/broken.jpg)\n\n> **@原作者**：转发内容\n>\n> ![图片 1]({base_url}/weibo/rt.webp)"
    );
    let rewritten_wb = localizer
        .localize_markdown_images(&weibo_md, &[], "weibo", Some(&media_dir))
        .await;

    assert!(rewritten_wb.contains(&format!("![图片 1](media/{png_md5}.png)")));
    assert!(rewritten_wb.contains(&format!("![图片 2](media/{png_md5}.png)")));
    assert!(rewritten_wb.contains(&format!("> ![图片 1](media/{webp_md5}.webp)")));
    // 404 image gracefully falls back to original remote URL
    assert!(rewritten_wb.contains(&format!("![坏图]({base_url}/broken.jpg)")));
    assert!(media_dir.join(format!("{png_md5}.png")).is_file());
    assert!(media_dir.join(format!("{webp_md5}.webp")).is_file());

    // Only 2 unique files written on disk (pic1.png and pic1-dup.png deduplicated by MD5!)
    let files_count = std::fs::read_dir(&media_dir).unwrap().count();
    assert_eq!(files_count, 2);

    // 2. Zhihu & Twitter Referer verification
    let zh_md = format!("![知乎图]({base_url}/zhihu/pin.jpg)");
    let rewritten_zh = localizer
        .localize_markdown_images(&zh_md, &[], "zhihu", Some(&media_dir))
        .await;
    assert_eq!(rewritten_zh, format!("![知乎图](media/{jpg_md5}.jpg)"));

    let tw_md = format!("![视频封面]({base_url}/twitter/poster.png)");
    let rewritten_tw = localizer
        .localize_markdown_images(&tw_md, &[], "twitter", Some(&media_dir))
        .await;
    assert_eq!(rewritten_tw, format!("![视频封面](media/{png_md5}.png)"));

    {
        let refs = seen_referers.lock().unwrap();
        assert!(refs.iter().any(|(k, r)| k == "weibo-pic1" && r.as_deref() == Some("https://weibo.com/")));
        assert!(refs.iter().any(|(k, r)| k == "zhihu-pin" && r.as_deref() == Some("https://www.zhihu.com/")));
        assert!(refs.iter().any(|(k, r)| k == "twitter-poster" && r.as_deref() == Some("https://x.com/")));
    }

    // 3. Switching media_dir re-verifies file existence and downloads cleanly into the new dir
    let media_dir_2 = tmp.path().join("media_dir_2");
    let rewritten_new_dir = localizer
        .localize_markdown_images(&zh_md, &[], "zhihu", Some(&media_dir_2))
        .await;
    assert_eq!(rewritten_new_dir, format!("![知乎图](media/{jpg_md5}.jpg)"));
    assert!(media_dir_2.join(format!("{jpg_md5}.jpg")).is_file());

    server.abort();
}

struct RichSocialMockBridge {
    base_url: String,
    current_url: Mutex<String>,
}

impl RichSocialMockBridge {
    fn new(base_url: String) -> Arc<Self> {
        Arc::new(Self {
            base_url,
            current_url: Mutex::new(String::new()),
        })
    }
}

impl BrowserCommandBridge for RichSocialMockBridge {
    fn send_command(
        &self,
        req: BridgeCommandRequest,
    ) -> Pin<Box<dyn Future<Output = Result<BridgeCommandResponse, WebCliError>> + Send>> {
        if req.action == "navigate" {
            if let Some(url) = req.payload.get("url").and_then(Value::as_str) {
                *self.current_url.lock().unwrap() = url.to_string();
            }
            return Box::pin(async {
                Ok(BridgeCommandResponse {
                    data: json!({ "timedOut": false }),
                    page: Some("page-1".to_string()),
                })
            });
        }

        let current_url = self.current_url.lock().unwrap().clone();
        let base = self.base_url.clone();
        let data = match req.action.as_str() {
            "tabs" => json!([{ "page": "page-1", "active": true, "url": current_url }]),
            "cookies" => {
                let url_arg = req.payload.get("url").and_then(Value::as_str).unwrap_or("");
                if url_arg.contains("x.com") || current_url.contains("x.com") {
                    json!([
                        { "name": "ct0", "value": "mock-ct0-token", "domain": ".x.com" },
                        { "name": "twid", "value": "u%3D200470872", "domain": ".x.com" }
                    ])
                } else {
                    json!([])
                }
            }
            "close-window" | "close-owned-tab" | "lease-release" => json!({ "ok": true }),
            "exec" => {
                let code = req.payload.get("code").and_then(Value::as_str).unwrap_or("");
                dispatch_rich_mock_eval(code, &current_url, &base)
            }
            _ => json!({ "ok": true }),
        };

        Box::pin(async move {
            Ok(BridgeCommandResponse {
                data,
                page: Some("page-1".to_string()),
            })
        })
    }
}

fn dispatch_rich_mock_eval(code: &str, current_url: &str, base: &str) -> Value {
    if code.contains("waitForDomStable") || code.contains("navigator.webdriver") {
        return json!({ "timedOut": false });
    }
    if code.trim() == "window.location.href" || (code.contains("location.href") && code.len() < 80) {
        return json!(current_url);
    }

    // ── Weibo rich longtext + retweet + multi-image mock ──
    if code.contains("__vue_app__") {
        return json!("123456");
    }
    if code.contains("/ajax/statuses/likelist") {
        return json!({ "ok": 1, "data": { "list": [] } });
    }
    if code.contains("/ajax/statuses/longtext?id=700001") {
        return json!({
            "ok": 1,
            "data": {
                "longTextContent": "第一段第一行\n第一段第二行 <img alt=\"[笑cry]\" src=\"https://face.t.sinajs.cn/t4/appstyle/expression/1.png\"><br><br>第二段包含短链 http://t.cn/A6Rust1"
            }
        });
    }
    if code.contains("/ajax/statuses/longtext?id=700002") {
        return json!({
            "ok": 1,
            "data": {
                "longTextContent": "原博长文第一行\n原博长文第二行"
            }
        });
    }
    if code.contains("/ajax/favorites/all_fav") {
        let page = extract_query_uint(code, "&page=").unwrap_or(1);
        if page > 1 {
            return json!({ "ok": 1, "data": [] });
        }
        return json!({
            "ok": 1,
            "data": [{
                "idstr": "700001",
                "mblogid": "WbRich01",
                "isLongText": true,
                "text_raw": "截断短文本...",
                "url_struct": [{
                    "short_url": "http://t.cn/A6Rust1",
                    "ori_url": "https://rust-lang.org/",
                    "url_title": "Rust 官网"
                }],
                "pic_ids": ["p1", "p2"],
                "pic_infos": {
                    "p1": { "largest": { "url": format!("{base}/weibo/pic1.png") } },
                    "p2": { "mw2000": { "url": format!("{base}/weibo/pic2.jpg") } }
                },
                "retweeted_status": {
                    "idstr": "700002",
                    "isLongText": true,
                    "text_raw": "原博截断...",
                    "user": { "idstr": "999", "screen_name": "原作者" },
                    "pic_ids": ["rt1"],
                    "pic_infos": {
                        "rt1": { "original": { "url": format!("{base}/weibo/rt.webp") } }
                    }
                },
                "created_at": "Sun Dec 20 10:00:00 +0800 2026",
                "source": "<a href=\"#\">Weibo Web</a>",
                "attitudes_count": 42,
                "comments_count": 5,
                "reposts_count": 8,
                "user": { "idstr": "8888", "screen_name": "微博博主" }
            }]
        });
    }

    // ── Zhihu rich HTML + Pin + answer-detail mock ──
    if code.contains("/api/v4/me?include=url_token") {
        return json!({ "url_token": "ideadig-rich" });
    }
    if code.contains("/api/v4/people/ideadig-rich/collections") {
        return json!({
            "data": [{ "id": 99001, "title": "Rich Readings", "item_count": 2 }],
            "paging": { "is_end": true, "totals": 1 }
        });
    }
    if code.contains("/api/v4/collections/99001/items") {
        let rich_answer_html = format!(
            concat!(
                "<h2>架构设计</h2>",
                "<p>支持<strong>加粗</strong>与<em>斜体</em>，外链：<a href=\"https://link.zhihu.com/?target=https%3A%2F%2Frust-lang.org%2F\">Rust 官网</a>。</p>",
                "<p>行内公式 <span class=\"ztext-math\" data-tex=\"E = mc^2\">E = mc^2</span></p>",
                "<p><span class=\"ztext-math\" data-tex=\"a_i + b_j = c_k \\\\\">a_i + b_j = c_k</span></p>",
                "<ul><li>要点一</li><li>要点二</li></ul>",
                "<blockquote><p>本地优先原则</p></blockquote>",
                "<pre><code class=\"language-rust\">fn main() {{}}</code></pre>",
                "<figure><noscript><img src=\"{base}/zhihu/fig.png\"></noscript>",
                "<img src=\"data:image/svg+xml;utf8,placeholder\" data-original=\"{base}/zhihu/fig.png\" data-actualsrc=\"{base}/zhihu/fig.png\">",
                "<figcaption>架构示意图</figcaption></figure>"
            ),
            base = base
        );
        return json!({
            "data": [
                {
                    "created": "2026-12-19T12:00:00+08:00",
                    "content": {
                        "type": "answer",
                        "id": 3001,
                        "question": { "id": 4001, "title": "Rust 本地优先架构实践" },
                        "content": rich_answer_html,
                        "author": { "name": "知乎架构师" },
                        "voteup_count": 320,
                        "url": "https://www.zhihu.com/question/4001/answer/3001"
                    }
                },
                {
                    "created": "2026-12-18T12:00:00+08:00",
                    "content": {
                        "type": "pin",
                        "id": 3002,
                        "content": [
                            { "type": "text", "content": "想法第一段" },
                            { "type": "image", "original_url": format!("{base}/zhihu/pin.jpg") },
                            { "type": "link", "title": "延伸阅读", "url": "https://link.zhihu.com/?target=https%3A%2F%2Fexample.com%2Fdoc" }
                        ],
                        "author": { "name": "想法作者" },
                        "reaction_count": 15,
                        "url": "https://www.zhihu.com/pin/3002"
                    }
                }
            ],
            "paging": { "is_end": true, "totals": 2 }
        });
    }
    if code.contains("/api/v4/answers/3001") {
        let rich_answer_html = format!(
            "<h2>完整回答</h2><p>公式 <span class=\"ztext-math\" data-tex=\"x_1 + x_2\">x_1 + x_2</span></p><figure><img src=\"data:image/svg+xml;utf8,x\" data-original=\"{base}/zhihu/fig.png\"></figure>"
        );
        return json!({
            "id": 3001,
            "content": rich_answer_html,
            "voteup_count": 320,
            "comment_count": 12,
            "created_time": 1766131200,
            "updated_time": 1766134800,
            "author": { "name": "知乎架构师" },
            "question": { "id": 4001, "title": "Rust 本地优先架构实践" }
        });
    }

    // ── Twitter rich bookmark + thread mock ──
    if code.contains("placeholder.json") && code.contains("operationName") {
        return Value::Null;
    }
    if code.contains("/UserByRestId?") {
        return json!({
            "data": { "user": { "result": { "__typename": "User", "rest_id": "200470872", "core": { "screen_name": "ideadig_tw" } } } }
        });
    }
    if code.contains("/UserByScreenName?") {
        return json!({
            "data": { "user": { "result": { "__typename": "User", "rest_id": "200470872" } } }
        });
    }
    if code.contains("/Likes?") {
        return json!({
            "data": { "user": { "result": { "__typename": "User", "timeline": { "timeline": { "instructions": [] } } } } }
        });
    }
    if code.contains("/Bookmarks?") {
        return json!({
            "data": {
                "bookmark_timeline_v2": {
                    "timeline": {
                        "instructions": [{
                            "entries": [{
                                "entryId": "tweet-7001",
                                "content": {
                                    "entryType": "TimelineTimelineItem",
                                    "itemContent": {
                                        "tweet_results": {
                                            "result": {
                                                "__typename": "Tweet",
                                                "rest_id": "7001",
                                                "core": {
                                                    "user_results": {
                                                        "result": { "core": { "screen_name": "alice", "name": "Alice" } }
                                                    }
                                                },
                                                "note_tweet": {
                                                    "note_tweet_results": {
                                                        "result": {
                                                            "text": "BoldTitle &amp; Notes\nLine 2\n\nRead https://t.co/doc1 https://t.co/media1",
                                                            "entity_set": {
                                                                "urls": [{
                                                                    "url": "https://t.co/doc1",
                                                                    "expanded_url": "https://example.com/guide",
                                                                    "display_url": "example.com/guide"
                                                                }]
                                                            },
                                                            "richtext": {
                                                                "richtext_tags": [{
                                                                    "from_index": 0,
                                                                    "to_index": 9,
                                                                    "richtext_types": ["Bold"]
                                                                }]
                                                            },
                                                            "media": {
                                                                "inline_media": [{
                                                                    "media_id": "m_photo_1",
                                                                    "index": 28
                                                                }]
                                                            }
                                                        }
                                                    }
                                                },
                                                "legacy": {
                                                    "full_text": "truncated",
                                                    "is_quote_status": true,
                                                    "favorite_count": 99,
                                                    "retweet_count": 12,
                                                    "bookmark_count": 30,
                                                    "created_at": "Sun Dec 20 08:00:00 +0000 2026",
                                                    "extended_entities": {
                                                        "media": [
                                                            {
                                                                "id_str": "m_photo_1",
                                                                "type": "photo",
                                                                "url": "https://t.co/media1",
                                                                "media_url_https": format!("{base}/twitter/photo.jpg")
                                                            },
                                                            {
                                                                "type": "video",
                                                                "url": "https://t.co/media1",
                                                                "media_url_https": format!("{base}/twitter/poster.png"),
                                                                "video_info": {
                                                                    "duration_millis": 12000,
                                                                    "variants": [{
                                                                        "content_type": "video/mp4",
                                                                        "bitrate": 832000,
                                                                        "url": "https://video.twimg.com/ext_tw_video/123/clip.mp4"
                                                                    }]
                                                                }
                                                            }
                                                        ]
                                                    }
                                                },
                                                "quoted_status_result": {
                                                    "result": {
                                                        "__typename": "Tweet",
                                                        "rest_id": "7000",
                                                        "core": {
                                                            "user_results": {
                                                                "result": { "core": { "screen_name": "bob", "name": "Bob" } }
                                                            }
                                                        },
                                                        "legacy": {
                                                            "full_text": "Quoted line 1\nQuoted line 2",
                                                            "created_at": "Sat Dec 19 08:00:00 +0000 2026",
                                                            "extended_entities": {
                                                                "media": [{
                                                                    "type": "photo",
                                                                    "media_url_https": format!("{base}/twitter/quote.webp")
                                                                }]
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }]
                        }]
                    }
                }
            }
        });
    }
    if code.contains("/TweetDetail?") {
        return json!({
            "data": {
                "threaded_conversation_with_injections_v2": {
                    "instructions": [{
                        "entries": [
                            {
                                "entryId": "tweet-7001",
                                "content": {
                                    "entryType": "TimelineTimelineItem",
                                    "itemContent": {
                                        "tweet_results": {
                                            "result": {
                                                "__typename": "Tweet",
                                                "rest_id": "7001",
                                                "core": { "user_results": { "result": { "core": { "screen_name": "alice" } } } },
                                                "legacy": {
                                                    "full_text": "Thread part 1\nSecond line",
                                                    "created_at": "Sun Dec 20 08:00:00 +0000 2026",
                                                    "extended_entities": {
                                                        "media": [{ "type": "photo", "media_url_https": format!("{base}/twitter/photo.jpg") }]
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            },
                            {
                                "entryId": "tweet-7099",
                                "content": {
                                    "entryType": "TimelineTimelineItem",
                                    "itemContent": {
                                        "tweet_results": {
                                            "result": {
                                                "__typename": "Tweet",
                                                "rest_id": "7099",
                                                "core": { "user_results": { "result": { "core": { "screen_name": "other_user" } } } },
                                                "legacy": {
                                                    "full_text": "Third party comment (should not be stitched)",
                                                    "in_reply_to_status_id_str": "7001",
                                                    "created_at": "Sun Dec 20 08:01:00 +0000 2026"
                                                }
                                            }
                                        }
                                    }
                                }
                            },
                            {
                                "entryId": "tweet-7002",
                                "content": {
                                    "entryType": "TimelineTimelineItem",
                                    "itemContent": {
                                        "tweet_results": {
                                            "result": {
                                                "__typename": "Tweet",
                                                "rest_id": "7002",
                                                "core": { "user_results": { "result": { "core": { "screen_name": "alice" } } } },
                                                "legacy": {
                                                    "full_text": "Thread part 2 by same author",
                                                    "in_reply_to_status_id_str": "7001",
                                                    "created_at": "Sun Dec 20 08:02:00 +0000 2026"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        ]
                    }]
                }
            }
        });
    }

    json!({})
}

fn build_rich_mock_connector(
    adapters_dir: &Path,
    media_dir: PathBuf,
    base_url: String,
) -> SocialConnector {
    materialize_tier1_adapters(adapters_dir).unwrap();
    let webcli = WebCli::builder()
        .access_policy(AccessPolicy::ReadOnly)
        .window_mode(WindowMode::Background)
        .fs_policy(FsPolicy::NoDiskIo)
        .external_adapters_dir(adapters_dir)
        .js_pool_size(1)
        .build_with_transport(RichSocialMockBridge::new(base_url))
        .expect("build rich mock webcli");
    SocialConnector::with_webcli(webcli).with_media_dir(media_dir)
}

#[tokio::test]
async fn weibo_longtext_retweet_and_multi_image_localization() {
    let (base_url, seen_referers, server) = spawn_mock_image_server().await;
    let tmp = TempDir::new().unwrap();
    let media_dir = tmp.path().join("media");
    let connector = build_rich_mock_connector(&tmp.path().join("adapters"), media_dir.clone(), base_url);

    // Verify Clone shares media_dir RwLock cleanly
    let cloned = connector.clone();
    assert_eq!(cloned.media_dir(), Some(media_dir.clone()));

    let report = connector
        .sync_bookmarks("weibo", 10, &HashSet::new())
        .await
        .expect("sync rich weibo bookmarks");
    assert_eq!(report.items.len(), 1);

    let item = &report.items[0];
    let png_md5 = md5_hex(SAMPLE_PNG_BYTES);
    let jpg_md5 = md5_hex(SAMPLE_JPG_BYTES);
    let webp_md5 = md5_hex(SAMPLE_WEBP_BYTES);

    // Longtext fetched, hard line break + paragraph preserved, emoji alt + t.cn expanded
    assert!(item.content.contains("第一段第一行  \n第一段第二行 [笑cry]"), "got: {}", item.content);
    assert!(item.content.contains("[Rust 官网](https://rust-lang.org/)"), "got: {}", item.content);
    // Multi-images localized to MD5 paths
    assert!(item.content.contains(&format!("![图片 1](media/{png_md5}.png)")), "got: {}", item.content);
    assert!(item.content.contains(&format!("![图片 2](media/{jpg_md5}.jpg)")), "got: {}", item.content);
    // Retweeted longtext formatted as blockquote with retweet image inside blockquote
    assert!(item.content.contains("> **@原作者**：原博长文第一行  \n> 原博长文第二行"), "got: {}", item.content);
    assert!(item.content.contains(&format!("> ![图片 1](media/{webp_md5}.webp)")), "got: {}", item.content);

    assert!(media_dir.join(format!("{png_md5}.png")).is_file());
    assert!(media_dir.join(format!("{jpg_md5}.jpg")).is_file());
    assert!(media_dir.join(format!("{webp_md5}.webp")).is_file());
    assert!(
        seen_referers
            .lock()
            .unwrap()
            .iter()
            .all(|(_, r)| r.as_deref() == Some("https://weibo.com/"))
    );

    server.abort();
}

#[tokio::test]
async fn zhihu_rich_html_to_markdown_and_md5_localization() {
    let (base_url, seen_referers, server) = spawn_mock_image_server().await;
    let tmp = TempDir::new().unwrap();
    let media_dir = tmp.path().join("media");
    let connector = build_rich_mock_connector(&tmp.path().join("adapters"), media_dir.clone(), base_url.clone());

    let png_md5 = md5_hex(SAMPLE_PNG_BYTES);
    let jpg_md5 = md5_hex(SAMPLE_JPG_BYTES);

    // 1. Direct unit test on zhihu_html_to_markdown
    let sample_html = format!(
        "<h2>标题</h2><p>公式 <span class=\"ztext-math\" data-tex=\"x_1 + y_2\">x_1 + y_2</span></p><figure><noscript><img src=\"{base_url}/zhihu/fig.png\"></noscript><img src=\"data:image/svg+xml;utf8,abc\" data-original=\"{base_url}/zhihu/fig.png\"></figure>"
    );
    let converted = zhihu_html_to_markdown(&sample_html);
    assert!(converted.contains("## 标题"), "got: {converted}");
    assert!(converted.contains("$x_1 + y_2$"), "got: {converted}");
    assert!(!converted.contains("data:image/svg+xml"), "got: {converted}");
    assert_eq!(converted.matches(&format!("{base_url}/zhihu/fig.png")).count(), 1);

    // 2. End-to-end collection sync (answer + pin) with MD5 image localization
    let report = connector
        .sync_bookmarks("zhihu", 10, &HashSet::new())
        .await
        .expect("sync rich zhihu bookmarks");
    assert_eq!(report.items.len(), 2);

    let answer = &report.items[0];
    assert!(answer.content.contains("## 架构设计"), "got: {}", answer.content);
    assert!(answer.content.contains("**加粗**"), "got: {}", answer.content);
    assert!(answer.content.contains("[Rust 官网](https://rust-lang.org/)"), "got: {}", answer.content);
    assert!(answer.content.contains("$E = mc^2$"), "got: {}", answer.content);
    assert!(answer.content.contains("$$\na_i + b_j = c_k\n$$"), "got: {}", answer.content);
    assert!(answer.content.contains("要点一"), "got: {}", answer.content);
    assert!(answer.content.contains("> 本地优先原则"), "got: {}", answer.content);
    assert!(answer.content.contains("fn main() {}"), "got: {}", answer.content);
    assert!(answer.content.contains("架构示意图"), "got: {}", answer.content);
    assert!(answer.content.contains(&format!("media/{png_md5}.png")), "got: {}", answer.content);
    assert!(!answer.content.contains("data:image/svg+xml"));

    // Pin item preserves text + localized image + unwrapped link
    let pin = &report.items[1];
    assert!(pin.content.contains("想法第一段"), "got: {}", pin.content);
    assert!(pin.content.contains(&format!("media/{jpg_md5}.jpg")), "got: {}", pin.content);
    assert!(pin.content.contains("[延伸阅读](https://example.com/doc)"), "got: {}", pin.content);

    // 3. hydrate_full_text with empty platform infers "zhihu" from URL and localizes image
    let hydrated = connector
        .hydrate_full_text("https://www.zhihu.com/question/4001/answer/3001", "")
        .await
        .expect("hydrate zhihu answer detail");
    assert!(hydrated.contains("## 完整回答"), "got: {hydrated}");
    assert!(hydrated.contains("$x_1 + x_2$"), "got: {hydrated}");
    assert!(hydrated.contains(&format!("media/{png_md5}.png")), "got: {hydrated}");

    assert!(
        seen_referers
            .lock()
            .unwrap()
            .iter()
            .all(|(_, r)| r.as_deref() == Some("https://www.zhihu.com/"))
    );

    server.abort();
}

#[tokio::test]
async fn twitter_typography_tco_quote_video_poster_and_thread_localization() {
    let (base_url, seen_referers, server) = spawn_mock_image_server().await;
    let tmp = TempDir::new().unwrap();
    let media_dir = tmp.path().join("media");
    let connector = build_rich_mock_connector(&tmp.path().join("adapters"), media_dir.clone(), base_url);

    let png_md5 = md5_hex(SAMPLE_PNG_BYTES);
    let jpg_md5 = md5_hex(SAMPLE_JPG_BYTES);
    let webp_md5 = md5_hex(SAMPLE_WEBP_BYTES);

    // 1. Direct formatter check for paragraph breaks, HTML entities, richtext, UTF-16 inline_media, t.co
    let sample_row = json!({
        "text": "🚀 Intro &amp; Summary\nSecond line\n\nCheck https://t.co/abc",
        "entities_urls": [{ "url": "https://t.co/abc", "expanded_url": "https://rust-lang.org", "display_url": "rust-lang.org" }],
        "richtext_tags": [{ "from_index": 3, "to_index": 8, "richtext_types": ["Bold", "Italic"] }],
        "inline_media": [{ "media_id": "im1", "index": 34, "url": "https://pbs.twimg.com/media/mid.jpg" }],
        "media_urls": ["https://pbs.twimg.com/media/mid.jpg", "https://pbs.twimg.com/media/tail.jpg"],
        "media_posters": ["https://pbs.twimg.com/media/mid.jpg", "https://pbs.twimg.com/media/tail.jpg"],
        "media_durations": [0, 0]
    });
    let formatted = format_twitter_tweet_markdown(sample_row.as_object().unwrap());
    assert!(formatted.contains("🚀 ***Intro*** & Summary  \nSecond line"), "got: {formatted}");
    assert!(formatted.contains("[rust-lang.org](https://rust-lang.org)"), "got: {formatted}");
    let pos_line2 = formatted.find("Second line").expect("Second line present");
    let pos_mid = formatted.find("![图片 1](https://pbs.twimg.com/media/mid.jpg)").expect("inline mid image present");
    let pos_check = formatted.find("Check [rust-lang.org]").expect("Check paragraph present");
    let pos_tail = formatted.find("![图片 2](https://pbs.twimg.com/media/tail.jpg)").expect("trailing image present");
    assert!(pos_line2 < pos_mid && pos_mid < pos_check && pos_check < pos_tail, "inline_media must sit between paragraphs without duplicating: {formatted}");
    assert_eq!(formatted.matches("https://pbs.twimg.com/media/mid.jpg").count(), 1);

    // 2. End-to-end Twitter bookmarks sync (inline_media photo + trailing video poster + quoted tweet blockquote + MD5)
    let report = connector
        .sync_bookmarks("x", 10, &HashSet::new())
        .await
        .expect("sync rich twitter bookmarks");
    assert_eq!(report.platform, "twitter");
    assert_eq!(report.items.len(), 1);

    let item = &report.items[0];
    let inline_photo_md = format!("![图片 1](media/{jpg_md5}.jpg)");
    let video_poster_md = format!("![视频封面](media/{png_md5}.png)");
    assert!(item.content.contains("**BoldTitle** & Notes  \nLine 2"), "got: {}", item.content);
    assert!(item.content.contains("[example.com/guide](https://example.com/guide)"), "got: {}", item.content);
    assert!(!item.content.contains("https://t.co/media1"), "trailing media t.co should be stripped: {}", item.content);
    assert!(item.content.contains(&inline_photo_md), "got: {}", item.content);
    assert_eq!(item.content.matches(&inline_photo_md).count(), 1, "inlined image must not duplicate: {}", item.content);
    let idx_p1 = item.content.find("Line 2").unwrap();
    let idx_inline = item.content.find(&inline_photo_md).unwrap();
    let idx_p2 = item.content.find("Read [example.com/guide]").unwrap();
    let idx_video = item.content.find(&video_poster_md).unwrap();
    assert!(idx_p1 < idx_inline && idx_inline < idx_p2 && idx_p2 < idx_video, "inline_media should stay between paragraphs: {}", item.content);
    assert!(item.content.contains("> **@bob**：Quoted line 1  \n> Quoted line 2"), "got: {}", item.content);
    assert!(item.content.contains(&format!("> ![图片 1](media/{webp_md5}.webp)")), "got: {}", item.content);

    // 3. hydrate_full_text with empty platform stitches same-author self-reply thread with `---`
    let thread_md = connector
        .hydrate_full_text("https://x.com/alice/status/7001", "")
        .await
        .expect("hydrate twitter thread");
    assert!(thread_md.contains("Thread part 1  \nSecond line"), "got: {thread_md}");
    assert!(thread_md.contains("\n\n---\n\nThread part 2 by same author"), "got: {thread_md}");
    assert!(!thread_md.contains("Third party comment"), "other user reply should not be stitched: {thread_md}");
    assert!(thread_md.contains(&format!("![图片 1](media/{jpg_md5}.jpg)")), "got: {thread_md}");

    assert!(
        seen_referers
            .lock()
            .unwrap()
            .iter()
            .all(|(_, r)| r.as_deref() == Some("https://x.com/"))
    );

    server.abort();
}

#[tokio::test]
async fn rss_connector_preserves_markdown_typography_from_html_feeds() {
    let rss_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:content="http://purl.org/rss/1.0/modules/content/">
  <channel>
    <title>Typography &amp; Layout RSS</title>
    <link>https://blog.example.com</link>
    <description>Rich RSS Formatting Test</description>
    <item>
      <guid>rss-rich-1</guid>
      <title>NotebookLM&#039;s Layout &amp; WeChat Sections</title>
      <link>https://blog.example.com/posts/layout</link>
      <description>Short summary teaser.</description>
      <content:encoded><![CDATA[
        <h2>Part 1: Overview</h2>
        <p>First paragraph with <strong>bold insight</strong> and a <a href="/guides/intro">relative guide</a>.</p>
        <p><img data-src="https://img.example.com/chart.png" src="data:image/gif;base64,R0lGODlhAQABAAAAACw=" alt="Chart" /></p>
        <section>WeChat section paragraph A.</section>
        <section>WeChat section paragraph B.</section>
        <div>Tweet line 1<br/><br/><a class="timestamp" data-timestamp="147">02:27</a> Key takeaway</div>
        <ul>
          <li>Point one</li>
          <li>Point two</li>
        </ul>
      ]]></content:encoded>
      <pubDate>Sun, 20 Dec 2026 10:00:00 GMT</pubDate>
    </item>
  </channel>
</rss>"#;

    let app = Router::new().route(
        "/rich.xml",
        get(move || async move {
            (
                StatusCode::OK,
                [(header::CONTENT_TYPE, "application/rss+xml; charset=utf-8")],
                rss_xml,
            )
        }),
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let connector = RssConnector::new().expect("create RssConnector");
    let res = connector
        .fetch_feed(&format!("http://{addr}/rich.xml"), None, None)
        .await
        .expect("fetch rich rss");

    assert_eq!(res.items.len(), 1);
    let item = &res.items[0];
    assert_eq!(item.title, "NotebookLM's Layout & WeChat Sections");
    assert!(item.content.contains("## Part 1: Overview"), "got:\n{}", item.content);
    assert!(
        item.content
            .contains("[relative guide](https://blog.example.com/guides/intro)"),
        "got:\n{}",
        item.content
    );
    assert!(
        item.content
            .contains("![Chart](https://img.example.com/chart.png)"),
        "got:\n{}",
        item.content
    );
    assert!(
        item.content
            .contains("WeChat section paragraph A.\n\nWeChat section paragraph B."),
        "got:\n{}",
        item.content
    );
    assert!(item.content.contains("02:27 Key takeaway"), "got:\n{}", item.content);
    assert!(item.content.contains("Point one"), "got:\n{}", item.content);

    server.abort();
}

#[test]
fn arxiv_url_normalization_and_latexml_html_to_markdown() {
    use ideadig_connectors::{arxiv_html_to_markdown, arxiv_html_url, is_arxiv_url};

    assert!(is_arxiv_url("https://arxiv.org/abs/2612.31345v1"));
    assert!(is_arxiv_url("https://export.arxiv.org/rss/cs.AI"));
    assert!(!is_arxiv_url("https://blog.example.com/abs/2612.31345"));

    assert_eq!(
        arxiv_html_url("http://arxiv.org/abs/2612.31345v1").as_deref(),
        Some("https://arxiv.org/html/2612.31345v1")
    );
    assert_eq!(
        arxiv_html_url("https://arxiv.org/pdf/2612.31345v1.pdf").as_deref(),
        Some("https://arxiv.org/html/2612.31345v1")
    );
    assert_eq!(
        arxiv_html_url("https://arxiv.org/abs/cs/9301113").as_deref(),
        Some("https://arxiv.org/html/cs/9301113")
    );
    assert_eq!(
        arxiv_html_url("oai:arXiv.org:2612.04192v2").as_deref(),
        Some("https://arxiv.org/html/2612.04192v2")
    );
    assert_eq!(
        arxiv_html_url("2612.04192").as_deref(),
        Some("https://arxiv.org/html/2612.04192")
    );

    // Non-LaTeXML error/landing page must return None so caller preserves abstract
    assert!(
        arxiv_html_to_markdown(
            "<html><body><h1>HTML is not available for this paper</h1></body></html>",
            "https://arxiv.org/html/2401.99999"
        )
        .is_none()
    );

    let sample_html = r##"<!DOCTYPE html>
<html>
<body>
  <nav class="ltx_page_navbar"><a href="/">arXiv</a><img src="https://static.arxiv.org/static/logos/arxiv-logo.svg" alt="archive"></nav>
  <nav class="ltx_TOC"><ul><li>TOC noise</li></ul></nav>
  <article class="ltx_document ltx_authors_1line">
    <h1 class="ltx_title ltx_title_document">AuroRUA: Open-Source Robot-Use Agents</h1>
    <div class="ltx_authors">
      <span class="ltx_creator ltx_role_author">
        <span class="ltx_personname">Rui Li<sup class="ltx_sup">1</sup>, Xingang Pan<sup class="ltx_sup">1</sup></span>
        <span class="ltx_author_notes"><span class="ltx_contact">Affiliation: NTU<br><a href="https://auro-rua.github.io/">https://auro-rua.github.io/</a></span></span>
      </span>
    </div>
    <div class="ltx_abstract">
      <h6 class="ltx_title ltx_title_abstract">Abstract</h6>
      <p class="ltx_p">We propose <span class="ltx_text ltx_font_bold">reflective fine-tuning</span> with <span class="ltx_text ltx_font_italic">targeted exploration</span> at scale <math class="ltx_Math" alttext="N \times K" display="inline"><semantics><mo>×</mo><annotation encoding="application/x-tex">N \times K</annotation></semantics></math>.</p>
    </div>
    <section class="ltx_section">
      <h2 class="ltx_title ltx_title_section"><span class="ltx_tag ltx_tag_section">I </span>Introduction</h2>
      <p class="ltx_p">Prior work <a href="#bib.bib1" class="ltx_ref">[1]</a> models policy rollouts as:</p>
      <table id="S3.E1" class="ltx_equation ltx_eqn_table">
        <tbody><tr class="ltx_equation ltx_eqn_row">
          <td class="ltx_eqn_cell"></td>
          <td class="ltx_eqn_cell"><math alttext="(Z,A)\sim P_{\theta}(\cdot\mid S,O,H)" display="block"><semantics><mi>Z</mi></semantics></math></td>
          <td class="ltx_eqn_cell ltx_eqn_eqno"><span class="ltx_tag ltx_tag_equation">(1)</span></td>
        </tr></tbody>
      </table>
      <figure class="ltx_figure">
        <img src="2612.31345v1/fig2_reft.png" class="ltx_graphics" width="476" height="132" alt="Refer to caption">
        <figcaption class="ltx_caption"><span class="ltx_tag">Fig. 2: </span>Overview of ReFT pipeline.</figcaption>
      </figure>
      <table class="ltx_tabular">
        <tbody class="ltx_tbody">
          <tr class="ltx_tr"><th class="ltx_th">Model</th><td class="ltx_td" colspan="2">Success Rate</td></tr>
          <tr class="ltx_tr"><td class="ltx_td">Baseline</td><td class="ltx_td">71.2%</td><td class="ltx_td">64.0%</td></tr>
          <tr class="ltx_tr"><td class="ltx_td">AuroRUA</td><td class="ltx_td">92.8%</td><td class="ltx_td">88.5%</td></tr>
        </tbody>
      </table>
    </section>
    <section class="ltx_bibliography">
      <h2 class="ltx_title ltx_title_bibliography">References</h2>
      <ul class="ltx_biblist">
        <li id="bib.bib1" class="ltx_bibitem">[1] J. Doe (2025) Robot Learning. <span class="ltx_bibblock ltx_bib_cited">Cited by: <a href="#S1">§I</a>.</span></li>
      </ul>
    </section>
    <footer class="ltx_page_footer"><img alt="[LOGO]" src="data:image/png;base64,iVBORw0KGgo=">Generated by LaTeXML</footer>
  </article>
</body>
</html>"##;

    let md = arxiv_html_to_markdown(sample_html, "https://arxiv.org/html/2612.31345v1")
        .expect("convert LaTeXML HTML");

    assert!(!md.contains("TOC noise"), "navbar/TOC must be stripped:\n{md}");
    assert!(!md.contains("static.arxiv.org"), "arXiv UI logo must be stripped:\n{md}");
    assert!(!md.contains("Generated by LaTeXML"), "footer must be stripped:\n{md}");
    assert!(!md.contains("# AuroRUA:"), "duplicate top H1 must be stripped:\n{md}");
    assert!(md.contains("Rui Li1, Xingang Pan1"), "authors missing:\n{md}");
    assert!(
        md.contains("[https://auro-rua.github.io/](https://auro-rua.github.io/)"),
        "external project link missing:\n{md}"
    );
    assert!(md.contains("## Abstract"), "Abstract heading missing:\n{md}");
    assert!(
        md.contains("**reflective fine-tuning** with *targeted exploration* at scale $N \\times K$."),
        "inline formatting or math broken:\n{md}"
    );
    assert!(md.contains("## I Introduction"), "section heading missing:\n{md}");
    assert!(
        md.contains("Prior work \\[1\\] models") && !md.contains("#bib.bib1"),
        "internal citation anchor should unwrap cleanly:\n{md}"
    );
    assert!(
        md.contains("$$\n(Z,A)\\sim P_{\\theta}(\\cdot\\mid S,O,H) \\quad (1)\n$$"),
        "display equation table conversion broken:\n{md}"
    );
    assert!(
        md.contains("![](https://arxiv.org/html/2612.31345v1/fig2_reft.png)"),
        "relative figure URL resolution broken:\n{md}"
    );
    assert!(
        md.contains("*Fig. 2: Overview of ReFT pipeline.*"),
        "figcaption missing:\n{md}"
    );
    assert!(
        md.contains("| Model | Success Rate |  |\n| --- | --- | --- |\n| Baseline | 71.2% | 64.0% |\n| AuroRUA | 92.8% | 88.5% |"),
        "ltx_tabular GFM table conversion broken:\n{md}"
    );
    assert!(!md.contains("Cited by:"), "bib back-citations must be stripped:\n{md}");
}

#[test]
fn arxiv_html_filters_latexml_preamble_leaks_and_ltx_error_nodes() {
    use ideadig_connectors::arxiv_html_to_markdown;

    let html = r##"<!DOCTYPE html>
<html>
<body>
  <article class="ltx_document ltx_authors_1line" lang="en">
    <div id="p1" class="ltx_para"><span id="p1.1" class="ltx_ERROR undefined">\setlist</span>
      <p id="p1.2" class="ltx_p">[itemize]leftmargin=18pt,noitemsep,topsep=2pt
        <span id="p1.2.1" class="ltx_ERROR undefined">\captionsetup</span>[figure]position=bottom,skip=9pt
        <span id="p1.2.2" class="ltx_ERROR undefined">\reportsetup</span> accent=3570BC,secondary=374A5D
        <span id="p1.2.3" class="ltx_ERROR undefined">\tcbset</span>nrAbstract/.append style=top=3mm
        <span id="p1.2.4" class="ltx_ERROR undefined">\pdfstringdefDisableCommands</span>
        <span id="p1.2.6" class="ltx_ERROR undefined">\reportaffiliation</span>[1]NUS
        <span id="p1.2.11" class="ltx_ERROR undefined">\reportresource</span>[code]GitHub: https://github.com/Enderfga/PixRenderer
        <span id="p1.2.18" class="ltx_ERROR undefined">\hypersetup</span>citecolor=reportDeepAccent,pdftitle=PixRenderer</p>
    </div>
    <h1 class="ltx_title ltx_title_document"><span class="ltx_ERROR undefined">\texorpdfstring</span>PixRenderer: VAE-Free Streaming Generative Reference Rendering</h1>
    <div id="abstract1" class="ltx_abstract">
      <h6 class="ltx_title ltx_title_abstract">Abstract</h6>
      <p class="ltx_p">We present <span class="ltx_ERROR undefined">\texorpdfstring</span><span class="ltx_ERROR undefined">\pdfxform</span>PixRenderer with adherence <math class="ltx_Math" alttext="\alpha = 1" display="inline"><semantics><mrow><mi>α</mi></mrow><annotation encoding="application/x-tex">\alpha = 1</annotation></semantics></math>.</p>
    </div>
    <div id="5" class="ltx_logical-block">
      <div id="p2" class="ltx_para">
        <img src="2612.41443v1/teaser.png" width="476" height="192" alt="[Uncaptioned image]">
        <span id="p2.1" class="ltx_ERROR undefined">\captionof</span>
        <p id="p2.2" class="ltx_p">Teaser caption preserved after abstract.</p>
      </div>
    </div>
    <div id="p3" class="ltx_para"><span id="p3.1" class="ltx_ERROR undefined">\reportabstract</span></div>
    <section id="S1" class="ltx_section">
      <h2 class="ltx_title ltx_title_section"><span class="ltx_tag ltx_tag_section">1 </span>Introduction</h2>
      <p class="ltx_p">As illustrated in <span class="ltx_ERROR undefined">\cref</span>fig:pipeline, we drop the 3D VAE.</p>
      <div class="ltx_flex_figure">
        <span class="ltx_ERROR undefined">{tabularx}</span>
        <p class="ltx_p"><span class="ltx_ERROR undefined">\toprule</span>Method Score 92.8<span class="ltx_ERROR undefined">\bottomrule</span></p>
      </div>
    </section>
  </article>
</body>
</html>"##;

    let md = arxiv_html_to_markdown(html, "https://arxiv.org/html/2612.41443v1")
        .expect("convert LaTeXML HTML with TeX errors");

    // Preamble leak block and all its leaked option arguments must be completely removed
    for leaked in [
        "\\setlist",
        "leftmargin=18pt",
        "\\captionsetup",
        "position=bottom,skip=9pt",
        "\\reportsetup",
        "accent=3570BC",
        "\\tcbset",
        "nrAbstract/.append",
        "\\pdfstringdefDisableCommands",
        "\\reportaffiliation",
        "\\reportresource",
        "\\hypersetup",
        "citecolor=reportDeepAccent",
    ] {
        assert!(!md.contains(leaked), "preamble leak `{leaked}` must be stripped:\n{md}");
    }

    // Inline ltx_ERROR nodes must be stripped across abstract, teaser, sections, and tables
    for err_cmd in [
        "\\texorpdfstring",
        "\\pdfxform",
        "\\captionof",
        "\\reportabstract",
        "\\cref",
        "{tabularx}",
        "\\toprule",
        "\\bottomrule",
    ] {
        assert!(!md.contains(err_cmd), "ltx_ERROR `{err_cmd}` must be stripped:\n{md}");
    }

    // Legitimate paper content and math TeX commands must remain intact
    assert!(md.starts_with("## Abstract"), "cleaned output should start cleanly at Abstract:\n{md}");
    assert!(md.contains("We present PixRenderer with adherence $\\alpha = 1$."), "abstract text or math broken:\n{md}");
    assert!(md.contains("![Uncaptioned image](https://arxiv.org/html/2612.41443v1/teaser.png)"), "post-abstract teaser image must not be dropped:\n{md}");
    assert!(md.contains("Teaser caption preserved after abstract."), "post-abstract teaser caption must not be dropped:\n{md}");
    assert!(md.contains("## 1 Introduction"), "section heading missing:\n{md}");
    assert!(md.contains("Method Score 92.8"), "table body text must remain after stripping ltx_ERROR:\n{md}");
}

#[tokio::test]
async fn arxiv_search_directly_fetches_html_full_text_with_404_abstract_fallback() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");

    let base_for_atom = base.clone();
    let app = Router::new()
        .route(
            "/api/query",
            get(move || {
                let b = base_for_atom.clone();
                let recent_ts = chrono::Utc::now().to_rfc3339();
                async move {
                    let atom = format!(
                        r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom">
  <title>ArXiv Query</title>
  <entry>
    <id>{b}/abs/2612.10001v1</id>
    <updated>{recent_ts}</updated>
    <published>{recent_ts}</published>
    <title>Paper One With HTML</title>
    <summary>Short abstract for paper one.</summary>
    <author><name>Alice Researcher</name></author>
    <link href="{b}/abs/2612.10001v1" rel="alternate" type="text/html"/>
  </entry>
  <entry>
    <id>{b}/abs/2612.10002v1</id>
    <updated>{recent_ts}</updated>
    <published>{recent_ts}</published>
    <title>Paper Two PDF Only</title>
    <summary>Fallback abstract for paper two when HTML returns 404.</summary>
    <author><name>Bob Theorist</name></author>
    <link href="{b}/abs/2612.10002v1" rel="alternate" type="text/html"/>
  </entry>
</feed>"#
                    );
                    (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "application/atom+xml; charset=utf-8")],
                        atom,
                    )
                }
            }),
        )
        .route(
            "/html/2612.10001v1",
            get(|| async {
                let html = r#"<!DOCTYPE html>
<html><body>
<article class="ltx_document">
  <h1 class="ltx_title ltx_title_document">Paper One With HTML</h1>
  <div class="ltx_abstract">
    <h6 class="ltx_title ltx_title_abstract">Abstract</h6>
    <p class="ltx_p">Full HTML abstract for paper one.</p>
  </div>
  <section class="ltx_section">
    <h2 class="ltx_title ltx_title_section">1 Methodology</h2>
    <p class="ltx_p">Detailed full-text section from arXiv HTML with formula <math alttext="\alpha + \beta = 1" display="inline"></math> and figure:</p>
    <figure class="ltx_figure">
      <img src="2612.10001v1/arch.png" alt="Refer to caption">
      <figcaption class="ltx_caption">Figure 1: System architecture.</figcaption>
    </figure>
  </section>
</article>
</body></html>"#;
                (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
                    html,
                )
            }),
        )
        .route(
            "/html/2612.10002v1",
            get(|| async { (StatusCode::NOT_FOUND, "No HTML available") }),
        );

    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let tmp = tempfile::tempdir().unwrap();
    let webcli = build_mock_webcli(&tmp.path().join("adapters"));
    let social = SocialConnector::with_webcli(webcli);

    let items = social
        .search_arxiv_atom_from_endpoint(&format!("{base}/api/query"), "agent", 5)
        .await
        .expect("search arxiv with direct HTML fetch");

    assert_eq!(items.len(), 2);

    let p1 = &items[0];
    assert_eq!(p1.title, "Paper One With HTML");
    assert!(!p1.needs_full_text);
    assert!(p1.content.contains("## Abstract"), "got:\n{}", p1.content);
    assert!(p1.content.contains("## 1 Methodology"), "got:\n{}", p1.content);
    assert!(
        p1.content.contains("$\\alpha + \\beta = 1$"),
        "got:\n{}",
        p1.content
    );
    assert!(
        p1.content
            .contains(&format!("![]({base}/html/2612.10001v1/arch.png)")),
        "got:\n{}",
        p1.content
    );

    let p2 = &items[1];
    assert_eq!(p2.title, "Paper Two PDF Only");
    assert!(!p2.needs_full_text);
    assert_eq!(
        p2.content,
        "Fallback abstract for paper two when HTML returns 404."
    );

    // Direct HTTP hydration for arXiv also fetches HTML without touching browser bridge
    let hydrated = social
        .hydrate_full_text(&format!("{base}/abs/2612.10001v1"), "arxiv")
        .await
        .expect("hydrate arxiv html");
    assert!(hydrated.contains("## 1 Methodology"));

    let hydrated_404 = social
        .hydrate_full_text(&format!("{base}/abs/2612.10002v1"), "arxiv")
        .await
        .expect("hydrate arxiv 404 gracefully");
    assert!(hydrated_404.is_empty());

    server.abort();
}

#[tokio::test]
#[ignore = "hits live export.arxiv.org and arxiv.org/html"]
async fn live_arxiv_search_fetches_html_full_text_smoke() {
    let tmp = tempfile::tempdir().unwrap();
    let webcli = build_mock_webcli(&tmp.path().join("adapters"));
    let social = SocialConnector::with_webcli(webcli);

    let items = social
        .search_platform("arxiv", "vision language model", 2)
        .await
        .expect("live arxiv search");
    assert!(!items.is_empty(), "expected at least 1 arXiv result");
    for it in &items {
        println!(
            "LIVE ARXIV: title={} url={} chars={} has_sections={}",
            it.title,
            it.url,
            it.content.chars().count(),
            it.content.contains("## ")
        );
    }
    assert!(
        items.iter().any(|it| it.content.chars().count() > 4000 && it.content.contains("## ")),
        "expected full HTML Markdown (>4000 chars with ## sections) for live arXiv paper"
    );
}

#[test]
fn test_youtube_url_exports_and_social_asr_hot_config() {
    assert_eq!(DEFAULT_OPENROUTER_ASR_MODEL, "cohere/transcribe-2-nano:floor");
    assert_eq!(MAX_ASR_CHUNK_BYTES, 8 * 1024 * 1024);
    assert_eq!(MAX_ASR_CHUNKS, 6);
    assert_eq!(MAX_INLINE_RSS_YOUTUBE_SUBTITLE_ITEMS, 15);

    assert!(is_youtube_url("https://www.youtube.com/watch?v=dQw4w9WgXcQ"));
    assert!(is_youtube_url("https://youtu.be/dQw4w9WgXcQ"));
    assert!(is_youtube_url("https://m.youtube.com/shorts/abc123"));
    assert!(!is_youtube_url("https://arxiv.org/abs/2612.10001"));
    assert!(!is_youtube_url("https://notyoutube.com/watch?v=1"));

    let formatted = format_asr_transcript_markdown(
        "First sentence about Rust audio processing. Second sentence continues the explanation.",
    );
    assert_eq!(
        formatted,
        "First sentence about Rust audio processing. Second sentence continues the explanation."
    );

    let tmp = TempDir::new().unwrap();
    let vidcli_tmp = tmp.path().join("vidcli_tmp");
    std::fs::create_dir_all(&vidcli_tmp).unwrap();
    let stale_file = vidcli_tmp.join("stale_leftover.mp3");
    std::fs::write(&stale_file, b"stale").unwrap();
    assert!(stale_file.exists());

    let webcli = build_mock_webcli(&tmp.path().join("adapters"));
    let social = SocialConnector::with_webcli(webcli).with_vidcli_temp_dir(vidcli_tmp.clone());
    assert!(vidcli_tmp.is_dir());
    assert!(
        !stale_file.exists(),
        "with_vidcli_temp_dir must clear stale leftover files on init"
    );

    let cloned = social.clone();
    assert!(cloned.asr_config().is_none());
    let cfg = OpenRouterAsrConfig {
        base_url: "https://openrouter.ai/api/v1".to_string(),
        model: DEFAULT_OPENROUTER_ASR_MODEL.to_string(),
        api_key: Some("sk-or-test".to_string()),
    };
    social.set_asr_config(Some(cfg.clone()));
    assert_eq!(cloned.asr_config(), Some(cfg));
    social.set_asr_config(None);
    assert!(cloned.asr_config().is_none());
}

#[test]
fn test_active_search_30d_timestamps_keys_and_twitter_formatting() {
    use chrono::TimeZone;
    use ideadig_connectors::{
        active_search_item_keys, apply_twitter_since_operator, format_paragraphs_with_hard_breaks,
        format_twitter_tweet_markdown, is_published_within_days,
    };

    let now = chrono::Utc.with_ymd_and_hms(2026, 12, 21, 12, 0, 0).unwrap();

    // 30-day window across Twitter, Reddit float Unix, YouTube relative, RFC3339, and Weibo partial
    assert!(is_published_within_days(
        Some("Sun Dec 20 19:49:10 +0000 2026"),
        now,
        30
    ));
    assert!(!is_published_within_days(
        Some("Mon Jul 13 13:00:34 +0000 2026"),
        now,
        30
    ));
    let recent_reddit_epoch = format!("{}.147", (now - chrono::Duration::days(5)).timestamp());
    let old_reddit_epoch = format!("{}.512", (now - chrono::Duration::days(45)).timestamp());
    assert!(is_published_within_days(Some(&recent_reddit_epoch), now, 30));
    assert!(!is_published_within_days(Some(&old_reddit_epoch), now, 30));
    assert!(is_published_within_days(Some("3d ago"), now, 30));
    assert!(is_published_within_days(Some("4w ago"), now, 30));
    assert!(is_published_within_days(Some("Streamed 9 hours ago"), now, 30));
    assert!(!is_published_within_days(Some("1mo ago"), now, 30));
    assert!(!is_published_within_days(Some("1y ago"), now, 30));
    assert!(is_published_within_days(Some("12月15日 10:00"), now, 30));
    assert!(!is_published_within_days(Some("10月01日 10:00"), now, 30));
    assert!(!is_published_within_days(None, now, 30));

    // Twitter since: operator parenthesizes OR queries cleanly
    assert_eq!(
        apply_twitter_since_operator("agent harness OR \"context engineering\"", "2026-11-21"),
        "(agent harness OR \"context engineering\") since:2026-11-21"
    );
    assert_eq!(
        apply_twitter_since_operator("deepseek v4 since:2026-12-01", "2026-11-21"),
        "deepseek v4 since:2026-12-01"
    );

    // Cross-variant dedup keys match /i/status/ vs /user/status/, watch?v= vs youtu.be, arxiv v1 vs bare
    let tw_a = active_search_item_keys("twitter", "2132946297845850355", "https://x.com/i/status/2132946297845850355");
    let tw_b = active_search_item_keys("rss", "", "https://twitter.com/karpathy/status/2132946297845850355");
    assert!(tw_a.contains(&"tw:2132946297845850355".to_string()));
    assert!(tw_b.contains(&"tw:2132946297845850355".to_string()));

    let ax_a = active_search_item_keys("arxiv", "", "https://arxiv.org/abs/2612.31339v1");
    let ax_b = active_search_item_keys("rss", "", "https://arxiv.org/abs/2612.31339");
    assert!(ax_a.contains(&"arxiv:2612.31339".to_string()));
    assert!(ax_b.contains(&"arxiv:2612.31339".to_string()));

    let yt_a = active_search_item_keys("youtube", "dQw4w9WgXcQ", "https://www.youtube.com/watch?v=dQw4w9WgXcQ");
    let yt_b = active_search_item_keys("rss", "", "https://youtu.be/dQw4w9WgXcQ");
    assert!(yt_a.contains(&"yt:dQw4w9WgXcQ".to_string()));
    assert!(yt_b.contains(&"yt:dQw4w9WgXcQ".to_string()));

    // Hard breaks preserve emoji bullets while leaving code fences and standard lists clean
    let formatted = format_paragraphs_with_hard_breaks(
        "Key results:\n🔹 More compute\n🔹 Larger KV cache\n\n- List A\n- List B\n\n```py\nx = 1\ny = 2\n```",
    );
    assert!(formatted.contains("Key results:  \n🔹 More compute  \n🔹 Larger KV cache"));
    assert!(formatted.contains("- List A\n- List B"));
    assert!(formatted.contains("```py\nx = 1\ny = 2\n```"));

    // X Article full Markdown formatting
    let row = serde_json::json!({
        "id": "123",
        "text": "https://t.co/xyz",
        "has_article": true,
        "article_title": "Deep Dive Into Agent Harnesses",
        "article_markdown": "## Section One\n\nFirst paragraph.\n\n- Bullet 1\n- Bullet 2",
        "article_preview": {
            "title": "Deep Dive Into Agent Harnesses",
            "cover_image_url": "https://pbs.twimg.com/media/cover.jpg"
        }
    });
    let md = format_twitter_tweet_markdown(row.as_object().unwrap());
    assert!(md.contains("### Deep Dive Into Agent Harnesses"));
    assert!(md.contains("![文章封面](https://pbs.twimg.com/media/cover.jpg)"));
    assert!(md.contains("## Section One"));
    assert!(!md.contains("https://t.co/xyz"));
}

#[tokio::test]
async fn url_titled_twitter_items_fetch_linked_webpage_title_and_markdown() {
    use ideadig_connectors::{
        RawFeedItem, derive_non_url_title_from_markdown, is_bare_url_title,
        is_url_titled_twitter_item,
    };

    assert!(is_bare_url_title("https://t.co/DyWxl936y5"));
    assert!(!is_bare_url_title("Claude Code 的上下文工程 https://t.co/DyWxl936y5"));
    assert!(is_url_titled_twitter_item(
        "rss",
        "https://x.com/dotey/status/2135266792629055938",
        "https://t.co/DyWxl936y5"
    ));
    assert!(is_url_titled_twitter_item(
        "twitter",
        "https://x.com/i/status/2091553924725502324",
        "https://t.co/phmv7KQC0l"
    ));

    // xgo.ing boilerplate & counter lines must never be picked as a derived title
    let xgo_stub = "[x.com/i/article/2135…](https://x.com/i/article/2135265722074816512)\n\n💬18🔄7❤️33👀9147📊25\n\n[⚡ Powered by xgo.ing](https://xgo.ing)";
    assert_eq!(derive_non_url_title_from_markdown(xgo_stub), None);
    assert_eq!(
        derive_non_url_title_from_markdown("# 齐俊元深度访谈：从 Today AI 到个人智能体新网络\n\n正文段落"),
        Some("齐俊元深度访谈：从 Today AI 到个人智能体新网络".to_string())
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");
    let app = Router::new().route(
        "/post/context-engineering",
        get(|| async {
            let html = r#"<!DOCTYPE html>
<html>
<head>
  <meta property="og:title" content="Context Engineering for Long-Horizon Agents" />
  <title>Fallback Title</title>
</head>
<body>
  <article>
    <h2>Memory and Tool Harness</h2>
    <p>Long-horizon agents rely on structured external memory, deterministic tool sandboxes, and clean context compaction boundaries across multi-hour execution sessions.</p>
  </article>
</body>
</html>"#;
            (
                StatusCode::OK,
                [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
                html,
            )
        }),
    );
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let tmp = tempfile::tempdir().unwrap();
    let webcli = build_mock_webcli(&tmp.path().join("adapters"));
    let social = SocialConnector::with_webcli(webcli);

    let mut items = vec![RawFeedItem {
        external_id: "2135266792629055938".to_string(),
        url: "https://x.com/dotey/status/2135266792629055938".to_string(),
        title: "https://t.co/DyWxl936y5".to_string(),
        author: Some("宝玉 (@dotey)".to_string()),
        platform: "rss".to_string(),
        published_at: Some("2026-12-22T06:50:49+00:00".to_string()),
        content: format!(
            "[article]({base}/post/context-engineering)\n\n💬18🔄7❤️33👀9147📊25\n\n[⚡ Powered by xgo.ing](https://xgo.ing)"
        ),
        is_bookmark: false,
        needs_full_text: true,
    }];

    let enriched = social
        .enrich_url_titled_twitter_items(&mut items, false)
        .await;
    assert_eq!(enriched, 1);
    assert_eq!(items[0].title, "Context Engineering for Long-Horizon Agents");
    assert!(!items[0].needs_full_text);
    assert!(
        items[0].content.contains("Memory and Tool Harness")
            && items[0].content.contains("structured external memory"),
        "got:\n{}",
        items[0].content
    );

    server.abort();
}

