//! Core foundation tests for Task 5 (`ideadig-core` Slice A).

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::post;
use axum::{Json, Router};
use ideadig_connectors::RawFeedItem;
use ideadig_core::{
    AppPaths, DEFAULT_METHODOLOGY_MD, Database, Direction, FeedFilter, InterestNode,
    InterestsConfig, JevClient, JevInput, JevMode, JevNodeSpec, JobRunRow, LlmClient, NewCorpusDoc,
    NewFeedItem, ProfileConfig, SecretStore, Settings, SourceRow, StanceItem, StorageDirsConfig,
    UpsertOutcome, WikiStore, WorldviewItem, WritingSample, WritingStyle, canonicalize_url,
    dedupe_and_cluster, load_interests, load_methodology, load_profile, load_settings,
    passes_jev_gate, save_interests, save_methodology, save_profile, save_settings,
};
use serde_json::{Value, json};
use tokio::net::TcpListener;

#[test]
fn canonicalize_url_strips_tracking_params_and_clusters_similar_stories() {
    let url_a = canonicalize_url(
        "https://example.com/posts/local-agent/?utm_source=twitter&utm_medium=social&id=42&fbclid=abc#comments",
    );
    let url_b = canonicalize_url("https://example.com/posts/local-agent?id=42&ref=hn&spm=1.2/");
    assert_eq!(url_a, "https://example.com/posts/local-agent?id=42");
    assert_eq!(
        canonicalize_url("https://example.com/posts/local-agent/?gclid=xyz#top"),
        "https://example.com/posts/local-agent"
    );
    assert_eq!(
        canonicalize_url("https://example.com/"),
        "https://example.com"
    );
    assert_eq!(url_a, url_b);
    let url_c = canonicalize_url("https://example.com/posts/local-agent/?ref=hn&id=42&spm=1.2");
    assert_eq!(url_a, url_c);
    let url_d = canonicalize_url("https://example.com/posts/local-agent?id=43");
    assert_ne!(url_a, url_d);

    let items = vec![
        RawFeedItem {
            external_id: "hn-1".to_owned(),
            url: "https://blog.example.org/rust-local-agent-runtime?utm_source=hn".to_owned(),
            title: "Rust Local-First AI Agent Runtime Launches With Embedded Skills".to_owned(),
            author: Some("alice".to_owned()),
            platform: "hn".to_owned(),
            published_at: Some("2026-12-19T08:00:00Z".to_owned()),
            content: "A new Rust local-first AI agent runtime launches with embedded skills and SQLite WAL storage for desktop knowledge work.".to_owned(),
            is_bookmark: false,
            needs_full_text: false,
        },
        RawFeedItem {
            external_id: "tw-1".to_owned(),
            url: "https://news.another.io/rust-local-first-agent-skills".to_owned(),
            title: "Rust Local-First AI Agent Runtime Launches With Embedded Skills".to_owned(),
            author: Some("bob".to_owned()),
            platform: "twitter".to_owned(),
            published_at: Some("2026-12-19T08:30:00Z".to_owned()),
            content: "Coverage of the Rust local-first AI agent runtime launching with embedded skills and SQLite WAL storage for desktop workflows.".to_owned(),
            is_bookmark: true,
            needs_full_text: false,
        },
        RawFeedItem {
            external_id: "arxiv-1".to_owned(),
            url: "https://arxiv.org/abs/2612.99999".to_owned(),
            title: "Quantum Error Correction Beyond Surface Codes Using LDPC Lattices".to_owned(),
            author: Some("carol".to_owned()),
            platform: "arxiv".to_owned(),
            published_at: Some("2026-12-19T06:00:00Z".to_owned()),
            content: "We study fault-tolerant quantum error correction thresholds on hypergraph product LDPC codes.".to_owned(),
            is_bookmark: false,
            needs_full_text: false,
        },
    ];

    let clusters = dedupe_and_cluster(&items);
    assert_eq!(
        clusters.len(),
        2,
        "expected the two near-duplicate agent stories to merge into 1 cluster and keep quantum paper separate; got {clusters:#?}"
    );
    let merged = clusters
        .iter()
        .find(|c| c.members.len() == 2)
        .expect("expected a merged cluster with 2 members");
    assert!(merged.sources.contains(&"hn".to_owned()));
    assert!(merged.sources.contains(&"twitter".to_owned()));
}

#[test]
fn sqlite_upsert_preserves_read_state_when_bookmark_merges() {
    let db = Database::open_in_memory().expect("open in-memory db");
    let canonical = canonicalize_url("https://example.com/deep-dive?utm_source=rss");

    let rss_item = NewFeedItem {
        external_id: "rss-101".to_owned(),
        canonical_url: canonical.clone(),
        title: "Deep Dive into Local Knowledge Engines".to_owned(),
        author: Some("Jane".to_owned()),
        platform: "rss".to_owned(),
        raw_text: "Initial RSS body".to_owned(),
        is_bookmark: false,
        ..Default::default()
    };

    let outcome1 = db.upsert_feed_item(&rss_item).expect("insert rss item");
    let inserted_id = match outcome1 {
        UpsertOutcome::Inserted(id) => id,
        other => panic!("expected Inserted, got {other:?}"),
    };

    db.update_feed_item_read_state(&inserted_id, "read")
        .expect("mark item as read");

    let bookmark_item = NewFeedItem {
        external_id: "tw-bm-999".to_owned(),
        canonical_url: canonical,
        title: "Deep Dive into Local Knowledge Engines".to_owned(),
        author: Some("Jane".to_owned()),
        platform: "twitter".to_owned(),
        raw_text: "Initial RSS body with expanded bookmark context".to_owned(),
        full_text_fetched: true,
        is_bookmark: true,
        ..Default::default()
    };

    let outcome2 = db
        .upsert_feed_item(&bookmark_item)
        .expect("merge bookmark into existing item");
    assert_eq!(outcome2, UpsertOutcome::BookmarkMerged(inserted_id.clone()));

    let row = db
        .get_feed_item(&inserted_id)
        .expect("fetch row")
        .expect("row exists");
    assert!(row.is_bookmark, "is_bookmark should flip to true");
    assert_eq!(
        row.read_state, "read",
        "existing read_state must be preserved on bookmark merge"
    );

    let all_rows = db
        .query_feed(&ideadig_core::FeedFilter::default())
        .expect("list all rows");
    assert_eq!(all_rows.len(), 1, "must remain a single deduplicated row");
}

#[test]
fn sqlite_corpus_fts5_searches_chinese_and_marks_missing() {
    let db = Database::open_in_memory().expect("open in-memory db");

    let doc1_path = PathBuf::from("/tmp/personal/think/agent-architecture.md");
    let doc2_path = PathBuf::from("/tmp/personal/think/ppt-guidelines.md");

    let doc1_id = db
        .upsert_corpus_doc(&NewCorpusDoc {
            id: None,
            path: doc1_path.to_string_lossy().into_owned(),
            sha256: "aaa111".to_owned(),
            format: "markdown".to_owned(),
            origin: "watched_dir".to_owned(),
            title: "本地优先 Agent 架构思考".to_owned(),
            extracted_text:
                "采用第一性原理拆解本地优先认知引擎，必须严格隔离客观事实与个人立场。".to_owned(),
            word_count: 35,
            ingested_at: None,
            status: None,
        })
        .expect("upsert doc1");

    let _doc2_id = db
        .upsert_corpus_doc(&NewCorpusDoc {
            id: None,
            path: doc2_path.to_string_lossy().into_owned(),
            sha256: "bbb222".to_owned(),
            format: "markdown".to_owned(),
            origin: "watched_dir".to_owned(),
            title: "PPT 写作风格指导方针".to_owned(),
            extracted_text: "一页一核心结论，标题即观点，避免大段文字堆砌。".to_owned(),
            word_count: 25,
            ingested_at: None,
            status: None,
        })
        .expect("upsert doc2");

    // Chinese substring search (tests FTS5 + CJK LIKE fallback seamlessly)
    let hits = db
        .search_corpus("第一性原理", 5)
        .expect("search Chinese term");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].doc_id, doc1_id);
    assert_eq!(hits[0].status, "active");

    let updated = db
        .mark_corpus_missing(std::slice::from_ref(&doc1_path))
        .expect("mark doc1 missing");
    assert_eq!(updated, 1);

    let reloaded = db
        .get_corpus_doc(&doc1_id)
        .expect("get doc1")
        .expect("doc1 exists");
    assert_eq!(reloaded.status, "source_missing");
}

