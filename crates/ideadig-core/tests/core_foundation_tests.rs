//! Core foundation tests for Task 5 (`ideadig-core` Slice A).

use std::path::PathBuf;
use std::sync::Arc;

use axum::routing::post;
use axum::{Json, Router};
use ideadig_connectors::RawFeedItem;
use ideadig_core::{
    AppPaths, ClearFetchedResult, DEFAULT_METHODOLOGY_MD, Database, Direction, FeedFilter,
    InterestNode, InterestsConfig, JobRunRow, NewCorpusDoc, NewFeedItem, NewFeedbackEvent,
    ProfileConfig, SecretStore, Settings, SourceRow, StanceItem, StorageDirsConfig, UpsertOutcome,
    WikiStore, WorldviewItem, WritingSample, WritingStyle, canonicalize_url, dedupe_and_cluster,
    load_interests, load_methodology, load_profile, load_settings, save_interests,
    save_methodology, save_profile, save_settings,
};
use serde_json::json;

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
    assert_eq!(
        ideadig_core::strip_think_tags("<THOUGHT>hidden</THOUGHT>visible"),
        "visible"
    );
    assert_eq!(
        ideadig_core::strip_think_tags("<seed:think>seed reasoning</seed:think>answer"),
        "answer"
    );
    assert_eq!(
        ideadig_core::strip_think_tags("orphan prefix</Seed:Think>clean"),
        "clean"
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
    assert_eq!(loaded_settings.llm_model, "qwen/qwen4-35b-a3b:floor");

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
        custom_keywords: Vec::new(),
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
            matched_node: Some(node.to_owned()),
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
    assert_eq!(filtered[0].matched_node.as_deref(), Some("node_a"));
    assert_eq!(filtered[1].matched_node.as_deref(), Some("node_c"));

    let empty = db
        .query_feed(&FeedFilter {
            matched_nodes: Some(Vec::new()),
            ..Default::default()
        })
        .expect("query empty matched_nodes");
    assert!(empty.is_empty());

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
    let asr_key = "sk-asr-local-encrypted-secret-789";

    store.set_openrouter_token(llm_key).expect("set llm key");
    store.set_asr_api_key(asr_key).expect("set asr key");
    assert!(secrets_path.exists(), "secrets.enc must be created");

    let raw = std::fs::read(&secrets_path).expect("read encrypted secrets");
    assert!(raw.starts_with(b"IDGSEC01"), "must carry versioned magic header");
    let raw_lossy = String::from_utf8_lossy(&raw);
    assert!(!raw_lossy.contains(llm_key), "ciphertext must not leak llm key");
    assert!(!raw_lossy.contains(asr_key), "ciphertext must not leak asr key");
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
    assert_eq!(reopened.get_asr_api_key().as_deref(), Some(asr_key));

    // Deleting a single secret preserves sibling keys across restarts.
    reopened
        .delete_asr_api_key()
        .expect("delete asr key");
    let after_delete = SecretStore::load_encrypted_file(&secrets_path).expect("decrypt map");
    assert_eq!(after_delete.get("openrouter_token").map(String::as_str), Some(llm_key));
    assert!(!after_delete.contains_key("asr_api_key"));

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

#[test]
fn deeplx_token_and_purge_legacy_translate_keys_respect_encryption_and_env_fallback() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::new(dir.path());
    let secrets_path = paths.secrets_path();
    let store = SecretStore::encrypted_file(&secrets_path);

    // Purging when secrets.enc does not exist yet must succeed without creating an empty file.
    store
        .purge_legacy_translate_keys()
        .expect("purge on missing file");
    assert!(!secrets_path.exists());

    let llm_key = "sk-llm-keep-123";
    let deeplx_token = "dlx-secret-token-999";
    store.set_openrouter_token(llm_key).expect("set llm");
    store.set_deeplx_token(deeplx_token).expect("set deeplx");

    let raw = std::fs::read(&secrets_path).expect("read encrypted secrets");
    let raw_lossy = String::from_utf8_lossy(&raw);
    assert!(!raw_lossy.contains(deeplx_token));
    assert!(!raw_lossy.contains("deeplx_token"));

    save_settings(
        &paths,
        &Settings {
            deeplx_urls: vec!["https://dlx.example.com".to_owned()],
            ..Settings::default()
        },
    )
    .expect("save settings");
    let settings_toml = std::fs::read_to_string(paths.settings_path()).expect("read settings.toml");
    assert!(!settings_toml.contains(deeplx_token));
    assert!(!settings_toml.contains("deeplx_token"));

    // Fresh store reloads encrypted deeplx_token and runs purge idempotently.
    let reopened = SecretStore::encrypted_file(&secrets_path);
    assert_eq!(reopened.get_deeplx_token().as_deref(), Some(deeplx_token));
    reopened
        .purge_legacy_translate_keys()
        .expect("purge legacy translate keys");
    let decrypted = SecretStore::load_encrypted_file(&secrets_path).expect("decrypt");
    assert_eq!(
        decrypted.get("openrouter_token").map(String::as_str),
        Some(llm_key)
    );
    assert_eq!(
        decrypted.get("deeplx_token").map(String::as_str),
        Some(deeplx_token)
    );

    reopened
        .purge_legacy_translate_keys()
        .expect("idempotent second purge");

    // Corrupted file must not be overwritten by purge_legacy_translate_keys.
    let mut tampered = std::fs::read(&secrets_path).expect("read for tamper");
    let last = tampered.len() - 1;
    tampered[last] ^= 0xFF;
    std::fs::write(&secrets_path, &tampered).expect("write tampered");
    let corrupted = SecretStore::encrypted_file(&secrets_path);
    assert!(corrupted.purge_legacy_translate_keys().is_err());
    assert_eq!(std::fs::read(&secrets_path).expect("read back"), tampered);

    // Env fallback and delete behavior.
    struct EnvGuard;
    impl Drop for EnvGuard {
        fn drop(&mut self) {
            // SAFETY: single test owning DEEPLX_TOKEN inside core_foundation_tests.
            unsafe { std::env::remove_var("DEEPLX_TOKEN") };
        }
    }
    // SAFETY: single test owning DEEPLX_TOKEN inside core_foundation_tests.
    unsafe { std::env::set_var("DEEPLX_TOKEN", "env-dlx-fallback") };
    let _guard = EnvGuard;

    let env_store = SecretStore::env_only();
    assert_eq!(
        env_store.get_deeplx_token().as_deref(),
        Some("env-dlx-fallback")
    );
    env_store
        .purge_legacy_translate_keys()
        .expect("env-only purge");

    let mem = SecretStore::in_memory();
    mem.set_deeplx_token("mem-dlx").expect("set dlx");
    mem.purge_legacy_translate_keys().expect("mem purge");
    assert_eq!(mem.get_deeplx_token().as_deref(), Some("mem-dlx"));
    mem.delete_deeplx_token().expect("delete dlx");
    assert_eq!(mem.get_deeplx_token().as_deref(), Some("env-dlx-fallback"));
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
    assert!(first_log.contains("elapsed_ms="));
    assert!(first_log.contains("请求耗时:"));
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
        InterestsConfig, LlmConcurrencyLimiter, Settings, SourceRow,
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
            custom_keywords: Vec::new(),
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
                    let usr = payload["messages"][1]["content"].as_str().unwrap_or("");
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
                    } else if sys.contains("兴趣画像与个性化评分规则") {
                        serde_json::json!({
                            "interest_profile": {
                                "long_term_interests": "本地 AI 工程",
                                "short_term_interests": "调度与量化",
                                "positive_preferences": "系统底层实测",
                                "negative_preferences": "空泛营销",
                                "quality_depth_innovation": "高信噪比",
                                "emerging_interests": "并发控制"
                            },
                            "profile_rules": [{ "profile_id": "tech-news", "custom_rules": "关注工程深度" }]
                        })
                        .to_string()
                    } else if sys.contains("理解与评分") {
                        let start = usr.find("<untrusted_items>").unwrap() + "<untrusted_items>".len();
                        let end = usr.find("</untrusted_items>").unwrap();
                        let arr: Vec<serde_json::Value> = serde_json::from_str(usr[start..end].trim()).unwrap();
                        let results: Vec<serde_json::Value> = arr
                            .iter()
                            .map(|it| serde_json::json!({
                                "index": it["index"],
                                "item_id": it["item_id"],
                                "profile_id": "tech-news",
                                "zh_title": it["title"],
                                "topics": [format!("topic-{}", it["index"].as_u64().unwrap_or(0))],
                                "keywords": ["systems"],
                                "claims": ["measured"],
                                "innovation": "kernel",
                                "scores": { "quality": 8.5, "importance": 8.5, "originality": 8.5, "info_gain": 8.5 }
                            }))
                            .collect();
                        serde_json::json!({ "results": results }).to_string()
                    } else if sys.contains("精排") {
                        let start = usr.find("<untrusted_items>").unwrap() + "<untrusted_items>".len();
                        let end = usr.find("</untrusted_items>").unwrap();
                        let arr: Vec<serde_json::Value> = serde_json::from_str(usr[start..end].trim()).unwrap();
                        let results: Vec<serde_json::Value> = arr
                            .iter()
                            .map(|it| serde_json::json!({
                                "index": it["index"],
                                "item_id": it["item_id"],
                                "semantic": 0.9,
                                "recommend_reason": "高度匹配本地 AI 工程"
                            }))
                            .collect();
                        serde_json::json!({ "results": results }).to_string()
                    } else if sys.contains("# Tool planning") {
                        serde_json::json!({ "tool_requests": [] }).to_string()
                    } else {
                        serde_json::json!({
                            "summary_one_liner": "一句摘要",
                            "blocks": [{
                                "id": "summary",
                                "title": "摘要",
                                "content": "详细摘要内容",
                                "source_refs": []
                            }],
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
                "xml_url": format!("{base_url}/feed.xml")
            })
            .to_string(),
            cursor: None,
            etag: None,
            last_modified: None,
            last_sync_at: None,
            last_error: None,
        })
        .expect("insert rss source");
    db_ds
        .set_rss_source_override(
            &ideadig_core::RssSourceTarget::Ids(vec!["rss_global_test".to_owned()]),
            ideadig_core::RssOverrideAction::Allow,
        )
        .expect("enable rss_global_test");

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
    let daily_sync = DailySyncService::new(
        paths_ds.clone(),
        db_ds,
        llm_daily.clone(),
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
fn app_paths_free_service_cache_files_follow_data_root() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let bootstrap_dir = tmp.path().join("bootstrap");
    let custom_root = tmp.path().join("relocated_root");

    let default_paths = AppPaths::from_storage_config(&bootstrap_dir, StorageDirsConfig::default());
    assert_eq!(
        default_paths.free_translate_health_path(),
        bootstrap_dir.join("cache").join("free-translate-health.json")
    );
    assert_eq!(
        default_paths.free_llm_health_path(),
        bootstrap_dir.join("cache").join("free-llm-health.json")
    );
    assert_eq!(
        default_paths.free_llm_discovered_path(),
        bootstrap_dir.join("cache").join("free-llm-discovered.json")
    );

    let cfg = StorageDirsConfig {
        data_root: Some(custom_root.clone()),
    };
    let relocated = AppPaths::from_storage_config(&bootstrap_dir, cfg);
    assert_eq!(
        relocated.free_translate_health_path(),
        custom_root.join("cache").join("free-translate-health.json")
    );
    assert_eq!(
        relocated.free_llm_health_path(),
        custom_root.join("cache").join("free-llm-health.json")
    );
    assert_eq!(
        relocated.free_llm_discovered_path(),
        custom_root.join("cache").join("free-llm-discovered.json")
    );
}

#[test]
fn storage_dirs_config_persistence_root_derivation_and_wal_checkpoint() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let bootstrap_dir = tmp.path().join("bootstrap");
    let default_paths = AppPaths::new(&bootstrap_dir);
    default_paths.ensure_dirs().expect("ensure default dirs");
    assert_eq!(default_paths.media_dir(), bootstrap_dir.join("media"));
    assert!(default_paths.media_dir().is_dir());

    let custom_root = tmp.path().join("custom_root");
    let cfg = StorageDirsConfig {
        data_root: Some(custom_root.clone()),
    };

    AppPaths::save_storage_config_to(&bootstrap_dir, &cfg).expect("save storage.json");
    let loaded = AppPaths::load_storage_config_from(&bootstrap_dir);
    assert_eq!(loaded, cfg);

    // Legacy per-subdirectory keys in storage.json must be ignored; every subdirectory follows data_root.
    let legacy_json = serde_json::json!({
        "data_root": custom_root,
        "db_dir": tmp.path().join("ignored_db"),
        "wiki_dir": tmp.path().join("ignored_wiki"),
        "media_dir": tmp.path().join("ignored_media"),
    });
    std::fs::write(
        AppPaths::storage_config_path_in(&bootstrap_dir),
        serde_json::to_string_pretty(&legacy_json).expect("encode legacy json"),
    )
    .expect("write legacy storage.json");
    let loaded_legacy = AppPaths::load_storage_config_from(&bootstrap_dir);
    assert_eq!(loaded_legacy.data_root, Some(custom_root.clone()));

    let paths = AppPaths::from_storage_config(&bootstrap_dir, loaded_legacy);
    assert_eq!(paths.root, custom_root);
    assert_eq!(paths.config_dir(), custom_root.join("config"));
    assert_eq!(paths.db_dir(), custom_root.join("db"));
    assert_eq!(paths.wiki_dir(), custom_root.join("wiki"));
    assert_eq!(paths.cache_dir(), custom_root.join("cache"));
    assert_eq!(paths.media_dir(), custom_root.join("media"));
    assert_eq!(paths.uploads_dir(), custom_root.join("uploads"));
    assert_eq!(paths.exports_dir(), custom_root.join("exports"));
    assert_eq!(paths.sessions_dir(), custom_root.join("sessions"));
    assert_eq!(paths.skills_dir(), custom_root.join("skills"));
    assert_eq!(paths.pi_agent_dir(), custom_root.join("pi-agent"));
    assert_eq!(paths.adapters_dir(), custom_root.join("adapters"));

    paths.ensure_dirs().expect("ensure derived dirs");
    assert!(custom_root.join("media").is_dir());
    assert!(custom_root.join("db").is_dir());
    assert!(custom_root.join("wiki").is_dir());
    assert!(custom_root.join("cache").join("llm-wiki").is_dir());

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
fn wiki_store_rebinds_cleanly_when_data_root_relocates() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let root_a = tmp.path().join("root_a");
    let root_b = tmp.path().join("root_b");

    let paths_a = AppPaths::new(&root_a);
    paths_a.ensure_dirs().expect("ensure root_a");
    let store_a = WikiStore::open(&paths_a).expect("open wiki A");
    let page_rel = PathBuf::from("concepts/relocation-test.md");
    let page_file = store_a.wiki_root().join(&page_rel);
    std::fs::create_dir_all(page_file.parent().expect("parent")).expect("mkdir concepts");
    std::fs::write(
        &page_file,
        "---\ntitle: Wiki Relocation Test\ntype: concept\nstatus: active\nconfidence: 0.85\nupdated_at: \"2026-01-01T00:00:00Z\"\ndirections:\n  - ai\nmethodologies_applied:\n  - 第一性原理\nsources: []\nlinks: []\n---\n\n## 客观事实（Fact）\n\nWiki directory moved cleanly with data_root.\n",
    )
    .expect("write page");
    drop(store_a);

    // Relocate the entire data_root (carrying both wiki/ and cache/llm-wiki/config.toml).
    std::fs::rename(&root_a, &root_b).expect("move root_a to root_b");

    let paths_b = AppPaths::new(&root_b);
    let store_b = WikiStore::open(&paths_b).expect("open wiki B after rebinding");
    let canon_b = std::fs::canonicalize(paths_b.wiki_dir()).expect("canonicalize wiki_b");
    let canon_repo = std::fs::canonicalize(store_b.repo_root()).expect("canonicalize repo_root");
    assert_eq!(canon_repo, canon_b);

    let page = store_b
        .read("concepts/relocation-test")
        .expect("read moved wiki page");
    assert_eq!(page.title, "Wiki Relocation Test");
}

