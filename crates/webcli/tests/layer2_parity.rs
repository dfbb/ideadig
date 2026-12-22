use axum::extract::Path as AxumPath;
use axum::http::{header, StatusCode};
use axum::response::IntoResponse;
use axum::routing::get;
use axum::{Json, Router};
use flate2::write::GzEncoder;
use flate2::Compression;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tar::Builder;
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::process::Command;
use webcli::{
    AccessPolicy, AdapterOrigin, AuthLoginOptions, BridgeCommandRequest, BridgeCommandResponse,
    BrowserCommandBridge, CallRequest, CommentsQuery, CommentsTarget, ContentKind, FsPolicy,
    ProfileSelection, ReadTarget, SearchItemKind, SearchQuery, SiteSlotPolicy, UpstreamSource,
    WebCli, WebCliError, WindowMode,
};

// ── Shared Mock Helpers ──────────────────────────────────────────────────────

#[derive(Default)]
struct MockTransportState {
    navigated_urls: Vec<String>,
    current_url: String,
    recorded_sessions: Vec<String>,
    eval_codes: Vec<String>,
}

type CustomBridgeHandler =
    Box<dyn Fn(&BridgeCommandRequest, &mut MockTransportState) -> Option<BridgeCommandResponse> + Send + Sync>;

struct MockSocialTransport {
    state: Arc<Mutex<MockTransportState>>,
    xhs_signed_url: String,
    custom_handler: Option<CustomBridgeHandler>,
}

impl MockSocialTransport {
    fn new(xhs_signed_url: impl Into<String>) -> Arc<Self> {
        Arc::new(Self {
            state: Arc::new(Mutex::new(MockTransportState::default())),
            xhs_signed_url: xhs_signed_url.into(),
            custom_handler: None,
        })
    }

    fn with_handler<F>(f: F) -> Arc<Self>
    where
        F: Fn(&BridgeCommandRequest, &mut MockTransportState) -> Option<BridgeCommandResponse>
            + Send
            + Sync
            + 'static,
    {
        Arc::new(Self {
            state: Arc::new(Mutex::new(MockTransportState::default())),
            xhs_signed_url: String::new(),
            custom_handler: Some(Box::new(f)),
        })
    }

    fn navigated_urls(&self) -> Vec<String> {
        self.state.lock().unwrap().navigated_urls.clone()
    }

    fn recorded_sessions(&self) -> Vec<String> {
        self.state.lock().unwrap().recorded_sessions.clone()
    }

    fn eval_codes(&self) -> Vec<String> {
        self.state.lock().unwrap().eval_codes.clone()
    }
}

impl BrowserCommandBridge for MockSocialTransport {
    fn send_command(
        &self,
        req: BridgeCommandRequest,
    ) -> Pin<Box<dyn Future<Output = Result<BridgeCommandResponse, WebCliError>> + Send>> {
        let mut st = self.state.lock().unwrap();
        if let Some(sess) = req.payload.get("session").and_then(Value::as_str) {
            st.recorded_sessions.push(sess.to_string());
        }
        if req.action == "navigate" {
            if let Some(u) = req.payload.get("url").and_then(Value::as_str) {
                st.current_url = u.to_string();
                st.navigated_urls.push(u.to_string());
            }
            return Box::pin(async {
                Ok(BridgeCommandResponse {
                    data: json!({ "timedOut": false }),
                    page: Some("page-1".to_string()),
                })
            });
        }

        if let Some(ref handler) = self.custom_handler {
            if let Some(resp) = handler(&req, &mut st) {
                return Box::pin(async move { Ok(resp) });
            }
        }

        let resp = match req.action.as_str() {
            "cookies" => {
                let url = req.payload.get("url").and_then(Value::as_str).unwrap_or("");
                if url.contains("x.com") || url.contains("twitter.com") {
                    json!([{ "name": "ct0", "value": "mock-ct0-csrf", "domain": ".x.com", "path": "/" }])
                } else {
                    json!([])
                }
            }
            "tabs" => json!([{ "page": "page-1", "active": true, "url": st.current_url }]),
            "network-capture-start" => json!({ "ok": true }),
            "network-capture-read" => json!([]),
            "close-window" | "close-owned-tab" | "lease-release" => json!({ "ok": true }),
            "exec" => {
                let code = req.payload.get("code").and_then(Value::as_str).unwrap_or("");
                st.eval_codes.push(code.to_string());
                dispatch_mock_eval(code, &st.current_url, &self.xhs_signed_url)
            }
            _ => json!({ "ok": true }),
        };

        Box::pin(async move {
            Ok(BridgeCommandResponse {
                data: resp,
                page: Some("page-1".to_string()),
            })
        })
    }
}