#[tokio::test]
async fn jev_client_serializes_verified_decisions_schema_and_normalizes_score() {
    let captured: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
    let captured_clone = Arc::clone(&captured);

    let app = Router::new()
        .route(
            "/decisions",
            post(
                |State(store): State<Arc<Mutex<Option<Value>>>>, Json(body): Json<Value>| async move {
                    *store.lock().unwrap() = Some(body);
                    Json(json!({
                        "answers": {
                            "is_relevant": { "noul": 0.8 },
                            "matched_node": { "choice": "n1" },
                            "info_gain": { "score": 3.0 },
                            "novel_topic_signal": { "noul": 0.2 }
                        }
                    }))
                },
            ),
        )
        .with_state(captured_clone);

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local addr");
    tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve");
    });

    let client = JevClient::new(
        JevMode::OpenRouterDecisions {
            base_url: format!("http://{addr}"),
            model: "cloudflare/clef-flash".to_owned(),
        },
        Some("test-token".to_owned()),
    )
    .expect("create jev client");

    let input = JevInput {
        item_id: "item-1".to_owned(),
        platform: "hn".to_owned(),
        author: Some("author1".to_owned()),
        title: "Embedded Rust Knowledge Engine".to_owned(),
        content: "Detailed benchmark comparing Tantivy BM25 and SQLite FTS5.".to_owned(),
        user_criteria: vec!["Prefer primary engineering benchmarks".to_owned()],
        nodes: vec![JevNodeSpec {
            id: "n1".to_owned(),
            name: "Local Knowledge Engines".to_owned(),
            description: "Local-first wikis, Rust search engines, SQLite WAL".to_owned(),
        }],
    };

    let eval = client.evaluate(&input, None).await.expect("jev evaluate");
    assert!((eval.is_relevant - 0.8).abs() < 1e-9);
    assert_eq!(eval.matched_node, "n1");
    assert!(
        (eval.info_gain - 0.75).abs() < 1e-9,
        "expected 3.0 / 4.0 == 0.75, got {}",
        eval.info_gain
    );
    assert!((eval.novel_topic_signal - 0.2).abs() < 1e-9);
    assert!(!eval.degraded);
    assert!(passes_jev_gate(&eval, false));

    let req_body = captured
        .lock()
        .unwrap()
        .clone()
        .expect("captured /decisions request");
    assert_eq!(req_body["model"], "cloudflare/clef-flash");
    assert!(req_body["state"].is_object());
    assert!(req_body["questions"].is_object());
    assert!(
        req_body["questions"]["is_relevant"]["instructions"]
            .as_str()
            .is_some()
    );
    assert_eq!(req_body["questions"]["is_relevant"]["type"], "noul");
    assert_eq!(req_body["questions"]["matched_node"]["type"], "choice");
    assert!(req_body["questions"]["matched_node"]["criteria"]["none"].is_string());
    assert_eq!(req_body["questions"]["info_gain"]["type"], "score");
    assert_eq!(
        req_body["questions"]["info_gain"]["criteria"]
            .as_array()
            .map(Vec::len),
        Some(5)
    );
    assert_eq!(req_body["questions"]["novel_topic_signal"]["type"], "noul");
}

#[tokio::test]
async fn jev_client_falls_back_to_llm_on_403_and_429() {
    for status_code in [StatusCode::FORBIDDEN, StatusCode::TOO_MANY_REQUESTS] {
        let app = Router::new()
            .route(
                "/decisions",
                post(move || async move { (status_code, "blocked or rate limited") }),
            )
            .route(
                "/chat/completions",
                post(|| async {
                    Json(json!({
                        "choices": [{
                            "message": {
                                "content": "```json\n{\"evaluations\":[{\"item_id\":\"it-42\",\"is_relevant\":0.83,\"matched_node\":\"n1\",\"info_gain\":0.72,\"novel_topic_signal\":0.15}]}\n```"
                            }
                        }]
                    }))
                }),
            );

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("local addr");
        tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve");
        });

        let base = format!("http://{addr}");
        let jev = JevClient::new(
            JevMode::OpenRouterDecisions {
                base_url: base.clone(),
                model: "cloudflare/clef-flash".to_owned(),
            },
            Some("test-token".to_owned()),
        )
        .expect("create jev");
        let llm = LlmClient::new(base, "test-token", "qwen/qwen4-35b-a3b").expect("create llm");

        let input = JevInput {
            item_id: "it-42".to_owned(),
            platform: "rss".to_owned(),
            author: None,
            title: "Fallback Test Article".to_owned(),
            content: "Substantial primary engineering evidence.".to_owned(),
            user_criteria: vec!["High signal only".to_owned()],
            nodes: vec![JevNodeSpec {
                id: "n1".to_owned(),
                name: "Agent Systems".to_owned(),
                description: "Local agent engineering".to_owned(),
            }],
        };

        let eval = jev
            .evaluate(&input, Some(&llm))
            .await
            .expect("fallback should succeed");
        assert!(eval.degraded, "must mark degraded == true on {status_code}");
        assert_eq!(eval.matched_node, "n1");
        assert!((eval.is_relevant - 0.83).abs() < 1e-9);
        assert!((eval.info_gain - 0.72).abs() < 1e-9);
        assert!((eval.novel_topic_signal - 0.15).abs() < 1e-9);
    }
}

#[test]
fn strip_think_tags_handles_matched_orphan_and_unclosed_blocks() {
    assert_eq!(
        ideadig_core::strip_think_tags("<think>reasoning</think>你好！"),
        "你好！"
    );
    assert_eq!(
        ideadig_core::strip_think_tags(
            "The user said \"hi\" again. Just give a brief greeting response.</think>你好！"
        ),
        "你好！"
    );
    assert_eq!(
        ideadig_core::strip_think_tags("<think>a</think>mid<think>b</think>end"),
        "midend"
    );
    assert_eq!(
        ideadig_core::strip_think_tags("normal answer without think tags"),
        "normal answer without think tags"
    );
    assert_eq!(
        ideadig_core::strip_think_tags("before<think>unclosed reasoning"),
        "before"
    );
}

#[test]
fn extract_json_payload_skips_prose_brackets_and_prefers_final_object() {
    let raw = r#"The documents are interviews. The rule says: distinguish [MY_STANCE] from [EXT_VIEW].
Draft keywords: ["终局思维", "中间节点"] and broken { brace.
{"topics": [{"domain": "AI", "subtopic": "Agents"}], "stances": []}"#;
    let payload = ideadig_core::extract_json_payload(raw).expect("should extract trailing JSON object");
    let v: serde_json::Value = serde_json::from_str(&payload).expect("valid json");
    assert_eq!(v["topics"][0]["domain"], "AI");

    let fenced = "Thinking with [MY_STANCE] and []\n```json\n{\"step\": 1}\n```\nFinal:\n```json\n{\"step\": 2}\n```";
    let payload2 = ideadig_core::extract_json_payload(fenced).expect("should pick last fenced block");
    let v2: serde_json::Value = serde_json::from_str(&payload2).expect("valid json");
    assert_eq!(v2["step"], 2);
}

#[tokio::test]
async fn chat_json_retries_once_after_truncated_reasoning_and_ignores_draft_arrays() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Debug, serde::Deserialize)]
    struct SampleOut {
        topics: Vec<String>,
    }

    let calls = Arc::new(AtomicUsize::new(0));
    let calls_srv = Arc::clone(&calls);
    let app = Router::new().route(
        "/chat/completions",
        post(move || {
            let calls_srv = Arc::clone(&calls_srv);
            async move {
                let n = calls_srv.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    // Simulated truncated reasoning containing a stray JSON array before truncation
                    Json(json!({
                        "choices": [{
                            "finish_reason": "length",
                            "message": {
                                "content": "The rule says distinguish [MY_STANCE] from [EXT_VIEW]. Draft: [\"终局思维\"]"
                            }
                        }]
                    }))
                } else {
                    // Second attempt returns reasoning + final JSON object without </think>
                    Json(json!({
                        "choices": [{
                            "finish_reason": "stop",
                            "message": {
                                "content": "Brief check [MY_STANCE], draft [\"a\"]. {\"topics\": [\"AI\"]}"
                            }
                        }]
                    }))
                }
            }
        }),
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = ideadig_core::LlmClient::new(format!("http://{addr}"), "test-key", "test-model")
        .expect("client");
    let out: SampleOut = client
        .chat_json("system", "user")
        .await
        .expect("retry should recover structured object");
    assert_eq!(out.topics, vec!["AI".to_owned()]);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[test]
fn build_jev_request_omits_matched_node_when_no_interest_nodes() {
    let mode = JevMode::OpenRouterDecisions {
        base_url: "https://openrouter.ai/api/v1".to_owned(),
        model: "cloudflare/clef-flash".to_owned(),
    };
    let empty_input = JevInput {
        item_id: "c1".to_owned(),
        platform: "rss".to_owned(),
        author: None,
        title: "Test".to_owned(),
        content: "Body".to_owned(),
        user_criteria: vec![],
        nodes: vec![],
    };
    let (_, body_empty) = ideadig_core::build_jev_request(&mode, &empty_input);
    let q_empty = body_empty["questions"].as_object().expect("questions object");
    assert!(
        !q_empty.contains_key("matched_node"),
        "matched_node must be omitted when criteria would only contain 'none'"
    );
    assert!(q_empty.contains_key("is_relevant"));
    assert!(q_empty.contains_key("info_gain"));
    assert!(q_empty.contains_key("novel_topic_signal"));

    let with_node = JevInput {
        nodes: vec![JevNodeSpec {
            id: "node_ai".to_owned(),
            name: "AI".to_owned(),
            description: "AI systems".to_owned(),
        }],
        ..empty_input
    };
    let (_, body_with_node) = ideadig_core::build_jev_request(&mode, &with_node);
    let criteria = body_with_node["questions"]["matched_node"]["criteria"]
        .as_object()
        .expect("matched_node criteria object");
    assert!(criteria.len() >= 2);
    assert!(criteria.contains_key("node_ai"));
    assert!(criteria.contains_key("none"));
}

