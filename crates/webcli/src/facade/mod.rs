pub mod normalizer;
pub mod router;
pub mod types;

pub use normalizer::html_to_markdown;
pub use types::{
    Comment, CommentsQuery, CommentsResult, CommentsTarget, ContentDetail, ContentKind,
    FacadeCaller, Metrics, ReadTarget, SearchItem, SearchItemKind, SearchQuery, SearchResult,
};

use crate::config::CallRequest;
use crate::error::WebCliError;
use crate::facade::normalizer::{
    extract_weibo_numeric_id, normalize_comments, normalize_content_detail, normalize_search_items,
};
use crate::facade::router::{route_comments, route_read, route_search, RoutedComments};
use serde_json::Value;

pub async fn search(
    caller: &dyn FacadeCaller,
    query: SearchQuery,
) -> Result<SearchResult, WebCliError> {
    let catalog = caller.catalog();
    let routed = route_search(&query, &catalog)?;
    let res = caller.call_adapter(routed.request).await?;
    let items = normalize_search_items(&routed.site, routed.default_kind, &res.data);
    Ok(SearchResult {
        site: routed.site,
        keyword: query.keyword,
        items,
        raw: res.data,
        elapsed_ms: res.elapsed_ms,
    })
}

pub async fn read(
    caller: &dyn FacadeCaller,
    target: ReadTarget,
) -> Result<ContentDetail, WebCliError> {
    let catalog = caller.catalog();
    let routed = route_read(&target, &catalog)?;
    let res = caller.call_adapter(routed.request).await?;
    Ok(normalize_content_detail(
        &routed.site,
        routed.fallback_id,
        routed.fallback_url,
        routed.kind,
        &res.data,
    ))
}