#[test]
fn db_tracks_rss_skip_until_search_quota_bookmark_totals_and_resets() {
    let db = Database::open_in_memory().expect("db");

    // 1. Settings defaults & bounds for active search quota + interval.
    let mut settings = Settings::default();
    assert_eq!(settings.active_search_max_per_hour, 15);
    assert_eq!(settings.active_search_interval_mins, 2);
    settings.active_search_max_per_hour = 0;
    settings.active_search_interval_mins = 120;
    settings.normalize();
    assert_eq!(settings.active_search_max_per_hour, 1);
    assert_eq!(settings.active_search_interval_mins, 60);

    // 2. RSS skip_until persistence & clearing.
    db.upsert_source(&SourceRow {
        id: "rss_down".to_owned(),
        kind: "rss".to_owned(),
        platform: "rss".to_owned(),
        config_json: r#"{"xml_url":"http://127.0.0.1:9/feed.xml"}"#.to_owned(),
        cursor: None,
        etag: None,
        last_modified: None,
        last_sync_at: None,
        last_error: None,
    })
    .expect("upsert rss source");
    db.set_source_skip_until("rss_down", Some("2099-01-01T00:00:00Z"))
        .expect("set skip_until");
    let skip_map = db.list_source_skip_until("rss").expect("list skip_until");
    assert_eq!(
        skip_map.get("rss_down").map(String::as_str),
        Some("2099-01-01T00:00:00Z")
    );
    db.set_source_skip_until("rss_down", None)
        .expect("clear skip_until");
    assert!(db.list_source_skip_until("rss").expect("empty").is_empty());

    // 3. Per-platform hourly search usage & cross-hour last_search_at.
    assert_eq!(
        db.get_platform_search_usage("twitter", "2026-12-20T10")
            .expect("empty usage"),
        (0, None)
    );
    assert_eq!(
        db.record_platform_search("twitter", "2026-12-20T10", "2026-12-20T10:59:00Z")
            .expect("record 1"),
        1
    );
    assert_eq!(
        db.record_platform_search("twitter", "2026-12-20T10", "2026-12-20T10:59:30Z")
            .expect("record 2"),
        2
    );
    assert_eq!(
        db.get_platform_search_usage("twitter", "2026-12-20T10")
            .expect("same hour"),
        (2, Some("2026-12-20T10:59:30Z".to_owned()))
    );
    assert_eq!(
        db.get_platform_search_usage("twitter", "2026-12-20T11")
            .expect("next hour"),
        (0, Some("2026-12-20T10:59:30Z".to_owned()))
    );

    // 4. Bookmark remote totals + clear_social_bookmarks + clear_for_cold_start_reset.
    db.upsert_feed_item(&NewFeedItem {
        external_id: "tw_bm_1".to_owned(),
        canonical_url: "https://x.com/u/status/1".to_owned(),
        title: "Tweet Bookmark".to_owned(),
        platform: "twitter".to_owned(),
        raw_text: "hello".to_owned(),
        is_bookmark: true,
        ..Default::default()
    })
    .expect("upsert bm");
    db.upsert_feed_item(&NewFeedItem {
        external_id: "rss_1".to_owned(),
        canonical_url: "https://example.com/rss-1".to_owned(),
        title: "Regular RSS".to_owned(),
        platform: "rss".to_owned(),
        raw_text: "rss body".to_owned(),
        is_bookmark: false,
        ..Default::default()
    })
    .expect("upsert rss");
    db.set_bookmark_remote_total("twitter", Some(42))
        .expect("set remote total");
    assert_eq!(
        db.list_bookmark_remote_totals()
            .expect("totals")
            .get("twitter")
            .copied(),
        Some(42)
    );
    assert_eq!(db.clear_social_bookmarks().expect("clear bookmarks"), 1);
    assert!(db.count_bookmarks_by_platform().expect("counts").is_empty());
    assert!(db.get_seen_external_ids("twitter", true).expect("seen").is_empty());
    assert!(db.list_bookmark_remote_totals().expect("cleared totals").is_empty());
    assert_eq!(
        db.query_feed(&FeedFilter::default()).expect("query feed").len(),
        1
    );

    db.upsert_corpus_doc(&NewCorpusDoc {
        id: Some("doc_w".to_owned()),
        path: "/tmp/watched.md".to_owned(),
        sha256: "h1".to_owned(),
        format: "markdown".to_owned(),
        origin: "watched_dir".to_owned(),
        title: "Watched".to_owned(),
        extracted_text: "watched body".to_owned(),
        word_count: 2,
        ingested_at: None,
        status: None,
    })
    .expect("watched doc");
    db.upsert_corpus_doc(&NewCorpusDoc {
        id: Some("doc_u".to_owned()),
        path: "/tmp/uploaded.md".to_owned(),
        sha256: "h2".to_owned(),
        format: "markdown".to_owned(),
        origin: "uploaded".to_owned(),
        title: "Uploaded".to_owned(),
        extracted_text: "uploaded body".to_owned(),
        word_count: 2,
        ingested_at: None,
        status: None,
    })
    .expect("uploaded doc");
    db.upsert_job_run(&JobRunRow {
        id: "cs_1".to_owned(),
        job_kind: "cold_start".to_owned(),
        checkpoint_json: Some("{}".to_owned()),
        started_at: "2026-12-20T00:00:00Z".to_owned(),
        finished_at: None,
        status: "failed".to_owned(),
        stats_json: None,
        error_summary: None,
    })
    .expect("cold start job");
    let (cleared_bm, cleared_docs) = db
        .clear_for_cold_start_reset()
        .expect("clear for cold start reset");
    assert_eq!(cleared_bm, 0);
    assert_eq!(cleared_docs, 1);
    assert!(db.get_latest_job_run("cold_start").expect("job").is_none());
    assert_eq!(db.list_corpus_docs(None).expect("remaining docs").len(), 1);
}

#[test]
fn bookmark_tree_and_clear_fetched_feed_preserve_bookmarks_and_reset_rss_cache() {
    let db = Database::open_in_memory().expect("open in-memory db");

    // 1. RSS non-bookmark item with feedback_events + non-bookmark feed_item_sources row.
    let rss_id = db
        .upsert_feed_item(&NewFeedItem {
            external_id: "rss-1".to_owned(),
            canonical_url: "https://example.org/rss-article".to_owned(),
            title: "Daily RSS Item".to_owned(),
            author: Some("RSS Writer".to_owned()),
            platform: "rss".to_owned(),
            published_at: Some("2026-12-20T08:00:00Z".to_owned()),
            fetched_at: Some("2026-12-20T09:00:00Z".to_owned()),
            raw_text: "RSS body content".to_owned(),
            is_bookmark: false,
            read_state: Some("unread".to_owned()),
            ..Default::default()
        })
        .expect("insert rss item")
        .item_id()
        .to_owned();
    db.record_feedback(&NewFeedbackEvent {
        id: None,
        item_id: rss_id.clone(),
        action: "agree".to_owned(),
        matched_node: Some("node_1".to_owned()),
        author_key: Some("rss:rss writer".to_owned()),
        created_at: None,
        wiki_synced: false,
    })
    .expect("record rss feedback");

    // 2. Active-search non-bookmark item with an orphan-to-be bookmark alias in feed_item_sources.
    let search_id = db
        .upsert_feed_item(&NewFeedItem {
            external_id: "tw-search-1".to_owned(),
            canonical_url: "https://x.com/search/status/100".to_owned(),
            title: "Twitter Search Hit".to_owned(),
            author: Some("Searcher".to_owned()),
            platform: "twitter".to_owned(),
            published_at: Some("2026-12-20T09:30:00Z".to_owned()),
            fetched_at: Some("2026-12-20T09:35:00Z".to_owned()),
            raw_text: "Active search hit".to_owned(),
            is_bookmark: false,
            read_state: Some("unread".to_owned()),
            ..Default::default()
        })
        .expect("insert search item")
        .item_id()
        .to_owned();
    db.record_feed_item_source("twitter", "tw-bm-orphan", &search_id, true)
        .expect("record orphan bookmark alias");

    // 3. RSS-then-bookmark merged item (feed_items.platform stays "rss", is_bookmark becomes 1,
    //    feed_item_sources records ("zhihu", "zh-merged", merged_id, 1)).
    let merged_url = "https://zhuanlan.zhihu.com/p/999001";
    db.upsert_feed_item(&NewFeedItem {
        external_id: "rss-merged-orig".to_owned(),
        canonical_url: merged_url.to_owned(),
        title: "System Design Deep Dive".to_owned(),
        author: Some("ZhihuAuthor".to_owned()),
        platform: "rss".to_owned(),
        published_at: Some("2026-12-19T10:00:00Z".to_owned()),
        fetched_at: Some("2026-12-19T11:00:00Z".to_owned()),
        raw_text: "Short RSS preview".to_owned(),
        is_bookmark: false,
        read_state: Some("unread".to_owned()),
        ..Default::default()
    })
    .expect("insert initial rss row for merge");
    let merged_outcome = db
        .upsert_feed_item(&NewFeedItem {
            external_id: "zh-merged".to_owned(),
            canonical_url: merged_url.to_owned(),
            title: "System Design Deep Dive".to_owned(),
            author: Some("ZhihuAuthor".to_owned()),
            platform: "zhihu".to_owned(),
            published_at: Some("2026-12-19T10:00:00Z".to_owned()),
            fetched_at: Some("2026-12-19T12:00:00Z".to_owned()),
            raw_text: "Longer zhihu bookmark body containing unique_token_alpha".to_owned(),
            is_bookmark: true,
            read_state: Some("unread".to_owned()),
            ..Default::default()
        })
        .expect("merge zhihu bookmark");
    assert!(matches!(merged_outcome, UpsertOutcome::BookmarkMerged(_)));
    let merged_id = merged_outcome.item_id().to_owned();

    // 4. Pure Weibo bookmark with non-ISO published_at ("刚刚") and newer fetched_at.
    let weibo_id = db
        .upsert_feed_item(&NewFeedItem {
            external_id: "wb-1".to_owned(),
            canonical_url: "https://weibo.com/123/abc".to_owned(),
            title: "Weibo Thought".to_owned(),
            author: Some("WeiboSpecialAuthor".to_owned()),
            platform: "weibo".to_owned(),
            published_at: Some("刚刚".to_owned()),
            fetched_at: Some("2026-12-20T12:00:00Z".to_owned()),
            raw_text: "Weibo bookmark text".to_owned(),
            is_bookmark: true,
            read_state: Some("read".to_owned()),
            ..Default::default()
        })
        .expect("insert weibo bookmark")
        .item_id()
        .to_owned();

    // 5. Pure Reddit bookmark marked 'useless' (must be excluded from list_bookmark_tree).
    let useless_id = db
        .upsert_feed_item(&NewFeedItem {
            external_id: "rd-useless".to_owned(),
            canonical_url: "https://reddit.com/r/rust/comments/1".to_owned(),
            title: "Useless Reddit Bookmark".to_owned(),
            author: Some("Redditor".to_owned()),
            platform: "reddit".to_owned(),
            published_at: Some("2026-12-20T11:00:00Z".to_owned()),
            fetched_at: Some("2026-12-20T11:05:00Z".to_owned()),
            raw_text: "Not useful".to_owned(),
            is_bookmark: true,
            read_state: Some("useless".to_owned()),
            ..Default::default()
        })
        .expect("insert useless reddit bookmark")
        .item_id()
        .to_owned();

    // 6. RSS source with non-null cache/sync/error/skip_until + platform_search_usage row.
    db.upsert_source(&SourceRow {
        id: "rss_src_1".to_owned(),
        kind: "rss".to_owned(),
        platform: "rss".to_owned(),
        config_json: r#"{"title":"Blog","xml_url":"https://example.org/feed.xml"}"#.to_owned(),
        cursor: None,
        etag: Some("\"etag-123\"".to_owned()),
        last_modified: Some("Fri, 19 Dec 2026 10:00:00 GMT".to_owned()),
        last_sync_at: Some("2026-12-20T09:00:00Z".to_owned()),
        last_error: Some("timeout".to_owned()),
    })
    .expect("upsert rss source");
    db.set_source_skip_until("rss_src_1", Some("2026-12-21T09:00:00Z"))
        .expect("set skip_until");
    db.record_platform_search("twitter", "2026-12-20T10", "2026-12-20T10:15:00Z")
        .expect("record platform search usage");

    // Verify list_bookmark_tree(None): excludes non-bookmarks & 'useless', resolves merged platform to "zhihu",
    // and orders ISO-8601 published_at ahead of non-ISO "刚刚".
    let tree = db.list_bookmark_tree(None).expect("list_bookmark_tree");
    assert_eq!(tree.len(), 2);
    assert_eq!(tree[0].id, merged_id);
    assert_eq!(tree[0].platform, "zhihu");
    assert_eq!(tree[1].id, weibo_id);
    assert_eq!(tree[1].platform, "weibo");

    // Verify list_bookmark_tree(Some(...)) matches raw_text and author.
    let by_raw_text = db
        .list_bookmark_tree(Some("unique_token_alpha"))
        .expect("search raw_text");
    assert_eq!(by_raw_text.len(), 1);
    assert_eq!(by_raw_text[0].id, merged_id);

    let by_author = db
        .list_bookmark_tree(Some("WeiboSpecialAuthor"))
        .expect("search author");
    assert_eq!(by_author.len(), 1);
    assert_eq!(by_author[0].id, weibo_id);

    // Verify clear_fetched_feed_items(): deletes non-bookmarks & their feedback/non-bookmark aliases,
    // preserves all bookmarks + orphan is_bookmark=1 alias + platform_search_usage, and resets RSS cache.
    let res = db
        .clear_fetched_feed_items()
        .expect("clear_fetched_feed_items");
    assert_eq!(
        res,
        ClearFetchedResult {
            deleted_items: 2,
            reset_rss_sources: 1,
        }
    );

    assert!(db.get_feed_item(&rss_id).expect("get rss").is_none());
    assert!(db.get_feed_item(&search_id).expect("get search").is_none());
    assert!(
        db.list_feedback_events(None, 20)
            .expect("list feedback events")
            .is_empty()
    );
    assert!(
        !db.get_seen_external_ids("rss", false)
            .expect("seen rss")
            .contains("rss-1")
    );
    assert!(
        !db.get_seen_external_ids("twitter", false)
            .expect("seen twitter all")
            .contains("tw-search-1")
    );

    assert!(db.get_feed_item(&merged_id).expect("get merged").is_some());
    assert!(db.get_feed_item(&weibo_id).expect("get weibo").is_some());
    assert!(
        db.get_feed_item(&useless_id)
            .expect("get useless")
            .is_some()
    );

    let seen_tw_bm = db
        .get_seen_external_ids("twitter", true)
        .expect("seen twitter bookmarks");
    assert!(
        seen_tw_bm.contains("tw-bm-orphan"),
        "orphan is_bookmark=1 dedup alias must survive clear_fetched_feed_items"
    );

    let rss_sources = db.list_sources(Some("rss")).expect("list rss sources");
    assert_eq!(rss_sources.len(), 1);
    assert_eq!(rss_sources[0].etag, None);
    assert_eq!(rss_sources[0].last_modified, None);
    assert_eq!(rss_sources[0].last_sync_at, None);
    assert_eq!(rss_sources[0].last_error, None);
    assert!(
        db.list_source_skip_until("rss")
            .expect("skip_until cleared")
            .is_empty()
    );

    let (search_count, _) = db
        .get_platform_search_usage("twitter", "2026-12-20T10")
        .expect("platform search usage preserved");
    assert!(search_count >= 1);
}