#[test]
fn config_and_methodology_roundtrip_excludes_secrets() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::new(dir.path());
    paths.ensure_dirs().expect("ensure dirs");

    let secret_store = SecretStore::in_memory();
    let dummy_secret = "sk-or-v1-super-secret-never-persist";
    let dummy_jev_secret = "sk-jev-independent-secret";
    let dummy_typesafe_secret = "ts-direct-independent-secret";
    secret_store
        .set_openrouter_token(dummy_secret)
        .expect("store token in memory");
    secret_store
        .set_jev_api_key(dummy_jev_secret)
        .expect("store jev key in memory");
    secret_store
        .set_typesafe_api_key(dummy_typesafe_secret)
        .expect("store typesafe key in memory");
    assert_eq!(
        secret_store.get_openrouter_token().as_deref(),
        Some(dummy_secret)
    );
    assert_eq!(
        secret_store.get_jev_api_key().as_deref(),
        Some(dummy_jev_secret)
    );
    assert_eq!(
        secret_store.get_typesafe_api_key().as_deref(),
        Some(dummy_typesafe_secret)
    );

    let settings = Settings {
        max_bookmarks_per_platform: 999, // must be clamped to <= 500
        corpus_dirs: vec![PathBuf::from("/tmp/corpus")],
        ..Settings::default()
    };
    save_settings(&paths, &settings).expect("save settings");

    let raw_toml = std::fs::read_to_string(paths.settings_path()).expect("read settings.toml");
    assert!(
        !raw_toml.contains(dummy_secret),
        "settings.toml must never contain API keys"
    );
    assert!(
        !raw_toml.contains("api_key") && !raw_toml.contains("token"),
        "settings.toml must not serialize secret fields"
    );

    let loaded_settings = load_settings(&paths).expect("load settings");
    assert_eq!(
        loaded_settings.max_bookmarks_per_platform, 500,
        "bookmark limit must clamp to <= 500"
    );
    assert_eq!(loaded_settings.llm_model, "qwen/qwen4-35b-a3b");

    let profile = ProfileConfig {
        worldview: vec![WorldviewItem {
            id: "wv_1".to_owned(),
            statement: "Local-first software compounds personal agency".to_owned(),
            source_doc_ids: vec!["doc_1".to_owned()],
        }],
        stances: vec![StanceItem {
            id: "st_1".to_owned(),
            position: "AI-only writes prevent sync conflicts".to_owned(),
            confidence: 0.9,
            source_doc_ids: vec!["doc_1".to_owned()],
        }],
        criteria: vec![],
        writing_style: WritingStyle {
            summary: "Concise and analytical".to_owned(),
            tone: "Direct".to_owned(),
            structure_rules: vec!["Lead with conclusion".to_owned()],
            ppt_rules: vec!["One claim per slide".to_owned()],
            samples: vec![WritingSample {
                doc_id: "doc_1".to_owned(),
                excerpt: "Verbatim sample paragraph.".to_owned(),
            }],
        },
    };
    save_profile(&paths, &profile).expect("save profile");
    assert_eq!(load_profile(&paths).expect("load profile"), profile);

    let interests = InterestsConfig {
        directions: vec![Direction {
            id: "dir_ai".to_owned(),
            name: "AI Engineering".to_owned(),
            description: "Local agents and tools".to_owned(),
            weight: 0.9,
            nodes: vec![InterestNode {
                id: "node_agent".to_owned(),
                name: "Local Agents".to_owned(),
                description: "Embedded local agents".to_owned(),
                weight: 0.85,
                source: "seed".to_owned(),
            }],
        }],
        pending_candidates: vec![],
    };
    save_interests(&paths, &interests).expect("save interests");
    assert_eq!(load_interests(&paths).expect("load interests"), interests);

    save_methodology(&paths, DEFAULT_METHODOLOGY_MD).expect("save methodology");
    let loaded_md = load_methodology(&paths).expect("load methodology");
    for method in [
        "第一性原理",
        "因果推理",
        "贝叶斯更新",
        "证伪主义",
        "系统思维",
        "二阶思维",
        "类比推理",
        "组合式创新",
    ] {
        assert!(
            loaded_md.contains(method),
            "DEFAULT_METHODOLOGY_MD missing method: {method}"
        );
    }
}

#[test]
fn sql_matched_nodes_filter_delete_rss_and_incomplete_job() {
    let db = Database::open_in_memory().expect("open in-memory db");

    for (idx, (node, rank)) in [("node_a", 0.9), ("node_b", 0.95), ("node_c", 0.8)]
        .into_iter()
        .enumerate()
    {
        db.upsert_feed_item(&NewFeedItem {
            external_id: format!("ext-{idx}"),
            canonical_url: format!("https://example.com/item/{idx}"),
            title: format!("Item {idx}"),
            platform: "rss".to_owned(),
            raw_text: "body".to_owned(),
            jev_matched_node: Some(node.to_owned()),
            rank_score: rank,
            ..Default::default()
        })
        .expect("insert item");
    }

    // Filter in SQL BEFORE LIMIT/OFFSET: node_b has highest rank (0.95) but must be excluded.
    let filtered = db
        .query_feed(&FeedFilter {
            matched_nodes: Some(vec!["node_a".to_owned(), "node_c".to_owned()]),
            limit: Some(2),
            ..Default::default()
        })
        .expect("query matched_nodes");
    assert_eq!(filtered.len(), 2);
    assert_eq!(filtered[0].jev_matched_node.as_deref(), Some("node_a"));
    assert_eq!(filtered[1].jev_matched_node.as_deref(), Some("node_c"));

    let empty = db
        .query_feed(&FeedFilter {
            matched_nodes: Some(Vec::new()),
            ..Default::default()
        })
        .expect("query empty matched_nodes");
    assert!(empty.is_empty());

    // delete_rss_sources_except must only remove unkept RSS rows and preserve non-RSS sources.
    for (id, kind, platform) in [
        ("rss_keep", "rss", "rss"),
        ("rss_drop", "rss", "rss"),
        ("social_1", "social", "twitter"),
    ] {
        db.upsert_source(&SourceRow {
            id: id.to_owned(),
            kind: kind.to_owned(),
            platform: platform.to_owned(),
            config_json: "{}".to_owned(),
            cursor: None,
            etag: None,
            last_modified: None,
            enabled: true,
            last_sync_at: None,
            last_error: None,
        })
        .expect("upsert source");
    }
    let keep: HashSet<String> = ["rss_keep".to_owned()].into_iter().collect();
    let deleted = db
        .delete_rss_sources_except(&keep)
        .expect("delete_rss_sources_except");
    assert_eq!(deleted, 1);
    let remaining_rss = db.list_sources(Some("rss")).expect("list rss");
    assert_eq!(remaining_rss.len(), 1);
    assert_eq!(remaining_rss[0].id, "rss_keep");
    assert_eq!(db.list_sources(Some("social")).expect("list social").len(), 1);

    // find_latest_incomplete_job ignores completed runs and returns newest incomplete run.
    for (id, started_at, status) in [
        ("cs_old_failed", "2026-12-19T01:00:00Z", "failed"),
        ("cs_mid_interrupted", "2026-12-19T02:00:00Z", "interrupted"),
        ("cs_new_completed", "2026-12-19T03:00:00Z", "completed"),
    ] {
        db.upsert_job_run(&JobRunRow {
            id: id.to_owned(),
            job_kind: "cold_start".to_owned(),
            checkpoint_json: None,
            started_at: started_at.to_owned(),
            finished_at: None,
            status: status.to_owned(),
            stats_json: None,
            error_summary: None,
        })
        .expect("upsert job");
    }
    assert_eq!(
        db.find_latest_incomplete_job("cold_start")
            .expect("find incomplete")
            .as_deref(),
        Some("cs_mid_interrupted")
    );
    assert_eq!(
        db.find_latest_incomplete_job("daily_sync")
            .expect("find missing kind"),
        None
    );
}

