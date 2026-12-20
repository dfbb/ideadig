use axum::Router;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::get;
use ideadig_connectors::{
    AudioTranscriber, ConnectorError, NoopVideoConnector, RawFeedItem, RssConnector,
    SocialConnector, VideoConnector, apply_bookmark_early_stop, clamp_bookmark_limit,
    materialize_tier1_adapters, parse_opml,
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
        return json!({
            "data": [
                {
                    "id": 83283292,
                    "title": "AI Systems",
                    "item_count": 4,
                    "description": "Core readings"
                }
            ],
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
    assert_eq!(paths.len(), 4);
    assert!(adapters_dir.join("weibo/favorites.js").is_file());
    assert!(adapters_dir.join("weibo/likes.js").is_file());
    assert!(adapters_dir.join("reddit/saved.js").is_file());
    assert!(adapters_dir.join("zhihu/collection.js").is_file());

    let webcli = build_mock_webcli(&adapters_dir);
    assert_eq!(
        webcli.command("weibo", "favorites").unwrap().origin,
        AdapterOrigin::External
    );
    assert_eq!(
        webcli.command("weibo", "likes").unwrap().origin,
        AdapterOrigin::External
    );
    assert_eq!(
        webcli.command("reddit", "saved").unwrap().origin,
        AdapterOrigin::External
    );
    assert_eq!(
        webcli.command("zhihu", "collection").unwrap().origin,
        AdapterOrigin::External
    );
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