pub async fn comments(
    caller: &dyn FacadeCaller,
    query: CommentsQuery,
) -> Result<CommentsResult, WebCliError> {
    let catalog = caller.catalog();
    let routed = route_comments(&query, &catalog)?;
    match routed {
        RoutedComments::Direct {
            site,
            target_id,
            request,
        } => {
            let res = caller.call_adapter(request).await?;
            let items = normalize_comments(&site, &res.data);
            Ok(CommentsResult {
                site,
                target_id,
                comments: items,
                raw: res.data,
                elapsed_ms: res.elapsed_ms,
            })
        }
        RoutedComments::WeiboResolveThenComments {
            mblogid,
            post_request,
            limit,
            profile,
            mut extra,
        } => {
            let post_res = caller.call_adapter(post_request).await?;
            let numeric_id = extract_weibo_numeric_id(&post_res.data).ok_or_else(|| {
                WebCliError::CommandExecution {
                    code: "weibo_id_resolution_failed".to_string(),
                    message: format!(
                        "could not extract numeric idstr for weibo mblogid '{mblogid}' from weibo/post"
                    ),
                    hint: None,
                }
            })?;

            extra.insert("id".to_string(), Value::String(numeric_id.clone()));
            if let Some(limit) = limit {
                extra.insert("limit".to_string(), Value::from(limit));
            }
            let mut comments_req = CallRequest::new("weibo", "comments", Value::Object(extra));
            comments_req.profile = profile;

            let comments_res = caller.call_adapter(comments_req).await?;
            let items = normalize_comments("weibo", &comments_res.data);
            Ok(CommentsResult {
                site: "weibo".to_string(),
                target_id: numeric_id,
                comments: items,
                raw: comments_res.data,
                elapsed_ms: post_res.elapsed_ms.saturating_add(comments_res.elapsed_ms),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::{CatalogSnapshot, EmbeddedBundle};
    use crate::config::{AdapterOrigin, CallResult, WebCliConfig};
    use serde_json::{json, Map};
    use std::collections::VecDeque;
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::{Arc, Mutex};

    struct MockCaller {
        catalog: Arc<CatalogSnapshot>,
        calls: Mutex<Vec<CallRequest>>,
        responses: Mutex<VecDeque<Result<CallResult, WebCliError>>>,
    }

    impl MockCaller {
        fn new(responses: Vec<Result<CallResult, WebCliError>>) -> Self {
            let cfg = WebCliConfig::default();
            let catalog =
                Arc::new(CatalogSnapshot::build(&cfg, EmbeddedBundle::load(), None, vec![]).unwrap());
            Self {
                catalog,
                calls: Mutex::new(Vec::new()),
                responses: Mutex::new(responses.into()),
            }
        }

        fn recorded(&self) -> Vec<CallRequest> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl FacadeCaller for MockCaller {
        fn call_adapter(
            &self,
            req: CallRequest,
        ) -> Pin<Box<dyn Future<Output = Result<CallResult, WebCliError>> + Send + '_>> {
            self.calls.lock().unwrap().push(req);
            let next = self.responses.lock().unwrap().pop_front().unwrap();
            Box::pin(async move { next })
        }

        fn catalog(&self) -> Arc<CatalogSnapshot> {
            Arc::clone(&self.catalog)
        }

        fn auth_status_summary(
            &self,
            _sites: Option<Vec<String>>,
            _quick: bool,
        ) -> Pin<Box<dyn Future<Output = Result<Value, WebCliError>> + Send + '_>> {
            Box::pin(async move { Ok(json!([])) })
        }
    }

    fn ok_result(site: &str, command: &str, data: Value) -> Result<CallResult, WebCliError> {
        Ok(CallResult {
            site: site.to_string(),
            command: command.to_string(),
            data,
            columns: None,
            origin: AdapterOrigin::Embedded,
            warnings: vec![],
            elapsed_ms: 12,
        })
    }

    #[tokio::test]
    async fn xiaohongshu_locator_preserves_signed_xsec_token_across_search_read_comments() {
        let signed_url =
            "https://www.xiaohongshu.com/explore/65f0a1b2c3d4e5f60718293a?xsec_token=AB12CD34==&xsec_source=pc_search";
        let mock = MockCaller::new(vec![
            ok_result(
                "xiaohongshu",
                "search",
                json!([
                    {
                        "rank": 1,
                        "title": "Rust Agent Tips",
                        "author": "alice",
                        "likes": 88,
                        "collects": 21,
                        "comments": 5,
                        "url": signed_url
                    }
                ]),
            ),
            ok_result(
                "xiaohongshu",
                "note",
                json!([
                    { "field": "title", "value": "Rust Agent Tips" },
                    { "field": "author", "value": "alice" },
                    { "field": "content", "value": "Full note body" },
                    { "field": "likes", "value": "88" }
                ]),
            ),
            ok_result(
                "xiaohongshu",
                "comments",
                json!([
                    { "rank": 1, "author": "bob", "text": "Great post!", "likes": 3 }
                ]),
            ),
        ]);

        let sr = search(&mock, SearchQuery::new("xiaohongshu", "rust")).await.unwrap();
        assert_eq!(sr.items.len(), 1);
        assert_eq!(sr.items[0].locator, signed_url);
        assert_eq!(sr.items[0].kind, SearchItemKind::Post);

        let detail = read(
            &mock,
            ReadTarget::Url {
                url: sr.items[0].locator.clone(),
                profile: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(detail.title.as_deref(), Some("Rust Agent Tips"));
        assert_eq!(detail.markdown, "Full note body");

        let cr = comments(
            &mock,
            CommentsQuery {
                target: CommentsTarget::Url {
                    url: sr.items[0].locator.clone(),
                },
                limit: Some(10),
                with_replies: Some(true),
                profile: None,
                extra: Map::new(),
            },
        )
        .await
        .unwrap();
        assert_eq!(cr.comments.len(), 1);
        assert_eq!(cr.comments[0].content, "Great post!");

        let recorded = mock.recorded();
        assert_eq!(recorded.len(), 3);
        assert_eq!(recorded[1].site, "xiaohongshu");
        assert_eq!(recorded[1].command, "note");
        assert_eq!(recorded[1].args["note-id"], json!(signed_url));

        assert_eq!(recorded[2].site, "xiaohongshu");
        assert_eq!(recorded[2].command, "comments");
        assert_eq!(recorded[2].args["note-id"], json!(signed_url));
        assert_eq!(recorded[2].args["with-replies"], json!(true));
    }

    #[tokio::test]
    async fn weibo_comments_auto_resolves_mblogid_via_post_then_calls_comments() {
        let mock = MockCaller::new(vec![
            ok_result(
                "weibo",
                "post",
                json!([
                    { "field": "id", "value": "5012345678901234" },
                    { "field": "mblogid", "value": "P1a2B3c4" },
                    { "field": "author", "value": "tester" }
                ]),
            ),
            ok_result(
                "weibo",
                "comments",
                json!([
                    { "rank": 1, "author": "fan", "text": "Nice!", "likes": 12, "replies": 2 }
                ]),
            ),
        ]);

        let cr = comments(
            &mock,
            CommentsQuery {
                target: CommentsTarget::Url {
                    url: "https://weibo.com/123456/P1a2B3c4".to_string(),
                },
                limit: Some(15),
                with_replies: None,
                profile: None,
                extra: Map::new(),
            },
        )
        .await
        .unwrap();

        assert_eq!(cr.site, "weibo");
        assert_eq!(cr.target_id, "5012345678901234");
        assert_eq!(cr.comments.len(), 1);
        assert_eq!(cr.comments[0].likes, Some(12));

        let recorded = mock.recorded();
        assert_eq!(recorded.len(), 2);
        assert_eq!(recorded[0].site, "weibo");
        assert_eq!(recorded[0].command, "post");
        assert_eq!(recorded[0].args["id"], json!("P1a2B3c4"));
        assert_eq!(recorded[1].site, "weibo");
        assert_eq!(recorded[1].command, "comments");
        assert_eq!(recorded[1].args["id"], json!("5012345678901234"));
        assert_eq!(recorded[1].args["limit"], json!(15));
    }

    #[tokio::test]
    async fn bluesky_douban_douyin_zhihu_weixin_routing_and_unsupported_capabilities() {
        let mock = MockCaller::new(vec![
            // 1. bluesky search -> User kind
            ok_result(
                "bluesky",
                "search",
                json!([{ "rank": 1, "handle": "alice.bsky.social", "name": "Alice" }]),
            ),
            // 2. bluesky read -> at:// conversion
            ok_result(
                "bluesky",
                "thread",
                json!([{ "author": "alice.bsky.social", "text": "Hello bsky", "likes": 4 }]),
            ),
            // 3. zhihu zhuanlan -> download in memory
            ok_result(
                "zhihu",
                "download",
                json!({ "title": "Zhuanlan Post", "markdown": "# Zhuanlan" }),
            ),
            // 4. weixin mp -> download in memory
            ok_result(
                "weixin",
                "download",
                json!({ "title": "Weixin Article", "markdown": "# Weixin" }),
            ),
            // 5. instagram search -> User kind
            ok_result(
                "instagram",
                "search",
                json!([{ "rank": 1, "username": "ig_user", "name": "IG User" }]),
            ),
            // 6. generic web fallback -> web/read with htmd conversion
            ok_result(
                "web",
                "read",
                json!({ "title": "Example", "html": "<h1>Title</h1><p>Hello <b>world</b></p>" }),
            ),
        ]);

        let bsky_search = search(&mock, SearchQuery::new("bluesky", "alice")).await.unwrap();
        assert_eq!(bsky_search.items[0].kind, SearchItemKind::User);

        let bsky_read = read(
            &mock,
            ReadTarget::Url {
                url: "https://bsky.app/profile/alice.bsky.social/post/3kxyz123".to_string(),
                profile: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(bsky_read.markdown, "Hello bsky");

        let zh = read(
            &mock,
            ReadTarget::Url {
                url: "https://zhuanlan.zhihu.com/p/123456".to_string(),
                profile: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(zh.source_kind, ContentKind::Article);

        let wx = read(
            &mock,
            ReadTarget::Url {
                url: "https://mp.weixin.qq.com/s/xyz789".to_string(),
                profile: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(wx.source_kind, ContentKind::Article);

        let ig = search(&mock, SearchQuery::new("instagram", "ig")).await.unwrap();
        assert_eq!(ig.items[0].kind, SearchItemKind::User);

        let web_doc = read(
            &mock,
            ReadTarget::Url {
                url: "https://example.org/blog/post".to_string(),
                profile: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(web_doc.site, "web");
        assert!(web_doc.markdown.contains("Title"));
        assert!(web_doc.markdown.contains("**world**"));

        // Unsupported comments capabilities
        for (site, url) in [
            ("bluesky", "https://bsky.app/profile/alice.bsky.social/post/3kxyz123"),
            ("douban", "https://movie.douban.com/subject/1292052/"),
            ("douyin", "https://www.douyin.com/video/7345678901234567890"),
        ] {
            let err = comments(
                &mock,
                CommentsQuery {
                    target: CommentsTarget::Url {
                        url: url.to_string(),
                    },
                    limit: None,
                    with_replies: None,
                    profile: None,
                    extra: Map::new(),
                },
            )
            .await
            .unwrap_err();
            assert!(
                matches!(err, WebCliError::UnsupportedCapability { site: ref s, .. } if s == site),
                "expected UnsupportedCapability for {site}, got {err:?}"
            );
        }

        let recorded = mock.recorded();
        assert_eq!(
            recorded[1].args["uri"],
            json!("at://alice.bsky.social/app.bsky.feed.post/3kxyz123")
        );
        assert_eq!(recorded[2].command, "download");
        assert!(recorded[2].capture_article_in_memory);
        assert_eq!(recorded[3].command, "download");
        assert!(recorded[3].capture_article_in_memory);
        assert_eq!(recorded[5].site, "web");
        assert_eq!(recorded[5].command, "read");
        assert!(recorded[5].capture_article_in_memory);
    }

    #[tokio::test]
    async fn routes_remaining_sites_with_exact_manifest_argument_keys() {
        let mock = MockCaller::new(vec![
            ok_result("zhihu", "question", json!([{ "id": "1", "author": "a", "content": "ans" }])),
            ok_result("zhihu", "answer-detail", json!({ "id": "222", "content": "ans detail" })),
            ok_result("zhihu", "answer-comments", json!([{ "id": "c1", "author": "u", "content": "hi" }])),
            ok_result("twitter", "thread", json!([{ "id": "99", "author": "t", "text": "tweet" }])),
            ok_result("twitter", "article", json!({ "title": "Art", "content": "body" })),
            ok_result("douyin", "detail", json!({ "aweme_id": "777", "desc": "clip" })),
            ok_result("bilibili", "video", json!([{ "field": "title", "value": "Bili Vid" }])),
            ok_result("youtube", "video", json!([{ "field": "title", "value": "YT Vid" }])),
            ok_result("hackernews", "read", json!([{ "type": "story", "author": "pg", "score": 100, "text": "HN" }])),
            ok_result("douban", "subject", json!({ "id": "1292052", "title": "Shawshank", "rating": 9.7 })),
            ok_result("weibo", "post", json!([{ "field": "id", "value": "501234" }, { "field": "text", "value": "wb" }])),
        ]);

        let _ = read(&mock, ReadTarget::Url { url: "https://www.zhihu.com/question/111".into(), profile: None }).await.unwrap();
        let _ = read(&mock, ReadTarget::Url { url: "https://www.zhihu.com/question/111/answer/222".into(), profile: None }).await.unwrap();
        let _ = comments(&mock, CommentsQuery {
            target: CommentsTarget::Url { url: "https://www.zhihu.com/question/111/answer/222".into() },
            limit: Some(5),
            with_replies: None,
            profile: None,
            extra: Map::new(),
        }).await.unwrap();
        let _ = read(&mock, ReadTarget::Url { url: "https://x.com/alice/status/1234567890".into(), profile: None }).await.unwrap();
        let _ = read(&mock, ReadTarget::Url { url: "https://x.com/i/article/987654321".into(), profile: None }).await.unwrap();
        let _ = read(&mock, ReadTarget::Url { url: "https://www.douyin.com/video/7345678901234567890".into(), profile: None }).await.unwrap();
        let _ = read(&mock, ReadTarget::Url { url: "https://www.bilibili.com/video/BV1xx411c7mD/".into(), profile: None }).await.unwrap();
        let _ = read(&mock, ReadTarget::Url { url: "https://www.youtube.com/watch?v=dQw4w9WgXcQ".into(), profile: None }).await.unwrap();
        let _ = read(&mock, ReadTarget::Url { url: "https://news.ycombinator.com/item?id=12345".into(), profile: None }).await.unwrap();
        let _ = read(&mock, ReadTarget::Url { url: "https://book.douban.com/subject/1292052/".into(), profile: None }).await.unwrap();
        let _ = read(&mock, ReadTarget::Url { url: "https://weibo.com/123456/P1a2B3c4".into(), profile: None }).await.unwrap();

        let rec = mock.recorded();
        assert_eq!((rec[0].site.as_str(), rec[0].command.as_str(), &rec[0].args["id"]), ("zhihu", "question", &json!("111")));
        assert_eq!((rec[1].site.as_str(), rec[1].command.as_str(), &rec[1].args["id"]), ("zhihu", "answer-detail", &json!("222")));
        assert_eq!((rec[2].site.as_str(), rec[2].command.as_str(), &rec[2].args["id"]), ("zhihu", "answer-comments", &json!("222")));
        assert_eq!((rec[3].site.as_str(), rec[3].command.as_str(), &rec[3].args["tweet-id"]), ("twitter", "thread", &json!("https://x.com/alice/status/1234567890")));
        assert_eq!((rec[4].site.as_str(), rec[4].command.as_str(), &rec[4].args["tweet-id"]), ("twitter", "article", &json!("https://x.com/i/article/987654321")));
        assert_eq!((rec[5].site.as_str(), rec[5].command.as_str(), &rec[5].args["target"]), ("douyin", "detail", &json!("https://www.douyin.com/video/7345678901234567890")));
        assert_eq!((rec[6].site.as_str(), rec[6].command.as_str(), &rec[6].args["bvid"]), ("bilibili", "video", &json!("BV1xx411c7mD")));
        assert_eq!((rec[7].site.as_str(), rec[7].command.as_str(), &rec[7].args["url"]), ("youtube", "video", &json!("https://www.youtube.com/watch?v=dQw4w9WgXcQ")));
        assert_eq!((rec[8].site.as_str(), rec[8].command.as_str(), &rec[8].args["id"]), ("hackernews", "read", &json!("12345")));
        assert_eq!((rec[9].site.as_str(), rec[9].command.as_str(), &rec[9].args["id"], &rec[9].args["type"]), ("douban", "subject", &json!("1292052"), &json!("book")));
        assert_eq!((rec[10].site.as_str(), rec[10].command.as_str(), &rec[10].args["id"]), ("weibo", "post", &json!("P1a2B3c4")));
    }

    #[tokio::test]
    async fn preserves_negative_reddit_scores_comment_likes_and_float_douban_ratings() {
        let mock = MockCaller::new(vec![
            ok_result(
                "reddit",
                "search",
                json!([{ "id": "abc123", "title": "Hot take", "score": -5, "url": "https://www.reddit.com/r/rust/comments/abc123/hot_take/" }]),
            ),
            ok_result(
                "douban",
                "search",
                json!([{ "rank": 1, "title": "Shawshank", "rating": "9.7", "url": "https://movie.douban.com/subject/1292052/" }]),
            ),
            ok_result(
                "reddit",
                "read",
                json!([
                    { "type": "post", "author": "op", "score": -5, "text": "OP body" },
                    { "type": "comment", "author": "critic", "score": -2, "text": "Downvoted comment" }
                ]),
            ),
        ]);

        let r_search = search(&mock, SearchQuery::new("reddit", "hot take")).await.unwrap();
        assert_eq!(r_search.items[0].metrics.score, Some(-5.0));

        let d_search = search(&mock, SearchQuery::new("douban", "shawshank")).await.unwrap();
        assert_eq!(d_search.items[0].metrics.score, Some(9.7));

        let r_comments = comments(
            &mock,
            CommentsQuery {
                target: CommentsTarget::Id {
                    site: "reddit".to_string(),
                    id: "abc123".to_string(),
                },
                limit: Some(10),
                with_replies: None,
                profile: None,
                extra: Map::new(),
            },
        )
        .await
        .unwrap();
        assert_eq!(r_comments.comments.len(), 1);
        assert_eq!(r_comments.comments[0].likes, Some(-2));
        assert_eq!(r_comments.comments[0].content, "Downvoted comment");
    }
}