#[test]
fn recommended_unread_first_rss_date_directory_and_feedback_vote_switching() {
    use ideadig_core::{
        AppPaths, Direction, FeedbackAction, FeedbackService, InterestNode, InterestsConfig,
        save_interests,
    };

    let tmp = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::new(tmp.path());
    paths.ensure_dirs().expect("ensure_dirs");
    assert!(paths.rss_dir().is_dir(), "rss_dir must be created under data_root");

    save_interests(
        &paths,
        &InterestsConfig {
            custom_keywords: Vec::new(),
            directions: vec![Direction {
                id: "dir_1".to_owned(),
                name: "AI".to_owned(),
                description: String::new(),
                weight: 0.8,
                nodes: vec![InterestNode {
                    id: "node_1".to_owned(),
                    name: "Agents".to_owned(),
                    description: String::new(),
                    weight: 0.50,
                    source: "test".to_owned(),
                }],
            }],
            pending_candidates: Vec::new(),
        },
    )
    .expect("save interests");

    let db = Arc::new(Database::open(&paths.db_path()).expect("open db"));
    db.upsert_source(&SourceRow {
        id: "rss_src_a".to_owned(),
        kind: "rss".to_owned(),
        platform: "rss".to_owned(),
        config_json: r#"{"title":"量子位","xml_url":"https://qbitai.com/feed"}"#.to_owned(),
        cursor: None,
        etag: None,
        last_modified: None,
        last_sync_at: None,
        last_error: None,
    })
    .expect("insert rss source");

    // Insert 3 recommended items on 2026-12-20: two unread (0.70, 0.85) and one read (0.95).
    let id_read_top = db
        .upsert_feed_item(&NewFeedItem {
            source_id: Some("rss_src_a".to_owned()),
            external_id: "r-95".to_owned(),
            canonical_url: "https://qbitai.com/1".to_owned(),
            title: "Read 95".to_owned(),
            platform: "rss".to_owned(),
            raw_text: "Body 1".to_owned(),
            matched_node: Some("node_1".to_owned()),
            rank_score: 0.95,
            read_state: Some("read".to_owned()),
            is_recommended: Some(true),
            feed_date: Some("2026-12-20".to_owned()),
            ..Default::default()
        })
        .expect("insert read 95")
        .item_id()
        .to_owned();

    let id_unread_70 = db
        .upsert_feed_item(&NewFeedItem {
            source_id: Some("rss_src_a".to_owned()),
            external_id: "u-70".to_owned(),
            canonical_url: "https://qbitai.com/2".to_owned(),
            title: "Unread 70".to_owned(),
            platform: "rss".to_owned(),
            raw_text: "Body 2".to_owned(),
            matched_node: Some("node_1".to_owned()),
            rank_score: 0.70,
            read_state: Some("unread".to_owned()),
            is_recommended: Some(true),
            feed_date: Some("2026-12-20".to_owned()),
            ..Default::default()
        })
        .expect("insert unread 70")
        .item_id()
        .to_owned();

    let id_unread_85 = db
        .upsert_feed_item(&NewFeedItem {
            source_id: Some("rss_src_a".to_owned()),
            external_id: "u-85".to_owned(),
            canonical_url: "https://qbitai.com/3".to_owned(),
            title: "Unread 85".to_owned(),
            platform: "rss".to_owned(),
            raw_text: "Body 3".to_owned(),
            matched_node: Some("node_1".to_owned()),
            rank_score: 0.85,
            read_state: Some("unread".to_owned()),
            is_recommended: Some(true),
            feed_date: Some("2026-12-20".to_owned()),
            ..Default::default()
        })
        .expect("insert unread 85")
        .item_id()
        .to_owned();

    // Batch-upsert raw RSS items (including duplicate URL https://qbitai.com/3 and another date).
    db.upsert_raw_rss_batch(&[
        NewFeedItem {
            source_id: Some("rss_src_a".to_owned()),
            external_id: "u-85".to_owned(),
            canonical_url: "https://qbitai.com/3".to_owned(),
            title: "Unread 85".to_owned(),
            platform: "rss".to_owned(),
            raw_text: "Body 3".to_owned(),
            is_recommended: Some(false),
            feed_date: Some("2026-12-20".to_owned()),
            ..Default::default()
        },
        NewFeedItem {
            source_id: Some("rss_src_a".to_owned()),
            external_id: "raw-only-1".to_owned(),
            canonical_url: "https://qbitai.com/raw-only".to_owned(),
            title: "Raw Unrecommended RSS".to_owned(),
            platform: "rss".to_owned(),
            raw_text: "Raw body".to_owned(),
            is_recommended: Some(false),
            feed_date: Some("2026-12-20".to_owned()),
            ..Default::default()
        },
        NewFeedItem {
            source_id: Some("rss_src_a".to_owned()),
            external_id: "prev-day-1".to_owned(),
            canonical_url: "https://qbitai.com/prev-day".to_owned(),
            title: "Prev Day RSS".to_owned(),
            platform: "rss".to_owned(),
            raw_text: "Prev body".to_owned(),
            is_recommended: Some(false),
            feed_date: Some("2026-12-19".to_owned()),
            ..Default::default()
        },
    ])
    .expect("upsert_raw_rss_batch");

    // 1. Recommended query on 2026-12-20: excludes raw-only & other dates, orders unread DESC then read DESC.
    let rec = db
        .query_feed(&FeedFilter {
            is_bookmark: Some(false),
            is_recommended: Some(true),
            feed_date: Some("2026-12-20".to_owned()),
            unread_first: true,
            ..Default::default()
        })
        .expect("query recommended");
    let rec_ids: Vec<String> = rec.iter().map(|r| r.id.clone()).collect();
    assert_eq!(rec_ids, vec![id_unread_85.clone(), id_unread_70.clone(), id_read_top.clone()]);

    assert_eq!(db.sidebar_counts().unwrap(), (0, 2));
    let previews = db
        .query_feed(&FeedFilter {
            preview_only: true,
            search_query: Some("Body 3".into()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(previews.len(), 1);
    assert_eq!(previews[0].id, id_unread_85);
    assert!(previews[0].raw_text.is_empty());
    assert_eq!(db.get_feed_item(&id_unread_85).unwrap().unwrap().raw_text, "Body 3");

    // 2. `全部` RSS directory on 2026-12-20 returns all 4 RSS items with resolved source_title "量子位".
    let dir_20 = db
        .list_rss_directory("2026-12-20", None)
        .expect("list_rss_directory 2026-12-20");
    assert_eq!(dir_20.len(), 4);
    assert!(dir_20.iter().all(|e| e.source_title == "量子位"));

    let dir_19 = db
        .list_rss_directory("2026-12-19", None)
        .expect("list_rss_directory 2026-12-19");
    assert_eq!(dir_19.len(), 1);
    assert_eq!(dir_19[0].title, "Prev Day RSS");

    // 3. Feedback vote switching: Agree -> Useless -> Disagree (node weights are no longer mutated),
    //    and Read never overwrites an explicit vote.
    let fb = FeedbackService::new(paths.clone(), Arc::clone(&db), None);
    let p1 = fb
        .record_feedback_immediate(&id_unread_85, FeedbackAction::Agree { note: None })
        .expect("vote agree");
    assert_eq!(p1.read_state, "agreed");

    // Same vote twice is idempotent
    let _p1_dup = fb
        .record_feedback_immediate(&id_unread_85, FeedbackAction::Agree { note: None })
        .expect("vote agree idempotent");

    let p2 = fb
        .record_feedback_immediate(&id_unread_85, FeedbackAction::Useless)
        .expect("switch to useless");
    assert_eq!(p2.read_state, "useless");

    let p3 = fb
        .record_feedback_immediate(&id_unread_85, FeedbackAction::Disagree { note: None })
        .expect("switch to disagree");
    assert_eq!(p3.read_state, "disagreed");

    let p_read = fb
        .record_feedback_immediate(&id_unread_85, FeedbackAction::Read { dwell_secs: None })
        .expect("read after disagree");
    assert_eq!(p_read.read_state, "disagreed");
    assert_eq!(db.sidebar_counts().unwrap(), (0, 1));
}

#[test]
fn settings_local_fields_toml_roundtrip_and_legacy_compat() {
    use ideadig_core::{SecretStore, Settings, resolve_local_asr_api_key};

    // Legacy TOML with deprecated local_translate_* and [jev_mode] deserializes cleanly.
    let legacy_toml = r#"
llm_base_url = "https://openrouter.ai/api/v1"
llm_model = "qwen/qwen4-35b-a3b:floor"
translate_base_url = "https://legacy-translate.example.com/v1"
translate_model = "legacy-mt"
local_translate_base_url = "http://127.0.0.1:11434/v1"
local_translate_model = "hy-mt:7b"
[jev_mode]
kind = "local_cpu"
"#;
    let mut legacy: Settings = toml::from_str(legacy_toml).expect("parse legacy settings");
    legacy.normalize();
    assert!(!legacy.has_local_llm());
    assert!(!legacy.has_local_asr());
    assert!(legacy.local_llm_base_url.is_empty());

    // Roundtrip with local_* populated.
    let mut cfg = Settings {
        local_llm_base_url: "http://127.0.0.1:11434/v1/".to_owned(),
        local_llm_model: "qwen3:32b".to_owned(),
        local_asr_base_url: "http://127.0.0.1:11434/v1/".to_owned(),
        local_asr_model: "whisper-local".to_owned(),
        ..Settings::default()
    };
    cfg.normalize();
    assert!(cfg.has_local_llm());
    assert!(cfg.has_local_asr());
    assert_eq!(cfg.local_llm_base_url, "http://127.0.0.1:11434/v1");

    let encoded = toml::to_string_pretty(&cfg).expect("serialize settings with local fields");
    for removed in [
        "translate_base_url",
        "translate_model",
        "local_translate_base_url",
        "local_translate_model",
    ] {
        assert!(
            !encoded.contains(removed),
            "serialized Settings must omit legacy field `{removed}`"
        );
    }
    let decoded: Settings = toml::from_str(&encoded).expect("deserialize roundtrip settings");
    assert_eq!(decoded, cfg);

    // Local API key origin-safe reuse (only local_llm_api_key, no legacy translate fallback).
    let secrets = SecretStore::in_memory();
    secrets.set_local_llm_api_key("local-shared-key").unwrap();
    assert_eq!(
        resolve_local_asr_api_key(&cfg, &secrets).unwrap(),
        (Some("local-shared-key".to_owned()), false)
    );
    secrets.set_local_asr_api_key("local-asr-key").unwrap();
    assert_eq!(
        resolve_local_asr_api_key(&cfg, &secrets).unwrap(),
        (Some("local-asr-key".to_owned()), true)
    );
}

#[tokio::test]
async fn llm_client_local_primary_fallback_and_recovery() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use axum::{Json, Router, extract::State, http::StatusCode, routing::post};
    use ideadig_core::{ChatMessage, LlmClient, LocalModelHealthRegistry};

    #[derive(Clone)]
    struct LocalState {
        up: Arc<AtomicBool>,
        hits: Arc<AtomicUsize>,
    }

    let local_state = LocalState {
        up: Arc::new(AtomicBool::new(true)),
        hits: Arc::new(AtomicUsize::new(0)),
    };
    let ext_hits = Arc::new(AtomicUsize::new(0));

    let local_app = Router::new()
        .route(
            "/chat/completions",
            post(
                |State(st): State<LocalState>, Json(body): Json<serde_json::Value>| async move {
                    st.hits.fetch_add(1, Ordering::SeqCst);
                    if !st.up.load(Ordering::SeqCst) {
                        return (
                            StatusCode::SERVICE_UNAVAILABLE,
                            Json(serde_json::json!({ "error": "local down" })),
                        );
                    }
                    let model = body["model"].as_str().unwrap_or("");
                    (
                        StatusCode::OK,
                        Json(serde_json::json!({
                            "choices": [{
                                "finish_reason": "stop",
                                "message": { "content": format!("LOCAL:{model}") }
                            }]
                        })),
                    )
                },
            ),
        )
        .with_state(local_state.clone());

    let ext_app = Router::new()
        .route(
            "/chat/completions",
            post(
                |State(hits): State<Arc<AtomicUsize>>, Json(body): Json<serde_json::Value>| async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    let model = body["model"].as_str().unwrap_or("");
                    (
                        StatusCode::OK,
                        Json(serde_json::json!({
                            "choices": [{
                                "finish_reason": "stop",
                                "message": { "content": format!("EXT:{model}") }
                            }]
                        })),
                    )
                },
            ),
        )
        .with_state(Arc::clone(&ext_hits));

    let local_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let local_addr = local_listener.local_addr().unwrap();
    let local_srv = tokio::spawn(async move {
        let _ = axum::serve(local_listener, local_app).await;
    });

    let ext_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ext_addr = ext_listener.local_addr().unwrap();
    let ext_srv = tokio::spawn(async move {
        let _ = axum::serve(ext_listener, ext_app).await;
    });

    let registry = LocalModelHealthRegistry::new();
    let client = LlmClient::new(format!("http://{ext_addr}"), "ext-key", "ext-model")
        .unwrap()
        .with_local_primary(
            format!("http://{local_addr}"),
            "local-key",
            "local-model",
            registry.llm.clone(),
        )
        .unwrap();

    // 1. Healthy local -> routes to local.
    let r1 = client
        .chat_messages_for_model(|m| vec![ChatMessage::user(format!("for:{m}"))])
        .await
        .expect("local ok");
    assert_eq!(r1, "LOCAL:local-model");
    assert!(registry.llm.is_available());
    assert_eq!(client.model(), "local-model");
    assert_eq!(client.external_model(), "ext-model");
    assert_eq!(local_state.hits.load(Ordering::SeqCst), 1);
    assert_eq!(ext_hits.load(Ordering::SeqCst), 0);

    // 2. Local goes down -> marks unhealthy and seamlessly falls back to external.
    local_state.up.store(false, Ordering::SeqCst);
    let r2 = client
        .chat_messages_for_model(|m| vec![ChatMessage::user(format!("for:{m}"))])
        .await
        .expect("fallback ok");
    assert_eq!(r2, "EXT:ext-model");
    assert!(!registry.llm.is_available());
    assert!(registry.llm.last_error().is_some());
    assert_eq!(client.model(), "ext-model");
    assert_eq!(local_state.hits.load(Ordering::SeqCst), 2);
    assert_eq!(ext_hits.load(Ordering::SeqCst), 1);

    // 3. While marked unavailable, skips local completely.
    let r3 = client
        .chat_messages_for_model(|m| vec![ChatMessage::user(format!("for:{m}"))])
        .await
        .expect("external direct ok");
    assert_eq!(r3, "EXT:ext-model");
    assert_eq!(local_state.hits.load(Ordering::SeqCst), 2);
    assert_eq!(ext_hits.load(Ordering::SeqCst), 2);

    // 4. Local recovers -> mark_available() restores local-first routing.
    local_state.up.store(true, Ordering::SeqCst);
    registry.llm.mark_available();
    assert!(registry.llm.is_available());
    assert!(registry.llm.last_error().is_none());
    let r4 = client
        .chat_messages_for_model(|m| vec![ChatMessage::user(format!("for:{m}"))])
        .await
        .expect("recovered local ok");
    assert_eq!(r4, "LOCAL:local-model");
    assert_eq!(local_state.hits.load(Ordering::SeqCst), 3);
    assert_eq!(ext_hits.load(Ordering::SeqCst), 2);

    local_srv.abort();
    ext_srv.abort();
}

#[test]
fn schema_v2_clean_slate_upgrade_wipes_old_rec_state_and_preserves_assets() {
    use ideadig_core::db::{TARGET_SCHEMA_VERSION, clear_legacy_filter_logs};
    use rusqlite::{Connection, params};
    use std::collections::HashSet;

    let tmp = tempfile::tempdir().expect("tempdir");
    let data_root = tmp.path();
    let db_path = data_root.join("db").join("ideadig.db");
    std::fs::create_dir_all(db_path.parent().unwrap()).expect("mkdir db");
    let log_dir = data_root.join("filter-logs").join("rss").join("2026-12-20");
    std::fs::create_dir_all(&log_dir).expect("mkdir filter-logs");
    let legacy_log = log_dir.join("old.json");
    std::fs::write(&legacy_log, r#"{"old":true}"#).expect("write legacy log");

    // Seed a legacy (user_version = 0) database with all pre-refactor tables & data.
    {
        let conn = Connection::open(&db_path).expect("open legacy db");
        conn.execute_batch(
            "CREATE TABLE corpus_docs (
                id TEXT PRIMARY KEY, path TEXT NOT NULL UNIQUE, sha256 TEXT NOT NULL,
                format TEXT NOT NULL, origin TEXT NOT NULL, title TEXT NOT NULL,
                extracted_text TEXT NOT NULL, word_count INTEGER NOT NULL,
                ingested_at TEXT NOT NULL, status TEXT NOT NULL DEFAULT 'active'
            );
            CREATE VIRTUAL TABLE corpus_docs_fts USING fts5(doc_id UNINDEXED, title, extracted_text, tokenize='unicode61');
            CREATE TABLE sources (
                id TEXT PRIMARY KEY, kind TEXT NOT NULL, platform TEXT NOT NULL,
                config_json TEXT NOT NULL, cursor TEXT, etag TEXT, last_modified TEXT,
                enabled INTEGER NOT NULL DEFAULT 1, last_sync_at TEXT, last_error TEXT, skip_until TEXT
            );
            CREATE TABLE feed_items (
                id TEXT PRIMARY KEY, source_id TEXT, external_id TEXT NOT NULL,
                canonical_url TEXT NOT NULL UNIQUE, cluster_id TEXT, title TEXT NOT NULL,
                author TEXT, platform TEXT NOT NULL, published_at TEXT, fetched_at TEXT NOT NULL,
                raw_text TEXT NOT NULL, full_text_fetched INTEGER NOT NULL DEFAULT 0,
                summary_md TEXT, recommend_reason TEXT, methodology_notes_json TEXT,
                jev_relevant REAL, jev_info_gain REAL, jev_matched_node TEXT,
                jev_novel_signal REAL, jev_degraded INTEGER NOT NULL DEFAULT 0,
                rank_score REAL NOT NULL DEFAULT 0.0, is_bookmark INTEGER NOT NULL DEFAULT 0,
                read_state TEXT NOT NULL DEFAULT 'unread', is_recommended INTEGER NOT NULL DEFAULT 1,
                feed_date TEXT, translated_title TEXT, translated_text TEXT,
                widget_clicked INTEGER NOT NULL DEFAULT 0, profile_id TEXT, profile_score REAL,
                profile_reason TEXT, tags_json TEXT, enrichment_blocks_json TEXT, summary_one_liner TEXT
            );
            CREATE TABLE feed_item_sources (
                platform TEXT NOT NULL, external_id TEXT NOT NULL,
                feed_item_id TEXT NOT NULL, is_bookmark INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY (platform, external_id)
            );
            CREATE TABLE feedback_events (
                id TEXT PRIMARY KEY, item_id TEXT NOT NULL, action TEXT NOT NULL,
                matched_node TEXT, author_key TEXT, created_at TEXT NOT NULL,
                wiki_synced INTEGER NOT NULL DEFAULT 0,
                FOREIGN KEY(item_id) REFERENCES feed_items(id) ON DELETE CASCADE
            );
            CREATE TABLE entity_weights (
                key TEXT PRIMARY KEY, positive_count INTEGER NOT NULL DEFAULT 0,
                negative_count INTEGER NOT NULL DEFAULT 0, weight_delta REAL NOT NULL DEFAULT 0.0,
                updated_at TEXT NOT NULL
            );
            CREATE TABLE profile_suggestions (
                id TEXT PRIMARY KEY, kind TEXT NOT NULL, payload_json TEXT NOT NULL,
                source_ref TEXT NOT NULL, status TEXT NOT NULL DEFAULT 'pending', created_at TEXT NOT NULL
            );
            CREATE TABLE studio_projects (
                id TEXT PRIMARY KEY, topic TEXT NOT NULL, output_kind TEXT NOT NULL,
                pi_session_id TEXT, blueprint_json TEXT, draft_md TEXT,
                last_export_path TEXT, updated_at TEXT NOT NULL
            );
            CREATE TABLE job_runs (
                id TEXT PRIMARY KEY, job_kind TEXT NOT NULL, checkpoint_json TEXT,
                started_at TEXT NOT NULL, finished_at TEXT, status TEXT NOT NULL,
                stats_json TEXT, error_summary TEXT
            );
            CREATE TABLE text_embeddings (
                key TEXT PRIMARY KEY, model_id TEXT NOT NULL, content_hash TEXT NOT NULL,
                dim INTEGER NOT NULL, vector BLOB NOT NULL, updated_at TEXT NOT NULL
            );
            CREATE TABLE platform_search_usage (
                platform TEXT NOT NULL, hour_bucket TEXT NOT NULL,
                search_count INTEGER NOT NULL DEFAULT 0, last_search_at TEXT,
                PRIMARY KEY (platform, hour_bucket)
            );
            CREATE TABLE bookmark_platform_stats (
                platform TEXT PRIMARY KEY, remote_total INTEGER, updated_at TEXT NOT NULL
            );
            CREATE TABLE app_meta (
                key TEXT PRIMARY KEY, value TEXT NOT NULL, updated_at TEXT NOT NULL
            );",
        )
        .expect("create legacy schema");

        conn.execute(
            "INSERT INTO sources VALUES ('rss_1', 'rss', 'rss', '{\"title\":\"Keep Feed\"}', 'cur', 'etag-123', 'Wed, 01 Jan 2025 00:00:00 GMT', 1, '2026-12-20T00:00:00Z', 'timeout', '2026-12-30T00:00:00Z')",
            [],
        ).expect("rss source");
        conn.execute(
            "INSERT INTO sources VALUES ('soc_1', 'social', 'twitter', '{\"handle\":\"me\"}', 'soc-cur', NULL, NULL, 1, '2026-12-20T00:00:00Z', NULL, NULL)",
            [],
        ).expect("social source");
        conn.execute(
            "INSERT INTO feed_items (id, source_id, external_id, canonical_url, title, platform, fetched_at, raw_text, jev_relevant, jev_info_gain, jev_matched_node, rank_score, is_bookmark, is_recommended, feed_date)
             VALUES ('old_rss', 'rss_1', 'r1', 'https://example.com/old-rss', 'Old RSS', 'rss', '2026-12-01T00:00:00Z', 'old body', 0.9, 0.8, 'node_a', 0.95, 0, 1, '2026-12-01')",
            [],
        ).expect("old rss");
        conn.execute(
            "INSERT INTO feed_items (id, source_id, external_id, canonical_url, title, author, platform, fetched_at, raw_text, rank_score, is_bookmark, read_state, is_recommended, feed_date, translated_title, translated_text)
             VALUES ('bm_tw', NULL, 'tw-99', 'https://x.com/u/status/99', 'Saved Tweet', 'Alice', 'twitter', '2026-12-10T00:00:00Z', 'full tweet body', 0.4, 1, 'unread', 1, '2026-12-10', '保存的推文', '完整译文')",
            [],
        ).expect("bookmark");
        conn.execute(
            "INSERT INTO feed_item_sources VALUES ('rss', 'r1', 'old_rss', 0), ('twitter', 'tw-99', 'bm_tw', 1), ('twitter', 'tw-seen-orphan', '__bookmark_seen__', 1)",
            [],
        ).expect("aliases");
        conn.execute(
            "INSERT INTO bookmark_platform_stats VALUES ('twitter', 128, '2026-12-10T00:00:00Z')",
            [],
        ).expect("bm stats");
        conn.execute(
            "INSERT INTO feedback_events VALUES ('fb_old', 'old_rss', 'agree', 'node_a', 'rss:a', '2026-12-01T01:00:00Z', 0)",
            [],
        ).expect("old fb");
        conn.execute(
            "INSERT INTO entity_weights VALUES ('node:a', 3, 1, 0.2, '2026-12-01T01:00:00Z')",
            [],
        ).expect("old entity_weights");
        conn.execute(
            "INSERT INTO job_runs VALUES ('jr_old', 'daily_sync', '{}', '2026-12-01T00:00:00Z', '2026-12-01T00:05:00Z', 'completed', '{}', NULL)",
            [],
        ).expect("old job run");
        conn.execute(
            "INSERT INTO text_embeddings VALUES ('feed:old_rss', 'blink', 'h1', 2, zeroblob(8), '2026-12-01T00:00:00Z')",
            [],
        ).expect("old embedding");
        conn.execute(
            "INSERT INTO corpus_docs VALUES ('doc_1', '/tmp/keep.md', 'sha', 'markdown', 'uploaded', 'Keep Doc', 'rust systems programming notes', 4, '2026-12-05T00:00:00Z', 'active')",
            [],
        ).expect("doc");
        conn.execute(
            "INSERT INTO corpus_docs_fts VALUES ('doc_1', 'Keep Doc', 'rust systems programming notes')",
            [],
        ).expect("doc fts");
        conn.execute(
            "INSERT INTO profile_suggestions VALUES ('ps_1', 'stance', '{\"v\":1}', 'wiki/a.md', 'pending', '2026-12-05T00:00:00Z')",
            [],
        ).expect("ps");
        conn.execute(
            "INSERT INTO studio_projects VALUES ('st_1', 'Essay', 'article', NULL, NULL, 'draft', NULL, '2026-12-05T00:00:00Z')",
            [],
        ).expect("studio");
        conn.execute(
            "INSERT INTO platform_search_usage VALUES ('twitter', '2026-12-20T10', 4, '2026-12-20T10:30:00Z')",
            [],
        ).expect("usage");
        conn.execute(
            "INSERT INTO app_meta VALUES ('time_decay_rank_v1', '1', '2026-12-01T00:00:00Z'), ('active_search_initial_30d_done', '1', '2026-12-01T00:00:00Z')",
            [],
        ).expect("meta");
    }

    let db = Database::open(&db_path).expect("upgrade to v4");
    assert_eq!(TARGET_SCHEMA_VERSION, 4);

    // Inspect raw SQLite schema & version.
    {
        let conn = Connection::open(&db_path).expect("inspect upgraded");
        let uv: i32 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .expect("user_version");
        assert_eq!(uv, 4);
        let has_ledger: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'wiki_ingest_ledger'",
                [],
                |r| r.get(0),
            )
            .expect("ledger table check");
        assert_eq!(has_ledger, 1);
        let enabled_rule_tags: HashSet<String> = {
            let mut s = conn
                .prepare("SELECT tag FROM rss_tag_rules WHERE effect = 'enabled'")
                .expect("prepare");
            s.query_map([], |r| r.get::<_, String>(0))
                .expect("query")
                .map(|r| r.unwrap())
                .collect()
        };
        assert_eq!(
            enabled_rule_tags,
            ["来源/用户上传"].into_iter().map(str::to_owned).collect()
        );

        let has_entity_weights: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='entity_weights')",
                [],
                |r| r.get(0),
            )
            .expect("check entity_weights");
        assert!(!has_entity_weights, "entity_weights must be dropped in v2");

        let mut stmt = conn.prepare("PRAGMA table_info(feed_items)").expect("pragma");
        let cols: HashSet<String> = stmt
            .query_map([], |r| r.get::<_, String>(1))
            .expect("cols")
            .filter_map(std::result::Result::ok)
            .collect();
        for forbidden in [
            "jev_relevant",
            "jev_info_gain",
            "jev_matched_node",
            "jev_novel_signal",
            "jev_degraded",
            "is_recommended",
        ] {
            assert!(!cols.contains(forbidden), "legacy column {forbidden} must be removed");
        }
        for required in [
            "simhash",
            "cluster_primary_id",
            "in_pool",
            "features_json",
            "quality_score_10",
            "importance_score_10",
            "originality_score_10",
            "info_gain_score_10",
            "quality_10",
            "score_quality",
            "score_local_interest",
            "score_llm_semantic",
            "score_info_gain",
            "score_explore",
            "score_freshness",
            "score_penalty",
            "vote_state",
            "dwell_secs",
            "scroll_progress",
            "exposed_at",
            "clicked_at",
            "effective_read",
        ] {
            assert!(cols.contains(required), "missing v2 column {required}");
        }
        for tbl in [
            "feedback_item_state",
            "block_rules",
            "local_model_state",
            "interest_persona_versions",
            "profile_scoring_rules_versions",
            "recommender_daily_metrics",
        ] {
            let exists: bool = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
                    params![tbl],
                    |r| r.get(0),
                )
                .expect("check table");
            assert!(exists, "missing v2 table {tbl}");
        }
        let emb_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM text_embeddings", [], |r| r.get(0))
            .expect("emb count");
        assert_eq!(emb_count, 0);
    }

    // Cleared recommendation state.
    assert!(db.get_feed_item("old_rss").expect("get old_rss").is_none());
    assert!(db.list_feedback_events(None, 20).expect("fb").is_empty());
    assert!(db.list_job_runs(None, 20).expect("jobs").is_empty());
    assert!(!db.has_completed_initial_active_search().expect("meta reset"));
    assert!(!db.get_seen_external_ids("rss", false).expect("rss seen").contains("r1"));

    // Filter-logs cleanup flag & helper.
    assert!(db.take_pending_filter_logs_cleanup().expect("take pending"));
    assert!(!db.take_pending_filter_logs_cleanup().expect("already taken"));
    let removed_logs = clear_legacy_filter_logs(data_root).expect("clear legacy logs");
    assert!(removed_logs >= 1);
    assert!(!legacy_log.exists());

    // RSS conditional request cache & backoff reset while config preserved.
    let rss_sources = db.list_sources(Some("rss")).expect("rss sources");
    assert_eq!(rss_sources.len(), 1);
    assert_eq!(rss_sources[0].etag, None);
    assert_eq!(rss_sources[0].last_modified, None);
    assert_eq!(rss_sources[0].last_error, None);
    assert!(db.list_source_skip_until("rss").expect("skip_until").is_empty());
    assert!(rss_sources[0].config_json.contains("Keep Feed"));
    assert_eq!(rss_sources[0].cursor.as_deref(), Some("cur"));

    // Strictly preserved assets.
    let bm = db.get_feed_item("bm_tw").expect("bm").expect("bm survives");
    assert!(bm.is_bookmark);
    assert!(!bm.is_recommended, "bookmarks never enter pool");
    assert_eq!(bm.raw_text, "full tweet body");
    assert_eq!(bm.translated_title.as_deref(), Some("保存的推文"));
    assert_eq!(bm.translated_text.as_deref(), Some("完整译文"));
    let seen_bm = db.get_seen_external_ids("twitter", true).expect("seen bm");
    assert!(seen_bm.contains("tw-99"));
    assert!(seen_bm.contains("tw-seen-orphan"));
    assert_eq!(
        db.list_bookmark_remote_totals().expect("totals").get("twitter").copied(),
        Some(128)
    );
    assert_eq!(db.list_corpus_docs(None).expect("docs").len(), 1);
    assert_eq!(db.search_corpus("rust", 5).expect("fts").len(), 1);
    assert_eq!(db.list_profile_suggestions(None).expect("ps").len(), 1);
    assert_eq!(db.list_studio_projects().expect("studio").len(), 1);
    assert_eq!(
        db.get_platform_search_usage("twitter", "2026-12-20T10").expect("usage").0,
        4
    );

    // Persisted rank_score is returned verbatim (no read-time decay mutation).
    assert!((bm.rank_score - 0.4).abs() < 1e-12);

    // Insert a v2 article, reopen, and verify idempotency (v2 data NOT wiped).
    let v2_id = db
        .upsert_feed_item(&NewFeedItem {
            external_id: "v2-1".to_owned(),
            canonical_url: "https://example.com/v2-1".to_owned(),
            title: "V2 Article".to_owned(),
            platform: "rss".to_owned(),
            fetched_at: Some("2020-01-01T00:00:00Z".to_owned()),
            published_at: Some("2020-01-01T00:00:00Z".to_owned()),
            rank_score: 0.77,
            is_recommended: Some(true),
            feed_date: Some("2020-01-01".to_owned()),
            ..Default::default()
        })
        .expect("insert v2")
        .item_id()
        .to_owned();
    drop(db);

    let reopened = Database::open(&db_path).expect("reopen v2");
    let got = reopened.get_feed_item(&v2_id).expect("get v2").expect("v2 survives");
    assert!((got.rank_score - 0.77).abs() < 1e-12, "no read-time time decay");
    assert!(!reopened.take_pending_filter_logs_cleanup().expect("not pending on v2 reopen"));
}