#[test]
fn bookmark_alias_seen_external_ids_survives_rss_merge() {
    let db = Database::open_in_memory().expect("open in-memory db");
    let raw_items = vec![
        RawFeedItem {
            external_id: "rss-entry-1".to_owned(),
            url: "https://example.org/deep-dive?utm_source=rss".to_owned(),
            title: "Local Knowledge Engine".to_owned(),
            author: Some("Alice".to_owned()),
            platform: "rss".to_owned(),
            published_at: None,
            content: "RSS snippet".to_owned(),
            is_bookmark: false,
            needs_full_text: false,
        },
        RawFeedItem {
            external_id: "tw-bm-77".to_owned(),
            url: "https://example.org/deep-dive?ref=twitter".to_owned(),
            title: "Local Knowledge Engine".to_owned(),
            author: Some("Alice".to_owned()),
            platform: "twitter".to_owned(),
            published_at: None,
            content: "Longer bookmark snippet".to_owned(),
            is_bookmark: true,
            needs_full_text: false,
        },
    ];

    let clusters = dedupe_and_cluster(&raw_items);
    assert_eq!(clusters.len(), 1);
    assert!(
        clusters[0]
            .members
            .iter()
            .any(|m| m.platform == "twitter" && m.external_id == "tw-bm-77" && m.is_bookmark),
        "URL dedupe must retain bookmark alias in cluster members"
    );

    let canonical = canonicalize_url("https://example.org/deep-dive");
    let inserted = db
        .upsert_feed_item(&NewFeedItem {
            external_id: "rss-entry-1".to_owned(),
            canonical_url: canonical.clone(),
            title: "Local Knowledge Engine".to_owned(),
            platform: "rss".to_owned(),
            raw_text: "RSS snippet".to_owned(),
            is_bookmark: false,
            ..Default::default()
        })
        .expect("insert rss");
    assert!(matches!(inserted, UpsertOutcome::Inserted(_)));

    let merged = db
        .upsert_feed_item(&NewFeedItem {
            external_id: "tw-bm-77".to_owned(),
            canonical_url: canonical,
            title: "Local Knowledge Engine".to_owned(),
            platform: "twitter".to_owned(),
            raw_text: "Longer bookmark snippet".to_owned(),
            is_bookmark: true,
            ..Default::default()
        })
        .expect("merge bookmark");
    assert!(matches!(merged, UpsertOutcome::BookmarkMerged(_)));

    let seen_twitter = db
        .get_seen_external_ids("twitter", true)
        .expect("seen twitter bookmarks");
    assert!(
        seen_twitter.contains("tw-bm-77"),
        "bookmark merged onto RSS row must still appear in seen twitter bookmark IDs"
    );
}

#[test]
fn encrypted_file_secret_store_roundtrip_and_tamper_resistance() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::new(dir.path());
    let secrets_path = paths.secrets_path();

    let store = SecretStore::encrypted_file(&secrets_path);
    let llm_key = "sk-llm-local-encrypted-secret-123";
    let jev_key = "sk-jev-local-encrypted-secret-456";
    let ts_key = "ts-direct-local-encrypted-secret-789";

    store.set_openrouter_token(llm_key).expect("set llm key");
    store.set_jev_api_key(jev_key).expect("set jev key");
    store.set_typesafe_api_key(ts_key).expect("set ts key");
    assert!(secrets_path.exists(), "secrets.enc must be created");

    let raw = std::fs::read(&secrets_path).expect("read encrypted secrets");
    assert!(raw.starts_with(b"IDGSEC01"), "must carry versioned magic header");
    let raw_lossy = String::from_utf8_lossy(&raw);
    assert!(!raw_lossy.contains(llm_key), "ciphertext must not leak llm key");
    assert!(!raw_lossy.contains(jev_key), "ciphertext must not leak jev key");
    assert!(!raw_lossy.contains(ts_key), "ciphertext must not leak typesafe key");
    assert!(
        !raw_lossy.contains("openrouter_token"),
        "ciphertext must encrypt JSON field names"
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&secrets_path)
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "secrets.enc must be owner-only (0600)");
    }

    // Fresh SecretStore simulates app restart and decrypts from disk.
    let reopened = SecretStore::encrypted_file(&secrets_path);
    assert_eq!(reopened.get_openrouter_token().as_deref(), Some(llm_key));
    assert_eq!(reopened.get_jev_api_key().as_deref(), Some(jev_key));
    assert_eq!(reopened.get_typesafe_api_key().as_deref(), Some(ts_key));

    // Deleting a single secret preserves sibling keys across restarts.
    reopened
        .delete_typesafe_api_key()
        .expect("delete typesafe key");
    let after_delete = SecretStore::load_encrypted_file(&secrets_path).expect("decrypt map");
    assert_eq!(after_delete.get("openrouter_token").map(String::as_str), Some(llm_key));
    assert_eq!(after_delete.get("jev_api_key").map(String::as_str), Some(jev_key));
    assert!(!after_delete.contains_key("typesafe_api_key"));

    // Flipping a byte in ciphertext must fail AEAD authentication.
    let mut tampered = std::fs::read(&secrets_path).expect("read for tamper");
    let last = tampered.len() - 1;
    tampered[last] ^= 0xFF;
    std::fs::write(&secrets_path, &tampered).expect("write tampered");
    assert!(
        SecretStore::load_encrypted_file(&secrets_path).is_err(),
        "tampered ciphertext must be rejected"
    );

    // Corrupted/unreadable secrets.enc must never be overwritten by get/set/delete.
    let recovered = SecretStore::encrypted_file(&secrets_path);
    let _ = recovered.get_openrouter_token();
    assert!(
        recovered.set_openrouter_token("sk-fresh-key").is_err(),
        "set_secret must refuse to overwrite corrupted secrets.enc"
    );
    assert!(
        recovered.delete_openrouter_token().is_err(),
        "delete_secret must refuse to overwrite corrupted secrets.enc"
    );
    assert_eq!(
        std::fs::read(&secrets_path).expect("read tampered after rejected write"),
        tampered,
        "corrupted secrets.enc bytes must remain untouched"
    );
}

#[tokio::test]
async fn llm_client_retries_transient_502_and_formats_http_root_cause() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use axum::{Json, Router, http::StatusCode, routing::post};

    let hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = Arc::clone(&hits);

    let app = Router::new().route(
        "/chat/completions",
        post(move || {
            let hits = Arc::clone(&hits_clone);
            async move {
                let n = hits.fetch_add(1, Ordering::SeqCst);
                if n == 0 {
                    (
                        StatusCode::BAD_GATEWAY,
                        Json(serde_json::json!({"error": "upstream reset"})),
                    )
                } else {
                    (
                        StatusCode::OK,
                        Json(serde_json::json!({
                            "choices": [{
                                "finish_reason": "stop",
                                "message": { "content": "{\"ok\":true}" }
                            }]
                        })),
                    )
                }
            }
        }),
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("local addr");
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = ideadig_core::LlmClient::new(format!("http://{addr}"), "test-key", "test-model")
        .expect("llm client");
    let val: serde_json::Value = client
        .chat_json("sys", "user")
        .await
        .expect("transient 502 must recover on retry");
    assert_eq!(val["ok"], serde_json::json!(true));
    assert_eq!(hits.load(Ordering::SeqCst), 2);
    server.abort();

    // Verify closed-port HTTP error includes underlying cause details beyond generic reqwest text.
    let dead_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("ephemeral port");
    let dead_addr = dead_listener.local_addr().expect("dead addr");
    drop(dead_listener);

    let dead_client = ideadig_core::LlmClient::with_timeout(
        format!("http://{dead_addr}"),
        "test-key",
        "test-model",
        std::time::Duration::from_secs(2),
    )
    .expect("dead client");
    let err = dead_client
        .chat_text("sys", "hi")
        .await
        .expect_err("closed port must error")
        .to_string();
    assert!(
        err.contains("[connect]") && err.contains("tcp connect error"),
        "HTTP error must surface root cause details, got: {err}"
    );
}

#[test]
fn find_best_resumable_job_id_prefers_higher_valid_checkpoint() {
    use std::sync::Arc;
    use ideadig_core::{ColdStartCheckpoint, ColdStartService, JobRunRow};

    let dir = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::new(dir.path());
    paths.ensure_dirs().expect("ensure dirs");
    let db = Arc::new(Database::open(&paths.db_path()).expect("open db"));

    let good_cp = ColdStartCheckpoint {
        batch_size: 4,
        completed_doc_batches: 2,
        doc_maps: vec![
            serde_json::json!({"topics": [{"name": "AI"}]}),
            serde_json::json!({"topics": [{"name": "Systems"}]}),
        ],
        ..Default::default()
    };
    let empty_cp = ColdStartCheckpoint {
        batch_size: 4,
        completed_doc_batches: 0,
        ..Default::default()
    };

    db.upsert_job_run(&JobRunRow {
        id: "cold_start_progress_12".to_owned(),
        job_kind: "cold_start".to_owned(),
        checkpoint_json: Some(serde_json::to_string(&good_cp).unwrap()),
        started_at: "2026-12-20T04:06:50+00:00".to_owned(),
        finished_at: Some("2026-12-20T07:06:43+00:00".to_owned()),
        status: "failed".to_owned(),
        stats_json: None,
        error_summary: Some("transient".to_owned()),
    })
    .expect("insert earlier good checkpoint");
    db.upsert_job_run(&JobRunRow {
        id: "cold_start_empty_fail".to_owned(),
        job_kind: "cold_start".to_owned(),
        checkpoint_json: Some(serde_json::to_string(&empty_cp).unwrap()),
        started_at: "2026-12-20T07:06:43+00:00".to_owned(),
        finished_at: Some("2026-12-20T07:06:43+00:00".to_owned()),
        status: "failed".to_owned(),
        stats_json: None,
        error_summary: Some("transient".to_owned()),
    })
    .expect("insert later empty fail");

    let llm = ideadig_core::LlmClient::new("http://127.0.0.1:9", "k", "m").expect("llm");
    let svc = ColdStartService::new(paths, db, llm, None, None);
    assert_eq!(
        svc.find_best_resumable_job_id()
            .expect("find best resumable")
            .as_deref(),
        Some("cold_start_progress_12")
    );
}

