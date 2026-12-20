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
    NewFeedItem, ProfileConfig, SecretStore, Settings, SourceRow, StanceItem, UpsertOutcome,
    WorldviewItem, WritingSample, WritingStyle, canonicalize_url, dedupe_and_cluster,
    load_interests, load_methodology, load_profile, load_settings, passes_jev_gate, save_interests,
    save_methodology, save_profile, save_settings,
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
fn config_and_methodology_roundtrip_excludes_secrets() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::new(dir.path());
    paths.ensure_dirs().expect("ensure dirs");

    let secret_store = SecretStore::in_memory();
    let dummy_secret = "sk-or-v1-super-secret-never-persist";
    secret_store
        .set_openrouter_token(dummy_secret)
        .expect("store token in memory");
    assert_eq!(
        secret_store.get_openrouter_token().as_deref(),
        Some(dummy_secret)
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
            topic: "LLM Wiki".to_owned(),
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
                keywords_zh: vec!["本地 Agent".to_owned()],
                keywords_en: vec!["local agent".to_owned()],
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