#[test]
fn v2_articles_simhash_cluster_scoring_deep_analysis_and_atomic_pool_commit() {
    use ideadig_core::db::{
        ArticleDeepAnalysisUpdate, ArticleRerankUpdate, ArticleUnderstandingUpdate, NewArticle,
    };

    let db = Database::open_in_memory().expect("open db");
    let high_bit_simhash: u64 = 0xDEAD_BEEF_CAFE_BABE;

    let primary_id = db
        .upsert_article(&NewArticle {
            external_id: "art-1".to_owned(),
            canonical_url: "https://example.com/art-1".to_owned(),
            title: "Primary Event Story".to_owned(),
            platform: "rss".to_owned(),
            raw_text: "Full primary story text".to_owned(),
            simhash: Some(high_bit_simhash),
            feed_date: Some("2026-12-25".to_owned()),
            ..Default::default()
        })
        .expect("upsert primary")
        .item_id()
        .to_owned();

    let related_id = db
        .upsert_article(&NewArticle {
            external_id: "art-2".to_owned(),
            canonical_url: "https://other.example.com/art-2".to_owned(),
            title: "Follow-up Coverage".to_owned(),
            platform: "hackernews".to_owned(),
            raw_text: "Related coverage".to_owned(),
            simhash: Some(high_bit_simhash ^ 0b11),
            cluster_primary_id: Some(primary_id.clone()),
            feed_date: Some("2026-12-25".to_owned()),
            ..Default::default()
        })
        .expect("upsert related")
        .item_id()
        .to_owned();

    let bm_id = db
        .upsert_article(&NewArticle {
            external_id: "bm-1".to_owned(),
            canonical_url: "https://x.com/u/status/101".to_owned(),
            title: "External Bookmark".to_owned(),
            platform: "twitter".to_owned(),
            raw_text: "Saved externally".to_owned(),
            is_bookmark: true,
            in_pool: true, // must be forced to false for external bookmarks
            feed_date: Some("2026-12-25".to_owned()),
            ..Default::default()
        })
        .expect("upsert bookmark")
        .item_id()
        .to_owned();

    db.update_article_understanding(
        &primary_id,
        &ArticleUnderstandingUpdate {
            profile_id: Some("tech-blog".to_owned()),
            translated_title: Some("主事件报道".to_owned()),
            features_json: Some(r#"{"topics":["rust"],"keywords":["sqlite"],"claims":["atomic"],"innovation":"wal"}"#.to_owned()),
            tags_json: Some(r#"["rust"]"#.to_owned()),
            quality_score_10: Some(9.0),
            importance_score_10: Some(8.0),
            originality_score_10: Some(7.0),
            info_gain_score_10: Some(8.5),
            quality_10: Some(8.0),
        },
    )
    .expect("understanding");

    db.update_article_rerank(
        &primary_id,
        &ArticleRerankUpdate {
            score_quality: 0.80,
            score_local_interest: 0.72,
            score_llm_semantic: 0.88,
            score_info_gain: 0.78,
            score_explore: 0.50,
            score_freshness: 0.95,
            score_penalty: 0.0,
            rank_score: 0.79,
            recommend_reason: Some("高原创度 SQLite 存储引擎剖析".to_owned()),
        },
    )
    .expect("rerank");

    db.update_article_deep_analysis(
        &primary_id,
        &ArticleDeepAnalysisUpdate {
            summary_md: Some("## 深度解析\n内容".to_owned()),
            summary_one_liner: Some("一句话结论".to_owned()),
            enrichment_blocks_json: Some(r#"[{"kind":"takeaways","items":["a"]}]"#.to_owned()),
            methodology_notes_json: Some(r#"{"steps":1}"#.to_owned()),
            profile_score: Some(8.0),
            profile_reason: Some("工程深度优秀".to_owned()),
        },
    )
    .expect("deep analysis");

    // Atomic pool commit ignores external bookmarks even if returned by callback.
    let committed = db
        .commit_daily_pool_selection("2026-12-25", |existing| {
            assert!(existing.is_empty());
            vec![primary_id.clone(), bm_id.clone()]
        })
        .expect("commit pool");
    assert_eq!(committed, vec![primary_id.clone()]);

    let primary = db.get_article(&primary_id).expect("get").expect("exists");
    assert_eq!(primary.simhash, Some(high_bit_simhash));
    assert!(primary.in_pool);
    assert!(!primary.is_bookmark);
    assert_eq!(primary.profile_id.as_deref(), Some("tech-blog"));
    assert_eq!(primary.quality_10, Some(8.0));
    assert_eq!(primary.score_llm_semantic, Some(0.88));
    assert_eq!(primary.recommend_reason.as_deref(), Some("高原创度 SQLite 存储引擎剖析"));
    assert_eq!(primary.enrichment_blocks_json.as_deref(), Some(r#"[{"kind":"takeaways","items":["a"]}]"#));

    let bm = db.get_article(&bm_id).expect("get bm").expect("exists");
    assert!(bm.is_bookmark);
    assert!(!bm.in_pool);

    let related = db.list_cluster_related_articles(&primary_id).expect("cluster");
    assert_eq!(related.len(), 1);
    assert_eq!(related[0].id, related_id);
    assert_eq!(related[0].cluster_primary_id.as_deref(), Some(primary_id.as_str()));

    let pool = db.list_pool_articles("2026-12-25").expect("pool");
    assert_eq!(pool.len(), 1);
    assert_eq!(pool[0].id, primary_id);

    // Reranking pool unread scores preserves membership and persists exact updated rank.
    db.update_pool_order_scores(&[(primary_id.clone(), 0.91, 0.44, 0.90, 0.05, 0.82)])
        .expect("update pool order scores");
    let updated = db.get_article(&primary_id).expect("get").expect("exists");
    assert!((updated.score_local_interest.unwrap() - 0.91).abs() < 1e-12);
    assert!((updated.rank_score - 0.82).abs() < 1e-12);
    assert!(updated.in_pool);
}

#[test]
fn v2_feedback_atomic_merge_effective_count_and_block_rules() {
    use ideadig_core::db::{FeedbackSignal, NewArticle};

    let db = Database::open_in_memory().expect("open db");
    let art_a = db
        .upsert_article(&NewArticle {
            external_id: "fb-a".to_owned(),
            canonical_url: "https://example.com/fb-a".to_owned(),
            title: "Article A".to_owned(),
            platform: "rss".to_owned(),
            feed_date: Some("2026-12-25".to_owned()),
            in_pool: true,
            ..Default::default()
        })
        .expect("art_a")
        .item_id()
        .to_owned();
    let art_b = db
        .upsert_article(&NewArticle {
            external_id: "fb-b".to_owned(),
            canonical_url: "https://example.com/fb-b".to_owned(),
            title: "Article B".to_owned(),
            platform: "rss".to_owned(),
            feed_date: Some("2026-12-25".to_owned()),
            in_pool: true,
            ..Default::default()
        })
        .expect("art_b")
        .item_id()
        .to_owned();
    let ext_bm = db
        .upsert_article(&NewArticle {
            external_id: "fb-bm".to_owned(),
            canonical_url: "https://x.com/u/status/55".to_owned(),
            title: "External BM".to_owned(),
            platform: "twitter".to_owned(),
            is_bookmark: true,
            ..Default::default()
        })
        .expect("bm")
        .item_id()
        .to_owned();

    // Exposure once per day (duplicate same-day exposure is idempotent).
    let exp1 = db
        .apply_feedback_event(
            &art_b,
            FeedbackSignal::Exposure { date: "2026-12-22".to_owned() },
            None,
            None,
            "2026-12-22T08:00:00Z",
        )
        .expect("exp1");
    assert!(exp1.inserted_exposure_today);
    let exp2 = db
        .apply_feedback_event(
            &art_b,
            FeedbackSignal::Exposure { date: "2026-12-22".to_owned() },
            None,
            None,
            "2026-12-22T09:00:00Z",
        )
        .expect("exp2");
    assert!(!exp2.inserted_exposure_today);
    assert_eq!(db.list_feedback_events(Some(&art_b), 10).unwrap().len(), 1);
    assert_eq!(db.count_effective_interactions_since(None).unwrap(), 0);
    assert_eq!(
        db.list_unclicked_exposed_before("2026-12-25T00:00:00Z").unwrap().len(),
        1
    );

    // Widget click isolates read_state and does NOT count as effective interaction.
    let w_res = db
        .apply_feedback_event(
            &art_a,
            FeedbackSignal::WidgetClick,
            None,
            None,
            "2026-12-25T01:00:00Z",
        )
        .expect("widget click");
    assert!(w_res.current.widget_clicked);
    assert!(w_res.first_linucb_eligible);
    assert!(db.mark_feedback_linucb_updated(&art_a).unwrap());
    assert!(!db.mark_feedback_linucb_updated(&art_a).unwrap());
    assert_eq!(db.get_article(&art_a).unwrap().unwrap().read_state, "unread");
    assert_eq!(db.count_effective_interactions_since(None).unwrap(), 0);

    // Reading progress keeps max dwell/scroll and latches effective_read.
    db.apply_feedback_event(
        &art_a,
        FeedbackSignal::ReadingProgress {
            dwell_secs: 45.0,
            scroll_progress: 0.72,
            effective_read: true,
        },
        None,
        None,
        "2026-12-25T02:00:00Z",
    )
    .expect("read1");
    let read2 = db
        .apply_feedback_event(
            &art_a,
            FeedbackSignal::ReadingProgress {
                dwell_secs: 10.0,
                scroll_progress: 0.20,
                effective_read: false,
            },
            None,
            None,
            "2026-12-25T02:05:00Z",
        )
        .expect("read2");
    assert!((read2.current.dwell_secs - 45.0).abs() < 1e-9);
    assert!((read2.current.scroll_progress - 0.72).abs() < 1e-9);
    assert!(read2.current.effective_read);
    assert_eq!(db.count_effective_interactions_since(None).unwrap(), 1);

    // Explicit vote switching: last wins; external_bookmark never increments effective n.
    let v1 = db
        .apply_feedback_event(
            &art_a,
            FeedbackSignal::Vote { vote: "like".to_owned() },
            None,
            Some(r#"["rust"]"#),
            "2026-12-25T03:00:00Z",
        )
        .expect("like");
    assert_eq!(v1.current.vote_state.as_deref(), Some("like"));
    let v2 = db
        .apply_feedback_event(
            &art_a,
            FeedbackSignal::Vote { vote: "not_interested".to_owned() },
            Some("too noisy"),
            Some(r#"["crypto"]"#),
            "2026-12-25T03:05:00Z",
        )
        .expect("not interested");
    assert_eq!(v2.previous.unwrap().vote_state.as_deref(), Some("like"));
    assert_eq!(v2.current.vote_state.as_deref(), Some("not_interested"));
    assert_eq!(db.get_article(&art_a).unwrap().unwrap().vote_state.as_deref(), Some("not_interested"));

    db.apply_feedback_event(
        &ext_bm,
        FeedbackSignal::ExternalBookmark,
        None,
        None,
        "2026-12-25T04:00:00Z",
    )
    .expect("external bm");
    assert_eq!(db.count_effective_interactions_since(None).unwrap(), 1);
    assert_eq!(
        db.count_effective_interactions_since(Some("2026-12-25T02:30:00Z")).unwrap(),
        1
    );
    assert_eq!(
        db.count_effective_interactions_since(Some("2026-12-25T04:00:00Z")).unwrap(),
        0
    );

    // Raw event stream preserved alongside merged state.
    assert_eq!(db.list_feedback_events(Some(&art_a), 20).unwrap().len(), 5);

    // Block rules CRUD (idempotent, case-insensitive topics).
    let r_src = db.add_block_rule("source", "rss_spam", Some("Spam Feed")).expect("block src");
    let r_src_dup = db.add_block_rule("source", "rss_spam", Some("Spam Feed")).expect("dup src");
    assert_eq!(r_src.id, r_src_dup.id);
    let r_topic = db.add_block_rule("topic", "Crypto", Some("Crypto")).expect("block topic");
    assert_eq!(r_topic.value, "crypto");
    assert_eq!(db.list_block_rules(None).unwrap().len(), 2);
    assert_eq!(db.list_block_rules(Some("topic")).unwrap().len(), 1);
    assert!(db.remove_block_rule_by_target("topic", "crypto").unwrap());
    assert!(db.remove_block_rule(&r_src.id).unwrap());
    assert!(db.list_block_rules(None).unwrap().is_empty());
}

#[test]
fn v2_local_model_state_and_30_version_persona_and_profile_rules_rollback() {
    use ideadig_core::db::LocalModelStateRow;

    let db = Database::open_in_memory().expect("open db");
    assert!(db.load_local_model_state().unwrap().is_none());

    let model = LocalModelStateRow {
        dim: 2,
        sparse_dim: 2,
        rocchio_s_pos: vec![1.5, -0.5],
        rocchio_s_neg: vec![0.25, 0.75],
        rocchio_prototype: vec![0.8, -0.6],
        effective_n: 14,
        adagrad_weights: vec![0.1, 0.2, -0.3, 0.4],
        adagrad_bias: -0.15,
        adagrad_grad_sq: vec![1.0, 2.0, 3.0, 4.0],
        adagrad_bias_grad_sq: 0.5,
        linucb_a_inv: vec![1.0, 0.0, 0.0, 0.5],
        topic_penalties_json: r#"{"crypto":{"weight":0.15,"ts":"2026-12-25T00:00:00Z"}}"#.to_owned(),
        last_full_retrain_at: Some("2026-12-25T06:00:00Z".to_owned()),
        updated_at: "2026-12-25T06:00:00Z".to_owned(),
    };
    db.save_local_model_state(&model).expect("save model");
    let loaded = db.load_local_model_state().unwrap().expect("loaded");
    assert_eq!(loaded.dim, 2);
    assert_eq!(loaded.sparse_dim, 2);
    assert_eq!(loaded.effective_n, 14);
    assert_eq!(loaded.rocchio_s_pos, model.rocchio_s_pos);
    assert_eq!(loaded.rocchio_s_neg, model.rocchio_s_neg);
    assert_eq!(loaded.rocchio_prototype, model.rocchio_prototype);
    assert_eq!(loaded.adagrad_weights, model.adagrad_weights);
    assert_eq!(loaded.adagrad_grad_sq, model.adagrad_grad_sq);
    assert!((loaded.adagrad_bias - (-0.15)).abs() < 1e-12);
    assert!((loaded.adagrad_bias_grad_sq - 0.5).abs() < 1e-12);
    assert_eq!(loaded.linucb_a_inv, model.linucb_a_inv);
    assert_eq!(loaded.topic_penalties_json, model.topic_penalties_json);
    assert_eq!(loaded.last_full_retrain_at.as_deref(), Some("2026-12-25T06:00:00Z"));

    // Rejects mismatched blob dimensions atomically without overwriting previous valid state.
    let mut bad_model = model.clone();
    bad_model.rocchio_s_pos = vec![1.0];
    assert!(db.save_local_model_state(&bad_model).is_err());
    assert_eq!(db.load_local_model_state().unwrap().unwrap().rocchio_s_pos, vec![1.5, -0.5]);

    // Interest persona: save 35 versions -> strictly retains latest 30 (6..=35), only v35 active.
    for i in 1..=35u64 {
        let saved = db
            .save_interest_persona_version(
                &format!("persona v{i}"),
                Some(&format!(r#"{{"v":{i}}}"#)),
                i * 10,
                if i == 1 { "bootstrap" } else { "auto" },
            )
            .expect("save persona");
        assert!(saved.is_active);
    }
    let versions = db.list_interest_persona_versions(50).unwrap();
    assert_eq!(versions.len(), 30);
    assert_eq!(versions.first().unwrap().version, 35);
    assert_eq!(versions.last().unwrap().version, 6);
    assert_eq!(versions.iter().filter(|v| v.is_active).count(), 1);
    assert_eq!(db.get_active_interest_persona().unwrap().unwrap().content_md, "persona v35");

    // Atomic rollback to v12 keeps all 30 versions intact and switches active pointer.
    let rolled = db.activate_interest_persona_version(12).expect("rollback persona");
    assert_eq!(rolled.version, 12);
    assert!(rolled.is_active);
    assert_eq!(db.get_active_interest_persona().unwrap().unwrap().version, 12);
    let after_rollback = db.list_interest_persona_versions(50).unwrap();
    assert_eq!(after_rollback.len(), 30);
    assert_eq!(after_rollback.iter().filter(|v| v.is_active).count(), 1);
    assert!(db.activate_interest_persona_version(999).is_err());

    // Profile scoring rules: independent 30-version retention & rollback per profile_id.
    for i in 1..=33u64 {
        db.save_profile_scoring_rule_version(
            "tech-blog",
            &format!("tech rules v{i}"),
            i,
            "auto",
        )
        .expect("tech rule");
    }
    db.save_profile_scoring_rule_version("paper", "paper rules v1", 1, "bootstrap")
        .expect("paper rule");

    let tech_versions = db.list_profile_scoring_rule_versions("tech-blog", 50).unwrap();
    assert_eq!(tech_versions.len(), 30);
    assert_eq!(tech_versions.first().unwrap().version, 33);
    assert_eq!(tech_versions.last().unwrap().version, 4);
    assert_eq!(db.list_profile_scoring_rule_versions("paper", 50).unwrap().len(), 1);

    db.activate_profile_scoring_rule_version("tech-blog", 10)
        .expect("rollback tech rule");
    assert_eq!(
        db.get_active_profile_scoring_rule("tech-blog").unwrap().unwrap().rules_md,
        "tech rules v10"
    );
    assert_eq!(
        db.get_active_profile_scoring_rule("paper").unwrap().unwrap().rules_md,
        "paper rules v1"
    );
    assert_eq!(db.list_active_profile_scoring_rules().unwrap().len(), 2);
}

#[test]
fn v2_recommender_daily_metrics_recompute_and_window_summary() {
    use ideadig_core::db::{DailyMetricsRow, FeedbackSignal, NewArticle};

    let db = Database::open_in_memory().expect("open db");
    let a1 = db
        .upsert_article(&NewArticle {
            external_id: "m1".to_owned(),
            canonical_url: "https://example.com/m1".to_owned(),
            title: "M1".to_owned(),
            platform: "rss".to_owned(),
            feed_date: Some("2026-12-25".to_owned()),
            in_pool: true,
            ..Default::default()
        })
        .unwrap()
        .item_id()
        .to_owned();
    let a2 = db
        .upsert_article(&NewArticle {
            external_id: "m2".to_owned(),
            canonical_url: "https://example.com/m2".to_owned(),
            title: "M2".to_owned(),
            platform: "rss".to_owned(),
            feed_date: Some("2026-12-25".to_owned()),
            in_pool: true,
            ..Default::default()
        })
        .unwrap()
        .item_id()
        .to_owned();

    db.apply_feedback_event(&a1, FeedbackSignal::Exposure { date: "2026-12-25".to_owned() }, None, None, "2026-12-25T08:00:00Z").unwrap();
    db.apply_feedback_event(&a1, FeedbackSignal::Click, None, None, "2026-12-25T08:05:00Z").unwrap();
    db.apply_feedback_event(&a1, FeedbackSignal::ReadingProgress { dwell_secs: 60.0, scroll_progress: 0.9, effective_read: true }, None, None, "2026-12-25T08:06:00Z").unwrap();
    db.apply_feedback_event(&a1, FeedbackSignal::Vote { vote: "like".to_owned() }, None, None, "2026-12-25T08:07:00Z").unwrap();

    db.apply_feedback_event(&a2, FeedbackSignal::Exposure { date: "2026-12-25".to_owned() }, None, None, "2026-12-25T08:00:00Z").unwrap();
    db.apply_feedback_event(&a2, FeedbackSignal::Vote { vote: "dislike".to_owned() }, None, None, "2026-12-25T08:10:00Z").unwrap();

    let today_metrics = db
        .recompute_daily_metrics("2026-12-25", Some(0.8), Some(0.6))
        .expect("recompute");
    assert_eq!(today_metrics.pool_size, 2);
    assert_eq!(today_metrics.exposures, 2);
    assert_eq!(today_metrics.clicks, 1);
    assert_eq!(today_metrics.effective_reads, 1);
    assert_eq!(today_metrics.likes, 1);
    assert_eq!(today_metrics.dislikes, 1);
    assert!((today_metrics.topic_dedup_ratio - 0.8).abs() < 1e-12);

    // Earlier day inside 7d window and another day outside 7d window (inside 30d window).
    db.upsert_daily_metrics(&DailyMetricsRow {
        metric_date: "2026-12-20".to_owned(),
        pool_size: 4,
        exposures: 2,
        clicks: 2,
        effective_reads: 1,
        likes: 1,
        dislikes: 0,
        not_interested: 0,
        disagrees: 0,
        bookmarks: 1,
        topic_dedup_ratio: 0.6,
        avg_pairwise_cosine_distance: 0.4,
        updated_at: "2026-12-20T23:59:00Z".to_owned(),
    })
    .unwrap();
    db.upsert_daily_metrics(&DailyMetricsRow {
        metric_date: "2026-12-10".to_owned(),
        pool_size: 10,
        exposures: 6,
        clicks: 3,
        effective_reads: 3,
        likes: 2,
        dislikes: 1,
        not_interested: 0,
        disagrees: 0,
        bookmarks: 0,
        topic_dedup_ratio: 0.5,
        avg_pairwise_cosine_distance: 0.5,
        updated_at: "2026-12-10T23:59:00Z".to_owned(),
    })
    .unwrap();

    let s7 = db.summarize_daily_metrics(7, "2026-12-25").expect("7d");
    assert_eq!(s7.daily.len(), 2);
    assert_eq!(s7.start_date, "2026-12-19");
    assert_eq!(s7.exposures, 4);
    assert_eq!(s7.likes, 2);
    assert_eq!(s7.dislikes, 1);
    assert_eq!(s7.effective_reads, 2);
    assert!((s7.like_rate - 0.5).abs() < 1e-12);
    assert!((s7.dislike_rate - 0.25).abs() < 1e-12);
    assert!((s7.effective_read_rate - 0.5).abs() < 1e-12);
    assert!((s7.avg_topic_dedup_ratio - 0.7).abs() < 1e-12);
    assert!((s7.avg_pairwise_cosine_distance - 0.5).abs() < 1e-12);

    let s30 = db.summarize_daily_metrics(30, "2026-12-25").expect("30d");
    assert_eq!(s30.daily.len(), 3);
    assert_eq!(s30.exposures, 10);
    assert_eq!(s30.likes, 4);
}

#[test]
fn rss_source_config_codec_and_platform_constants_round_trip() {
    use ideadig_core::{
        ALL_BOOKMARK_PLATFORMS, ALL_SEARCH_PLATFORMS, RssSourceConfig, encode_rss_source_config,
        parse_rss_source_config,
    };

    assert_eq!(
        ALL_SEARCH_PLATFORMS,
        ["twitter", "zhihu", "reddit", "hn", "arxiv", "youtube"]
    );
    assert_eq!(ALL_BOOKMARK_PLATFORMS, ["twitter", "zhihu", "weibo", "reddit"]);

    let cfg = RssSourceConfig {
        title: "Rust Blog".to_owned(),
        xml_url: "https://blog.rust-lang.org/feed.xml".to_owned(),
        html_url: Some("https://blog.rust-lang.org".to_owned()),
        profile_route: Some("  engineering  ".to_owned()),
    };
    let encoded = encode_rss_source_config(&cfg);
    let parsed = parse_rss_source_config(&encoded);
    assert_eq!(parsed.title, "Rust Blog");
    assert_eq!(parsed.xml_url, "https://blog.rust-lang.org/feed.xml");
    assert_eq!(parsed.html_url.as_deref(), Some("https://blog.rust-lang.org"));
    assert_eq!(parsed.profile_route.as_deref(), Some("engineering"));

    let legacy = parse_rss_source_config(r#"{"url":"https://legacy.example/rss.xml","title":""}"#);
    assert_eq!(legacy.xml_url, "https://legacy.example/rss.xml");
    assert_eq!(legacy.title, "https://legacy.example/rss.xml");
    assert_eq!(legacy.html_url, None);
    assert_eq!(legacy.profile_route, None);
}

#[test]
fn standalone_reconcile_watched_dirs_ingests_and_marks_missing_without_llm() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::new(tmp.path());
    paths.ensure_dirs().expect("ensure_dirs");
    let watched = tmp.path().join("notes");
    std::fs::create_dir_all(&watched).expect("create notes");
    let note_path = watched.join("idea.md");
    std::fs::write(&note_path, "# Local-first Idea\n\nDeep module design notes.").expect("write");

    let db = Database::open(&paths.db_path()).expect("open db");
    let first = ideadig_core::reconcile_watched_dirs(&db, std::slice::from_ref(&watched))
        .expect("reconcile add");
    assert_eq!(first.newly_ingested, 1);
    assert_eq!(first.marked_missing, 0);
    assert_eq!(first.newly_ingested_docs.len(), 1);

    std::fs::remove_file(&note_path).expect("remove note");
    let second = ideadig_core::reconcile_watched_dirs(&db, std::slice::from_ref(&watched))
        .expect("reconcile delete");
    assert_eq!(second.newly_ingested, 0);
    assert_eq!(second.marked_missing, 1);
}

#[test]
fn commit_settings_prewrite_failure_is_atomic_across_toml_secrets_and_sqlite() {
    use ideadig_core::{
        ContentProfileCatalog, PlatformToggleDraft, SettingsCommitDraft, commit_settings,
    };

    let tmp = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::new(tmp.path());
    paths.ensure_dirs().expect("ensure_dirs");
    let secrets = SecretStore::encrypted_file(paths.secrets_path());
    let db = Database::open(&paths.db_path()).expect("open db");
    let catalog = ContentProfileCatalog::load(paths.clone(), None).expect("catalog");

    let mut initial = Settings::default();
    initial.llm_base_url = "https://openrouter.ai/api/v1".to_owned();
    save_settings(&paths, &initial).expect("save initial settings");
    secrets.set_openrouter_token("orig-or-key").expect("set key");
    db.upsert_source(&SourceRow {
        id: "rss_keep".to_owned(),
        kind: "rss".to_owned(),
        platform: "rss".to_owned(),
        config_json: r#"{"title":"Keep","xml_url":"https://keep.example/feed.xml"}"#.to_owned(),
        cursor: None,
        etag: None,
        last_modified: None,
        last_sync_at: None,
        last_error: None,
    })
    .expect("seed source");

    let settings_before = std::fs::read(paths.settings_path()).expect("settings bytes");
    let secrets_before = std::fs::read(paths.secrets_path()).expect("secrets bytes");
    let sources_before = db.list_sources(Some("rss")).expect("sources before");

    let base_draft = |search_route: Option<&str>| SettingsCommitDraft {
        schedule_cron: "0 7 * * *".to_owned(),
        daily_time: Some("07:00".to_owned()),
        rss_interval_mins: 60,
        bookmark_interval_mins: 240,
        active_search_schedule_mins: 720,
        diting_auto_update: true,
        debug_recommendation_log: false,
        llm_base_url: "https://evil.example/v1".to_owned(),
        llm_model: "changed-model".to_owned(),
        asr_base_url: "https://openrouter.ai/api/v1".to_owned(),
        asr_model: initial.asr_model.clone(),
        local_llm_base_url: String::new(),
        local_llm_model: String::new(),
        local_asr_base_url: String::new(),
        local_asr_model: String::new(),
        free_llm_fallback_enabled: true,
        free_llm_auto_discover: true,
        deeplx_urls: Vec::new(),
        recommendation: initial.recommendation.clone(),
        max_bookmarks_per_platform: 999,
        active_search_max_per_hour: 0,
        active_search_interval_mins: 90,
        active_search_platforms: vec![PlatformToggleDraft {
            platform: "hn".to_owned(),
            enabled: true,
            profile_route: search_route.map(str::to_owned),
        }],
        bookmark_platforms: vec![PlatformToggleDraft {
            platform: "twitter".to_owned(),
            enabled: true,
            profile_route: None,
        }],
        corpus_dirs: Vec::new(),
        skill_dirs: Vec::new(),
        llm_api_key_input: Some("should-not-write".to_owned()),
        deeplx_token_input: None,
        asr_api_key_input: None,
        local_llm_api_key_input: None,
        local_asr_api_key_input: None,
    };

    assert!(commit_settings(&paths, &secrets, &catalog, base_draft(Some("no_such_route"))).is_err());

    let mut bad_rec = base_draft(None);
    bad_rec.recommendation.rerank_budget_m = 0;
    assert!(commit_settings(&paths, &secrets, &catalog, bad_rec).is_err());

    assert_eq!(std::fs::read(paths.settings_path()).expect("settings after"), settings_before);
    assert_eq!(std::fs::read(paths.secrets_path()).expect("secrets after"), secrets_before);
    assert_eq!(db.list_sources(Some("rss")).expect("sources after"), sources_before);
}

#[test]
fn commit_settings_applies_five_slot_secret_matrix_clamps_and_change_summary() {
    use ideadig_core::{
        ContentProfileCatalog, PlatformToggleDraft, SettingsChangeSummary, SettingsCommitDraft,
        all_urls_share_origin_with, commit_settings, split_deeplx_urls,
    };

    assert_eq!(
        split_deeplx_urls(&[" https://a.example/x , https://b.example/y\n ".to_owned()]),
        vec!["https://a.example/x", "https://b.example/y"]
    );
    assert!(all_urls_share_origin_with(
        &["https://a.example/v2".to_owned()],
        &["https://a.example/v1".to_owned()],
    ));
    assert!(!all_urls_share_origin_with(
        &[],
        &["https://a.example/v1".to_owned()],
    ));

    let tmp = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::new(tmp.path());
    paths.ensure_dirs().expect("ensure_dirs");
    let watched = tmp.path().join("corpus_a");
    std::fs::create_dir_all(&watched).expect("create corpus_a");
    let secrets = SecretStore::encrypted_file(paths.secrets_path());
    let db = Database::open(&paths.db_path()).expect("open db");
    let catalog = ContentProfileCatalog::load(paths.clone(), None).expect("catalog");
    db.upsert_source(&SourceRow {
        id: "rss_untouched".to_owned(),
        kind: "rss".to_owned(),
        platform: "rss".to_owned(),
        config_json: r#"{"title":"Untouched","xml_url":"https://untouched.example/rss.xml"}"#.to_owned(),
        cursor: None,
        etag: None,
        last_modified: None,
        last_sync_at: None,
        last_error: None,
    })
    .expect("seed untouched rss");
    let sources_before = db.list_sources(Some("rss")).expect("sources before");

    let mut initial = Settings::default();
    initial.llm_base_url = "https://openrouter.ai/api/v1".to_owned();
    initial.asr_base_url = "https://asr-a.example/v1".to_owned();
    initial.deeplx_urls = vec!["https://dlx-a.example/translate".to_owned()];
    initial.local_llm_base_url = "http://127.0.0.1:8080/v1".to_owned();
    initial.local_llm_model = "local-m".to_owned();
    initial.local_asr_base_url = "http://127.0.0.1:8090/v1".to_owned();
    initial.local_asr_model = "local-asr".to_owned();
    save_settings(&paths, &initial).expect("save initial");

    secrets.set_openrouter_token("or-old").unwrap();
    secrets.set_deeplx_token("dlx-old").unwrap();
    secrets.set_asr_api_key("asr-old").unwrap();
    secrets.set_local_llm_api_key("lllm-old").unwrap();
    secrets.set_local_asr_api_key("lasr-old").unwrap();

    // Pass 1: same-origin keeps existing secrets for OpenRouter/DeepLX/LocalAsr;
    // new input sets CloudAsr; cross-origin deletes LocalLlm.
    let draft1 = SettingsCommitDraft {
        schedule_cron: "0 8 * * *".to_owned(),
        daily_time: Some("08:00".to_owned()),
        rss_interval_mins: 60,
        bookmark_interval_mins: 240,
        active_search_schedule_mins: 720,
        diting_auto_update: false,
        debug_recommendation_log: false,
        llm_base_url: "https://openrouter.ai/api/v2".to_owned(),
        llm_model: initial.llm_model.clone(),
        asr_base_url: "https://asr-b.example/v1".to_owned(),
        asr_model: initial.asr_model.clone(),
        local_llm_base_url: "http://127.0.0.1:9999/v1".to_owned(),
        local_llm_model: "local-m".to_owned(),
        local_asr_base_url: "http://127.0.0.1:8090/v2".to_owned(),
        local_asr_model: "local-asr".to_owned(),
        free_llm_fallback_enabled: true,
        free_llm_auto_discover: true,
        deeplx_urls: vec!["https://dlx-a.example/v2/translate".to_owned()],
        recommendation: initial.recommendation.clone(),
        max_bookmarks_per_platform: 999,
        active_search_max_per_hour: 0,
        active_search_interval_mins: 90,
        active_search_platforms: vec![PlatformToggleDraft {
            platform: "hn".to_owned(),
            enabled: true,
            profile_route: None,
        }],
        bookmark_platforms: vec![],
        corpus_dirs: vec![watched.display().to_string(), watched.display().to_string()],
        skill_dirs: vec![],
        llm_api_key_input: Some("  ".to_owned()),
        deeplx_token_input: None,
        asr_api_key_input: Some("asr-new".to_owned()),
        local_llm_api_key_input: None,
        local_asr_api_key_input: None,
    };
    let out1 = commit_settings(&paths, &secrets, &catalog, draft1).expect("commit 1");
    assert_eq!(out1.saved.max_bookmarks_per_platform, 500);
    assert_eq!(out1.saved.active_search_max_per_hour, 1);
    assert_eq!(out1.saved.active_search_interval_mins, 60);
    assert_eq!(out1.saved.corpus_dirs.len(), 1);
    assert_eq!(
        out1.changes,
        SettingsChangeSummary {
            reset_llm_concurrency_limiters: true,
            reset_local_llm_health: true,
            reset_local_asr_health: true,
            free_translation_config_changed: true,
            added_corpus_dirs: vec![watched.clone()],
        }
    );
    assert_eq!(secrets.get_openrouter_token().as_deref(), Some("or-old"));
    assert_eq!(secrets.get_deeplx_token().as_deref(), Some("dlx-old"));
    assert_eq!(secrets.get_asr_api_key().as_deref(), Some("asr-new"));
    assert_eq!(secrets.get_local_llm_api_key(), None);
    assert_eq!(secrets.get_local_asr_api_key().as_deref(), Some("lasr-old"));
    assert_eq!(db.list_sources(Some("rss")).unwrap(), sources_before);

    // Pass 2: empty DeepLX & empty LocalAsr & cross-origin CloudAsr/OpenRouter delete secrets.
    let draft2 = SettingsCommitDraft {
        schedule_cron: "0 8 * * *".to_owned(),
        daily_time: None,
        rss_interval_mins: 60,
        bookmark_interval_mins: 240,
        active_search_schedule_mins: 720,
        diting_auto_update: false,
        debug_recommendation_log: false,
        llm_base_url: "https://other.example/v1".to_owned(),
        llm_model: initial.llm_model.clone(),
        asr_base_url: "https://asr-c.example/v1".to_owned(),
        asr_model: initial.asr_model.clone(),
        local_llm_base_url: String::new(),
        local_llm_model: String::new(),
        local_asr_base_url: String::new(),
        local_asr_model: String::new(),
        free_llm_fallback_enabled: true,
        free_llm_auto_discover: true,
        deeplx_urls: vec![],
        recommendation: initial.recommendation.clone(),
        max_bookmarks_per_platform: 0,
        active_search_max_per_hour: 999,
        active_search_interval_mins: 15,
        active_search_platforms: vec![],
        bookmark_platforms: vec![],
        corpus_dirs: vec![watched.display().to_string()],
        skill_dirs: vec![],
        llm_api_key_input: None,
        deeplx_token_input: None,
        asr_api_key_input: None,
        local_llm_api_key_input: None,
        local_asr_api_key_input: None,
    };
    let out2 = commit_settings(&paths, &secrets, &catalog, draft2).expect("commit 2");
    assert_eq!(out2.saved.max_bookmarks_per_platform, 1);
    assert_eq!(out2.saved.active_search_max_per_hour, 500);
    assert_eq!(out2.saved.active_search_interval_mins, 15);
    assert_eq!(secrets.get_openrouter_token(), None);
    assert_eq!(secrets.get_deeplx_token(), None);
    assert_eq!(secrets.get_asr_api_key(), None);
    assert_eq!(secrets.get_local_asr_api_key(), None);
    assert_eq!(db.list_sources(Some("rss")).unwrap(), sources_before);
}

#[test]
fn schema_v3_migration_matrix_m1_to_m10() {
    use rusqlite::{Connection, params};
    use std::collections::HashSet;

    fn open_v2_db(path: &std::path::Path) -> Connection {
        let conn = Connection::open(path).expect("open v2 seed");
        conn.execute_batch(
            "CREATE TABLE corpus_docs (
                id TEXT PRIMARY KEY, path TEXT NOT NULL UNIQUE, sha256 TEXT NOT NULL,
                format TEXT NOT NULL, origin TEXT NOT NULL, title TEXT NOT NULL,
                extracted_text TEXT NOT NULL, word_count INTEGER NOT NULL,
                ingested_at TEXT NOT NULL, status TEXT NOT NULL DEFAULT 'active'
            );
            CREATE VIRTUAL TABLE corpus_docs_fts USING fts5(doc_id UNINDEXED, title, extracted_text, tokenize='unicode61');
            CREATE TABLE sources (
                id TEXT PRIMARY KEY, kind TEXT NOT NULL, platform TEXT NOT NULL,
                config_json TEXT NOT NULL, cursor TEXT, etag TEXT, last_modified TEXT,
                enabled INTEGER NOT NULL DEFAULT 1, last_sync_at TEXT, last_error TEXT, skip_until TEXT
            );
            CREATE TABLE feed_items (
                id TEXT PRIMARY KEY, source_id TEXT, external_id TEXT NOT NULL,
                canonical_url TEXT NOT NULL UNIQUE, cluster_id TEXT, cluster_primary_id TEXT,
                simhash INTEGER, title TEXT NOT NULL, author TEXT, platform TEXT NOT NULL,
                published_at TEXT, fetched_at TEXT NOT NULL, raw_text TEXT NOT NULL,
                full_text_fetched INTEGER NOT NULL DEFAULT 0, summary_md TEXT, recommend_reason TEXT,
                methodology_notes_json TEXT, profile_id TEXT, profile_score REAL, profile_reason TEXT,
                tags_json TEXT, enrichment_blocks_json TEXT, summary_one_liner TEXT, features_json TEXT,
                quality_score_10 REAL, importance_score_10 REAL, originality_score_10 REAL,
                info_gain_score_10 REAL, quality_10 REAL, score_quality REAL, score_local_interest REAL,
                score_llm_semantic REAL, score_info_gain REAL, score_explore REAL, score_freshness REAL,
                score_penalty REAL, rank_score REAL NOT NULL DEFAULT 0.0, is_bookmark INTEGER NOT NULL DEFAULT 0,
                in_pool INTEGER NOT NULL DEFAULT 0, read_state TEXT NOT NULL DEFAULT 'unread',
                vote_state TEXT, dwell_secs REAL NOT NULL DEFAULT 0.0, scroll_progress REAL NOT NULL DEFAULT 0.0,
                exposed_at TEXT, clicked_at TEXT, effective_read INTEGER NOT NULL DEFAULT 0,
                feed_date TEXT, translated_title TEXT, translated_text TEXT,
                widget_clicked INTEGER NOT NULL DEFAULT 0, matched_node TEXT
            );
            CREATE TABLE feed_item_sources (
                platform TEXT NOT NULL, external_id TEXT NOT NULL,
                feed_item_id TEXT NOT NULL, is_bookmark INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY (platform, external_id)
            );
            CREATE TABLE feedback_item_state (
                item_id TEXT PRIMARY KEY, vote_state TEXT, bookmarked_in_app INTEGER NOT NULL DEFAULT 0,
                exposed_at TEXT, last_exposed_date TEXT, clicked_at TEXT, widget_clicked INTEGER NOT NULL DEFAULT 0,
                dwell_secs REAL NOT NULL DEFAULT 0.0, scroll_progress REAL NOT NULL DEFAULT 0.0,
                effective_read INTEGER NOT NULL DEFAULT 0, has_linucb_update INTEGER NOT NULL DEFAULT 0,
                is_effective_interaction INTEGER NOT NULL DEFAULT 0, effective_at TEXT, updated_at TEXT NOT NULL
            );
            CREATE TABLE feedback_events (
                id TEXT PRIMARY KEY, item_id TEXT NOT NULL, action TEXT NOT NULL, note TEXT,
                dwell_secs REAL, scroll_progress REAL, matched_node TEXT, author_key TEXT,
                topics_json TEXT, created_at TEXT NOT NULL, wiki_synced INTEGER NOT NULL DEFAULT 0
            );
            CREATE TABLE block_rules (
                id TEXT PRIMARY KEY, kind TEXT NOT NULL CHECK(kind IN ('source', 'topic')),
                value TEXT NOT NULL, label TEXT, created_at TEXT NOT NULL, UNIQUE(kind, value)
            );
            CREATE TABLE platform_search_usage (
                platform TEXT NOT NULL, hour_bucket TEXT NOT NULL,
                search_count INTEGER NOT NULL DEFAULT 0, last_search_at TEXT,
                PRIMARY KEY (platform, hour_bucket)
            );
            CREATE TABLE bookmark_platform_stats (
                platform TEXT PRIMARY KEY, remote_total INTEGER, updated_at TEXT NOT NULL
            );
            CREATE TABLE profile_suggestions (
                id TEXT PRIMARY KEY, kind TEXT NOT NULL, payload_json TEXT NOT NULL,
                source_ref TEXT NOT NULL, status TEXT NOT NULL DEFAULT 'pending', created_at TEXT NOT NULL
            );
            CREATE TABLE studio_projects (
                id TEXT PRIMARY KEY, topic TEXT NOT NULL, output_kind TEXT NOT NULL,
                pi_session_id TEXT, blueprint_json TEXT, draft_md TEXT,
                last_export_path TEXT, updated_at TEXT NOT NULL
            );
            CREATE TABLE local_model_state (
                id INTEGER PRIMARY KEY CHECK(id = 1), dim INTEGER NOT NULL, sparse_dim INTEGER NOT NULL,
                rocchio_s_pos BLOB NOT NULL, rocchio_s_neg BLOB NOT NULL, rocchio_prototype BLOB NOT NULL,
                effective_n INTEGER NOT NULL DEFAULT 0, adagrad_weights BLOB NOT NULL,
                adagrad_bias REAL NOT NULL DEFAULT 0.0, adagrad_grad_sq BLOB NOT NULL,
                adagrad_bias_grad_sq REAL NOT NULL DEFAULT 0.0, linucb_a_inv BLOB NOT NULL,
                topic_penalties_json TEXT NOT NULL DEFAULT '{}', last_full_retrain_at TEXT, updated_at TEXT NOT NULL
            );
            CREATE TABLE interest_persona_versions (
                version INTEGER PRIMARY KEY AUTOINCREMENT, content_md TEXT NOT NULL,
                structured_json TEXT, effective_n_baseline INTEGER NOT NULL DEFAULT 0,
                trigger_reason TEXT NOT NULL DEFAULT 'auto', is_active INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL
            );
            CREATE TABLE profile_scoring_rules_versions (
                id INTEGER PRIMARY KEY AUTOINCREMENT, profile_id TEXT NOT NULL, version INTEGER NOT NULL,
                rules_md TEXT NOT NULL, effective_n_baseline INTEGER NOT NULL DEFAULT 0,
                trigger_reason TEXT NOT NULL DEFAULT 'auto', is_active INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL, UNIQUE(profile_id, version)
            );
            CREATE TABLE recommender_daily_metrics (
                metric_date TEXT PRIMARY KEY, pool_size INTEGER NOT NULL DEFAULT 0,
                exposures INTEGER NOT NULL DEFAULT 0, clicks INTEGER NOT NULL DEFAULT 0,
                effective_reads INTEGER NOT NULL DEFAULT 0, likes INTEGER NOT NULL DEFAULT 0,
                dislikes INTEGER NOT NULL DEFAULT 0, not_interested INTEGER NOT NULL DEFAULT 0,
                disagrees INTEGER NOT NULL DEFAULT 0, bookmarks INTEGER NOT NULL DEFAULT 0,
                topic_dedup_ratio REAL NOT NULL DEFAULT 0.0, avg_pairwise_cosine_distance REAL NOT NULL DEFAULT 0.0,
                updated_at TEXT NOT NULL
            );
            CREATE TABLE job_runs (
                id TEXT PRIMARY KEY, job_kind TEXT NOT NULL, checkpoint_json TEXT,
                started_at TEXT NOT NULL, finished_at TEXT, status TEXT NOT NULL,
                stats_json TEXT, error_summary TEXT
            );
            CREATE TABLE text_embeddings (
                key TEXT PRIMARY KEY, model_id TEXT NOT NULL, content_hash TEXT NOT NULL,
                dim INTEGER NOT NULL, vector BLOB NOT NULL, updated_at TEXT NOT NULL
            );
            CREATE TABLE app_meta (
                key TEXT PRIMARY KEY, value TEXT NOT NULL, updated_at TEXT NOT NULL
            );
            PRAGMA user_version = 2;",
        )
        .expect("seed v2 schema");
        conn
    }

    fn enabled_tags(path: &std::path::Path) -> HashSet<String> {
        let conn = Connection::open(path).expect("inspect tags");
        let mut stmt = conn
            .prepare("SELECT tag FROM rss_tag_rules WHERE effect = 'enabled'")
            .expect("prepare");
        stmt.query_map([], |r| r.get::<_, String>(0))
            .expect("query")
            .map(|r| r.unwrap())
            .collect()
    }

    fn user_version(path: &std::path::Path) -> i32 {
        Connection::open(path)
            .expect("inspect uv")
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .expect("uv")
    }

    let tmp = tempfile::tempdir().expect("tempdir");

    // M1: empty DB -> user_version = 4, default enabled tags = starter + user uploaded.
    let m1_path = tmp.path().join("m1.db");
    let _m1 = Database::open(&m1_path).expect("open m1");
    assert_eq!(user_version(&m1_path), 4);
    assert_eq!(
        enabled_tags(&m1_path),
        ["合集/精选入门包", "来源/用户上传"]
            .into_iter()
            .map(str::to_owned)
            .collect()
    );

    // M2: v2 DB with enabled + disabled RSS, articles, feedback, app_meta -> zero wipe,
    // disabled becomes single_block, only 来源/用户上传 enabled.
    let m2_path = tmp.path().join("m2.db");
    {
        let conn = open_v2_db(&m2_path);
        conn.execute(
            "INSERT INTO sources VALUES ('rss_on','rss','rss','{\"title\":\"On\",\"xml_url\":\"https://on.example/feed.xml\",\"category\":\"AI, /Tech\"}',NULL,NULL,NULL,1,'2026-12-20T00:00:00Z',NULL,NULL)",
            [],
        ).unwrap();
        conn.execute(
            "INSERT INTO sources VALUES ('rss_off','rss','rss','{\"title\":\"Off\",\"xml_url\":\"https://off.example/feed.xml\"}',NULL,NULL,NULL,0,NULL,NULL,NULL)",
            [],
        ).unwrap();
        conn.execute(
            "INSERT INTO feed_items (id,source_id,external_id,canonical_url,title,platform,fetched_at,raw_text,is_bookmark,in_pool)
             VALUES ('art_1','rss_on','e1','https://on.example/1','Art 1','rss','2026-12-20T00:00:00Z','body',0,1)",
            [],
        ).unwrap();
        conn.execute(
            "INSERT INTO feedback_events (id,item_id,action,created_at) VALUES ('fb_1','art_1','like','2026-12-20T01:00:00Z')",
            [],
        ).unwrap();
        conn.execute(
            "INSERT INTO app_meta VALUES ('keep_key','keep_val','2026-12-20T00:00:00Z')",
            [],
        ).unwrap();
    }
    let _m2 = Database::open(&m2_path).expect("upgrade m2");
    assert_eq!(user_version(&m2_path), 4);
    assert_eq!(
        enabled_tags(&m2_path),
        ["来源/用户上传"].into_iter().map(str::to_owned).collect()
    );
    {
        let conn = Connection::open(&m2_path).unwrap();
        let art_n: i64 = conn.query_row("SELECT COUNT(*) FROM feed_items WHERE id='art_1'", [], |r| r.get(0)).unwrap();
        let fb_n: i64 = conn.query_row("SELECT COUNT(*) FROM feedback_events WHERE id='fb_1'", [], |r| r.get(0)).unwrap();
        let meta_v: String = conn.query_row("SELECT value FROM app_meta WHERE key='keep_key'", [], |r| r.get(0)).unwrap();
        assert_eq!((art_n, fb_n, meta_v.as_str()), (1, 1, "keep_val"));
        let (st_on, rs_on): (String, String) = conn
            .query_row("SELECT status, reason FROM rss_source_state WHERE source_id='rss_on'", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        assert_eq!((st_on.as_str(), rs_on.as_str()), ("enabled", "enabled_tag"));
        let (st_off, rs_off): (String, String) = conn
            .query_row("SELECT status, reason FROM rss_source_state WHERE source_id='rss_off'", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        assert_eq!((st_off.as_str(), rs_off.as_str()), ("blocked", "single_block"));
        let tags_on: HashSet<String> = {
            let mut s = conn.prepare("SELECT tag FROM rss_source_tags WHERE source_id='rss_on'").unwrap();
            s.query_map([], |r| r.get::<_, String>(0)).unwrap().map(|r| r.unwrap()).collect()
        };
        assert_eq!(
            tags_on,
            ["来源/用户上传", "自定义/AI", "自定义/Tech"].into_iter().map(str::to_owned).collect()
        );
        let cfg_on: String = conn.query_row("SELECT config_json FROM sources WHERE id='rss_on'", [], |r| r.get(0)).unwrap();
        assert!(!cfg_on.contains("\"category\""), "category must be stripped: {cfg_on}");
    }

    // M3: v2 DB with active-search article only, or platform_search_usage only -> upgrade.
    let m3a = tmp.path().join("m3a.db");
    {
        let conn = open_v2_db(&m3a);
        conn.execute(
            "INSERT INTO feed_items (id,source_id,external_id,canonical_url,title,platform,fetched_at,raw_text)
             VALUES ('s1',NULL,'e1','https://news.ycombinator.com/1','HN','hn','2026-12-20T00:00:00Z','body')",
            [],
        ).unwrap();
    }
    let _ = Database::open(&m3a).unwrap();
    assert_eq!(enabled_tags(&m3a), ["来源/用户上传"].into_iter().map(str::to_owned).collect());

    let m3b = tmp.path().join("m3b.db");
    {
        let conn = open_v2_db(&m3b);
        conn.execute(
            "INSERT INTO platform_search_usage VALUES ('hn','2026-12-20T10',1,'2026-12-20T10:00:00Z')",
            [],
        ).unwrap();
    }
    let _ = Database::open(&m3b).unwrap();
    assert_eq!(enabled_tags(&m3b), ["来源/用户上传"].into_iter().map(str::to_owned).collect());

    // M4: empty v2 DB -> fresh install (both tags enabled).
    let m4 = tmp.path().join("m4.db");
    {
        let _conn = open_v2_db(&m4);
    }
    let _ = Database::open(&m4).unwrap();
    assert_eq!(
        enabled_tags(&m4),
        ["合集/精选入门包", "来源/用户上传"].into_iter().map(str::to_owned).collect()
    );

    // M5: v0 active-search-only DB (via platform_search_usage) -> steps v2 then v3, only 来源/用户上传 enabled.
    let m5 = tmp.path().join("m5.db");
    {
        let conn = Connection::open(&m5).unwrap();
        conn.execute_batch(
            "CREATE TABLE platform_search_usage (
                platform TEXT NOT NULL, hour_bucket TEXT NOT NULL,
                search_count INTEGER NOT NULL DEFAULT 0, last_search_at TEXT,
                PRIMARY KEY (platform, hour_bucket)
            );
            INSERT INTO platform_search_usage VALUES ('twitter','2026-12-20T10',2,'2026-12-20T10:00:00Z');",
        ).unwrap();
    }
    let _ = Database::open(&m5).unwrap();
    assert_eq!(user_version(&m5), 4);
    assert_eq!(enabled_tags(&m5), ["来源/用户上传"].into_iter().map(str::to_owned).collect());

    // M6: clearing rss_tag_rules persists across reopens.
    {
        let conn = Connection::open(&m1_path).unwrap();
        conn.execute("DELETE FROM rss_tag_rules", []).unwrap();
    }
    drop(_m1);
    drop(Database::open(&m1_path).unwrap());
    drop(Database::open(&m1_path).unwrap());
    assert!(enabled_tags(&m1_path).is_empty());

    // M7 + M8 + M9 + M10: duplicate merging, block propagation, field union, NULL url_key untouched.
    let m7 = tmp.path().join("m7.db");
    {
        let conn = open_v2_db(&m7);
        // M7+M9: dup_a enabled with placeholder title & cat A; dup_b disabled with real title, cat B, profile_route.
        conn.execute(
            "INSERT INTO sources VALUES ('dup_b','rss','rss','{\"title\":\"Real Title\",\"xml_url\":\"http://EXAMPLE.COM:80/feed/#x\",\"category\":\"CatB\",\"profile_route\":\"tech-news\"}',NULL,NULL,NULL,0,'2026-12-21T00:00:00Z',NULL,NULL)",
            [],
        ).unwrap();
        conn.execute(
            "INSERT INTO sources VALUES ('dup_a','rss','rss','{\"title\":\"https://example.com/feed\",\"xml_url\":\"https://example.com/feed\",\"category\":\"CatA\"}',NULL,NULL,NULL,1,'2026-12-19T00:00:00Z',NULL,NULL)",
            [],
        ).unwrap();
        conn.execute(
            "INSERT INTO feed_items (id,source_id,external_id,canonical_url,title,platform,fetched_at,raw_text)
             VALUES ('it_a','dup_a','a','https://example.com/a','A','rss','2026-12-20T00:00:00Z','a'),
                    ('it_b','dup_b','b','https://example.com/b','B','rss','2026-12-20T00:00:00Z','b')",
            [],
        ).unwrap();
        // M8: another dup pair where dropped row has a block_rule.
        conn.execute(
            "INSERT INTO sources VALUES ('m8_keep','rss','rss','{\"title\":\"M8 Keep\",\"xml_url\":\"https://m8.example/rss\"}',NULL,NULL,NULL,1,NULL,NULL,NULL)",
            [],
        ).unwrap();
        conn.execute(
            "INSERT INTO sources VALUES ('m8_drop','rss','rss','{\"title\":\"M8 Drop\",\"xml_url\":\"http://m8.example/rss/\"}',NULL,NULL,NULL,0,NULL,NULL,NULL)",
            [],
        ).unwrap();
        conn.execute(
            "INSERT INTO block_rules VALUES ('br_m8','source','m8_drop','M8 Drop','2026-12-20T00:00:00Z')",
            [],
        ).unwrap();
        // M10: two NULL url_key rows must NOT be merged.
        conn.execute(
            "INSERT INTO sources VALUES ('null_1','rss','rss','{\"title\":\"Bad 1\",\"xml_url\":\"not-a-url\"}',NULL,NULL,NULL,1,NULL,NULL,NULL)",
            [],
        ).unwrap();
        conn.execute(
            "INSERT INTO sources VALUES ('null_2','rss','rss','{\"title\":\"Bad 2\",\"xml_url\":\"ftp://bad.example/feed\"}',NULL,NULL,NULL,1,NULL,NULL,NULL)",
            [],
        ).unwrap();
    }
    let _ = Database::open(&m7).unwrap();
    {
        let conn = Connection::open(&m7).unwrap();
        let dup_cnt: i64 = conn.query_row("SELECT COUNT(*) FROM sources WHERE id IN ('dup_a','dup_b')", [], |r| r.get(0)).unwrap();
        assert_eq!(dup_cnt, 1, "M7 duplicates merged");
        let (kept_id, kept_cfg, kept_uts): (String, String, i64) = conn
            .query_row("SELECT id, config_json, user_title_set FROM sources WHERE id IN ('dup_a','dup_b')", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap();
        assert_eq!(kept_id, "dup_a", "enabled row wins");
        assert_eq!(kept_uts, 1, "M9 inherited real title sets user_title_set=1");
        let v: serde_json::Value = serde_json::from_str(&kept_cfg).unwrap();
        assert_eq!(v.get("title").and_then(|x| x.as_str()), Some("Real Title"));
        assert_eq!(v.get("profile_route").and_then(|x| x.as_str()), Some("tech-news"));
        assert!(v.get("category").is_none());
        let dup_tags: HashSet<String> = {
            let mut s = conn.prepare("SELECT tag FROM rss_source_tags WHERE source_id=?1").unwrap();
            s.query_map(params![&kept_id], |r| r.get::<_, String>(0)).unwrap().map(|r| r.unwrap()).collect()
        };
        assert_eq!(
            dup_tags,
            ["来源/用户上传", "自定义/CatA", "自定义/CatB"].into_iter().map(str::to_owned).collect()
        );
        let repointed: i64 = conn
            .query_row("SELECT COUNT(*) FROM feed_items WHERE id IN ('it_a','it_b') AND source_id=?1", params![&kept_id], |r| r.get(0))
            .unwrap();
        assert_eq!(repointed, 2, "M7 all feed_items repointed");
        let m8_status: String = conn
            .query_row("SELECT reason FROM rss_source_state WHERE source_id='m8_keep'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(m8_status, "single_block", "M8 propagated block_rule");
        let m8_leftover_br: i64 = conn
            .query_row("SELECT COUNT(*) FROM block_rules WHERE kind='source' AND value='m8_drop'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(m8_leftover_br, 0, "M8 dropped row block_rule removed");
        let null_cnt: i64 = conn.query_row("SELECT COUNT(*) FROM sources WHERE id IN ('null_1','null_2')", [], |r| r.get(0)).unwrap();
        assert_eq!(null_cnt, 2, "M10 NULL url_key rows untouched");
    }
}