#[cfg(debug_assertions)]
#[tokio::test]
async fn debug_llm_log_records_requests_and_overwrites_on_restart() {
    use axum::{Json, Router, http::StatusCode, routing::post};

    let dir = tempfile::tempdir().expect("tempdir");
    let log_path = dir.path().join(ideadig_core::llm_log::DEBUG_LLM_LOG_FILENAME);
    ideadig_core::llm_log::init_at_path(log_path.clone()).expect("init debug llm log");

    let app = Router::new().route(
        "/chat/completions",
        post(|| async {
            (
                StatusCode::OK,
                Json(serde_json::json!({
                    "choices": [{
                        "finish_reason": "stop",
                        "message": { "content": "PONG_DEBUG_LOG" }
                    }]
                })),
            )
        }),
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("local addr");
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let secret_key = "sk-super-secret-never-log-me";
    let client = ideadig_core::LlmClient::new(format!("http://{addr}"), secret_key, "debug-model")
        .expect("llm client");
    let reply = client
        .chat_text("debug system", "FIRST_RUN_MARKER")
        .await
        .expect("chat text");
    assert_eq!(reply, "PONG_DEBUG_LOG");
    server.abort();

    let first_log = std::fs::read_to_string(&log_path).expect("read first log");
    assert!(first_log.contains("IdeaDig Debug LLM Request Log"));
    assert!(first_log.contains(">>> REQUEST"));
    assert!(first_log.contains("payload_bytes:"));
    assert!(first_log.contains("FIRST_RUN_MARKER"));
    assert!(first_log.contains("PONG_DEBUG_LOG"));
    assert!(
        !first_log.contains(secret_key),
        "debug LLM log must never leak bearer API keys"
    );

    // Re-initializing (simulating app restart) must overwrite/truncate previous entries.
    ideadig_core::llm_log::init_at_path(log_path.clone()).expect("re-init debug llm log");
    let second_log = std::fs::read_to_string(&log_path).expect("read overwritten log");
    assert!(second_log.contains("IdeaDig Debug LLM Request Log"));
    assert!(
        !second_log.contains("FIRST_RUN_MARKER"),
        "re-initializing debug LLM log on restart must overwrite old log content"
    );
}

#[tokio::test]
async fn cold_start_hierarchical_p02_reduce_bounds_payload_size() {
    use std::sync::{Arc, Mutex};
    use axum::{Json, Router, http::StatusCode, routing::post};
    use ideadig_core::{ColdStartCheckpoint, ColdStartOptions, ColdStartService, JobRunRow};

    let dir = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::new(dir.path());
    paths.ensure_dirs().expect("ensure dirs");
    let db = Arc::new(Database::open(&paths.db_path()).expect("open db"));

    // Seed 12 bulky doc_maps (~48k compact chars > 24k budget) so P02 must run hierarchical merge.
    let mut doc_maps = Vec::new();
    for i in 0..12usize {
        let doc_id = format!("doc_{i:02}");
        db.upsert_corpus_doc(&ideadig_core::NewCorpusDoc {
            id: Some(doc_id.clone()),
            path: format!("/tmp/{doc_id}.md"),
            sha256: format!("sha_{i:02}"),
            format: "markdown".to_owned(),
            origin: "watched_dir".to_owned(),
            title: format!("Doc {i}"),
            extracted_text: "测试文档内容".to_owned(),
            word_count: 100,
            ingested_at: None,
            status: Some("active".to_owned()),
        })
        .expect("insert corpus doc");

        let stances: Vec<serde_json::Value> = (0..18)
            .map(|s| {
                serde_json::json!({
                    "claim": format!("第 {i} 批观点 {s}：本地优先与工程化验证是 AI 产品建立长期护城河的核心前提"),
                    "confidence": 0.85,
                    "evidence_quote": format!("原文引述 {i}-{s}：必须以真实商业闭环和工程可靠性为核心判断标准"),
                    "doc_id": doc_id,
                })
            })
            .collect();
        doc_maps.push(serde_json::json!({
            "topics": [{
                "domain": "AI 工程",
                "subtopic": format!("子方向 {i}"),
                "keywords_zh": ["AI Agent", "本地优先"],
                "keywords_en": ["ai agent", "local-first"],
                "doc_ids": [doc_id],
            }],
            "stances": stances,
            "worldview_signals": [{"principle": format!("世界观 {i}"), "doc_id": doc_id}],
            "decision_criteria": [{"criterion": format!("判断标准 {i}"), "doc_id": doc_id}],
            "style_observations": {
                "tone": "直接务实",
                "structure_habits": ["先结论后展开"],
                "ppt_guidelines": [],
                "verbatim_excerpts": [{"doc_id": doc_id, "excerpt": "原生代表节选内容示例。"}]
            }
        }));
    }
    let raw_compact_chars = serde_json::to_string(&doc_maps).unwrap().chars().count();
    assert!(
        raw_compact_chars > 30_000,
        "test fixture must exceed P02 budget, got {raw_compact_chars}"
    );

    let active_docs = db.list_corpus_docs(Some("active")).expect("list active docs");
    let cp = ColdStartCheckpoint {
        batch_size: 1,
        corpus_fingerprint: ColdStartCheckpoint::fingerprint_docs(&active_docs),
        completed_doc_batches: 12,
        doc_maps,
        ..Default::default()
    };
    let job_id = "cold_start_large_reduce_test".to_owned();
    db.upsert_job_run(&JobRunRow {
        id: job_id.clone(),
        job_kind: "cold_start".to_owned(),
        checkpoint_json: Some(serde_json::to_string(&cp).unwrap()),
        started_at: "2026-12-20T04:00:00+00:00".to_owned(),
        finished_at: Some("2026-12-20T05:00:00+00:00".to_owned()),
        status: "failed".to_owned(),
        stats_json: None,
        error_summary: Some("prior failure".to_owned()),
    })
    .expect("seed job checkpoint");

    // 12 docs / batch_size 1 = 12 chunks, matching 12 completed batches so P01 is skipped.
    let recorded_char_lens = Arc::new(Mutex::new(Vec::<usize>::new()));
    let merge_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let final_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let lens_clone = Arc::clone(&recorded_char_lens);
    let merge_clone = Arc::clone(&merge_calls);
    let final_clone = Arc::clone(&final_calls);

    let app = Router::new().route(
        "/chat/completions",
        post(move |Json(payload): Json<serde_json::Value>| {
            let lens = Arc::clone(&lens_clone);
            let merges = Arc::clone(&merge_clone);
            let finals = Arc::clone(&final_clone);
            async move {
                let body_str = serde_json::to_string(&payload).unwrap();
                lens.lock().unwrap().push(body_str.chars().count());
                let sys = payload["messages"][0]["content"].as_str().unwrap_or("");
                let content = if sys.contains("分层归并压缩器") {
                    merges.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    serde_json::json!({
                        "topics": [{
                            "domain": "AI 工程",
                            "keywords": ["本地 Agent 运行时"],
                            "doc_ids": ["doc_00"]
                        }],
                        "stances": [{
                            "claim": "工程可靠性是核心壁垒",
                            "confidence": 0.9,
                            "evidence_quote": "必须以真实商业闭环和工程可靠性为核心判断标准",
                            "doc_id": "doc_00"
                        }],
                        "worldview_signals": [{"principle": "长期主义", "doc_id": "doc_00"}],
                        "decision_criteria": [{"criterion": "商业闭环优先", "doc_id": "doc_00"}],
                        "style_observations": {
                            "tone": "直接务实",
                            "structure_habits": ["先结论后展开"],
                            "ppt_guidelines": [],
                            "verbatim_excerpts": [{"doc_id": "doc_00", "excerpt": "原生代表节选内容示例。"}]
                        }
                    })
                    .to_string()
                } else {
                    finals.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    serde_json::json!({
                        "interests": {
                            "directions": [{
                                "id": "dir_ai",
                                "name": "AI 工程",
                                "description": "AI engineering",
                                "nodes": [{
                                    "id": "node_agent",
                                    "name": "本地 Agent 运行时",
                                    "description": "Local-first AI agent runtimes",
                                    "source": "seed"
                                }]
                            }]
                        },
                        "profile": {
                            "worldview": [{"id": "wv_1", "statement": "长期主义", "source_doc_ids": ["doc_00"]}],
                            "stances": [{"id": "st_1", "position": "工程可靠性是核心壁垒", "confidence": 0.9, "source_doc_ids": ["doc_00"]}],
                            "criteria": [{"id": "cr_1", "name": "商业闭环", "description": "商业闭环优先", "source_doc_ids": ["doc_00"]}],
                            "writing_style": {
                                "summary": "直接务实",
                                "tone": "克制清晰",
                                "structure_rules": ["先结论后展开"],
                                "ppt_rules": [],
                                "samples": [{"doc_id": "doc_00", "excerpt": "原生代表节选内容示例。"}]
                            }
                        }
                    })
                    .to_string()
                };
                (
                    StatusCode::OK,
                    Json(serde_json::json!({
                        "choices": [{
                            "finish_reason": "stop",
                            "message": { "content": content }
                        }]
                    })),
                )
            }
        }),
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("local addr");
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let llm = ideadig_core::LlmClient::new(format!("http://{addr}"), "k", "m").expect("llm");
    let svc = ColdStartService::new(paths.clone(), db, llm, None, None);
    let res = svc
        .run_cold_start(ColdStartOptions {
            batch_size: 1,
            resume_job_id: Some(job_id),
            ..Default::default()
        })
        .await
        .expect("hierarchical P02 reduce must succeed");
    server.abort();

    assert_eq!(res.directions_count, 1);
    assert_eq!(res.interest_nodes_count, 1);
    assert!(
        merge_calls.load(std::sync::atomic::Ordering::SeqCst) >= 2,
        "expected hierarchical pre-reduce merge calls"
    );
    assert_eq!(final_calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    for len in recorded_char_lens.lock().unwrap().iter() {
        assert!(
            *len <= 32_000,
            "every P02 request must stay bounded under 32k chars, observed {len}"
        );
    }
}

#[test]
fn llm_concurrency_starts_at_8_and_steps_down_by_2_to_1() {
    let client = ideadig_core::LlmClient::new("http://127.0.0.1:9", "k", "m")
        .expect("llm")
        .with_initial_concurrency(8);
    let cloned = client.clone();
    assert_eq!(client.current_concurrency(), 8);
    assert_eq!(cloned.current_concurrency(), 8);

    // Duplicate step-down within the same wave of 8 only decrements once, and
    // backoff_concurrency_from distinguishes AlreadyLowered from AtMinimum.
    assert_eq!(client.step_down_concurrency_from(8), Some((8, 6)));
    assert_eq!(cloned.step_down_concurrency_from(8), None);
    assert_eq!(
        cloned.backoff_concurrency_from(8),
        ideadig_core::ConcurrencyBackoff::AlreadyLowered {
            prev: 8,
            current: 6,
        }
    );
    assert_eq!(cloned.current_concurrency(), 6);

    assert_eq!(client.step_down_concurrency_from(6), Some((6, 4)));
    assert_eq!(client.step_down_concurrency_from(4), Some((4, 2)));
    assert_eq!(client.step_down_concurrency_from(2), Some((2, 1)));
    assert_eq!(client.step_down_concurrency_from(1), None);
    assert_eq!(
        client.backoff_concurrency_from(1),
        ideadig_core::ConcurrencyBackoff::AtMinimum
    );
    assert_eq!(cloned.current_concurrency(), 1);
}

#[test]
fn llm_clients_share_global_concurrency_limiter_by_default() {
    let client_a = ideadig_core::LlmClient::new("http://127.0.0.1:9", "k1", "m1").expect("llm a");
    let client_b = ideadig_core::LlmClient::new("http://127.0.0.1:9", "k2", "m2").expect("llm b");
    let global = ideadig_core::LlmConcurrencyLimiter::global();
    assert!(
        client_a
            .concurrency_limiter()
            .ptr_eq(client_b.concurrency_limiter()),
        "separate LlmClient instances must share one global concurrency limiter"
    );
    assert!(
        client_a.concurrency_limiter().ptr_eq(&global),
        "default LlmClient must attach to LlmConcurrencyLimiter::global()"
    );
}

#[tokio::test]
async fn cold_start_p01_steps_down_concurrency_on_overload_and_recovers() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use axum::{Json, Router, http::StatusCode, routing::post};
    use ideadig_core::{ColdStartOptions, ColdStartService};

    let dir = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::new(dir.path());
    paths.ensure_dirs().expect("ensure dirs");
    let db = Arc::new(Database::open(&paths.db_path()).expect("open db"));

    for i in 0..10usize {
        let doc_id = format!("doc_conc_{i:02}");
        db.upsert_corpus_doc(&ideadig_core::NewCorpusDoc {
            id: Some(doc_id.clone()),
            path: format!("/tmp/{doc_id}.md"),
            sha256: format!("sha_conc_{i:02}"),
            format: "markdown".to_owned(),
            origin: "watched_dir".to_owned(),
            title: format!("Concurrency Doc {i}"),
            extracted_text: format!("个人文档内容 {i}：关于本地 AI 工程与系统架构的讨论。"),
            word_count: 50,
            ingested_at: None,
            status: Some("active".to_owned()),
        })
        .expect("insert doc");
    }

    let in_flight = Arc::new(AtomicUsize::new(0));
    let peak_in_flight = Arc::new(AtomicUsize::new(0));
    let in_flight_clone = Arc::clone(&in_flight);
    let peak_clone = Arc::clone(&peak_in_flight);

    let app = Router::new().route(
        "/chat/completions",
        post(move |Json(payload): Json<serde_json::Value>| {
            let in_flight = Arc::clone(&in_flight_clone);
            let peak = Arc::clone(&peak_clone);
            async move {
                let current = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(current, Ordering::SeqCst);
                tokio::time::sleep(std::time::Duration::from_millis(60)).await;
                let observed = in_flight.load(Ordering::SeqCst).max(current);
                in_flight.fetch_sub(1, Ordering::SeqCst);

                // Reject when concurrency exceeds 4 to force 8 -> 6 -> 4 adaptive backoff.
                if observed > 4 {
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(serde_json::json!({"error": "server overloaded"})),
                    );
                }

                let sys = payload["messages"][0]["content"].as_str().unwrap_or("");
                let content = if sys.contains("画像归并器") {
                    serde_json::json!({
                        "interests": {
                            "directions": [{
                                "id": "dir_ai",
                                "name": "AI 工程",
                                "description": "AI engineering",
                                "nodes": [{
                                    "id": "node_local_ai",
                                    "name": "本地 AI 工程",
                                    "description": "Local AI engineering",
                                    "source": "seed"
                                }]
                            }]
                        },
                        "profile": {
                            "worldview": [{"id": "wv_1", "statement": "工程实用主义", "source_doc_ids": ["doc_conc_00"]}],
                            "stances": [{"id": "st_1", "position": "本地优先", "confidence": 0.9, "source_doc_ids": ["doc_conc_00"]}],
                            "criteria": [{"id": "cr_1", "name": "可靠性", "description": "稳定可控", "source_doc_ids": ["doc_conc_00"]}],
                            "writing_style": {
                                "summary": "简洁直接",
                                "tone": "务实",
                                "structure_rules": ["结论先行"],
                                "ppt_rules": [],
                                "samples": [{"doc_id": "doc_conc_00", "excerpt": "关于本地 AI 工程与系统架构的讨论。"}]
                            }
                        }
                    })
                    .to_string()
                } else {
                    serde_json::json!({
                        "topics": [{
                            "domain": "AI 工程",
                            "keywords": ["本地 AI"],
                            "doc_ids": ["doc_conc_00"]
                        }],
                        "stances": [{
                            "claim": "本地优先",
                            "confidence": 0.9,
                            "evidence_quote": "关于本地 AI 工程与系统架构的讨论",
                            "doc_id": "doc_conc_00"
                        }],
                        "worldview_signals": [{"principle": "工程实用主义", "doc_id": "doc_conc_00"}],
                        "decision_criteria": [{"criterion": "稳定可控", "doc_id": "doc_conc_00"}],
                        "style_observations": {
                            "tone": "务实",
                            "structure_habits": ["结论先行"],
                            "ppt_guidelines": [],
                            "verbatim_excerpts": [{"doc_id": "doc_conc_00", "excerpt": "关于本地 AI 工程与系统架构的讨论。"}]
                        }
                    })
                    .to_string()
                };

                (
                    StatusCode::OK,
                    Json(serde_json::json!({
                        "choices": [{
                            "finish_reason": "stop",
                            "message": { "content": content }
                        }]
                    })),
                )
            }
        }),
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("local addr");
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let llm = ideadig_core::LlmClient::new(format!("http://{addr}"), "k", "m")
        .expect("llm")
        .with_initial_concurrency(8);
    assert_eq!(llm.current_concurrency(), 8);
    let svc = ColdStartService::new(paths.clone(), db, llm.clone(), None, None);
    let res = svc
        .run_cold_start(ColdStartOptions {
            batch_size: 1,
            ..Default::default()
        })
        .await
        .expect("adaptive backoff must recover from concurrency overload");
    server.abort();

    assert!(
        peak_in_flight.load(Ordering::SeqCst) > 4,
        "initial wave must attempt >4 concurrent requests (starting at 8)"
    );
    assert!(
        llm.current_concurrency() <= 4,
        "concurrency must have stepped down from 8 -> 6 -> 4, got {}",
        llm.current_concurrency()
    );
    assert_eq!(res.directions_count, 1);
    assert_eq!(res.interest_nodes_count, 1);
}

#[tokio::test]
async fn two_concurrent_queues_share_single_global_llm_budget_and_backoff() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use axum::{Json, Router, http::StatusCode, routing::{get, post}};
    use ideadig_connectors::RssConnector;
    use ideadig_core::{
        ColdStartOptions, ColdStartService, DailySyncService, Direction, InterestNode,
        InterestsConfig, JevClient, JevMode, LlmConcurrencyLimiter, Settings, SourceRow,
        SyncOptions, SyncTrigger, save_interests, save_settings,
    };

    let dir_cs = tempfile::tempdir().expect("tempdir cs");
    let paths_cs = AppPaths::new(dir_cs.path());
    paths_cs.ensure_dirs().expect("ensure dirs cs");
    let db_cs = Arc::new(Database::open(&paths_cs.db_path()).expect("open db cs"));
    for i in 0..8usize {
        let doc_id = format!("doc_g_{i:02}");
        db_cs
            .upsert_corpus_doc(&ideadig_core::NewCorpusDoc {
                id: Some(doc_id.clone()),
                path: format!("/tmp/{doc_id}.md"),
                sha256: format!("sha_g_{i:02}"),
                format: "markdown".to_owned(),
                origin: "watched_dir".to_owned(),
                title: format!("Global Queue Doc {i}"),
                extracted_text: format!("个人文档内容 {i}：全局并发控制与调度测试。"),
                word_count: 50,
                ingested_at: None,
                status: Some("active".to_owned()),
            })
            .expect("insert doc");
    }

    let dir_ds = tempfile::tempdir().expect("tempdir ds");
    let paths_ds = AppPaths::new(dir_ds.path());
    paths_ds.ensure_dirs().expect("ensure dirs ds");
    let db_ds = Arc::new(Database::open(&paths_ds.db_path()).expect("open db ds"));
    save_interests(
        &paths_ds,
        &InterestsConfig {
            directions: vec![Direction {
                id: "dir_ai".to_owned(),
                name: "AI 工程".to_owned(),
                description: "AI engineering".to_owned(),
                weight: 0.9,
                nodes: vec![InterestNode {
                    id: "node_local_ai".to_owned(),
                    name: "本地 AI 工程".to_owned(),
                    description: "Local AI engineering".to_owned(),
                    weight: 0.9,
                    source: "seed".to_owned(),
                }],
            }],
            pending_candidates: Vec::new(),
        },
    )
    .expect("save interests");

    let rss_topics = [
        ("Rust Async Scheduler Internals", "Deep dive into work-stealing executors and tokio task polling."),
        ("NVFP4 Quantization Benchmarks", "Comparing low-bit matrix kernels on Apple Silicon and Hopper GPUs."),
        ("SQLite WAL Checkpointing Notes", "Analyzing write-ahead log growth under mixed concurrent readers."),
        ("Distributed Consensus Raft Variants", "Leader election latency and log compaction across geo-replicated clusters."),
        ("WebAssembly Component Model Guide", "Interface types and cross-language WIT bindings for edge sandboxes."),
        ("Compiler Register Allocation Survey", "Graph coloring versus linear scan trade-offs in JIT backends."),
        ("Embedded Git Packfile Delta Compression", "How libgit2 stores delta chains and verifies object integrity."),
        ("Linux io_uring Zero-Copy Networking", "Registered buffers and submission queue polling for high-throughput proxies."),
    ];
    let mut rss_items_xml = String::new();
    for (i, (title, desc)) in rss_topics.iter().enumerate() {
        rss_items_xml.push_str(&format!(
            "<item><title>{title}</title><link>https://example.com/topic-{i}</link><description>{desc}</description></item>"
        ));
    }
    let rss_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><rss version="2.0"><channel><title>Test Feed</title><link>https://example.com</link><description>Test</description>{rss_items_xml}</channel></rss>"#
    );

    let in_flight = Arc::new(AtomicUsize::new(0));
    let peak_in_flight = Arc::new(AtomicUsize::new(0));
    let in_flight_clone = Arc::clone(&in_flight);
    let peak_clone = Arc::clone(&peak_in_flight);

    let app = Router::new()
        .route("/feed.xml", get(move || {
            let xml = rss_xml.clone();
            async move { (StatusCode::OK, [("content-type", "application/rss+xml")], xml) }
        }))
        .route(
            "/decisions",
            post(|| async {
                (
                    StatusCode::OK,
                    Json(serde_json::json!({
                        "answers": {
                            "is_relevant": { "noul": 0.9 },
                            "info_gain": { "score": 3 },
                            "novel_topic_signal": { "noul": 0.2 },
                            "matched_node": { "choice": "node_local_ai" }
                        }
                    })),
                )
            }),
        )
        .route(
            "/chat/completions",
            post(move |Json(payload): Json<serde_json::Value>| {
                let in_flight = Arc::clone(&in_flight_clone);
                let peak = Arc::clone(&peak_clone);
                async move {
                    let current = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(current, Ordering::SeqCst);
                    tokio::time::sleep(std::time::Duration::from_millis(70)).await;
                    let observed = in_flight.load(Ordering::SeqCst).max(current);
                    in_flight.fetch_sub(1, Ordering::SeqCst);

                    // Reject when combined concurrency across BOTH queues exceeds 4.
                    if observed > 4 {
                        return (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            Json(serde_json::json!({"error": "combined concurrency overload"})),
                        );
                    }

                    let sys = payload["messages"][0]["content"].as_str().unwrap_or("");
                    let content = if sys.contains("画像归并器") {
                        serde_json::json!({
                            "interests": {
                                "directions": [{
                                    "id": "dir_ai",
                                    "name": "AI 工程",
                                    "description": "AI engineering",
                                    "nodes": [{
                                        "id": "node_local_ai",
                                        "name": "本地 AI 工程",
                                        "description": "Local AI engineering",
                                        "source": "seed"
                                    }]
                                }]
                            },
                            "profile": {
                                "worldview": [{"id": "wv_1", "statement": "工程实用主义", "source_doc_ids": ["doc_g_00"]}],
                                "stances": [{"id": "st_1", "position": "本地优先", "confidence": 0.9, "source_doc_ids": ["doc_g_00"]}],
                                "criteria": [{"id": "cr_1", "name": "可靠性", "description": "稳定可控", "source_doc_ids": ["doc_g_00"]}],
                                "writing_style": {
                                    "summary": "简洁直接",
                                    "tone": "务实",
                                    "structure_rules": ["结论先行"],
                                    "ppt_rules": [],
                                    "samples": [{"doc_id": "doc_g_00", "excerpt": "全局并发控制与调度测试。"}]
                                }
                            }
                        })
                        .to_string()
                    } else if sys.contains("Map 阶段") {
                        serde_json::json!({
                            "topics": [{"domain": "AI 工程", "keywords": ["本地 AI"], "doc_ids": ["doc_g_00"]}],
                            "stances": [{"claim": "本地优先", "confidence": 0.9, "evidence_quote": "全局并发控制", "doc_id": "doc_g_00"}],
                            "worldview_signals": [{"principle": "工程实用主义", "doc_id": "doc_g_00"}],
                            "decision_criteria": [{"criterion": "稳定可控", "doc_id": "doc_g_00"}],
                            "style_observations": {
                                "tone": "务实",
                                "structure_habits": ["结论先行"],
                                "ppt_guidelines": [],
                                "verbatim_excerpts": [{"doc_id": "doc_g_00", "excerpt": "全局并发控制与调度测试。"}]
                            }
                        })
                        .to_string()
                    } else {
                        serde_json::json!({
                            "summary_one_liner": "一句摘要",
                            "summary_md": "详细摘要内容",
                            "recommend_reason": "高度匹配本地 AI 工程",
                            "methodology_notes": [],
                            "novel_interest_candidate": null
                        })
                        .to_string()
                    };

                    (
                        StatusCode::OK,
                        Json(serde_json::json!({
                            "choices": [{
                                "finish_reason": "stop",
                                "message": { "content": content }
                            }]
                        })),
                    )
                }
            }),
        );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("local addr");
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let base_url = format!("http://{addr}");
    save_settings(
        &paths_ds,
        &Settings {
            llm_base_url: base_url.clone(),
            enabled_search_platforms: Vec::new(),
            enabled_bookmark_platforms: Vec::new(),
            ..Settings::default()
        },
    )
    .expect("save settings ds");
    db_ds
        .upsert_source(&SourceRow {
            id: "rss_global_test".to_owned(),
            kind: "rss".to_owned(),
            platform: "rss".to_owned(),
            config_json: serde_json::json!({
                "title": "Test Feed",
                "xml_url": format!("{base_url}/feed.xml"),
                "category": "test"
            })
            .to_string(),
            cursor: None,
            etag: None,
            last_modified: None,
            enabled: true,
            last_sync_at: None,
            last_error: None,
        })
        .expect("insert rss source");

    // Two distinct LlmClient instances sharing ONE limiter (initial 8) — simulating
    // Interest Generation (ColdStart) and Daily Sync running concurrently.
    let shared_limiter = LlmConcurrencyLimiter::new(8);
    let llm_interest = ideadig_core::LlmClient::new(base_url.clone(), "k1", "m")
        .expect("llm interest")
        .with_concurrency_limiter(shared_limiter.clone());
    let llm_daily = ideadig_core::LlmClient::new(base_url.clone(), "k2", "m")
        .expect("llm daily")
        .with_concurrency_limiter(shared_limiter.clone());

    let cold_start = ColdStartService::new(paths_cs.clone(), db_cs, llm_interest.clone(), None, None);
    let jev = JevClient::new(
        JevMode::OpenRouterDecisions {
            base_url: base_url.clone(),
            model: "cloudflare/clef-flash".to_owned(),
        },
        Some("k".to_owned()),
    )
    .expect("jev");
    let daily_sync = DailySyncService::new(
        paths_ds.clone(),
        db_ds,
        llm_daily.clone(),
        jev,
        RssConnector::new().expect("rss"),
        None,
        None,
        None,
    );

    let (cs_res, ds_res) = tokio::join!(
        cold_start.run_cold_start(ColdStartOptions {
            batch_size: 1,
            ..Default::default()
        }),
        daily_sync.run_daily_sync_with_options(
            SyncTrigger::Manual,
            SyncOptions {
                force: true,
                platforms: None,
            },
            None,
        )
    );
    server.abort();

    let cs_res = cs_res.expect("cold start must succeed despite concurrent daily sync");
    let ds_res = ds_res.expect("daily sync must succeed despite concurrent cold start");
    let peak = peak_in_flight.load(Ordering::SeqCst);

    assert!(
        peak <= 8,
        "combined in-flight requests across BOTH queues must never exceed global ceiling 8, got {peak}"
    );
    assert!(
        peak > 4,
        "combined queues should start above 4 before stepping down, got {peak}"
    );
    assert_eq!(llm_interest.current_concurrency(), shared_limiter.limit());
    assert_eq!(llm_daily.current_concurrency(), shared_limiter.limit());
    assert!(
        shared_limiter.limit() <= 4,
        "shared global concurrency must step down to <= 4, got {}",
        shared_limiter.limit()
    );
    assert_eq!(cs_res.directions_count, 1);
    assert_eq!(ds_res.summarized, 8);
    assert!(
        ds_res.errors.is_empty(),
        "daily sync must not drop items on AlreadyLowered: {:?}",
        ds_res.errors
    );
}