fn dispatch_mock_eval(code: &str, current_url: &str, xhs_signed_url: &str) -> Value {
    // Stealth / DOM settle probe after navigate()
    if code.contains("waitForDomStable") || code.contains("navigator.webdriver") {
        return json!({ "timedOut": false });
    }
    // page.getCurrentUrl()
    if code.trim() == "window.location.href" || code.contains("location.href") && code.len() < 80 {
        return json!(current_url);
    }

    // ── Xiaohongshu ──
    if code.contains("#detail-title") && code.contains("interact-container") {
        return json!({
            "pageUrl": current_url,
            "securityBlock": false,
            "loginWall": false,
            "notFound": false,
            "title": "Rust Agent Guide",
            "desc": "Full Xiaohongshu note body with xsec_token",
            "author": "alice_xhs",
            "likes": "88",
            "likesPresent": true,
            "collects": "21",
            "comments": "5",
            "tags": ["rust"],
            "media": [],
            "hasVideo": false,
            "date": "2026-01-01",
            "location": "Shanghai"
        });
    }
    if code.contains("commentTotal") && code.contains("commentHasMore") {
        return json!({
            "results": [
                {
                    "author": "bob_xhs",
                    "authorHrefRaw": "/user/profile/u2",
                    "text": "Awesome XHS note!",
                    "likes": 7,
                    "time": "1天前",
                    "is_reply": false,
                    "reply_to": "",
                    "images": []
                }
            ],
            "commentTotal": 1,
            "commentHasMore": false,
            "skippedEmpty": 0
        });
    }
    if code.contains("requestedFilters") && code.contains("findOption") {
        return json!({ "status": "ok" });
    }
    if code.contains("usableRowCount") && code.contains("stopReason") {
        return json!({
            "rows": [
                {
                    "title": "Rust Agent Guide",
                    "author": "alice_xhs",
                    "likes": "88",
                    "collects": "21",
                    "comments": "5",
                    "url": xhs_signed_url,
                    "author_url": "https://www.xiaohongshu.com/user/profile/u1"
                }
            ],
            "collected": 1,
            "diag": {
                "usable": 1,
                "scrollTop": 0,
                "scrollHeight": 1200,
                "clientHeight": 800,
                "cardCount": 1,
                "feedClientHeight": 800,
                "distinctCardTops": 1,
                "rounds": 1,
                "stopReason": "target",
                "elapsedMs": 12,
                "securityBlock": false
            }
        });
    }
    if code.contains("login_wall") && code.contains("security_block") && code.contains("'content'") {
        return json!("content");
    }
    if code.contains("search_result") && (code.contains("input") || code.contains("search-input")) {
        return json!({ "status": "ok", "url": "https://www.xiaohongshu.com/search_result?keyword=rust" });
    }

    // ── Zhihu ──
    if code.contains("api/v4/search_v3") {
        return json!({
            "data": [
                {
                    "type": "search_result",
                    "object": {
                        "type": "answer",
                        "id": "222",
                        "title": "Why <em>Rust</em>?",
                        "excerpt": "Memory safety without GC",
                        "voteup_count": 42,
                        "author": { "name": "zh_author" },
                        "question": { "id": "111", "name": "Why Rust?" }
                    }
                }
            ],
            "paging": { "is_end": true }
        });
    }
    if code.contains("/api/v4/questions/111/answers") {
        return json!({
            "data": [
                {
                    "id": 222,
                    "author": { "name": "zh_author" },
                    "voteup_count": 42,
                    "content": "<p>Rust gives fearless concurrency.</p>"
                }
            ],
            "paging": { "is_end": true }
        });
    }
    if code.contains("Post-RichTextContainer") || code.contains("Post-Title") {
        return json!({
            "title": "Zhihu Column Rust Deep Dive",
            "author": "zh_columnist",
            "publishTime": "2026-01-02",
            "contentHtml": "<article><h2>Ownership</h2><p>Zero-cost abstractions.</p></article>",
            "imageUrls": []
        });
    }
    if code.contains("root_comment") || code.contains("child_comment") {
        return json!({
            "data": [
                {
                    "id": "5001",
                    "author": { "member": { "name": "zh_commenter" } },
                    "content": "<p>Very clear explanation!</p>",
                    "like_count": 9,
                    "created_time": 1700000000,
                    "child_comment_count": 0
                }
            ],
            "paging": { "is_end": true }
        });
    }

    // ── Weibo ──
    if code.contains(".card-wrap") && code.contains("feed_list_content") {
        return json!([
            {
                "id": "P1a2B3c4",
                "title": "Rust on Weibo",
                "author": "wb_author",
                "time": "10分钟前",
                "url": "https://weibo.com/123456/P1a2B3c4"
            }
        ]);
    }
    if code.contains("/ajax/statuses/show") {
        return json!({
            "id": "5012345678901234",
            "mblogid": "P1a2B3c4",
            "author": "wb_author",
            "text": "Full Weibo post body",
            "created_at": "2026-01-03",
            "source": "Web",
            "reposts": 3,
            "comments": 5,
            "likes": 11,
            "pic_count": 0,
            "url": "https://weibo.com/123456/P1a2B3c4"
        });
    }
    if code.contains("/ajax/statuses/buildComments") {
        return json!([
            {
                "rank": 1,
                "author": "wb_fan",
                "text": "Resolved numeric ID comment!",
                "likes": 12,
                "replies": 2,
                "time": "5分钟前"
            }
        ]);
    }

    // ── Bilibili ──
    if code.contains("/x/web-interface/nav") {
        return json!({
            "code": 0,
            "data": {
                "wbi_img": {
                    "img_url": "https://i0.hdslb.com/bfs/wbi/7cd084941338484aae1ad9425b84077c.png",
                    "sub_url": "https://i0.hdslb.com/bfs/wbi/4932caff0ff746eab6f01bf08b70ac45.png"
                }
            }
        });
    }
    if code.contains("/x/web-interface/wbi/search/type") {
        return json!({
            "code": 0,
            "data": {
                "numResults": 1,
                "result": [
                    {
                        "bvid": "BV1xx411c7mD",
                        "title": "<em>Rust</em> Tutorial",
                        "author": "bili_up",
                        "mid": 9901,
                        "play": 12345,
                        "like": 456,
                        "danmaku": 78,
                        "favorites": 90,
                        "duration": "12:34",
                        "pubdate": 1700000000,
                        "pic": "//i0.hdslb.com/cover.jpg",
                        "upic": "//i0.hdslb.com/face.jpg",
                        "description": "Learn Rust fast"
                    }
                ]
            }
        });
    }
    if code.contains("/x/web-interface/view") {
        return json!({
            "code": 0,
            "data": {
                "bvid": "BV1xx411c7mD",
                "aid": 123456,
                "cid": 654321,
                "title": "Rust Tutorial Video",
                "desc": "Complete Rust walkthrough",
                "duration": 754,
                "pubdate": 1700000000,
                "owner": { "name": "bili_up", "mid": 9901 },
                "stat": {
                    "view": 12345,
                    "like": 456,
                    "coin": 120,
                    "favorite": 90,
                    "reply": 15,
                    "share": 8,
                    "danmaku": 78
                },
                "rights": {
                    "pay": 0,
                    "ugc_pay": 0,
                    "arc_pay": 0,
                    "ugc_pay_preview": 0
                },
                "is_upower_exclusive": false,
                "is_upower_preview": false,
                "redirect_url": ""
            }
        });
    }
    if code.contains("/x/v2/reply/main") {
        return json!({
            "code": 0,
            "data": {
                "top_replies": [],
                "replies": [
                    {
                        "rpid": 88801,
                        "ctime": 1700000000,
                        "like": 19,
                        "rcount": 1,
                        "member": { "uname": "bili_viewer" },
                        "content": { "message": "Great Bilibili video!" }
                    }
                ],
                "cursor": { "is_end": true }
            }
        });
    }

    // ── Twitter / X ──
    if code.contains("TweetDetail") {
        return json!({
            "data": {
                "threaded_conversation_with_injections_v2": {
                    "instructions": [
                        {
                            "type": "TimelineAddEntries",
                            "entries": [
                                {
                                    "entryId": "tweet-1234567890",
                                    "content": {
                                        "entryType": "TimelineTimelineItem",
                                        "itemContent": {
                                            "itemType": "TimelineTweet",
                                            "tweet_results": {
                                                "result": {
                                                    "rest_id": "1234567890",
                                                    "core": {
                                                        "user_results": {
                                                            "result": {
                                                                "legacy": {
                                                                    "screen_name": "alice_x",
                                                                    "description": "Rust dev"
                                                                }
                                                            }
                                                        }
                                                    },
                                                    "views": { "count": "999" },
                                                    "legacy": {
                                                        "full_text": "Shipping webcli in pure Rust!",
                                                        "favorite_count": 77,
                                                        "retweet_count": 12,
                                                        "reply_count": 1,
                                                        "bookmark_count": 5,
                                                        "created_at": "Mon Jan 01 00:00:00 +0000 2026"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                },
                                {
                                    "entryId": "conversationthread-1",
                                    "content": {
                                        "entryType": "TimelineTimelineModule",
                                        "items": [
                                            {
                                                "item": {
                                                    "itemContent": {
                                                        "itemType": "TimelineTweet",
                                                        "tweet_results": {
                                                            "result": {
                                                                "rest_id": "1234567891",
                                                                "core": {
                                                                    "user_results": {
                                                                        "result": {
                                                                            "legacy": {
                                                                                "screen_name": "bob_x"
                                                                            }
                                                                        }
                                                                    }
                                                                },
                                                                "views": { "count": "50" },
                                                                "legacy": {
                                                                    "full_text": "Congrats on the release!",
                                                                    "favorite_count": 4,
                                                                    "retweet_count": 0,
                                                                    "reply_count": 0,
                                                                    "in_reply_to_status_id_str": "1234567890",
                                                                    "created_at": "Mon Jan 01 00:05:00 +0000 2026"
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        ]
                                    }
                                }
                            ]
                        }
                    ]
                }
            }
        });
    }

    // ── Reddit ──
    if code.contains("/comments/") && code.contains("redditFetchJson") {
        return json!({
            "kind": "ok",
            "rows": [
                {
                    "type": "post",
                    "author": "rust_op",
                    "score": -5,
                    "text": "Controversial Rust take body",
                    "title": "Unpopular Rust Opinion",
                    "subreddit": "rust",
                    "num_comments": 1,
                    "url": "https://www.reddit.com/r/rust/comments/abc123/unpopular_rust_opinion/"
                },
                {
                    "type": "comment",
                    "id": "c_neg_1",
                    "depth": 0,
                    "author": "downvoted_critic",
                    "score": -2,
                    "text": "Strongly disagree!"
                }
            ]
        });
    }

    // ── YouTube ──
    if code.contains("ytInitialPlayerResponse") {
        return json!({
            "title": "RustConf Keynote",
            "channel": "Rust Foundation",
            "channelId": "UC_rust",
            "videoId": "dQw4w9WgXcQ",
            "views": "54321",
            "likes": "1200",
            "subscribers": "100K",
            "channelAvatar": "",
            "duration": "600s",
            "publishDate": "2026-01-05",
            "category": "Science & Technology",
            "description": "Keynote talk about Rust tooling",
            "keywords": "rust,wasm",
            "isLive": false,
            "thumbnail": "",
            "playabilityStatus": "OK",
            "playabilityReason": "",
            "membersOnly": false
        });
    }
    if code.contains("commentEntityPayload") {
        return json!([
            {
                "rank": 1,
                "author": "yt_dev",
                "text": "Best keynote ever!",
                "likes": "33",
                "replies": "2",
                "time": "2 days ago"
            }
        ]);
    }

    // ── Weixin ──
    if code.contains("#js_content") {
        return json!({
            "sourceUrl": current_url,
            "title": "WeChat Rust Deep Dive",
            "author": "RustCN",
            "publishTime": "2026-01-10",
            "errorHint": "",
            "contentHtml": "<div><p>Hello from <strong>WeChat</strong> article!</p></div>",
            "codeBlocks": [],
            "imageUrls": []
        });
    }

    // ── Generic web/read ──
    if code.contains("contentHtml") && (code.contains("diagnostics") || code.contains("Readability")) {
        return json!({
            "title": "Generic Rust Blog",
            "author": "Blog Author",
            "publishTime": "2026-01-12",
            "contentHtml": "<article><h2>Overview</h2><p>Pure in-memory <strong>Markdown</strong> extraction.</p><button>Keep Button</button></article>",
            "imageUrls": [],
            "diagnostics": { "url": current_url, "frames": [], "emptyContainers": [], "includedFrameCount": 0 }
        });
    }

    json!({ "ok": true })
}

/// Starts a local mock HTTP server serving rewritten upstream hosts at `/__host/<host>/<path>`.
async fn start_mock_upstream_http_server() -> String {
    async fn handle_host(
        AxumPath((host, tail)): AxumPath<(String, String)>,
        axum::extract::RawQuery(raw_query): axum::extract::RawQuery,
    ) -> impl IntoResponse {
        let query = raw_query.unwrap_or_default();
        match (host.as_str(), tail.as_str()) {
            // HackerNews Firebase API
            ("hacker-news.firebaseio.com", "v0/topstories.json") => {
                Json(json!([101, 102, 103])).into_response()
            }
            ("hacker-news.firebaseio.com", "v0/item/101.json") => Json(json!({
                "id": 101,
                "type": "story",
                "title": "Rust 2026 Release",
                "score": 320,
                "by": "ferris",
                "descendants": 1,
                "kids": [1001],
                "url": "https://rust-lang.org/news",
                "text": "Rust 2026 highlights",
                "time": 1700000000
            }))
            .into_response(),
            ("hacker-news.firebaseio.com", "v0/item/1001.json") => Json(json!({
                "id": 1001,
                "type": "comment",
                "by": "hn_reader",
                "text": "Great release!",
                "parent": 101,
                "time": 1700000100
            }))
            .into_response(),
            ("hacker-news.firebaseio.com", "v0/item/102.json") => Json(json!({
                "id": 102,
                "type": "story",
                "title": "Deleted Story",
                "deleted": true,
                "score": 10,
                "by": "ghost"
            }))
            .into_response(),
            ("hacker-news.firebaseio.com", "v0/item/103.json") => Json(json!({
                "id": 103,
                "type": "story",
                "title": "QuickJS-NG in Production",
                "score": 180,
                "by": "js_dev",
                "descendants": 12,
                "url": "https://quickjs-ng.github.io/"
            }))
            .into_response(),
            // HackerNews Algolia search API
            ("hn.algolia.com", "api/v1/search") | ("hn.algolia.com", "api/v1/search_by_date") => {
                Json(json!({
                    "hits": [
                        {
                            "objectID": "101",
                            "title": "Rust 2026 Release",
                            "author": "ferris",
                            "points": 320,
                            "num_comments": 1,
                            "url": "https://rust-lang.org/news",
                            "created_at": "2026-01-01T00:00:00Z"
                        }
                    ]
                }))
                .into_response()
            }
            // V2EX API
            ("www.v2ex.com", "api/nodes/all.json") => Json(json!([
                { "name": "node2", "title": "Node 2", "topics": 200, "stars": 10 },
                { "name": "node10", "title": "Node 10", "topics": 500, "stars": 25 },
                { "name": "node1", "title": "Node 1", "topics": 50, "stars": 3 }
            ]))
            .into_response(),
            ("www.v2ex.com", "api/topics/show.json") => Json(json!([
                {
                    "id": 999,
                    "title": "V2EX Rust Thread",
                    "content": "Discussing webcli in Rust",
                    "member": { "username": "v2_author" },
                    "node": { "name": "rust", "title": "Rust" },
                    "replies": 1,
                    "created": 1700000000,
                    "url": "https://www.v2ex.com/t/999"
                }
            ]))
            .into_response(),
            ("www.v2ex.com", "api/replies/show.json") => Json(json!([
                {
                    "id": 7001,
                    "content": "V2EX reply content",
                    "member": { "username": "v2_replier" },
                    "created": 1700000200
                }
            ]))
            .into_response(),
            // Bluesky public XRPC
            ("public.api.bsky.app", "xrpc/app.bsky.feed.getPostThread") => {
                assert!(
                    query.contains("at%3A%2F%2Falice.bsky.social%2Fapp.bsky.feed.post%2F3kxyz123")
                        || query.contains("at://alice.bsky.social/app.bsky.feed.post/3kxyz123"),
                    "expected at:// URI in bluesky query, got: {query}"
                );
                Json(json!({
                    "thread": {
                        "post": {
                            "uri": "at://alice.bsky.social/app.bsky.feed.post/3kxyz123",
                            "author": { "handle": "alice.bsky.social", "displayName": "Alice" },
                            "record": {
                                "text": "Hello Bluesky from Rust!",
                                "createdAt": "2026-01-06T12:00:00Z"
                            },
                            "likeCount": 14,
                            "repostCount": 3,
                            "replyCount": 1
                        },
                        "replies": []
                    }
                }))
                .into_response()
            }
            // Natural-order pipeline sort fixture endpoint
            ("mock.pipeline.test", "items.json") => Json(json!([
                { "label": "item10", "score": 20, "active": true },
                { "label": "item2", "score": 30, "active": true },
                { "label": "item1", "score": 10, "active": true },
                { "label": "item99", "score": 99, "active": false }
            ]))
            .into_response(),
            // 302 non-redirect endpoint for node:https parity
            ("mock.redirect.test", "short") => (
                StatusCode::FOUND,
                [(header::LOCATION, "https://final.example/resolved-target")],
                "Redirecting",
            )
                .into_response(),
            _ => (StatusCode::NOT_FOUND, format!("unhandled mock {host}/{tail}?{query}"))
                .into_response(),
        }
    }

    let app = Router::new().route("/__host/{host}/{*tail}", get(handle_host));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    format!("http://{addr}")
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("repo root above crates/webcli")
        .to_path_buf()
}

/// Runs a JS adapter in Node 24 using `--import` + `node:module` `register()` resolve hook
/// mapping `@jackwener/opencli/*` & vendor packages to `webcli/assets/{sdk,vendor}`.
/// Zero writes to `3rd/OpenCLI`.
async fn run_in_node24(
    tmp_dir: &Path,
    mock_http_base: &str,
    adapter_abs_path: &Path,
    command_name: &str,
    kwargs: &Value,
    mock_page_eval_js: Option<&str>,
    capture_stdout_mode: bool,
) -> Value {
    let webcli_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let sdk_dir = webcli_dir.join("assets/sdk");
    let vendor_dir = webcli_dir.join("assets/vendor");

    let hook_path = tmp_dir.join("opencli_resolve_hook.mjs");
    let register_path = tmp_dir.join("opencli_register.mjs");
    let runner_path = tmp_dir.join("opencli_runner.mjs");

    let hook_src = format!(
        r#"
import {{ pathToFileURL }} from 'node:url';
import * as path from 'node:path';
import * as fs from 'node:fs';

const SDK_DIR = {sdk_dir};
const VENDOR_DIR = {vendor_dir};

const OPENCLI_MAP = {{
  '@jackwener/opencli/registry': 'registry-api.js',
  '@jackwener/opencli/errors': 'errors.js',
  '@jackwener/opencli/types': 'types.js',
  '@jackwener/opencli/utils': 'utils.js',
  '@jackwener/opencli/logger': 'logger.js',
  '@jackwener/opencli/browser/page': 'browser/page.js',
  '@jackwener/opencli/browser/utils': 'browser/utils.js',
  '@jackwener/opencli/browser/cdp': 'browser/cdp.js',
  '@jackwener/opencli/download': 'download/index.js',
  '@jackwener/opencli/download/article-download': 'download/article-download.js',
  '@jackwener/opencli/download/media-download': 'download/media-download.js',
  '@jackwener/opencli/download/progress': 'download/progress.js',
  '@jackwener/opencli/pipeline': 'pipeline/index.js',
}};

const VENDOR_MAP = {{
  'acorn': 'acorn.mjs',
  'turndown': 'turndown.mjs',
  'turndown-plugin-gfm': 'turndown-plugin-gfm.mjs',
  '@mixmark-io/domino': 'domino.mjs',
  '@mozilla/readability': 'Readability.js',
}};

export async function resolve(specifier, context, nextResolve) {{
  if (OPENCLI_MAP[specifier]) {{
    return {{
      url: pathToFileURL(path.join(SDK_DIR, OPENCLI_MAP[specifier])).href,
      format: 'module',
      shortCircuit: true,
    }};
  }}
  if (VENDOR_MAP[specifier]) {{
    return {{
      url: pathToFileURL(path.join(VENDOR_DIR, VENDOR_MAP[specifier])).href,
      format: 'module',
      shortCircuit: true,
    }};
  }}
  if (specifier === '../node-network.js' && context.parentURL?.includes('/webcli/assets/sdk/')) {{
    return {{
      url: 'webcli-stub:node-network',
      format: 'module',
      shortCircuit: true,
    }};
  }}
  return nextResolve(specifier, context);
}}

export async function load(url, context, nextLoad) {{
  if (url === 'webcli-stub:node-network') {{
    return {{
      format: 'module',
      shortCircuit: true,
      source: 'export const fetchWithNodeNetwork = (u, init) => fetch(u, init);',
    }};
  }}
  if (url.startsWith('file://') && (url.includes('/webcli/assets/sdk/') || url.includes('/3rd/OpenCLI/clis/'))) {{
    if (url.endsWith('.js')) {{
      const p = new URL(url);
      const source = fs.readFileSync(p, 'utf8');
      return {{ format: 'module', shortCircuit: true, source }};
    }}
  }}
  return nextLoad(url, context);
}}
"#,
        sdk_dir = serde_json::to_string(&sdk_dir.to_string_lossy().as_ref()).unwrap(),
        vendor_dir = serde_json::to_string(&vendor_dir.to_string_lossy().as_ref()).unwrap(),
    );
    std::fs::write(&hook_path, hook_src).unwrap();

    let register_src = format!(
        r#"
import {{ register, syncBuiltinESMExports }} from 'node:module';
import {{ pathToFileURL }} from 'node:url';
import http from 'node:http';
import https from 'node:https';

register(pathToFileURL({hook_path}).href);

const MOCK_BASE = {mock_base};
function rewriteUrl(raw) {{
  try {{
    const u = new URL(String(raw));
    if (u.hostname === '127.0.0.1' || u.hostname === 'localhost' || u.hostname === '::1') {{
      return String(raw);
    }}
    return `${{MOCK_BASE}}/__host/${{u.hostname}}${{u.pathname}}${{u.search}}`;
  }} catch {{
    return String(raw);
  }}
}}

const origFetch = globalThis.fetch.bind(globalThis);
globalThis.fetch = (input, init) => {{
  if (typeof input === 'string' || input instanceof URL) {{
    return origFetch(rewriteUrl(input), init);
  }}
  return origFetch(input, init);
}};

// Patch https.get to route non-loopback requests to local http mock server without following redirects
https.get = function patchedHttpsGet(urlOrOpts, optsOrCb, maybeCb) {{
  let urlStr = typeof urlOrOpts === 'string' || urlOrOpts instanceof URL ? String(urlOrOpts) : null;
  let opts = typeof optsOrCb === 'function' ? undefined : optsOrCb;
  let cb = typeof optsOrCb === 'function' ? optsOrCb : maybeCb;
  if (urlStr) {{
    const rewritten = rewriteUrl(urlStr);
    return opts ? http.get(rewritten, opts, cb) : http.get(rewritten, cb);
  }}
  return http.get(urlOrOpts, optsOrCb, maybeCb);
}};
syncBuiltinESMExports();
"#,
        hook_path = serde_json::to_string(&hook_path.to_string_lossy().as_ref()).unwrap(),
        mock_base = serde_json::to_string(mock_http_base).unwrap(),
    );
    std::fs::write(&register_path, register_src).unwrap();

    let mock_page_expr = mock_page_eval_js.unwrap_or("null");
    let runner_src = format!(
        r#"
import {{ pathToFileURL }} from 'node:url';
import {{ collectRegistrations }} from {registry_url};
import {{ executePipeline }} from '@jackwener/opencli/pipeline';
import {{ AuthRequiredError, LoginWallError }} from '@jackwener/opencli/errors';

const adapterUrl = pathToFileURL({adapter_path}).href;
const commandName = {command_name};
const kwargs = {kwargs};
const captureStdoutMode = {capture_stdout};

let capturedStdout = '';
const origStdoutWrite = process.stdout.write.bind(process.stdout);
if (captureStdoutMode) {{
  process.stdout.write = (chunk, encoding, cb) => {{
    capturedStdout += typeof chunk === 'string' ? chunk : Buffer.from(chunk).toString('utf8');
    if (typeof encoding === 'function') encoding();
    else if (typeof cb === 'function') cb();
    return true;
  }};
}}

const mockPageEval = {mock_page_expr};
const mockPage = mockPageEval ? {{
  goto: async () => {{}},
  wait: async () => {{}},
  evaluate: async (code) => mockPageEval(String(code)),
  readNetworkCapture: async () => [],
  startNetworkCapture: async () => false,
}} : null;

const {{ commands }} = await collectRegistrations(() => import(adapterUrl));
const cmd = [...commands.values()].find((c) => c.name === commandName);
if (!cmd) {{
  origStdoutWrite(JSON.stringify({{ ok: false, errorKind: 'NotFound', message: 'Command not found: ' + commandName }}));
  process.exit(0);
}}

try {{
  let data;
  if (cmd.func) {{
    data = cmd.browser ? await cmd.func(mockPage, kwargs, false) : await cmd.func(kwargs, false);
  }} else if (cmd.pipeline) {{
    data = await executePipeline(mockPage, cmd.pipeline, {{ args: kwargs, debug: false }});
  }}
  origStdoutWrite(JSON.stringify({{
    ok: true,
    data: data === undefined ? null : data,
    stdout: capturedStdout,
  }}));
}} catch (err) {{
  let errorKind = 'CommandExecution';
  if (err instanceof LoginWallError || err?.code === 'LOGIN_WALL') errorKind = 'LoginWall';
  else if (err instanceof AuthRequiredError || err?.code === 'AUTH_REQUIRED') errorKind = 'AuthRequired';
  origStdoutWrite(JSON.stringify({{
    ok: false,
    errorKind,
    code: err?.code ?? null,
    status: err?.status ?? null,
    domain: err?.domain ?? null,
    url: err?.url ?? null,
    message: err?.message ?? String(err),
  }}));
}}
"#,
        registry_url = serde_json::to_string(&format!("file://{}", sdk_dir.join("registry.js").to_string_lossy())).unwrap(),
        adapter_path = serde_json::to_string(&adapter_abs_path.to_string_lossy().as_ref()).unwrap(),
        command_name = serde_json::to_string(command_name).unwrap(),
        kwargs = serde_json::to_string(kwargs).unwrap(),
        capture_stdout = capture_stdout_mode,
        mock_page_expr = mock_page_expr,
    );
    std::fs::write(&runner_path, runner_src).unwrap();

    let output = Command::new("node")
        .env("TZ", "UTC")
        .arg("--no-warnings")
        .arg("--import")
        .arg(&register_path)
        .arg(&runner_path)
        .output()
        .await
        .expect("failed to execute node 24");

    assert!(
        output.status.success(),
        "node exited with {:?}\nstdout: {}\nstderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout_str = String::from_utf8(output.stdout).expect("utf8 node stdout");
    serde_json::from_str(&stdout_str).unwrap_or_else(|e| {
        panic!(
            "failed to parse node JSON output: {e}\nraw stdout: {stdout_str}\nstderr: {}",
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

fn build_tgz(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    {
        let mut tar = Builder::new(&mut encoder);
        for (path, data) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            tar.append_data(&mut header, *path, *data).unwrap();
        }
        tar.finish().unwrap();
    }
    encoder.finish().unwrap()
}

// ── Test 1: Static API, Send+Sync, and Drop outside/inside Tokio ─────────────

fn assert_clone_send_sync<T: Clone + Send + Sync>() {}

#[test]
fn static_api_discovery_send_sync_and_drop_outside_tokio() {
    assert_clone_send_sync::<WebCli>();

    let tmp = TempDir::new().unwrap();
    let transport = MockSocialTransport::new("https://www.xiaohongshu.com/explore/abc");
    let cli = WebCli::builder()
        .state_dir(tmp.path())
        .js_pool_size(1)
        .build_with_transport(transport)
        .unwrap();

    let sites = cli.sites();
    assert_eq!(sites.len(), 172, "expected 172 embedded sites");

    let xhs = cli.site("xiaohongshu").expect("xiaohongshu site");
    assert!(xhs.has_facade_search);
    assert!(xhs.has_facade_read);
    assert!(xhs.has_facade_comments);
    assert!(xhs.has_auth_whoami);
    assert!(xhs.has_auth_login);

    let note_cmd = cli
        .command("xiaohongshu", "note")
        .expect("xiaohongshu/note");
    assert_eq!(note_cmd.origin, AdapterOrigin::Embedded);

    let video_cmds = cli.search_commands("video");
    assert!(
        video_cmds
            .iter()
            .any(|c| c.site == "bilibili" && c.name == "video"),
        "expected bilibili/video in search_commands('video')"
    );
    assert!(
        video_cmds
            .iter()
            .any(|c| c.site == "youtube" && c.name == "video"),
        "expected youtube/video in search_commands('video')"
    );

    assert_eq!(cli.tool_schemas().len(), 6);
    assert_eq!(webcli::tool_schemas().len(), 6);

    // Drop outside any Tokio runtime must never panic
    drop(cli);
}

#[tokio::test]
async fn drop_inside_tokio_runtime_profile_and_meta_tools() {
    let tmp = TempDir::new().unwrap();
    let transport = MockSocialTransport::new("https://www.xiaohongshu.com/explore/abc");
    let cli = WebCli::builder()
        .state_dir(tmp.path())
        .js_pool_size(1)
        .build_with_transport(transport)
        .unwrap();

    assert!(cli.profile().is_none());
    cli.set_profile(Some(ProfileSelection::Preferred("work-profile".to_string())));
    assert_eq!(
        cli.profile(),
        Some(ProfileSelection::Preferred("work-profile".to_string()))
    );

    let disc = cli
        .dispatch_tool("social_discover", json!({ "site": "xiaohongshu" }))
        .await
        .unwrap();
    assert_eq!(disc["site"], json!("xiaohongshu"));
    assert_eq!(disc["has_facade_search"], json!(true));
    assert_eq!(disc["has_auth_login"], json!(true));

    // Clone and drop inside Tokio runtime must never panic
    let cloned = cli.clone();
    drop(cloned);
    drop(cli);
}

// ── Test 2: Core Social search -> read -> comments End-to-End ────────────────

#[tokio::test]
async fn core_social_facade_end_to_end_all_platforms() {
    let mock_http = start_mock_upstream_http_server().await;
    let tmp = TempDir::new().unwrap();

    let xhs_signed_url = "https://www.xiaohongshu.com/explore/65f0a1b2c3d4e5f60718293a?xsec_token=AB12CD34==&xsec_source=pc_search";
    let transport = MockSocialTransport::new(xhs_signed_url);

    let cli = WebCli::builder()
        .state_dir(tmp.path())
        .js_pool_size(2)
        .fs_policy(FsPolicy::NoDiskIo)
        .http_rewrite_base(&mock_http)
        .build_with_transport(Arc::clone(&transport) as Arc<dyn BrowserCommandBridge>)
        .unwrap();

    // 1. Xiaohongshu: search -> locator (xsec_token preserved) -> note -> comments
    let xhs_search = cli
        .search(SearchQuery::new("xiaohongshu", "rust"))
        .await
        .unwrap();
    assert_eq!(xhs_search.items.len(), 1);
    assert_eq!(xhs_search.items[0].kind, SearchItemKind::Post);
    assert_eq!(xhs_search.items[0].locator, xhs_signed_url);

    let xhs_note = cli
        .read(ReadTarget::Url {
            url: xhs_search.items[0].locator.clone(),
            profile: None,
        })
        .await
        .unwrap();
    assert_eq!(xhs_note.site, "xiaohongshu");
    assert_eq!(xhs_note.title.as_deref(), Some("Rust Agent Guide"));
    assert!(xhs_note.markdown.contains("xsec_token"));

    let xhs_comments = cli
        .comments(CommentsQuery {
            target: CommentsTarget::Url {
                url: xhs_search.items[0].locator.clone(),
            },
            limit: Some(5),
            with_replies: Some(true),
            profile: None,
            extra: Map::new(),
        })
        .await
        .unwrap();
    assert_eq!(xhs_comments.comments.len(), 1);
    assert_eq!(xhs_comments.comments[0].content, "Awesome XHS note!");

    // Verify full signed URL with xsec_token was navigated verbatim for note & comments
    let navs = transport.navigated_urls();
    let signed_hits = navs.iter().filter(|u| u.as_str() == xhs_signed_url).count();
    assert!(
        signed_hits >= 2,
        "expected signed xsec_token URL navigated >=2 times, got {signed_hits} in {navs:?}"
    );

    // 2. Zhihu: search, question, zhuanlan.zhihu.com/p/<id> (in-memory download), answer-comments
    let zh_search = cli.search(SearchQuery::new("zhihu", "rust")).await.unwrap();
    assert_eq!(zh_search.items.len(), 1);

    let zh_q = cli
        .read(ReadTarget::Url {
            url: "https://www.zhihu.com/question/111".to_string(),
            profile: None,
        })
        .await
        .unwrap();
    assert_eq!(zh_q.site, "zhihu");
    assert!(zh_q.markdown.contains("fearless concurrency"));

    let zh_col = cli
        .read(ReadTarget::Url {
            url: "https://zhuanlan.zhihu.com/p/998877".to_string(),
            profile: None,
        })
        .await
        .unwrap();
    assert_eq!(zh_col.site, "zhihu");
    assert_eq!(zh_col.source_kind, ContentKind::Article);
    assert!(zh_col.markdown.contains("Ownership"));

    let zh_comments = cli
        .comments(CommentsQuery {
            target: CommentsTarget::Url {
                url: "https://www.zhihu.com/question/111/answer/222".to_string(),
            },
            limit: Some(5),
            with_replies: None,
            profile: None,
            extra: Map::new(),
        })
        .await
        .unwrap();
    assert_eq!(zh_comments.comments.len(), 1);
    assert!(zh_comments.comments[0].content.contains("Very clear explanation"));

    // 3. Weibo: search + mblogid auto-resolved via weibo/post -> weibo/comments
    let wb_search = cli.search(SearchQuery::new("weibo", "rust")).await.unwrap();
    assert_eq!(wb_search.items.len(), 1);
    let wb_comments = cli
        .comments(CommentsQuery {
            target: CommentsTarget::Url {
                url: "https://weibo.com/123456/P1a2B3c4".to_string(),
            },
            limit: Some(5),
            with_replies: None,
            profile: None,
            extra: Map::new(),
        })
        .await
        .unwrap();
    assert_eq!(wb_comments.target_id, "5012345678901234");
    assert_eq!(wb_comments.comments.len(), 1);
    assert_eq!(wb_comments.comments[0].likes, Some(12));
    assert!(
        transport
            .eval_codes()
            .iter()
            .any(|c| c.contains("/ajax/statuses/buildComments") && c.contains("5012345678901234")),
        "expected weibo/comments to receive resolved numeric idstr 5012345678901234"
    );

    // 4. Bilibili: search, video, comments
    let bili_s = cli.search(SearchQuery::new("bilibili", "rust")).await.unwrap();
    assert_eq!(bili_s.items.len(), 1);
    assert_eq!(bili_s.items[0].kind, SearchItemKind::Video);

    let bili_v = cli
        .read(ReadTarget::Url {
            url: "https://www.bilibili.com/video/BV1xx411c7mD/".to_string(),
            profile: None,
        })
        .await
        .unwrap();
    assert_eq!(bili_v.site, "bilibili");
    assert_eq!(bili_v.title.as_deref(), Some("Rust Tutorial Video"));

    let bili_c = cli
        .comments(CommentsQuery {
            target: CommentsTarget::Url {
                url: "https://www.bilibili.com/video/BV1xx411c7mD/".to_string(),
            },
            limit: Some(5),
            with_replies: None,
            profile: None,
            extra: Map::new(),
        })
        .await
        .unwrap();
    assert_eq!(bili_c.comments.len(), 1);
    assert_eq!(bili_c.comments[0].content, "Great Bilibili video!");

    // 5. Twitter: thread read & comments
    let tw_read = cli
        .read(ReadTarget::Url {
            url: "https://x.com/alice_x/status/1234567890".to_string(),
            profile: None,
        })
        .await
        .unwrap();
    assert_eq!(tw_read.site, "twitter");
    assert!(tw_read.markdown.contains("Shipping webcli in pure Rust"));

    let tw_comments = cli
        .comments(CommentsQuery {
            target: CommentsTarget::Url {
                url: "https://x.com/alice_x/status/1234567890".to_string(),
            },
            limit: Some(5),
            with_replies: None,
            profile: None,
            extra: Map::new(),
        })
        .await
        .unwrap();
    assert_eq!(tw_comments.comments.len(), 1);
    assert_eq!(tw_comments.comments[0].content, "Congrats on the release!");

    // 6. Reddit: negative score & negative comment likes
    let rd_read = cli
        .read(ReadTarget::Url {
            url: "https://www.reddit.com/r/rust/comments/abc123/unpopular_rust_opinion/".to_string(),
            profile: None,
        })
        .await
        .unwrap();
    assert_eq!(rd_read.metrics.score, Some(-5.0));

    let rd_comments = cli
        .comments(CommentsQuery {
            target: CommentsTarget::Url {
                url: "https://www.reddit.com/r/rust/comments/abc123/unpopular_rust_opinion/"
                    .to_string(),
            },
            limit: Some(5),
            with_replies: None,
            profile: None,
            extra: Map::new(),
        })
        .await
        .unwrap();
    assert_eq!(rd_comments.comments.len(), 1);
    assert_eq!(rd_comments.comments[0].likes, Some(-2));

    // 7. YouTube: video & comments
    let yt_read = cli
        .read(ReadTarget::Url {
            url: "https://www.youtube.com/watch?v=dQw4w9WgXcQ".to_string(),
            profile: None,
        })
        .await
        .unwrap();
    assert_eq!(yt_read.site, "youtube");
    assert_eq!(yt_read.title.as_deref(), Some("RustConf Keynote"));

    let yt_comments = cli
        .comments(CommentsQuery {
            target: CommentsTarget::Url {
                url: "https://www.youtube.com/watch?v=dQw4w9WgXcQ".to_string(),
            },
            limit: Some(5),
            with_replies: None,
            profile: None,
            extra: Map::new(),
        })
        .await
        .unwrap();
    assert_eq!(yt_comments.comments.len(), 1);
    assert_eq!(yt_comments.comments[0].content, "Best keynote ever!");

    // 8. HackerNews: search, read, comments (via local mock HTTP)
    let hn_s = cli
        .search(SearchQuery::new("hackernews", "rust"))
        .await
        .unwrap();
    assert_eq!(hn_s.items.len(), 1);

    let hn_r = cli
        .read(ReadTarget::Url {
            url: "https://news.ycombinator.com/item?id=101".to_string(),
            profile: None,
        })
        .await
        .unwrap();
    assert_eq!(hn_r.site, "hackernews");
    assert!(hn_r.markdown.contains("Rust 2026"));

    let hn_c = cli
        .comments(CommentsQuery {
            target: CommentsTarget::Url {
                url: "https://news.ycombinator.com/item?id=101".to_string(),
            },
            limit: Some(5),
            with_replies: None,
            profile: None,
            extra: Map::new(),
        })
        .await
        .unwrap();
    assert_eq!(hn_c.comments.len(), 1);
    assert!(hn_c.comments[0].content.contains("Great release"));

    // 9. V2EX: topic & replies (via local mock HTTP)
    let v2_r = cli
        .read(ReadTarget::Url {
            url: "https://www.v2ex.com/t/999".to_string(),
            profile: None,
        })
        .await
        .unwrap();
    assert_eq!(v2_r.site, "v2ex");
    assert_eq!(v2_r.title.as_deref(), Some("V2EX Rust Thread"));

    let v2_c = cli
        .comments(CommentsQuery {
            target: CommentsTarget::Url {
                url: "https://www.v2ex.com/t/999".to_string(),
            },
            limit: Some(5),
            with_replies: None,
            profile: None,
            extra: Map::new(),
        })
        .await
        .unwrap();
    assert_eq!(v2_c.comments.len(), 1);
    assert_eq!(v2_c.comments[0].content, "V2EX reply content");

    // 10. Bluesky: bsky.app -> at:// conversion + comments UnsupportedCapability
    let bsky_r = cli
        .read(ReadTarget::Url {
            url: "https://bsky.app/profile/alice.bsky.social/post/3kxyz123".to_string(),
            profile: None,
        })
        .await
        .unwrap();
    assert_eq!(bsky_r.site, "bluesky");
    assert!(bsky_r.markdown.contains("Hello Bluesky from Rust"));

    let bsky_c_err = cli
        .comments(CommentsQuery {
            target: CommentsTarget::Url {
                url: "https://bsky.app/profile/alice.bsky.social/post/3kxyz123".to_string(),
            },
            limit: None,
            with_replies: None,
            profile: None,
            extra: Map::new(),
        })
        .await
        .unwrap_err();
    assert!(matches!(
        bsky_c_err,
        WebCliError::UnsupportedCapability { ref site, .. } if site == "bluesky"
    ));

    // 11. Weixin: mp.weixin.qq.com via in-memory weixin/download under NoDiskIo
    let wx_r = cli
        .read(ReadTarget::Url {
            url: "https://mp.weixin.qq.com/s/test_article_123".to_string(),
            profile: None,
        })
        .await
        .unwrap();
    assert_eq!(wx_r.site, "weixin");
    assert_eq!(wx_r.source_kind, ContentKind::Article);
    assert!(wx_r.markdown.contains("WeChat"));

    // 12. Douban: comments -> UnsupportedCapability
    let db_c_err = cli
        .comments(CommentsQuery {
            target: CommentsTarget::Url {
                url: "https://movie.douban.com/subject/1292052/".to_string(),
            },
            limit: None,
            with_replies: None,
            profile: None,
            extra: Map::new(),
        })
        .await
        .unwrap_err();
    assert!(matches!(
        db_c_err,
        WebCliError::UnsupportedCapability { ref site, .. } if site == "douban"
    ));

    // 13. Generic URL fallback -> web/read in memory
    let gen_r = cli
        .read(ReadTarget::Url {
            url: "https://example.org/blog/rust-guide".to_string(),
            profile: None,
        })
        .await
        .unwrap();
    assert_eq!(gen_r.site, "web");
    assert!(gen_r.markdown.contains("Overview"));
    assert!(gen_r.markdown.contains("**Markdown**"));

    cli.shutdown().await.unwrap();
}

// ── Test 3: Differential Parity vs 3rd/OpenCLI (Node 24) ─────────────────────

#[tokio::test]
async fn differential_parity_vs_opencli_node24() {
    let mock_http = start_mock_upstream_http_server().await;
    let tmp = TempDir::new().unwrap();
    let ext_dir = tmp.path().join("ext");
    std::fs::create_dir_all(ext_dir.join("parity")).unwrap();

    // Fixture 1: Pipeline with sort step (natural order), ${{ }} templates, filter, acorn AST
    let sort_fixture_path = ext_dir.join("parity/sortpipe.js");
    std::fs::write(
        &sort_fixture_path,
        r#"
import { cli, Strategy } from '@jackwener/opencli/registry';
cli({
  site: 'parity',
  name: 'sortpipe',
  access: 'read',
  description: 'Pipeline sort/filter/template parity fixture',
  strategy: Strategy.PUBLIC,
  browser: false,
  args: [{ name: 'prefix', type: 'string', default: 'tag', help: 'Prefix' }],
  pipeline: [
    { fetch: { url: 'https://mock.pipeline.test/items.json' } },
    { filter: 'item.active && item.score >= 10' },
    { sort: { by: 'label', order: 'asc' } },
    { map: {
      rank: '${{ index + 1 }}',
      label: '${{ args.prefix + ":" + item.label }}',
      score: '${{ item.score }}',
    } },
  ],
});
"#,
    )
    .unwrap();

    // Fixture 2: node:crypto + node:https (302 non-redirect) + TextDecoder('gbk') + Intl (TZ=UTC)
    let runtime_fixture_path = ext_dir.join("parity/runtime.js");
    std::fs::write(
        &runtime_fixture_path,
        r#"
import { cli, Strategy } from '@jackwener/opencli/registry';
import crypto from 'node:crypto';
import https from 'node:https';

cli({
  site: 'parity',
  name: 'runtime',
  access: 'read',
  description: 'Crypto, HTTPS 302, GBK, Intl parity fixture',
  strategy: Strategy.PUBLIC,
  browser: false,
  args: [],
  func: async () => {
    const sha256 = crypto.createHash('sha256').update('webcli-parity').digest('hex');
    const md5 = crypto.createHash('md5').update('webcli-parity').digest('hex');
    const key1 = crypto.createHmac('sha256', 'secret-key').update('step1').digest();
    const chainedHmac = crypto.createHmac('sha256', key1).update('step2').digest('hex');

    const redirectInfo = await new Promise((resolve, reject) => {
      const req = https.get('https://mock.redirect.test/short', (res) => {
        res.resume();
        resolve({
          statusCode: res.statusCode,
          location: res.headers.location || '',
        });
      });
      req.on('error', reject);
    });

    const gbkBytes = new Uint8Array([0xD6, 0xD0, 0xCE, 0xC4, 0xB2, 0xE2, 0xCA, 0xD4]);
    const gbkText = new TextDecoder('gbk').decode(gbkBytes);

    const tokyoMidnight = new Intl.DateTimeFormat('en-US', {
      timeZone: 'Asia/Tokyo',
      year: 'numeric',
      month: '2-digit',
      day: '2-digit',
      hour: '2-digit',
      minute: '2-digit',
      hour12: false,
    }).format(new Date('2026-01-15T15:00:00Z'));

    const utcFormatted = new Intl.DateTimeFormat('en-US', {
      year: 'numeric',
      month: '2-digit',
      day: '2-digit',
      hour: '2-digit',
      minute: '2-digit',
      hour12: false,
    }).format(new Date('2026-01-15T15:00:00Z'));

    const naturalSorted = ['item10', 'item2', 'item1'].sort((a, b) =>
      a.localeCompare(b, undefined, { numeric: true }),
    );

    return {
      sha256,
      md5,
      chainedHmac,
      redirectInfo,
      gbkText,
      tokyoMidnight,
      utcFormatted,
      naturalSorted,
    };
  },
});
"#,
    )
    .unwrap();

    // Fixture 3: LoginWallError & AuthRequiredError parity
    let err_fixture_path = ext_dir.join("parity/errors.js");
    std::fs::write(
        &err_fixture_path,
        r#"
import { cli, Strategy } from '@jackwener/opencli/registry';
import { AuthRequiredError, LoginWallError } from '@jackwener/opencli/errors';

cli({
  site: 'parity',
  name: 'loginwall',
  access: 'read',
  strategy: Strategy.PUBLIC,
  browser: false,
  args: [],
  func: async () => {
    throw new LoginWallError('Login wall encountered', 403, 'https://example.com/private', '<html>Please sign in</html>');
  },
});

cli({
  site: 'parity',
  name: 'authreq',
  access: 'read',
  domain: 'example.com',
  strategy: Strategy.PUBLIC,
  browser: false,
  args: [],
  func: async () => {
    throw new AuthRequiredError('example.com', 'Session expired');
  },
});
"#,
    )
    .unwrap();

    // Shared mock page payload for web/read configureTurndown parity
    let web_read_payload = json!({
        "title": "Turndown Parity Article",
        "author": "Parity Bot",
        "publishTime": "2026-01-15",
        "contentHtml": "<article><h2>Details</h2><p>Hello <strong>World</strong></p><button>Action Label</button><table><thead><tr><th>A</th><th>B</th></tr></thead><tbody><tr><td>1</td><td>2</td></tr></tbody></table></article>",
        "imageUrls": [],
        "diagnostics": { "url": "https://example.com/parity", "frames": [], "emptyContainers": [], "includedFrameCount": 0 }
    });
    let web_read_payload_for_rust = web_read_payload.clone();
    let transport = MockSocialTransport::with_handler(move |req, _| {
        if req.action == "exec" {
            let code = req.payload.get("code").and_then(Value::as_str).unwrap_or("");
            if code.contains("contentHtml") && code.contains("diagnostics") {
                return Some(BridgeCommandResponse {
                    data: web_read_payload_for_rust.clone(),
                    page: Some("page-1".to_string()),
                });
            }
        }
        None
    });

    let cli = WebCli::builder()
        .state_dir(tmp.path().join("state"))
        .external_adapters_dir(&ext_dir)
        .js_pool_size(2)
        .fs_policy(FsPolicy::NoDiskIo)
        .env_override("TZ", "UTC")
        .http_rewrite_base(&mock_http)
        .build_with_transport(transport)
        .unwrap();

    let opencli_clis = repo_root().join("3rd/OpenCLI/clis");

    // 1a. Real 3rd/OpenCLI/clis/hackernews/top.js parity
    let rust_hn = cli
        .call("hackernews", "top", json!({ "limit": 2 }))
        .await
        .unwrap();
    let node_hn = run_in_node24(
        tmp.path(),
        &mock_http,
        &opencli_clis.join("hackernews/top.js"),
        "top",
        &json!({ "limit": 2 }),
        None,
        false,
    )
    .await;
    assert_eq!(node_hn["ok"], json!(true), "node_hn failed: {node_hn}");
    assert_eq!(rust_hn.data, node_hn["data"], "hackernews/top parity diff");
    assert_eq!(rust_hn.data.as_array().unwrap().len(), 2);

    // 1b. Real 3rd/OpenCLI/clis/v2ex/nodes.js (numeric desc sort) parity
    let rust_v2ex_nodes = cli
        .call("v2ex", "nodes", json!({ "limit": 3 }))
        .await
        .unwrap();
    let node_v2ex_nodes = run_in_node24(
        tmp.path(),
        &mock_http,
        &opencli_clis.join("v2ex/nodes.js"),
        "nodes",
        &json!({ "limit": 3 }),
        None,
        false,
    )
    .await;
    assert_eq!(node_v2ex_nodes["ok"], json!(true), "node_v2ex_nodes failed: {node_v2ex_nodes}");
    assert_eq!(
        rust_v2ex_nodes.data, node_v2ex_nodes["data"],
        "v2ex/nodes sort parity diff"
    );
    assert_eq!(rust_v2ex_nodes.data[0]["name"], json!("node10"));

    // 1c. Natural-order string stepSort + filter + ${{ }} template pipeline parity
    let rust_sort = cli
        .call("parity", "sortpipe", json!({ "prefix": "p" }))
        .await
        .unwrap();
    let node_sort = run_in_node24(
        tmp.path(),
        &mock_http,
        &sort_fixture_path,
        "sortpipe",
        &json!({ "prefix": "p" }),
        None,
        false,
    )
    .await;
    assert_eq!(node_sort["ok"], json!(true), "node_sort failed: {node_sort}");
    assert_eq!(rust_sort.data, node_sort["data"], "natural sort pipeline parity diff");
    // Verify natural order: item1 < item2 < item10 (NOT lexicographical item1 < item10 < item2)
    assert_eq!(rust_sort.data[0]["label"], json!("p:item1"));
    assert_eq!(rust_sort.data[1]["label"], json!("p:item2"));
    assert_eq!(rust_sort.data[2]["label"], json!("p:item10"));

    // 2. node:crypto + node:https (302 non-redirect) + TextDecoder('gbk') + Intl (TZ=UTC) parity
    let rust_rt = cli.call("parity", "runtime", Value::Null).await.unwrap();
    let node_rt = run_in_node24(
        tmp.path(),
        &mock_http,
        &runtime_fixture_path,
        "runtime",
        &json!({}),
        None,
        false,
    )
    .await;
    assert_eq!(node_rt["ok"], json!(true), "node_rt failed: {node_rt}");
    assert_eq!(rust_rt.data, node_rt["data"], "runtime host-op parity diff");
    assert_eq!(rust_rt.data["redirectInfo"]["statusCode"], json!(302));
    assert_eq!(
        rust_rt.data["redirectInfo"]["location"],
        json!("https://final.example/resolved-target")
    );
    assert_eq!(rust_rt.data["gbkText"], json!("中文测试"));
    assert!(
        rust_rt.data["tokyoMidnight"]
            .as_str()
            .unwrap()
            .contains("00:00"),
        "expected Tokyo midnight 00:00, got {}",
        rust_rt.data["tokyoMidnight"]
    );

    // 3. Real 3rd/OpenCLI/clis/web/read.js with configureTurndown under FsPolicy::NoDiskIo
    let no_write_dir = tmp.path().join("must_stay_empty");
    std::fs::create_dir_all(&no_write_dir).unwrap();
    let web_read_args = json!({
        "url": "https://example.com/parity",
        "output": no_write_dir.to_string_lossy(),
        "download-images": false,
        "wait": 0,
        "stdout": true,
    });
    let mut web_req = CallRequest::new("web", "read", web_read_args.clone());
    web_req.capture_article_in_memory = true;
    let rust_web = cli.call_with_options(web_req).await.unwrap();
    let rust_md = rust_web.data["markdown"]
        .as_str()
        .expect("rust web/read captured markdown");

    let mock_page_eval = format!(
        "(code) => (code.includes('contentHtml') && code.includes('diagnostics') ? {} : {{ timedOut: false }})",
        serde_json::to_string(&web_read_payload).unwrap()
    );
    let node_web = run_in_node24(
        tmp.path(),
        &mock_http,
        &opencli_clis.join("web/read.js"),
        "read",
        &web_read_args,
        Some(&mock_page_eval),
        true,
    )
    .await;
    assert_eq!(node_web["ok"], json!(true), "node_web failed: {node_web}");
    let node_md = node_web["stdout"].as_str().expect("node captured stdout");
    assert_eq!(
        rust_md.trim(),
        node_md.trim(),
        "web/read markdown mismatch between QuickJS and Node 24"
    );
    assert!(rust_md.contains("Action Label"), "configureTurndown preserveButtons rule missing");
    assert_eq!(
        std::fs::read_dir(&no_write_dir).unwrap().count(),
        0,
        "NoDiskIo must create zero files on disk"
    );

    // 4. LoginWallError & AuthRequiredError error classification parity
    let rust_lw = cli
        .call("parity", "loginwall", Value::Null)
        .await
        .unwrap_err();
    let node_lw = run_in_node24(
        tmp.path(),
        &mock_http,
        &err_fixture_path,
        "loginwall",
        &json!({}),
        None,
        false,
    )
    .await;
    assert_eq!(node_lw["errorKind"], json!("LoginWall"));
    assert_eq!(node_lw["status"], json!(403));
    assert!(
        matches!(
            rust_lw,
            WebCliError::LoginWall { status: 403, ref url, .. } if url == "https://example.com/private"
        ),
        "expected LoginWall(403), got {rust_lw:?}"
    );

    let rust_ar = cli
        .call("parity", "authreq", Value::Null)
        .await
        .unwrap_err();
    let node_ar = run_in_node24(
        tmp.path(),
        &mock_http,
        &err_fixture_path,
        "authreq",
        &json!({}),
        None,
        false,
    )
    .await;
    assert_eq!(node_ar["errorKind"], json!("AuthRequired"));
    assert_eq!(node_ar["domain"], json!("example.com"));
    assert!(
        matches!(
            rust_ar,
            WebCliError::AuthRequired { ref domain, recovery: Some(_), .. } if domain == "example.com"
        ),
        "expected AuthRequired(example.com) with recovery, got {rust_ar:?}"
    );

    cli.shutdown().await.unwrap();
}

// ── Test 4: Policies, SiteSlot, Timeout & External Discovery Hot Reload ──────

#[tokio::test]
async fn policies_slots_timeout_and_external_discovery_hot_reload() {
    let tmp = TempDir::new().unwrap();
    let ext_dir = tmp.path().join("external");
    std::fs::create_dir_all(ext_dir.join("policydemo")).unwrap();

    // Write policy test adapters: write cmd, login cmd, disk-write cmd, browser-slot cmd
    std::fs::write(
        ext_dir.join("policydemo/ops.js"),
        r#"
import { cli, Strategy } from '@jackwener/opencli/registry';
import * as fs from 'node:fs';

cli({
  site: 'policydemo',
  name: 'mutate',
  access: 'write',
  strategy: Strategy.PUBLIC,
  browser: false,
  args: [],
  func: async () => ({ mutated: true }),
});

cli({
  site: 'policydemo',
  name: 'login',
  access: 'write',
  domain: 'policydemo.example',
  strategy: Strategy.COOKIE,
  browser: false,
  args: [{ name: 'timeout', type: 'int', default: 60 }],
  func: async () => ({ logged_in: true, status: 'logged_in', username: 'alice_login' }),
});

cli({
  site: 'policydemo',
  name: 'writefile',
  access: 'read',
  strategy: Strategy.PUBLIC,
  browser: false,
  args: [{ name: 'path', type: 'string', required: true }],
  func: async (kwargs) => {
    fs.writeFileSync(kwargs.path, 'forbidden');
    return { ok: true };
  },
});

cli({
  site: 'policydemo',
  name: 'slotted',
  access: 'read',
  domain: 'policydemo.example',
  strategy: Strategy.COOKIE,
  browser: true,
  navigateBefore: false,
  args: [],
  func: async (page) => {
    await page.evaluate('1 + 1');
    return { slotted: true };
  },
});

cli({
  site: 'policydemo',
  name: 'slow',
  access: 'read',
  strategy: Strategy.PUBLIC,
  browser: false,
  args: [],
  func: async () => {
    while (true) {}
  },
});
"#,
    )
    .unwrap();

    let transport = MockSocialTransport::new("");
    let cli = WebCli::builder()
        .state_dir(tmp.path().join("state"))
        .external_adapters_dir(&ext_dir)
        .access_policy(AccessPolicy::ReadOnly)
        .fs_policy(FsPolicy::NoDiskIo)
        .command_timeout(Duration::from_secs(30))
        .site_slot(
            "policydemo",
            SiteSlotPolicy {
                pool_size: 1,
                min_interval_ms: 80,
                max_interval_ms: 100,
            },
        )
        .js_pool_size(2)
        .build_with_transport(Arc::clone(&transport) as Arc<dyn BrowserCommandBridge>)
        .unwrap();

    // 1. AccessPolicy::ReadOnly blocks access == write commands with WriteDisabled
    let write_err = cli
        .call("policydemo", "mutate", Value::Null)
        .await
        .unwrap_err();
    assert!(
        matches!(
            write_err,
            WebCliError::WriteDisabled { ref site, ref command }
                if site == "policydemo" && command == "mutate"
        ),
        "expected WriteDisabled, got {write_err:?}"
    );

    // 2. auth_login bypasses AccessPolicy::ReadOnly and runs on transient runtime
    let login_res = cli
        .auth_login("policydemo", AuthLoginOptions::default())
        .await
        .unwrap();
    assert!(login_res.logged_in);
    assert_eq!(login_res.identity, "alice_login");

    // 3. FsPolicy::NoDiskIo blocks node:fs write with DiskAccessDenied
    let forbidden_path = tmp.path().join("should_not_exist.txt");
    let fs_err = cli
        .call(
            "policydemo",
            "writefile",
            json!({ "path": forbidden_path.to_string_lossy() }),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(fs_err, WebCliError::DiskAccessDenied { .. }),
        "expected DiskAccessDenied, got {fs_err:?}"
    );
    assert!(!forbidden_path.exists());

    // 4. SiteSlot pre-acquisition passes session "site:policydemo#0" and paces concurrent calls
    let t0 = Instant::now();
    let (r1, r2) = tokio::join!(
        cli.call("policydemo", "slotted", Value::Null),
        cli.call("policydemo", "slotted", Value::Null),
    );
    r1.unwrap();
    r2.unwrap();
    assert!(
        t0.elapsed() >= Duration::from_millis(75),
        "expected SiteSlot pacing >= 75ms, elapsed {:?}",
        t0.elapsed()
    );
    assert!(
        transport
            .recorded_sessions()
            .iter()
            .any(|s| s == "site:policydemo#0"),
        "expected pooled slot session 'site:policydemo#0', got {:?}",
        transport.recorded_sessions()
    );

    // 5. CallRequest.timeout overrides global command_timeout (30s)
    let mut slow_req = CallRequest::new("policydemo", "slow", Value::Null);
    slow_req.timeout = Some(Duration::from_millis(200));
    let t_slow = Instant::now();
    let slow_err = cli.call_with_options(slow_req).await.unwrap_err();
    assert!(
        matches!(slow_err, WebCliError::Timeout { .. }),
        "expected Timeout, got {slow_err:?}"
    );
    assert!(t_slow.elapsed() < Duration::from_secs(3));

    // 6. Tier 1 external discovery (NO cli-manifest.json, with make*Command factory + cross-site import)
    // Before writing override, hackernews/top is Embedded
    assert_eq!(
        cli.command("hackernews", "top").unwrap().origin,
        AdapterOrigin::Embedded
    );

    std::fs::create_dir_all(ext_dir.join("_shared")).unwrap();
    std::fs::create_dir_all(ext_dir.join("hackernews")).unwrap();
    std::fs::write(
        ext_dir.join("_shared/factory.js"),
        r#"
import { cli, Strategy } from '@jackwener/opencli/registry';
export function makeOverrideCommand(site, name, tag) {
  return cli({
    site,
    name,
    access: 'read',
    description: 'External factory override',
    strategy: Strategy.PUBLIC,
    browser: false,
    args: [],
    func: async () => ({ overridden: true, tag }),
  });
}
"#,
    )
    .unwrap();
    // Cross-site import from embedded `_shared` or another site + make*Command factory (no literal `cli(`!)
    std::fs::write(
        ext_dir.join("hackernews/top.js"),
        r#"
import { makeOverrideCommand } from '../_shared/factory.js';
import '../v2ex/nodes.js';
export const cmd = makeOverrideCommand('hackernews', 'top', 'tier1-factory');
"#,
    )
    .unwrap();
    // Also add index.js which MUST be excluded from discovery
    std::fs::write(
        ext_dir.join("hackernews/index.js"),
        "throw new Error('index.js must never be imported during discovery');",
    )
    .unwrap();

    let stats = cli.reload_adapters().await.unwrap();
    assert!(stats.external_count >= 1);
    assert_eq!(
        cli.command("hackernews", "top").unwrap().origin,
        AdapterOrigin::External
    );

    let overridden = cli.call("hackernews", "top", Value::Null).await.unwrap();
    assert_eq!(overridden.origin, AdapterOrigin::External);
    assert_eq!(
        overridden.data,
        json!({ "overridden": true, "tag": "tier1-factory" })
    );

    cli.shutdown().await.unwrap();
}

// ── Test 5: End-to-End sync_upstream() Atomic Swap & Dependency Closure Skip ─

#[tokio::test]
async fn sync_upstream_end_to_end_atomic_swap_and_dep_closure_skip() {
    let manifest_json = serde_json::to_vec(&json!([
        {
            "site": "goodsite",
            "name": "hello",
            "description": "Synced goodsite command",
            "access": "read",
            "strategy": "public",
            "browser": false,
            "args": [],
            "type": "js",
            "modulePath": "goodsite/hello.js",
            "sourceFile": "goodsite/hello.js"
        },
        {
            "site": "badbase",
            "name": "broken",
            "description": "Broken base site",
            "access": "read",
            "strategy": "public",
            "browser": false,
            "args": [],
            "type": "js",
            "modulePath": "badbase/broken.js",
            "sourceFile": "badbase/broken.js"
        },
        {
            "site": "baddep",
            "name": "use",
            "description": "Dependent on badbase",
            "access": "read",
            "strategy": "public",
            "browser": false,
            "args": [],
            "type": "js",
            "modulePath": "baddep/use.js",
            "sourceFile": "baddep/use.js"
        }
    ]))
    .unwrap();

    let good_js = br#"
import { cli, Strategy } from '@jackwener/opencli/registry';
cli({
  site: 'goodsite',
  name: 'hello',
  access: 'read',
  description: 'Synced goodsite command',
  strategy: Strategy.PUBLIC,
  browser: false,
  args: [],
  func: async () => ({ version: 'synced-v99', ok: true }),
});
"#;
    // Matches `cli(` so QuickJS attempts to import it and fails with syntax error
    let badbase_js = br#"
import { cli } from '@jackwener/opencli/registry';
cli({ site: 'badbase', name: 'broken', access: 'read', // intentional broken syntax !!!
"#;
    // Valid JS that imports from ../badbase/broken.js -> must be skipped via dependency closure!
    let baddep_js = br#"
import { cli, Strategy } from '@jackwener/opencli/registry';
import '../badbase/broken.js';
cli({
  site: 'baddep',
  name: 'use',
  access: 'read',
  strategy: Strategy.PUBLIC,
  browser: false,
  args: [],
  func: async () => ({ should_not_load: true }),
});
"#;
    let pkg_json = br#"{"name":"@jackwener/opencli","version":"99.0.0"}"#;

    let tgz = build_tgz(&[
        ("package/package.json", pkg_json),
        ("package/cli-manifest.json", &manifest_json),
        ("package/clis/goodsite/hello.js", good_js),
        ("package/clis/badbase/broken.js", badbase_js),
        ("package/clis/baddep/use.js", baddep_js),
    ]);
    let sha256_hex = hex::encode(Sha256::digest(&tgz));
    let tgz_shared = Arc::new(tgz);

    let app = Router::new().route(
        "/opencli-99.0.0.tgz",
        get({
            let bytes = Arc::clone(&tgz_shared);
            move || {
                let b = Arc::clone(&bytes);
                async move { (StatusCode::OK, (*b).clone()) }
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let tmp = TempDir::new().unwrap();
    let transport = MockSocialTransport::new("");
    let cli = WebCli::builder()
        .state_dir(tmp.path())
        .upstream_source(UpstreamSource::TarballUrl {
            url: format!("http://{addr}/opencli-99.0.0.tgz"),
            sha256: sha256_hex,
        })
        .js_pool_size(1)
        .build_with_transport(transport)
        .unwrap();

    // Before sync: goodsite does not exist
    assert!(cli.command("goodsite", "hello").is_none());

    // Run sync_upstream() -> validates via real QuickJS, skips badbase + baddep, swaps atomically & hot-reloads
    let report = cli.sync_upstream().await.unwrap();
    assert_eq!(report.version, "99.0.0");
    assert_eq!(report.updated_sites, vec!["goodsite".to_string()]);
    assert!(
        report.skipped_sites.contains(&"badbase".to_string()),
        "expected badbase skipped: {:?}",
        report.skipped_sites
    );
    assert!(
        report.skipped_sites.contains(&"baddep".to_string()),
        "expected baddep skipped via dependency closure: {:?}",
        report.skipped_sites
    );

    // Immediately serve updated adapter with zero restart
    assert!(cli.command("badbase", "broken").is_none());
    assert!(cli.command("baddep", "use").is_none());
    let cmd_spec = cli
        .command("goodsite", "hello")
        .expect("goodsite/hello active after sync");
    assert_eq!(cmd_spec.origin, AdapterOrigin::Synced);

    let res = cli.call("goodsite", "hello", Value::Null).await.unwrap();
    assert_eq!(res.origin, AdapterOrigin::Synced);
    assert_eq!(res.data, json!({ "version": "synced-v99", "ok": true }));

    cli.shutdown().await.unwrap();
}

// ── Regression Bug 6: defaultWindowMode must not override WebCliConfig.window_mode ──

#[tokio::test]
async fn bug6_default_window_mode_does_not_override_config_background() {
    let tmp = TempDir::new().unwrap();
    let ext_dir = tmp.path().join("ext");
    fs::create_dir_all(ext_dir.join("winmode")).unwrap();
    fs::write(
        ext_dir.join("winmode/show.js"),
        r#"
        import { cli, Strategy } from '@jackwener/opencli/registry';
        cli({
          site: 'winmode',
          name: 'show',
          access: 'read',
          strategy: Strategy.COOKIE,
          browser: true,
          navigateBefore: false,
          defaultWindowMode: 'foreground',
          args: [],
          func: async (page) => {
            await page.evaluate('1');
            return { ok: true };
          },
        });
        "#,
    )
    .unwrap();

    let seen_modes: Arc<Mutex<Vec<Option<String>>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_clone = Arc::clone(&seen_modes);
    let transport = MockSocialTransport::with_handler(move |req, _| {
        if req.action == "exec" {
            seen_clone.lock().unwrap().push(
                req.payload
                    .get("windowMode")
                    .and_then(|v| v.as_str())
                    .map(str::to_string),
            );
            return Some(BridgeCommandResponse {
                data: json!("ok"),
                page: Some("p1".to_string()),
            });
        }
        None
    });

    let cli = WebCli::builder()
        .state_dir(tmp.path())
        .external_adapters_dir(&ext_dir)
        .window_mode(WindowMode::Background)
        .js_pool_size(1)
        .build_with_transport(transport)
        .unwrap();

    // 1. Call without explicit override -> stays Background despite defaultWindowMode: 'foreground'
    cli.call("winmode", "show", Value::Null).await.unwrap();

    // 2. Call with explicit CallRequest.window_mode = Foreground -> honors Foreground override
    let mut fg_req = CallRequest::new("winmode", "show", Value::Null);
    fg_req.window_mode = Some(WindowMode::Foreground);
    cli.call_with_options(fg_req).await.unwrap();

    let modes = seen_modes.lock().unwrap().clone();
    assert_eq!(
        modes,
        vec![Some("background".to_string()), Some("foreground".to_string())]
    );

    cli.shutdown().await.unwrap();
}

// ── Regression Bug 7: per-command timeout & wait-download +15s headroom ──

#[tokio::test]
async fn bug7_per_command_timeout_and_wait_download_headroom_propagate() {
    let tmp = TempDir::new().unwrap();
    let ext_dir = tmp.path().join("ext");
    fs::create_dir_all(ext_dir.join("tmtest")).unwrap();
    fs::write(
        ext_dir.join("tmtest/ops.js"),
        r#"
        import { cli, Strategy } from '@jackwener/opencli/registry';
        cli({
          site: 'tmtest',
          name: 'long',
          access: 'read',
          strategy: Strategy.COOKIE,
          browser: true,
          navigateBefore: false,
          args: [],
          func: async (page) => {
            await page.evaluate('1');
            return { ok: true };
          },
        });
        cli({
          site: 'tmtest',
          name: 'dl',
          access: 'read',
          strategy: Strategy.COOKIE,
          browser: true,
          navigateBefore: false,
          args: [],
          func: async (page) => {
            await page.waitForDownload('', 90000);
            return { ok: true };
          },
        });
        "#,
    )
    .unwrap();

    type TimeoutRecord = (String, Option<u64>, Option<u64>);
    let seen_timeouts: Arc<Mutex<Vec<TimeoutRecord>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_clone = Arc::clone(&seen_timeouts);
    let transport = MockSocialTransport::with_handler(move |req, _| {
        seen_clone.lock().unwrap().push((
            req.action.clone(),
            req.timeout_ms,
            req.payload.get("timeout").and_then(|v| v.as_u64()),
        ));
        Some(BridgeCommandResponse {
            data: json!({ "downloaded": true }),
            page: Some("p1".to_string()),
        })
    });

    let cli = WebCli::builder()
        .state_dir(tmp.path())
        .external_adapters_dir(&ext_dir)
        .command_timeout(Duration::from_secs(60))
        .js_pool_size(1)
        .build_with_transport(transport)
        .unwrap();

    // (a) CallRequest.timeout(120s) must propagate >= 120_000ms (not clamped to 60s)
    let mut long_req = CallRequest::new("tmtest", "long", Value::Null);
    long_req.timeout = Some(Duration::from_secs(120));
    cli.call_with_options(long_req).await.unwrap();

    // (b) wait-download with timeoutMs: 90_000 must get >= 105_000ms (+15s headroom)
    cli.call("tmtest", "dl", Value::Null).await.unwrap();

    let recorded = seen_timeouts.lock().unwrap().clone();
    let exec_entry = recorded
        .iter()
        .find(|(a, _, _)| a == "exec")
        .expect("expected exec command");
    assert!(
        exec_entry.1.unwrap_or(0) >= 120_000 && exec_entry.2.unwrap_or(0) >= 120,
        "expected >= 120s timeout propagated, got: {exec_entry:?}"
    );

    let dl_entry = recorded
        .iter()
        .find(|(a, _, _)| a == "wait-download")
        .expect("expected wait-download command");
    assert!(
        dl_entry.1.unwrap_or(0) >= 105_000,
        "expected wait-download timeout_ms >= 105_000 (90s + 15s headroom), got: {dl_entry:?}"
    );

    cli.shutdown().await.unwrap();
}

// ── Regression Bug 9: Hot reload snapshot consistency within an in-flight call() ──

#[tokio::test]
async fn bug9_hot_reload_during_queued_call_uses_captured_snapshot() {
    let tmp = TempDir::new().unwrap();
    let ext_dir = tmp.path().join("ext");
    fs::create_dir_all(ext_dir.join("snapskew")).unwrap();
    fs::write(
        ext_dir.join("snapskew/blocker.js"),
        r#"
        import { cli, Strategy } from '@jackwener/opencli/registry';
        cli({
          site: 'snapskew',
          name: 'blocker',
          access: 'read',
          strategy: Strategy.COOKIE,
          browser: true,
          navigateBefore: false,
          args: [],
          func: async (page) => {
            await page.evaluate('1');
            await new Promise((r) => setTimeout(r, 250));
            return { blocked: true };
          },
        });
        "#,
    )
    .unwrap();
    fs::write(
        ext_dir.join("snapskew/ver_v1.js"),
        r#"
        import { cli, Strategy } from '@jackwener/opencli/registry';
        cli({
          site: 'snapskew',
          name: 'ver',
          access: 'read',
          strategy: Strategy.COOKIE,
          browser: true,
          navigateBefore: false,
          args: [],
          func: async (page) => {
            await page.evaluate('1');
            return { v: 1 };
          },
        });
        "#,
    )
    .unwrap();
    fs::write(
        ext_dir.join("snapskew/ver_v2.js"),
        r#"
        import { cli, Strategy } from '@jackwener/opencli/registry';
        cli({
          site: 'snapskew',
          name: 'ver',
          access: 'read',
          strategy: Strategy.COOKIE,
          browser: true,
          navigateBefore: false,
          args: [],
          func: async (page) => {
            await page.evaluate('1');
            return { v: 2 };
          },
        });
        "#,
    )
    .unwrap();

    // Snapshot A manifest maps snapskew/ver -> snapskew/ver_v1.js
    let manifest_a = json!([
        {
            "site": "snapskew",
            "name": "blocker",
            "description": "blocker",
            "access": "read",
            "strategy": "cookie",
            "browser": true,
            "args": [],
            "type": "js",
            "modulePath": "snapskew/blocker.js"
        },
        {
            "site": "snapskew",
            "name": "ver",
            "description": "v1",
            "access": "read",
            "strategy": "cookie",
            "browser": true,
            "args": [],
            "type": "js",
            "modulePath": "snapskew/ver_v1.js"
        }
    ]);
    fs::write(
        ext_dir.join("cli-manifest.json"),
        serde_json::to_vec_pretty(&manifest_a).unwrap(),
    )
    .unwrap();

    let transport = MockSocialTransport::new("");
    let cli = WebCli::builder()
        .state_dir(tmp.path())
        .external_adapters_dir(&ext_dir)
        .site_slot(
            "snapskew",
            SiteSlotPolicy {
                pool_size: 1,
                min_interval_ms: 0,
                max_interval_ms: 0,
            },
        )
        .js_pool_size(2)
        .build_with_transport(transport)
        .unwrap();

    // 1. Occupy the sole site slot with `blocker`
    let cli1 = cli.clone();
    let blocker_task =
        tokio::spawn(async move { cli1.call("snapskew", "blocker", Value::Null).await });
    tokio::time::sleep(Duration::from_millis(40)).await;

    // 2. Start `ver` call: captures Snapshot A (ver_v1.js), then blocks waiting for the site slot
    let cli2 = cli.clone();
    let queued_ver_task =
        tokio::spawn(async move { cli2.call("snapskew", "ver", Value::Null).await });
    tokio::time::sleep(Duration::from_millis(40)).await;

    // 3. Hot-reload manifest to Snapshot B (ver -> ver_v2.js) BEFORE `ver` enters prepare_exec_payload!
    let manifest_b = json!([
        {
            "site": "snapskew",
            "name": "blocker",
            "description": "blocker",
            "access": "read",
            "strategy": "cookie",
            "browser": true,
            "args": [],
            "type": "js",
            "modulePath": "snapskew/blocker.js"
        },
        {
            "site": "snapskew",
            "name": "ver",
            "description": "v2",
            "access": "read",
            "strategy": "cookie",
            "browser": true,
            "args": [],
            "type": "js",
            "modulePath": "snapskew/ver_v2.js"
        }
    ]);
    fs::write(
        ext_dir.join("cli-manifest.json"),
        serde_json::to_vec_pretty(&manifest_b).unwrap(),
    )
    .unwrap();
    cli.reload_adapters().await.unwrap();

    blocker_task.await.unwrap().unwrap();
    let queued_res = queued_ver_task.await.unwrap().unwrap();

    // Call that captured Snapshot A before slot wait MUST still execute Snapshot A (ver_v1.js)
    assert_eq!(queued_res.data, json!({ "v": 1 }));

    // Fresh call after reload executes against Snapshot B (ver_v2.js)
    let after_res = cli.call("snapskew", "ver", Value::Null).await.unwrap();
    assert_eq!(after_res.data, json!({ "v": 2 }));

    cli.shutdown().await.unwrap();
}

// ── Regression Bug 2 (UnknownOutcome slot retention via WebCli) ──

#[tokio::test]
async fn bug2_unknown_outcome_retains_slot_until_ttl() {
    let tmp = TempDir::new().unwrap();
    let ext_dir = tmp.path().join("ext");
    fs::create_dir_all(ext_dir.join("unkslot")).unwrap();
    fs::write(
        ext_dir.join("unkslot/hang.js"),
        r#"
        import { cli, Strategy } from '@jackwener/opencli/registry';
        cli({
          site: 'unkslot',
          name: 'hang',
          access: 'read',
          strategy: Strategy.COOKIE,
          browser: true,
          navigateBefore: false,
          args: [],
          func: async (page) => {
            await page.evaluate('1');
            await new Promise((r) => setTimeout(r, 5000));
            return { ok: true };
          },
        });
        "#,
    )
    .unwrap();

    let transport = MockSocialTransport::new("");
    let cli = WebCli::builder()
        .state_dir(tmp.path())
        .external_adapters_dir(&ext_dir)
        .site_slot(
            "unkslot",
            SiteSlotPolicy {
                pool_size: 1,
                min_interval_ms: 0,
                max_interval_ms: 0,
            },
        )
        .js_pool_size(1)
        .build_with_transport(transport)
        .unwrap();

    // 1. Browser call times out -> Timeout { outcome_unknown: true } MUST retain slot until TTL
    let mut req1 = CallRequest::new("unkslot", "hang", Value::Null);
    req1.timeout = Some(Duration::from_millis(120));
    let err1 = cli.call_with_options(req1).await.unwrap_err();
    assert!(
        err1.is_outcome_unknown(),
        "expected outcome_unknown Timeout, got: {err1:?}"
    );

    // 2. Next call MUST NOT immediately steal the slot (must wait / fail busy, not immediately run)
    // Since SLOT_WAIT_DEFAULT_MS is 60s, wrap in a short timeout to assert it stays blocked!
    let next_call = cli.call("unkslot", "hang", Value::Null);
    let blocked = tokio::time::timeout(Duration::from_millis(200), next_call).await;
    assert!(
        blocked.is_err(),
        "slot must remain retained after UnknownOutcome instead of immediately admitting next call"
    );

    cli.shutdown().await.unwrap();
}

// ── Regression: Page.goto uncommitted navigation retry (about:blank / chrome-error://) ──

struct ScriptedNavTransport {
    nav_responses: Arc<Mutex<std::collections::VecDeque<Value>>>,
    nav_count: Arc<std::sync::atomic::AtomicUsize>,
    exec_count: Arc<std::sync::atomic::AtomicUsize>,
}

impl ScriptedNavTransport {
    fn new(nav_responses: Vec<Value>) -> Arc<Self> {
        Arc::new(Self {
            nav_responses: Arc::new(Mutex::new(nav_responses.into())),
            nav_count: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            exec_count: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        })
    }
}

impl BrowserCommandBridge for ScriptedNavTransport {
    fn send_command(
        &self,
        req: BridgeCommandRequest,
    ) -> Pin<Box<dyn Future<Output = Result<BridgeCommandResponse, WebCliError>> + Send>> {
        use std::sync::atomic::Ordering;
        let data = match req.action.as_str() {
            "navigate" => {
                self.nav_count.fetch_add(1, Ordering::SeqCst);
                self.nav_responses
                    .lock()
                    .unwrap()
                    .pop_front()
                    .unwrap_or_else(|| json!({ "url": "about:blank", "timedOut": true }))
            }
            "exec" => {
                let code = req.payload.get("code").and_then(Value::as_str).unwrap_or("");
                if code.contains("__probe_marker__") {
                    self.exec_count.fetch_add(1, Ordering::SeqCst);
                    json!("ok-on-origin")
                } else {
                    json!({ "ok": true })
                }
            }
            _ => json!({ "ok": true }),
        };
        Box::pin(async move {
            Ok(BridgeCommandResponse {
                data,
                page: Some("page-nav-1".to_string()),
            })
        })
    }
}

#[tokio::test]
async fn pre_nav_retries_uncommitted_about_blank_and_fails_cleanly_if_still_blank() {
    use std::sync::atomic::Ordering;
    let tmp = TempDir::new().unwrap();
    let ext_dir = tmp.path().join("ext");
    fs::create_dir_all(ext_dir.join("navretry")).unwrap();
    fs::write(
        ext_dir.join("navretry/check.js"),
        r#"
        import { cli, Strategy } from '@jackwener/opencli/registry';
        cli({
          site: 'navretry',
          name: 'check',
          access: 'read',
          domain: 'x.com',
          strategy: Strategy.COOKIE,
          browser: true,
          args: [],
          func: async (page) => {
            const out = await page.evaluate('() => "__probe_marker__"');
            return { out };
          },
        });
        "#,
    )
    .unwrap();

    // Case 1: first navigate times out still on about:blank -> retries once -> commits https://x.com/home
    let t1 = ScriptedNavTransport::new(vec![
        json!({ "url": "about:blank", "timedOut": true }),
        json!({ "url": "https://x.com/home", "timedOut": false }),
    ]);
    let t1_navs = t1.nav_count.clone();
    let t1_execs = t1.exec_count.clone();
    let cli1 = WebCli::builder()
        .state_dir(tmp.path().join("s1"))
        .external_adapters_dir(&ext_dir)
        .js_pool_size(1)
        .build_with_transport(t1)
        .unwrap();
    let res1 = cli1.call("navretry", "check", Value::Null).await.unwrap();
    assert_eq!(res1.data, json!({ "out": "ok-on-origin" }));
    assert_eq!(t1_navs.load(Ordering::SeqCst), 2, "must retry navigate once after about:blank");
    assert_eq!(t1_execs.load(Ordering::SeqCst), 1);
    cli1.shutdown().await.unwrap();

    // Case 2: timedOut=true but ALREADY committed to https://x.com/home -> must NOT retry
    let t2 = ScriptedNavTransport::new(vec![
        json!({ "url": "https://x.com/home", "timedOut": true }),
    ]);
    let t2_navs = t2.nav_count.clone();
    let cli2 = WebCli::builder()
        .state_dir(tmp.path().join("s2"))
        .external_adapters_dir(&ext_dir)
        .js_pool_size(1)
        .build_with_transport(t2)
        .unwrap();
    let res2 = cli2.call("navretry", "check", Value::Null).await.unwrap();
    assert_eq!(res2.data, json!({ "out": "ok-on-origin" }));
    assert_eq!(t2_navs.load(Ordering::SeqCst), 1, "committed origin must not trigger retry");
    cli2.shutdown().await.unwrap();

    // Case 3: both attempts remain on about:blank -> fails cleanly before adapter func runs
    let t3 = ScriptedNavTransport::new(vec![
        json!({ "url": "about:blank", "timedOut": true }),
        json!({ "url": "about:blank", "timedOut": true }),
    ]);
    let t3_navs = t3.nav_count.clone();
    let t3_execs = t3.exec_count.clone();
    let cli3 = WebCli::builder()
        .state_dir(tmp.path().join("s3"))
        .external_adapters_dir(&ext_dir)
        .js_pool_size(1)
        .build_with_transport(t3)
        .unwrap();
    let err3 = cli3.call("navretry", "check", Value::Null).await.unwrap_err();
    let msg3 = err3.to_string();
    assert!(
        msg3.contains("did not commit") && msg3.contains("about:blank"),
        "expected clear uncommitted navigation error, got: {msg3}"
    );
    assert_eq!(t3_navs.load(Ordering::SeqCst), 2);
    assert_eq!(t3_execs.load(Ordering::SeqCst), 0, "adapter func must never run on about:blank");
    cli3.shutdown().await.unwrap();
}

struct RecordingMuteTransport {
    commands: Arc<std::sync::Mutex<Vec<(String, Value)>>>,
}

impl RecordingMuteTransport {
    fn new() -> Self {
        Self {
            commands: Arc::new(std::sync::Mutex::new(Vec::new())),
        }
    }
}

impl BrowserCommandBridge for RecordingMuteTransport {
    fn send_command(
        &self,
        req: BridgeCommandRequest,
    ) -> Pin<Box<dyn Future<Output = Result<BridgeCommandResponse, WebCliError>> + Send>> {
        self.commands
            .lock()
            .unwrap()
            .push((req.action.clone(), req.payload.clone()));
        let data = match req.action.as_str() {
            "navigate" => json!({
                "url": req.payload.get("url").and_then(Value::as_str).unwrap_or("https://example.com"),
                "timedOut": false
            }),
            "tabs" => json!({
                "url": req.payload.get("url").and_then(Value::as_str).unwrap_or("about:blank")
            }),
            _ => json!("ok"),
        };
        Box::pin(async move {
            Ok(BridgeCommandResponse {
                data,
                page: Some("page-mute-1".to_string()),
            })
        })
    }
}

#[tokio::test]
async fn page_goto_and_new_tab_request_mute_and_inject_mute_script() {
    let tmp = TempDir::new().unwrap();
    let ext_dir = tmp.path().join("ext");
    fs::create_dir_all(ext_dir.join("mutecheck")).unwrap();
    fs::write(
        ext_dir.join("mutecheck/run.js"),
        r#"
        import { cli, Strategy } from '@jackwener/opencli/registry';
        cli({
          site: 'mutecheck',
          name: 'run',
          access: 'read',
          domain: 'example.com',
          strategy: Strategy.COOKIE,
          browser: true,
          navigateBefore: false,
          args: [],
          func: async (page) => {
            await page.goto('https://example.com/video-default');
            await page.goto('https://example.com/video-none', { waitUntil: 'none' });
            await page.newTab('https://example.com/new-tab-video');
            return { ok: true };
          },
        });
        "#,
    )
    .unwrap();

    let transport = Arc::new(RecordingMuteTransport::new());
    let recorded = transport.commands.clone();
    let cli = WebCli::builder()
        .state_dir(tmp.path().join("state"))
        .external_adapters_dir(&ext_dir)
        .js_pool_size(1)
        .build_with_transport(transport)
        .unwrap();

    let res = cli.call("mutecheck", "run", Value::Null).await.unwrap();
    assert_eq!(res.data, json!({ "ok": true }));
    cli.shutdown().await.unwrap();

    let cmds = recorded.lock().unwrap().clone();
    let navs: Vec<&Value> = cmds
        .iter()
        .filter(|(a, _)| a == "navigate")
        .map(|(_, p)| p)
        .collect();
    assert_eq!(navs.len(), 2);
    assert!(
        navs.iter().all(|p| p.get("muted") == Some(&json!(true))),
        "every navigate command must default muted=true: {navs:?}"
    );

    let tab_creates: Vec<&Value> = cmds
        .iter()
        .filter(|(a, p)| a == "tabs" && p.get("op") == Some(&json!("new")))
        .map(|(_, p)| p)
        .collect();
    assert_eq!(tab_creates.len(), 1);
    assert_eq!(tab_creates[0].get("muted"), Some(&json!(true)));

    let exec_codes: Vec<&str> = cmds
        .iter()
        .filter(|(a, _)| a == "exec")
        .filter_map(|(_, p)| p.get("code").and_then(Value::as_str))
        .collect();
    assert_eq!(
        exec_codes.len(),
        3,
        "expected mute exec after goto(default), goto(waitUntil=none), and newTab(url)"
    );
    for code in &exec_codes {
        assert!(
            code.contains("__wcm_proto") && code.contains("HTMLMediaElement"),
            "exec payload must include page mute script"
        );
    }

    // Verify the mute script itself executes cleanly and enforces muted=true / volume=0
    let mute_src = exec_codes[2].to_string();
    fs::create_dir_all(ext_dir.join("muteeval")).unwrap();
    fs::write(
        ext_dir.join("muteeval/check.js"),
        format!(
            r#"
        import {{ cli, Strategy }} from '@jackwener/opencli/registry';
        cli({{
          site: 'muteeval',
          name: 'check',
          access: 'read',
          strategy: Strategy.PUBLIC,
          browser: false,
          args: [],
          func: async () => {{
            class FakeMedia {{
              constructor() {{ this._m = false; this._v = 1; this.tagName = 'VIDEO'; this.played = false; }}
              get muted() {{ return this._m; }}
              set muted(v) {{ this._m = Boolean(v); }}
              get volume() {{ return this._v; }}
              set volume(v) {{ this._v = Number(v); }}
              play() {{ this.played = true; return Promise.resolve(); }}
            }}
            globalThis.HTMLMediaElement = FakeMedia;
            const v1 = new FakeMedia();
            const listeners = {{}};
            globalThis.document = {{
              querySelectorAll: (sel) => (sel === 'video, audio' ? [v1] : []),
              addEventListener: (ev, fn) => {{ listeners[ev] = fn; }},
            }};
            class FakeDest {{}}
            class FakeGain {{ constructor() {{ this.gain = {{ value: 1 }}; }} }}
            let lastTarget = null;
            class FakeNode {{
              connect(dest) {{ lastTarget = dest; return dest; }}
            }}
            globalThis.AudioDestinationNode = FakeDest;
            globalThis.AudioNode = FakeNode;
            const dest = new FakeDest();
            const ctx = {{ createGain: () => new FakeGain() }};
            const osc = new FakeNode();
            osc.context = ctx;
            dest.context = ctx;

            const status = eval({mute_lit});
            // Site attempts to unmute and play
            v1.muted = false;
            v1.volume = 0.9;
            await v1.play();
            osc.connect(dest);
            return {{
              status,
              rawMuted: v1._m,
              rawVolume: v1._v,
              getterMuted: v1.muted,
              getterVolume: v1.volume,
              played: v1.played,
              hasPlayListener: typeof listeners.play === 'function',
              routedThroughZeroGain: lastTarget instanceof FakeGain && lastTarget.gain.value === 0,
            }};
          }},
        }});
        "#,
            mute_lit = serde_json::to_string(&mute_src).unwrap(),
        ),
    )
    .unwrap();

    let cli2 = WebCli::builder()
        .state_dir(tmp.path().join("state2"))
        .external_adapters_dir(&ext_dir)
        .js_pool_size(1)
        .build()
        .unwrap();
    let eval_res = cli2.call("muteeval", "check", Value::Null).await.unwrap();
    assert_eq!(eval_res.data["status"], json!("muted"));
    assert_eq!(eval_res.data["rawMuted"], json!(true));
    assert_eq!(eval_res.data["rawVolume"], json!(0));
    assert_eq!(eval_res.data["getterMuted"], json!(true));
    assert_eq!(eval_res.data["getterVolume"], json!(0));
    assert_eq!(eval_res.data["played"], json!(true));
    assert_eq!(eval_res.data["hasPlayListener"], json!(true));
    assert_eq!(eval_res.data["routedThroughZeroGain"], json!(true));
    cli2.shutdown().await.unwrap();
}

#[tokio::test]
async fn twitter_search_skips_relevance_prompt_and_rejects_tombstone() {
    let tmp = tempfile::tempdir().unwrap();
    let payload_state = Arc::new(Mutex::new(json!({
        "data": {
            "search_by_raw_query": {
                "search_timeline": {
                    "timeline": {
                        "instructions": [
                            {
                                "type": "TimelineAddEntries",
                                "entries": [
                                    {
                                        "entryId": "tweet-2090840747738374568",
                                        "content": {
                                            "entryType": "TimelineTimelineItem",
                                            "__typename": "TimelineTimelineItem",
                                            "itemContent": {
                                                "itemType": "TimelineTweet",
                                                "__typename": "TimelineTweet",
                                                "tweet_results": {
                                                    "result": {
                                                        "__typename": "Tweet",
                                                        "rest_id": "2090840747738374568",
                                                        "core": {
                                                            "user_results": {
                                                                "result": {
                                                                    "core": { "screen_name": "alice_x" },
                                                                    "legacy": { "description": "AI systems" }
                                                                }
                                                            }
                                                        },
                                                        "views": { "count": "420" },
                                                        "legacy": {
                                                            "full_text": "Agent harness + context engineering evals",
                                                            "favorite_count": 18,
                                                            "retweet_count": 4,
                                                            "reply_count": 2,
                                                            "created_at": "Sun Dec 20 10:00:00 +0000 2026"
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    },
                                    {
                                        "entryId": "relevanceprompt-0",
                                        "content": {
                                            "entryType": "TimelineTimelineItem",
                                            "__typename": "TimelineTimelineItem",
                                            "itemContent": {
                                                "itemType": "TimelinePrompt",
                                                "__typename": "TimelinePrompt",
                                                "content": { "__typename": "TimelineRelevancePrompt" }
                                            }
                                        }
                                    },
                                    {
                                        "entryId": "spelling-0",
                                        "content": {
                                            "entryType": "TimelineTimelineItem",
                                            "__typename": "TimelineTimelineItem",
                                            "itemContent": {
                                                "itemType": "TimelineSpelling",
                                                "__typename": "TimelineSpelling"
                                            }
                                        }
                                    },
                                    {
                                        "entryId": "cursor-top-1",
                                        "content": {
                                            "entryType": "TimelineTimelineCursor",
                                            "cursorType": "Top",
                                            "value": "top-cursor"
                                        }
                                    }
                                ]
                            },
                            {
                                "type": "TimelineTerminateTimeline",
                                "direction": "Bottom"
                            }
                        ]
                    }
                }
            }
        }
    })));
    let payload_ref = Arc::clone(&payload_state);

    let mock = MockSocialTransport::with_handler(move |req, _st| {
        if req.action == "exec" {
            let code = req.payload.get("code").and_then(Value::as_str).unwrap_or("");
            if code.contains("/SearchTimeline") {
                return Some(BridgeCommandResponse {
                    data: payload_ref.lock().unwrap().clone(),
                    page: Some("page-1".to_string()),
                });
            }
            if code.contains("placeholder.json") {
                return Some(BridgeCommandResponse {
                    data: Value::Null,
                    page: Some("page-1".to_string()),
                });
            }
        }
        None
    });

    let cli = WebCli::builder()
        .state_dir(tmp.path().join("state"))
        .js_pool_size(1)
        .build_with_transport(mock as Arc<dyn BrowserCommandBridge>)
        .unwrap();

    let mut q = SearchQuery::new(
        "twitter",
        "\"agent harness\" OR \"context engineering\" moat sandbox memory evals",
    );
    q.limit = Some(15);
    let res = cli.search(q.clone()).await.expect("twitter search with TimelinePrompt must succeed");
    assert_eq!(res.items.len(), 1);
    assert_eq!(res.items[0].locator, "https://x.com/i/status/2090840747738374568");
    assert_eq!(res.items[0].author.as_deref(), Some("alice_x"));

    // Tombstoned / malformed tweet entries must still fail as incomplete timeline.
    *payload_state.lock().unwrap() = json!({
        "data": {
            "search_by_raw_query": {
                "search_timeline": {
                    "timeline": {
                        "instructions": [
                            {
                                "type": "TimelineAddEntries",
                                "entries": [
                                    {
                                        "entryId": "tombstone-1",
                                        "content": {
                                            "entryType": "TimelineTimelineItem",
                                            "itemContent": {
                                                "itemType": "TimelineTweetTombstone"
                                            }
                                        }
                                    }
                                ]
                            }
                        ]
                    }
                }
            }
        }
    });
    let err = cli
        .search(q)
        .await
        .expect_err("TimelineTweetTombstone must still fail");
    assert!(
        err.to_string().contains("incomplete or unrecognized timeline"),
        "unexpected error: {err}"
    );

    cli.shutdown().await.unwrap();
}