#[test]
fn storage_dirs_config_persistence_overrides_and_wal_checkpoint() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let bootstrap_dir = tmp.path().join("bootstrap");
    let default_paths = AppPaths::new(&bootstrap_dir);
    default_paths.ensure_dirs().expect("ensure default dirs");
    assert_eq!(default_paths.media_dir(), bootstrap_dir.join("media"));
    assert!(default_paths.media_dir().is_dir());

    let custom_root = tmp.path().join("custom_root");
    let custom_db = tmp.path().join("custom_db");
    let custom_wiki = tmp.path().join("custom_wiki");
    let custom_cache = tmp.path().join("custom_cache");
    let custom_media = tmp.path().join("custom_media");
    let custom_uploads = tmp.path().join("custom_uploads");
    let custom_exports = tmp.path().join("custom_exports");
    let custom_sessions = tmp.path().join("custom_sessions");

    let cfg = StorageDirsConfig {
        data_root: Some(custom_root.clone()),
        db_dir: Some(custom_db.clone()),
        wiki_dir: Some(custom_wiki.clone()),
        cache_dir: Some(custom_cache.clone()),
        media_dir: Some(custom_media.clone()),
        uploads_dir: Some(custom_uploads.clone()),
        exports_dir: Some(custom_exports.clone()),
        sessions_dir: Some(custom_sessions.clone()),
    };

    AppPaths::save_storage_config_to(&bootstrap_dir, &cfg).expect("save storage.json");
    let loaded = AppPaths::load_storage_config_from(&bootstrap_dir);
    assert_eq!(loaded, cfg);

    let paths = AppPaths::from_storage_config(&bootstrap_dir, loaded);
    assert_eq!(paths.root, custom_root);
    assert_eq!(paths.db_dir(), custom_db);
    assert_eq!(paths.wiki_dir(), custom_wiki);
    assert_eq!(paths.cache_dir(), custom_cache);
    assert_eq!(paths.media_dir(), custom_media);
    assert_eq!(paths.uploads_dir(), custom_uploads);
    assert_eq!(paths.exports_dir(), custom_exports);
    assert_eq!(paths.sessions_dir(), custom_sessions);

    paths.ensure_dirs().expect("ensure overridden dirs");
    assert!(custom_media.is_dir());
    assert!(custom_db.is_dir());
    assert!(custom_wiki.is_dir());
    assert!(custom_cache.join("llm-wiki").is_dir());

    let db = Database::open(&paths.db_path()).expect("open db");
    db.upsert_corpus_doc(&NewCorpusDoc {
        id: Some("doc_wal_1".to_owned()),
        path: "/tmp/wal-note.md".to_owned(),
        sha256: "wal123".to_owned(),
        format: "markdown".to_owned(),
        origin: "watched_dir".to_owned(),
        title: "WAL Checkpoint Note".to_owned(),
        extracted_text: "Verifies WAL checkpoint truncates cleanly before db move.".to_owned(),
        word_count: 9,
        ingested_at: None,
        status: Some("active".to_owned()),
    })
    .expect("insert doc");
    db.checkpoint_wal().expect("checkpoint_wal must succeed");

    // Verify studio_projects.last_export_path remapping.
    let old_exports = tmp.path().join("old_exports");
    let new_exports = tmp.path().join("new_exports");
    std::fs::create_dir_all(old_exports.join("studio-p1")).expect("mkdir old_exports");
    let old_pptx = old_exports.join("studio-p1").join("deck.pptx");
    std::fs::write(&old_pptx, b"pptx").expect("write old pptx");

    db.upsert_studio_project(&ideadig_core::StudioProjectRow {
        id: "p1".to_owned(),
        topic: "Remap Test".to_owned(),
        output_kind: "ppt".to_owned(),
        pi_session_id: None,
        blueprint_json: None,
        draft_md: None,
        last_export_path: Some(old_pptx.display().to_string()),
        updated_at: "2026-01-01T00:00:00Z".to_owned(),
    })
    .expect("insert studio project");
    db.upsert_studio_project(&ideadig_core::StudioProjectRow {
        id: "p2".to_owned(),
        topic: "Unrelated Path".to_owned(),
        output_kind: "article".to_owned(),
        pi_session_id: None,
        blueprint_json: None,
        draft_md: None,
        last_export_path: Some("/tmp/outside/report.md".to_owned()),
        updated_at: "2026-01-01T00:00:00Z".to_owned(),
    })
    .expect("insert unrelated studio project");

    let remapped = db
        .remap_studio_export_paths(&old_exports, &new_exports)
        .expect("remap_studio_export_paths");
    assert_eq!(remapped, 1);
    let p1 = db.get_studio_project("p1").expect("get p1").expect("some p1");
    assert_eq!(
        p1.last_export_path.as_deref(),
        Some(
            new_exports
                .join("studio-p1")
                .join("deck.pptx")
                .display()
                .to_string()
                .as_str()
        )
    );
    let p2 = db.get_studio_project("p2").expect("get p2").expect("some p2");
    assert_eq!(p2.last_export_path.as_deref(), Some("/tmp/outside/report.md"));
}

#[test]
fn wiki_store_rebinds_cleanly_when_wiki_dir_moves_with_same_cache_dir() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().join("root");
    let shared_cache = tmp.path().join("shared_cache");
    let wiki_a = tmp.path().join("wiki_a");
    let wiki_b = tmp.path().join("wiki_b");

    let paths_a = AppPaths::with_overrides(
        &root,
        StorageDirsConfig {
            wiki_dir: Some(wiki_a.clone()),
            cache_dir: Some(shared_cache.clone()),
            ..Default::default()
        },
    );
    let store_a = WikiStore::open(&paths_a).expect("open wiki A");
    let page_rel = PathBuf::from("concepts/relocation-test.md");
    let page_file = store_a.wiki_root().join(&page_rel);
    std::fs::create_dir_all(page_file.parent().expect("parent")).expect("mkdir concepts");
    std::fs::write(
        &page_file,
        "---\ntitle: Wiki Relocation Test\ntype: concept\nstatus: active\nconfidence: 0.85\nupdated_at: \"2026-01-01T00:00:00Z\"\ndirections:\n  - ai\nmethodologies_applied:\n  - 第一性原理\nsources: []\nlinks: []\n---\n\n## 客观事实（Fact）\n\nWiki directory moved cleanly while cache stayed in place.\n",
    )
    .expect("write page");
    drop(store_a);

    std::fs::rename(&wiki_a, &wiki_b).expect("move wiki_a to wiki_b");

    let paths_b = AppPaths::with_overrides(
        &root,
        StorageDirsConfig {
            wiki_dir: Some(wiki_b.clone()),
            cache_dir: Some(shared_cache),
            ..Default::default()
        },
    );
    let store_b = WikiStore::open(&paths_b).expect("open wiki B after rebinding");
    let canon_b = std::fs::canonicalize(&wiki_b).expect("canonicalize wiki_b");
    let canon_repo = std::fs::canonicalize(store_b.repo_root()).expect("canonicalize repo_root");
    assert_eq!(canon_repo, canon_b);

    let page = store_b
        .read("concepts/relocation-test")
        .expect("read moved wiki page");
    assert_eq!(page.title, "Wiki Relocation Test");
}
