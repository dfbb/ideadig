//! Pipeline integration tests for Task 6 (`crates/ideadig-core` Slice B).

use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::http::header;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::{Duration as ChronoDuration, Utc};
use ideadig_connectors::RssConnector;
use ideadig_core::{
    AppPaths, BlueprintRequest, ColdStartCheckpoint, ColdStartOptions, ColdStartService,
    DailyScheduler, DailySyncService, Database, Direction, DocStudioService, FeedbackAction,
    FeedbackService, InterestNode, InterestsConfig, LlmClient, NewFeedItem,
    ProfileConfig, RankedFeedItem, SECTION_AI_INFERENCE, SECTION_EVOLUTION,
    SECTION_EXT_VIEW, SECTION_FACT, SECTION_MY_STANCE, Settings, SourceRow, StanceItem,
    StudioExportFormat, SyncOptions, SyncTrigger, WikiEvolveJob, WikiSourcePayload, WikiStore,
    WikiTriggerKind, WikiUpdater, compute_time_decay_multiplier, ensure_default_configs,
    load_interests, mmr_rerank, save_interests, save_settings,
};
use serde_json::{Value, json};
use tokio::net::TcpListener;

fn valid_four_layer_body(fact: &str, ext: &str, stance: &str, inf: &str, evo: &str) -> String {
    format!(
        "{SECTION_FACT}\n- {fact} [S1]\n\n\
         {SECTION_EXT_VIEW}\n- {ext} [S1]\n\n\
         {SECTION_MY_STANCE}\n{stance}\n\n\
         {SECTION_AI_INFERENCE}\n- [第一性原理] {inf}\n\n\
         {SECTION_EVOLUTION}\n- 2026-12-19: {evo}\n"
    )
}

fn sample_frontmatter(
    slug: &str,
    page_type: &str,
    title: &str,
    confidence: f64,
    links: Value,
) -> Value {
    json!({
        "id": slug,
        "type": page_type,
        "title": title,
        "directions": ["dir_ai_infra"],
        "confidence": confidence,
        "updated_at": "2026-12-19T10:00:00Z",
        "methodologies_applied": ["第一性原理 First Principles"],
        "sources": [
            {
                "ref_id": "S1",
                "kind": "rss",
                "title": title,
                "locator": "https://example.com/article",
                "captured_at": "2026-12-19T10:00:00Z"
            }
        ],
        "links": links
    })
}

async fn spawn_router(app: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local addr");
    tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve");
    });
    format!("http://{addr}")
}

#[test]
fn ranking_formula_and_mmr_diversity() {
    assert!((compute_time_decay_multiplier(0.0) - 1.0).abs() < 1e-9);
    assert!(
        (compute_time_decay_multiplier(7.0 * 24.0) - 0.50).abs() < 1e-9,
        "7-day-old multiplier must be 0.50"
    );
    assert!(
        (compute_time_decay_multiplier(30.0 * 24.0) - 0.20).abs() < 1e-9,
        "30-day-old multiplier must be 0.20"
    );

    // MMR should demote near-duplicate cluster member out of #2 slot in favor of a distinct topic.
    let items = vec![
        RankedFeedItem {
            id: "a1".to_owned(),
            title: "Rust Local-First AI Agent Runtime Launches With Skills".to_owned(),
            snippet: "Embedded SQLite WAL and local skills runtime for desktop agents.".to_owned(),
            cluster_id: Some("c1".to_owned()),
            matched_node: Some("node_agent".to_owned()),
            score: 0.92,
            embedding: None,
        },
        RankedFeedItem {
            id: "a2".to_owned(),
            title: "Rust Local-First AI Agent Runtime Launches With Skills Coverage".to_owned(),
            snippet: "Embedded SQLite WAL and local skills runtime for desktop agents review."
                .to_owned(),
            cluster_id: Some("c1".to_owned()),
            matched_node: Some("node_agent".to_owned()),
            score: 0.91,
            embedding: None,
        },
        RankedFeedItem {
            id: "b1".to_owned(),
            title: "Photonic Interconnect Benchmarks for Distributed Inference Clusters".to_owned(),
            snippet: "Optical switching latency measurements across 1024 GPU fabrics.".to_owned(),
            cluster_id: Some("c2".to_owned()),
            matched_node: Some("node_hw".to_owned()),
            score: 0.86,
            embedding: None,
        },
    ];

    let reranked = mmr_rerank(items, 0.70);
    assert_eq!(reranked[0].id, "a1");
    assert_eq!(
        reranked[1].id, "b1",
        "MMR must promote diverse story b1 ahead of near-duplicate a2"
    );
    assert_eq!(reranked[2].id, "a2");
}

#[tokio::test]
async fn feedback_signals_enforce_weights_and_stance_isolation() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::new(dir.path());
    ensure_default_configs(&paths).expect("ensure configs");

    let interests = InterestsConfig {
        custom_keywords: Vec::new(),
        directions: vec![Direction {
            id: "dir_ai".to_owned(),
            name: "AI Infra".to_owned(),
            description: "Local AI".to_owned(),
            weight: 0.8,
            nodes: vec![InterestNode {
                id: "node_agent".to_owned(),
                name: "Local Agents".to_owned(),
                description: "Embedded local agents".to_owned(),
                weight: 0.50,
                source: "seed".to_owned(),
            }],
        }],
        pending_candidates: vec![],
    };
    save_interests(&paths, &interests).expect("save interests");

    let db = Arc::new(Database::open(&paths.db_path()).expect("open db"));
    let wiki_calls = Arc::new(AtomicUsize::new(0));
    let wiki_calls_clone = Arc::clone(&wiki_calls);

    let app = Router::new()
        .route(
            "/chat/completions",
            post(
                move |State(counter): State<Arc<AtomicUsize>>, Json(body): Json<Value>| async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    let user_msg = body["messages"][1]["content"].as_str().unwrap_or("");
                    let is_bm = user_msg.contains("\"external_bookmark\"");
                    let already_exists = user_msg.contains("claims/local-agent-test");
                    // Deliberately attempt a `[MY_STANCE]` violation on external_bookmark to prove hard-block!
                    let stance = if is_bm {
                        "- 我非常认同这个外部收藏的结论（违规测试）"
                    } else {
                        "- 支持本地优先架构，减少云端同步冲突。"
                    };
                    let op = if already_exists {
                        json!({
                            "action": "append",
                            "slug": "claims/local-agent-test",
                            "add_sources": [{
                                "ref_id": "S2",
                                "kind": "rss",
                                "title": "本地优先 Agent 测试",
                                "locator": "https://example.com/article",
                                "captured_at": "2026-12-19T10:00:00Z"
                            }],
                            "append_sections": {
                                "fact": ["- 实测 SQLite WAL 支持并发读。[S2]"],
                                "my_stance": [stance],
                                "evolution_log": ["- 2026-12-19: 收到用户反馈更新。"]
                            }
                        })
                    } else {
                        json!({
                            "action": "upsert",
                            "slug": "claims/local-agent-test",
                            "frontmatter": sample_frontmatter(
                                "claims/local-agent-test",
                                "claim",
                                "本地优先 Agent 测试",
                                0.85,
                                json!([])
                            ),
                            "body_md": valid_four_layer_body(
                                "实测 SQLite WAL 支持并发读。",
                                "外部作者认为端侧存储更可靠。",
                                stance,
                                "约束在 I/O 延迟而非算力。",
                                "收到用户反馈更新。"
                            )
                        })
                    };
                    let plan = json!({
                        "commit_summary": "wiki(feedback): test update",
                        "methodologies_used": ["第一性原理 First Principles"],
                        "operations": [op],
                        "profile_suggestions": []
                    });
                    Json(json!({
                        "choices": [{ "message": { "content": plan.to_string() } }]
                    }))
                },
            ),
        )
        .with_state(wiki_calls_clone);

    let base_url = spawn_router(app).await;
    let llm = LlmClient::new(base_url, "test-token", "qwen/qwen4-35b-a3b").expect("llm");
    let store = Arc::new(WikiStore::open(&paths).expect("open wiki"));
    let updater = WikiUpdater::spawn(Arc::clone(&store), Arc::clone(&db), paths.clone(), llm);
    let feedback = FeedbackService::new(paths.clone(), Arc::clone(&db), Some(updater));

    // Seed 4 items for the 5 actions.
    let mk_item = |ext: &str, url: &str, gain: f64| -> String {
        db.upsert_feed_item(&NewFeedItem {
            source_id: Some("src_hn".to_owned()),
            external_id: ext.to_owned(),
            canonical_url: url.to_owned(),
            title: format!("Item {ext}"),
            author: Some("alice".to_owned()),
            platform: "hn".to_owned(),
            raw_text: "Engineering benchmark details.".to_owned(),
            matched_node: Some("node_agent".to_owned()),
            score_info_gain: Some(gain),
            ..Default::default()
        })
        .expect("insert item")
        .item_id()
        .to_owned()
    };

    let id_agree = mk_item("1", "https://example.com/1", 0.70);
    let id_disagree = mk_item("2", "https://example.com/2", 0.70);
    let id_useless = mk_item("3", "https://example.com/3", 0.70);
    let id_read_low = mk_item("4", "https://example.com/4", 0.50);
    let id_bm = mk_item("5", "https://example.com/5", 0.80);

    // 1. agree: node.weight adjustment retired, writes Wiki
    let res_agree = feedback
        .apply_feedback(&id_agree, FeedbackAction::Agree { note: None })
        .await
        .expect("agree");
    assert!(res_agree.wiki_report.is_some());
    assert_eq!(db.get_feed_item(&id_agree).unwrap().unwrap().read_state, "agreed");

    // 2. disagree: node.weight adjustment retired, writes Wiki
    let res_disagree = feedback
        .apply_feedback(&id_disagree, FeedbackAction::Disagree { note: Some("反例存在".to_owned()) })
        .await
        .expect("disagree");
    assert!(res_disagree.wiki_report.is_some());

    // 3. useless: MUST NEVER invoke WikiUpdater!
    let calls_before_useless = wiki_calls.load(Ordering::SeqCst);
    let res_useless = feedback
        .apply_feedback(&id_useless, FeedbackAction::Useless)
        .await
        .expect("useless");
    assert!(res_useless.wiki_report.is_none());
    assert_eq!(
        wiki_calls.load(Ordering::SeqCst),
        calls_before_useless,
        "useless must NEVER call WikiUpdater"
    );

    // 4. low-gain read (< 0.75): marks read, does NOT write Wiki
    let calls_before_read = wiki_calls.load(Ordering::SeqCst);
    let res_read = feedback
        .apply_feedback(&id_read_low, FeedbackAction::Read { dwell_secs: Some(30) })
        .await
        .expect("read");
    assert!(res_read.wiki_report.is_none());
    assert_eq!(wiki_calls.load(Ordering::SeqCst), calls_before_read);
    assert_eq!(db.get_feed_item(&id_read_low).unwrap().unwrap().read_state, "read");

    // 5. external_bookmark: node.weight remains untouched (0.50), AND hard-blocks `[MY_STANCE]` edit!
    let bm_err = feedback
        .apply_feedback(&id_bm, FeedbackAction::ExternalBookmark)
        .await
        .expect_err("external_bookmark attempting to alter [MY_STANCE] must be hard-rejected");
    assert!(
        bm_err.to_string().contains("MY_STANCE") || bm_err.to_string().contains("个人立场"),
        "unexpected error: {bm_err}"
    );
    let reloaded = load_interests(&paths).expect("reload interests");
    assert!((reloaded.find_node("node_agent").unwrap().weight - 0.50).abs() < 1e-9);
}

#[tokio::test]
async fn wiki_updater_serializes_writes_validates_schema_and_commits_git2() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::new(dir.path());
    ensure_default_configs(&paths).expect("ensure configs");

    let db = Arc::new(Database::open(&paths.db_path()).expect("open db"));
    let store = Arc::new(WikiStore::open(&paths).expect("open wiki"));

    // Verify isolated jieba config under <data_dir>/cache/llm-wiki/config.toml.
    let raw_wiki_cfg = fs::read_to_string(paths.wiki_config_path()).expect("read wiki config");
    assert!(raw_wiki_cfg.contains("jieba"));

    let call_idx = Arc::new(AtomicUsize::new(0));
    let call_idx_clone = Arc::clone(&call_idx);

    let app = Router::new()
        .route(
            "/chat/completions",
            post(
                move |State(counter): State<Arc<AtomicUsize>>, Json(body): Json<Value>| async move {
                    let n = counter.fetch_add(1, Ordering::SeqCst);
                    let sys = body["messages"][0]["content"].as_str().unwrap_or("");
                    let user = body["messages"][1]["content"].as_str().unwrap_or("");

                    let plan = if sys.contains("定点 Schema") {
                        // P08 repair response: fix confidence from 2.5 -> 0.88!
                        json!({
                            "commit_summary": "wiki(personal_doc): 新增本地优先架构主张（修复后）",
                            "methodologies_used": ["第一性原理 First Principles"],
                            "operations": [{
                                "action": "upsert",
                                "slug": "claims/local-first-agents",
                                "frontmatter": sample_frontmatter(
                                    "claims/local-first-agents",
                                    "claim",
                                    "本地优先智能体架构主张",
                                    0.88,
                                    json!([{ "target": "concepts/asupersync-bridge", "relation": "builds_on" }])
                                ),
                                "body_md": valid_four_layer_body(
                                    "本地优先架构通过内嵌搜索引擎实现毫秒级中文分词检索。",
                                    "部分团队偏好纯云端托管向量库。",
                                    "- 个人知识沉淀必须采用本地优先原则与零外部依赖。",
                                    "采用第一性原理分析数据主权约束。",
                                    "首次建立本地优先主张页面。"
                                )
                            }],
                            "profile_suggestions": []
                        })
                    } else if user.contains("JobTwo") {
                        // Second concurrent job: creates linked concept page.
                        json!({
                            "commit_summary": "wiki(personal_doc): 新增异步桥接概念",
                            "methodologies_used": ["系统思维 Systems Thinking"],
                            "operations": [{
                                "action": "upsert",
                                "slug": "concepts/asupersync-bridge",
                                "frontmatter": sample_frontmatter(
                                    "concepts/asupersync-bridge",
                                    "concept",
                                    "异步运行时桥接概念",
                                    0.80,
                                    json!([])
                                ),
                                "body_md": valid_four_layer_body(
                                    "有界通道隔离不同异步执行器。",
                                    "外部工程团队也采用专用工作线程桥接。",
                                    "- 专用线程加有界通道最易维护。",
                                    "降低运行时耦合。",
                                    "建立概念页。"
                                )
                            }],
                            "profile_suggestions": []
                        })
                    } else {
                        // First call (P07 for JobOne): deliberate schema violation confidence = 2.5 (> 1.0)!
                        let _ = n;
                        json!({
                            "commit_summary": "wiki(personal_doc): broken schema draft",
                            "methodologies_used": ["第一性原理 First Principles"],
                            "operations": [{
                                "action": "upsert",
                                "slug": "claims/local-first-agents",
                                "frontmatter": sample_frontmatter(
                                    "claims/local-first-agents",
                                    "claim",
                                    "本地优先智能体架构主张",
                                    2.5,
                                    json!([{ "target": "concepts/asupersync-bridge", "relation": "builds_on" }])
                                ),
                                "body_md": valid_four_layer_body(
                                    "本地优先架构通过内嵌搜索引擎实现毫秒级中文分词检索。",
                                    "部分团队偏好纯云端托管向量库。",
                                    "- 个人知识沉淀必须采用本地优先原则与零外部依赖。",
                                    "采用第一性原理分析数据主权约束。",
                                    "首次建立本地优先主张页面。"
                                )
                            }],
                            "profile_suggestions": []
                        })
                    };

                    Json(json!({
                        "choices": [{ "message": { "content": plan.to_string() } }]
                    }))
                },
            ),
        )
        .with_state(call_idx_clone);

    let base_url = spawn_router(app).await;
    let llm = LlmClient::new(base_url, "test-token", "qwen/qwen4-35b-a3b").expect("llm");
    let updater = WikiUpdater::spawn(Arc::clone(&store), Arc::clone(&db), paths.clone(), llm);

    let job1 = WikiEvolveJob {
        trigger_kind: WikiTriggerKind::PersonalDoc,
        source: WikiSourcePayload {
            source_id: "doc_1".to_owned(),
            kind: "personal_doc".to_owned(),
            title: "JobOne".to_owned(),
            locator: "corpus://doc_1".to_owned(),
            author: None,
            content: "本地优先架构分析".to_owned(),
            user_note: None,
        },
        hint_query: None,
        doc_sha256: None,
    };
    let job2 = WikiEvolveJob {
        trigger_kind: WikiTriggerKind::PersonalDoc,
        source: WikiSourcePayload {
            source_id: "doc_2".to_owned(),
            kind: "personal_doc".to_owned(),
            title: "JobTwo".to_owned(),
            locator: "corpus://doc_2".to_owned(),
            author: None,
            content: "异步桥接设计".to_owned(),
            user_note: None,
        },
        hint_query: None,
        doc_sha256: None,
    };

    // Enqueue 2 jobs concurrently to test serialized writer queue.
    let (r1, r2) = tokio::join!(updater.enqueue(job1), updater.enqueue(job2));
    let report1 = r1.expect("job1 should succeed after P08 repair");
    let report2 = r2.expect("job2 should succeed");

    assert!(report1.repaired_via_p08, "job1 must have triggered P08 repair");
    assert!(!report1.commit_hash.is_empty());
    assert!(!report2.commit_hash.is_empty());
    assert_ne!(report1.commit_hash, report2.commit_hash);

    // Verify 4-layer Markdown on disk.
    let page = store.read("claims/local-first-agents").expect("read page");
    assert!(page.body_md.contains(SECTION_FACT));
    assert!(page.body_md.contains(SECTION_EXT_VIEW));
    assert!(page.body_md.contains(SECTION_MY_STANCE));
    assert!(page.body_md.contains(SECTION_AI_INFERENCE));
    assert!(page.body_md.contains(SECTION_EVOLUTION));
    assert!(
        page.body_md.contains("[[concepts/asupersync-bridge]]"),
        "frontmatter links must be projected to wikilinks"
    );

    // Verify Tantivy Chinese search (jieba tokenizer).
    let hits = store.search("第一性原理", None, 5).expect("chinese search");
    assert!(
        hits.iter().any(|h| h.slug == "claims/local-first-agents"),
        "expected jieba Tantivy search hit for Chinese query, got {hits:?}"
    );

    // Verify concept graph contains projected link edge.
    let graph = store.graph(None, None).expect("build graph");
    assert!(
        graph.edge_count >= 1,
        "expected >= 1 edge in wiki graph, got {}",
        graph.edge_count
    );

    // Verify embedded git2 history & unified diff.
    let hist = store
        .history("claims/local-first-agents", 10)
        .expect("git2 history");
    assert_eq!(hist.len(), 1);
    assert!(hist[0].message.contains("修复后"));
    assert!(
        hist[0].diff.contains("+") && hist[0].diff.contains("第一性原理"),
        "expected non-empty unified git2 diff, got: {}",
        hist[0].diff
    );
}

#[tokio::test]
async fn profile_reconcile_updates_only_impacted_claims() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::new(dir.path());
    ensure_default_configs(&paths).expect("ensure configs");

    let db = Arc::new(Database::open(&paths.db_path()).expect("open db"));
    let store = Arc::new(WikiStore::open(&paths).expect("open wiki"));

    let app = Router::new().route(
        "/chat/completions",
        post(|Json(body): Json<Value>| async move {
            let sys = body["messages"][0]["content"].as_str().unwrap_or("");
            let user = body["messages"][1]["content"].as_str().unwrap_or("");

            let resp = if sys.contains("画像反向对账器") {
                json!({
                    "commit_summary": "wiki(reconcile): 同步本地 Agent 立场更新",
                    "operations": [{
                        "action": "upsert",
                        "slug": "claims/local-agent-stance",
                        "frontmatter": sample_frontmatter(
                            "claims/local-agent-stance",
                            "claim",
                            "本地 Agent 架构立场",
                            0.95,
                            json!([])
                        ),
                        "body_md": valid_four_layer_body(
                            "SQLite WAL 支持本地单机高并发读。",
                            "外部评论认为云端多租户更易协作。",
                            "- 更新后的立场：本地优先配合按需云端同步是最佳平衡。",
                            "重新评估工程复杂度边界。",
                            "2026-12-19: 用户手动更新个人画像（ProfileReconcile），调整本地 Agent 立场。"
                        )
                    }]
                })
            } else if user.contains("QuantumClaim") {
                json!({
                    "commit_summary": "wiki(personal_doc): seed quantum claim",
                    "methodologies_used": ["第一性原理 First Principles"],
                    "operations": [{
                        "action": "upsert",
                        "slug": "claims/quantum-error-correction",
                        "frontmatter": sample_frontmatter(
                            "claims/quantum-error-correction",
                            "claim",
                            "量子纠错短期进展",
                            0.60,
                            json!([])
                        ),
                        "body_md": valid_four_layer_body(
                            "表面码阈值研究持续推进。",
                            "学界预期十年内实现容错演示。",
                            "- 短期内保持观望。",
                            "依赖硬件错误率下降。",
                            "初始建立。"
                        )
                    }],
                    "profile_suggestions": []
                })
            } else {
                json!({
                    "commit_summary": "wiki(personal_doc): seed local agent claim",
                    "methodologies_used": ["第一性原理 First Principles"],
                    "operations": [{
                        "action": "upsert",
                        "slug": "claims/local-agent-stance",
                        "frontmatter": sample_frontmatter(
                            "claims/local-agent-stance",
                            "claim",
                            "本地 Agent 架构立场",
                            0.80,
                            json!([])
                        ),
                        "body_md": valid_four_layer_body(
                            "SQLite WAL 支持本地单机高并发读。",
                            "外部评论认为云端多租户更易协作。",
                            "- 初始立场：必须纯离线本地运行。",
                            "评估数据主权优势。",
                            "初始建立。"
                        )
                    }],
                    "profile_suggestions": []
                })
            };

            Json(json!({
                "choices": [{ "message": { "content": resp.to_string() } }]
            }))
        }),
    );

    let base_url = spawn_router(app).await;
    let llm = LlmClient::new(base_url, "test-token", "qwen/qwen4-35b-a3b").expect("llm");
    let updater = WikiUpdater::spawn(Arc::clone(&store), Arc::clone(&db), paths.clone(), llm);

    // Seed two claims: one impacted, one unrelated.
    updater
        .enqueue(WikiEvolveJob {
            trigger_kind: WikiTriggerKind::PersonalDoc,
            source: WikiSourcePayload {
                source_id: "d1".to_owned(),
                kind: "personal_doc".to_owned(),
                title: "LocalAgentClaim".to_owned(),
                locator: "corpus://d1".to_owned(),
                author: None,
                content: "本地 Agent 架构".to_owned(),
                user_note: None,
            },
            hint_query: None,
            doc_sha256: None,
        })
        .await
        .expect("seed local agent claim");

    updater
        .enqueue(WikiEvolveJob {
            trigger_kind: WikiTriggerKind::PersonalDoc,
            source: WikiSourcePayload {
                source_id: "d2".to_owned(),
                kind: "personal_doc".to_owned(),
                title: "QuantumClaim".to_owned(),
                locator: "corpus://d2".to_owned(),
                author: None,
                content: "量子纠错".to_owned(),
                user_note: None,
            },
            hint_query: None,
            doc_sha256: None,
        })
        .await
        .expect("seed quantum claim");

    let before = ProfileConfig {
        stances: vec![StanceItem {
            id: "st_1".to_owned(),
            position: "必须纯离线本地运行".to_owned(),
            confidence: 0.80,
            source_doc_ids: vec!["d1".to_owned()],
        }],
        ..Default::default()
    };
    let after = ProfileConfig {
        stances: vec![StanceItem {
            id: "st_1".to_owned(),
            position: "本地优先配合按需云端同步是最佳平衡".to_owned(),
            confidence: 0.95,
            source_doc_ids: vec!["d1".to_owned()],
        }],
        ..Default::default()
    };

    let report = updater
        .reconcile_profile(&before, &after)
        .await
        .expect("reconcile")
        .expect("expected reconcile commit");

    assert!(report.commit_summary.starts_with("wiki(reconcile):"));
    assert_eq!(report.touched_slugs, vec!["claims/local-agent-stance"]);

    let updated = store.read("claims/local-agent-stance").expect("read updated");
    assert!(updated.body_md.contains("SQLite WAL 支持本地单机高并发读"));
    assert!(updated.body_md.contains("外部评论认为云端多租户更易协作"));
    assert!(updated.body_md.contains("本地优先配合按需云端同步是最佳平衡"));

    let hist_impacted = store.history("claims/local-agent-stance", 10).unwrap();
    assert_eq!(hist_impacted.len(), 2);
    assert!(hist_impacted[0].message.starts_with("wiki(reconcile):"));

    let hist_unrelated = store.history("claims/quantum-error-correction", 10).unwrap();
    assert_eq!(
        hist_unrelated.len(),
        1,
        "unrelated claim must not be touched by reconcile"
    );
}

#[tokio::test]
async fn deleted_watched_file_marks_source_missing_preserving_wiki() {
    let dir = tempfile::tempdir().expect("tempdir");
    let data_dir = dir.path().join("data");
    let watched_dir = dir.path().join("personal");
    fs::create_dir_all(&watched_dir).expect("mkdir personal");

    let doc1 = watched_dir.join("note-one.md");
    let doc2 = watched_dir.join("note-two.md");
    fs::write(&doc1, "# 笔记一\n\n本地优先软件能够沉淀长期个人复利。").expect("write doc1");
    fs::write(&doc2, "# 笔记二\n\n保持清晰的方法论和证伪清单。").expect("write doc2");

    let paths = AppPaths::new(&data_dir);
    ensure_default_configs(&paths).expect("ensure configs");
    let db = Arc::new(Database::open(&paths.db_path()).expect("open db"));
    let store = Arc::new(WikiStore::open(&paths).expect("open wiki"));

    let app = Router::new().route(
        "/chat/completions",
        post(|| async {
            let plan = json!({
                "commit_summary": "wiki(personal_doc): digest note-one",
                "methodologies_used": ["第一性原理 First Principles"],
                "operations": [{
                    "action": "upsert",
                    "slug": "digests/note-one-digest",
                    "frontmatter": sample_frontmatter(
                        "digests/note-one-digest",
                        "digest",
                        "笔记一摘要",
                        0.85,
                        json!([])
                    ),
                    "body_md": valid_four_layer_body(
                        "本地优先软件沉淀个人复利。",
                        "无外部观点。",
                        "- 支持本地优先。",
                        "基于数据所有权推演。",
                        "来自 note-one.md。"
                    )
                }],
                "profile_suggestions": []
            });
            Json(json!({
                "choices": [{ "message": { "content": plan.to_string() } }]
            }))
        }),
    );

    let base_url = spawn_router(app).await;
    let llm = LlmClient::new(base_url, "test-token", "qwen/qwen4-35b-a3b").expect("llm");
    let updater = WikiUpdater::spawn(Arc::clone(&store), Arc::clone(&db), paths.clone(), llm.clone());
    let cold_start = ColdStartService::new(
        paths.clone(),
        Arc::clone(&db),
        llm,
        Some(updater.clone()),
        None,
    );

    let init_report = cold_start
        .reconcile_watched_dirs(std::slice::from_ref(&watched_dir))
        .expect("initial scan");
    assert_eq!(init_report.newly_ingested, 2);
    assert_eq!(init_report.marked_missing, 0);

    // Write a Wiki digest citing doc1.
    updater
        .enqueue(WikiEvolveJob {
            trigger_kind: WikiTriggerKind::PersonalDoc,
            source: WikiSourcePayload {
                source_id: "doc_note1".to_owned(),
                kind: "personal_doc".to_owned(),
                title: "笔记一".to_owned(),
                locator: format!("file://{}", doc1.display()),
                author: None,
                content: "本地优先软件能够沉淀长期个人复利。".to_owned(),
                user_note: None,
            },
            hint_query: None,
            doc_sha256: None,
        })
        .await
        .expect("write digest");

    // Delete doc1 from the watched directory and reconcile.
    fs::remove_file(&doc1).expect("remove doc1");
    let after_delete = cold_start
        .reconcile_watched_dirs(std::slice::from_ref(&watched_dir))
        .expect("reconcile after delete");
    assert_eq!(after_delete.marked_missing, 1);
    assert_eq!(after_delete.missing_paths, vec![doc1.clone()]);

    let docs = db.list_corpus_docs(None).expect("list docs");
    let doc1_row = docs
        .iter()
        .find(|d| d.path == doc1.to_string_lossy())
        .expect("doc1 row preserved");
    let doc2_row = docs
        .iter()
        .find(|d| d.path == doc2.to_string_lossy())
        .expect("doc2 row present");
    assert_eq!(doc1_row.status, "source_missing");
    assert_eq!(doc2_row.status, "active");

    // Wiki digest MUST remain intact!
    let wiki_page = store
        .read("digests/note-one-digest")
        .expect("wiki digest must survive deleted source file");
    assert!(wiki_page.body_md.contains("本地优先软件沉淀个人复利"));
}

#[tokio::test]
async fn cold_start_and_daily_sync_checkpoint_resume() {
    let dir = tempfile::tempdir().expect("tempdir");
    let data_dir = dir.path().join("data");
    let personal_dir = dir.path().join("personal");
    fs::create_dir_all(&personal_dir).expect("mkdir personal");
    fs::write(
        personal_dir.join("doc1.md"),
        "# 本地知识库思考\n\n本地优先架构与个人长期记忆复利。",
    )
    .expect("write doc1");
    fs::write(
        personal_dir.join("doc2.md"),
        "# 写作风格样本\n\n短句、主动语态，直击核心结论。",
    )
    .expect("write doc2");

    let paths = AppPaths::new(&data_dir);
    ensure_default_configs(&paths).expect("ensure configs");
    let db = Arc::new(Database::open(&paths.db_path()).expect("open db"));
    let store = Arc::new(WikiStore::open(&paths).expect("open wiki"));

    // Mock server serving RSS feed, JEV /decisions, and OpenAI /chat/completions (both JSON & SSE).
    let fail_batch2_once = Arc::new(Mutex::new(true));
    let p01_calls = Arc::new(AtomicUsize::new(0));
    let state = (Arc::clone(&fail_batch2_once), Arc::clone(&p01_calls));

    let rss_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0"><channel><title>Engineering Feed</title>
<item>
  <title>Zero-Copy Embedded Search Indexes in Rust</title>
  <link>https://blog.example.com/zero-copy-search?utm_source=rss</link>
  <guid>rss-item-1</guid>
  <description>Detailed primary benchmark of zero-copy Tantivy indexes with Chinese jieba tokenization and SIMD acceleration across desktop workloads.</description>
</item>
</channel></rss>"#;

    let app = Router::new()
        .route(
            "/feed.xml",
            get(move || async move {
                ([(header::CONTENT_TYPE, "application/rss+xml")], rss_xml)
            }),
        )
        .route(
            "/decisions",
            post(|| async {
                Json(json!({
                    "answers": {
                        "is_relevant": { "noul": 0.91 },
                        "matched_node": { "choice": "node_agent" },
                        "info_gain": { "score": 3.4 },
                        "novel_topic_signal": { "noul": 0.85 }
                    }
                }))
            }),
        )
        .route(
            "/chat/completions",
            post(
                |State((fail_once, p01_counter)): State<(Arc<Mutex<bool>>, Arc<AtomicUsize>)>,
                 Json(body): Json<Value>| async move {
                    let is_stream = body["stream"].as_bool().unwrap_or(false);
                    let sys = body["messages"][0]["content"].as_str().unwrap_or("");
                    let user = body["messages"][1]["content"].as_str().unwrap_or("");

                    if is_stream {
                        // P11 streaming SSE draft
                        let sse = concat!(
                            "data: {\"choices\":[{\"delta\":{\"content\":\"# 本地优先智能体架构白皮书\\n\\n\"}}]}\n\n",
                            "data: {\"choices\":[{\"delta\":{\"content\":\"## 核心结论\\n\\n采用本地优先引擎显著提升检索延迟 [1]。\\n\\n\"}}]}\n\n",
                            "data: {\"choices\":[{\"delta\":{\"content\":\"## 参考来源\\n- [1] 本地优先智能体 — wiki://claims/seed-doc\\n\"}}]}\n\n",
                            "data: [DONE]\n\n"
                        );
                        return (
                            [(header::CONTENT_TYPE, "text/event-stream")],
                            sse.to_owned(),
                        )
                            .into_response();
                    }

                    // P01 Map stage: fail batch 2 on the very first attempt to test checkpoint resume!
                    if sys.contains("Map 阶段") {
                        p01_counter.fetch_add(1, Ordering::SeqCst);
                        if user.contains("第 2 / 2 批") {
                            let mut guard = fail_once.lock().unwrap();
                            if *guard {
                                *guard = false;
                                return (
                                    axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                                    "simulated transient failure on batch 2",
                                )
                                    .into_response();
                            }
                        }
                        let map_json = json!({
                            "topics": [{ "domain": "AI Infra", "keywords": ["本地 Agent", "Local Agents"], "doc_ids": ["doc1"] }],
                            "stances": [{ "claim": "本地优先架构沉淀长期复利", "confidence": 0.88, "evidence_quote": "本地优先架构与个人长期记忆复利", "doc_id": "doc1" }],
                            "worldview_signals": [{ "principle": "数据主权优先", "doc_id": "doc1" }],
                            "decision_criteria": [{ "criterion": "重一手实测数据", "doc_id": "doc1" }],
                            "style_observations": {
                                "tone": "直接简洁",
                                "structure_habits": ["先结论后展开"],
                                "ppt_guidelines": [],
                                "verbatim_excerpts": [{ "doc_id": "doc2", "excerpt": "短句、主动语态，直击核心结论。" }]
                            }
                        });
                        return Json(json!({ "choices": [{ "message": { "content": map_json.to_string() } }] })).into_response();
                    }

                    // P02 Reduce stage
                    if sys.contains("Reduce 阶段") {
                        let reduce_json = json!({
                            "interests": {
                                "directions": [{
                                    "id": "dir_ai_infra",
                                    "name": "AI 基础设施",
                                    "description": "本地智能体与检索系统",
                                    "nodes": [{
                                        "id": "node_agent",
                                        "name": "本地优先 Agent",
                                        "description": "Local-first AI agents and embedded engines",
                                        "source": "seed"
                                    }]
                                }]
                            },
                            "profile": {
                                "worldview": [{ "id": "wv_1", "statement": "数据主权优先", "source_doc_ids": ["doc1"] }],
                                "stances": [{ "id": "st_1", "position": "本地优先架构沉淀长期复利", "confidence": 0.88, "source_doc_ids": ["doc1"] }],
                                "criteria": [{ "id": "cr_1", "name": "一手数据", "description": "重实测基准", "source_doc_ids": ["doc1"] }],
                                "writing_style": {
                                    "summary": "简洁直接",
                                    "tone": "主动语态",
                                    "structure_rules": ["先结论后展开"],
                                    "ppt_rules": [],
                                    "samples": [{ "doc_id": "doc2", "excerpt": "短句、主动语态，直击核心结论。" }]
                                }
                            }
                        });
                        return Json(json!({ "choices": [{ "message": { "content": reduce_json.to_string() } }] })).into_response();
                    }

                    // P27 Interest persona evolution (v1 bootstrap during sync)
                    if sys.contains("兴趣画像与个性化评分规则") {
                        let p27_json = json!({
                            "interest_profile": {
                                "long_term_interests": "本地优先 Agent 与检索系统",
                                "short_term_interests": "Rust 零拷贝索引",
                                "positive_preferences": "重一手实测基准",
                                "negative_preferences": "排斥空泛炒作",
                                "quality_depth_innovation": "注重深度与工程创新",
                                "emerging_interests": "SIMD 检索加速"
                            },
                            "profile_rules": [{
                                "profile_id": "tech-news",
                                "custom_rules": "优先包含基准数据的技术新闻。"
                            }]
                        });
                        return Json(json!({ "choices": [{ "message": { "content": p27_json.to_string() } }] })).into_response();
                    }

                    // P25 Understand & score batch
                    if sys.contains("理解与评分") {
                        let p25_json = json!({
                            "results": [{
                                "index": 0,
                                "item_id": "",
                                "profile_id": "tech-news",
                                "zh_title": "Rust 零拷贝内嵌索引基准",
                                "topics": ["Rust", "Tantivy", "SIMD"],
                                "keywords": ["zero-copy", "SIMD"],
                                "claims": ["零拷贝索引降低延迟"],
                                "innovation": "SIMD 零拷贝全文检索",
                                "scores": {
                                    "quality": 8.5,
                                    "importance": 8.5,
                                    "originality": 9.0,
                                    "info_gain": 9.5
                                }
                            }]
                        });
                        return Json(json!({ "choices": [{ "message": { "content": p25_json.to_string() } }] })).into_response();
                    }

                    // P26 LLM rerank batch
                    if sys.contains("精排") {
                        let p26_json = json!({
                            "results": [{
                                "index": 0,
                                "item_id": "",
                                "semantic": 0.92,
                                "recommend_reason": "命中「本地优先 Agent」，包含一手零拷贝索引基准数据。"
                            }]
                        });
                        return Json(json!({ "choices": [{ "message": { "content": p26_json.to_string() } }] })).into_response();
                    }

                    // P24 Content enrichment tool plan
                    if sys.contains("# Tool planning") {
                        return Json(json!({ "choices": [{ "message": { "content": json!({ "tool_requests": [] }).to_string() } }] })).into_response();
                    }

                    // P06 Daily item summarize & novel interest candidate
                    if sys.contains("精读分析器") {
                        let p06_json = json!({
                            "summary_one_liner": "Rust 零拷贝内嵌索引结合 SIMD 显著降低桌面端检索延迟。",
                            "recommend_reason": "命中「本地优先 Agent」，包含一手零拷贝索引基准数据。",
                            "entities": ["Tantivy", "SIMD"],
                            "blocks": [
                                {
                                    "id": "summary",
                                    "title": "摘要",
                                    "content": "本文展示了 Tantivy 零拷贝索引与中文分词在桌面端的一手性能数据。",
                                    "source_refs": []
                                }
                            ],
                            "methodology_notes": [{
                                "method": "第一性原理 First Principles",
                                "insight": "内存映射减少序列化拷贝，直接消除检索瓶颈。"
                            }],
                            "novel_interest_candidate": {
                                "suggested_direction_id": "dir_ai_infra",
                                "name": "SIMD 零拷贝全文检索",
                                "description": "桌面端零拷贝索引与 SIMD 向量化检索技术",
                                "reason": "JEV novel_topic_signal >= 0.75 且当前兴趣树未覆盖"
                            }
                        });
                        return Json(json!({ "choices": [{ "message": { "content": p06_json.to_string() } }] })).into_response();
                    }

                    // P10 Document blueprint
                    if sys.contains("文档蓝图架构师") {
                        let bp_json = json!({
                            "title_candidates": ["本地优先智能体架构白皮书"],
                            "core_thesis": "本地优先引擎兼顾隐私与毫秒级知识复利。",
                            "methodology_lenses": ["第一性原理 First Principles"],
                            "sections": [{
                                "heading": "核心结论",
                                "key_points": ["本地内嵌索引消除云端往返延迟"],
                                "evidence_refs": ["W1"],
                                "suggested_table_or_callout": null
                            }],
                            "counterarguments_to_address": [],
                            "references": [{
                                "ref_id": "W1",
                                "label": "本地优先智能体",
                                "locator": "wiki://claims/seed-doc"
                            }]
                        });
                        return Json(json!({ "choices": [{ "message": { "content": bp_json.to_string() } }] })).into_response();
                    }

                    // Default: P07 Wiki evolve (used during ColdStart Step B)
                    let wiki_plan = json!({
                        "commit_summary": "wiki(personal_doc): seed initial page",
                        "methodologies_used": ["第一性原理 First Principles"],
                        "operations": [{
                            "action": "upsert",
                            "slug": "claims/seed-doc",
                            "frontmatter": sample_frontmatter(
                                "claims/seed-doc",
                                "claim",
                                "本地优先智能体",
                                0.88,
                                json!([])
                            ),
                            "body_md": valid_four_layer_body(
                                "本地优先软件数据保存在本机。",
                                "外部观点关注多端同步。",
                                "- 个人知识库应坚持本地优先。",
                                "从物理延迟与隐私边界推导。",
                                "冷启动初始化。"
                            )
                        }],
                        "profile_suggestions": []
                    });
                    Json(json!({ "choices": [{ "message": { "content": wiki_plan.to_string() } }] })).into_response()
                },
            ),
        )
        .with_state(state);

    let base_url = spawn_router(app).await;
    // Pin concurrency to 1 in this test so a single simulated batch-2 failure surfaces immediately
    // for SQLite checkpoint-resume verification (adaptive 8->6->4->2->1 backoff is tested separately).
    let llm = LlmClient::new(base_url.clone(), "test-token", "qwen/qwen4-35b-a3b")
        .expect("llm")
        .with_initial_concurrency(1);

    let settings = Settings {
        llm_base_url: base_url.clone(),
        ..Settings::default()
    };
    save_settings(&paths, &settings).expect("save settings");

    let updater = WikiUpdater::spawn(Arc::clone(&store), Arc::clone(&db), paths.clone(), llm.clone());
    let cold_start = ColdStartService::new(
        paths.clone(),
        Arc::clone(&db),
        llm.clone(),
        Some(updater.clone()),
        None,
    );

    // 1. First cold-start run fails deliberately on batch 2 (batch_size = 1 for 2 docs).
    let (prog_tx1, mut prog_rx1) = tokio::sync::mpsc::channel(64);
    let err = cold_start
        .run_cold_start_with_progress(
            ColdStartOptions {
                corpus_dirs: vec![personal_dir.clone()],
                batch_size: 1,
                initial_wiki_seed_limit: 1,
                ..Default::default()
            },
            Some(prog_tx1),
        )
        .await
        .expect_err("first run should fail on batch 2");
    assert!(err.to_string().contains("500"));
    let mut run1_stages = Vec::new();
    while let Ok(p) = prog_rx1.try_recv() {
        run1_stages.push(p.stage);
    }
    assert!(run1_stages.iter().any(|s| s == "corpus_scan"));
    assert!(run1_stages.iter().any(|s| s == "bookmark_cluster"));
    assert!(run1_stages.iter().any(|s| s == "doc_map"));

    let failed_job = db
        .get_latest_job_run("cold_start")
        .expect("latest job")
        .expect("cold_start job exists");
    assert_eq!(failed_job.status, "failed");
    let saved_cp: ColdStartCheckpoint =
        serde_json::from_str(failed_job.checkpoint_json.as_deref().unwrap()).expect("parse cp");
    assert_eq!(saved_cp.completed_doc_batches, 1);

    // 2. Resume with `resume_job_id` — must skip batch 1 and complete cleanly!
    let (prog_tx2, mut prog_rx2) = tokio::sync::mpsc::channel(64);
    let cs_res = cold_start
        .run_cold_start_with_progress(
            ColdStartOptions {
                corpus_dirs: vec![personal_dir.clone()],
                batch_size: 1,
                resume_job_id: Some(failed_job.id.clone()),
                initial_wiki_seed_limit: 1,
                ..Default::default()
            },
            Some(prog_tx2),
        )
        .await
        .expect("resumed cold start must succeed");
    let mut run2_stages = Vec::new();
    while let Ok(p) = prog_rx2.try_recv() {
        run2_stages.push(p.stage);
    }
    assert!(run2_stages.iter().any(|s| s == "doc_map"));
    assert!(run2_stages.iter().any(|s| s == "profile_reduce"));
    assert!(run2_stages.iter().any(|s| s == "wiki_seed"));
    assert!(run2_stages.iter().any(|s| s == "finalize"));
    assert_eq!(cs_res.job_id, failed_job.id);
    assert_eq!(cs_res.directions_count, 1);
    assert_eq!(cs_res.interest_nodes_count, 1);
    assert_eq!(
        p01_calls.load(Ordering::SeqCst),
        3,
        "batch 1 (run1) + batch 2 fail (run1) + batch 2 retry (run2) = 3 calls; batch 1 not re-run!"
    );

    // 3. Configure 1 RSS source and run DailySyncService.
    db.upsert_source(&SourceRow {
        id: "rss_mock".to_owned(),
        kind: "rss".to_owned(),
        platform: "rss".to_owned(),
        config_json: json!({ "xml_url": format!("{base_url}/feed.xml") }).to_string(),
        cursor: None,
        etag: None,
        last_modified: None,
        last_sync_at: None,
        last_error: None,
    })
    .expect("insert rss source");
    db.set_rss_source_override(
        &ideadig_core::RssSourceTarget::Ids(vec!["rss_mock".to_owned()]),
        ideadig_core::RssOverrideAction::Allow,
    )
    .expect("enable rss_mock");

    let feedback = FeedbackService::new(paths.clone(), Arc::clone(&db), Some(updater));
    let test_model = Arc::new(
        ideadig_core::LocalInterestModel::with_encoder(
            Arc::new(HashTestEncoder::new("test-cs-sync")),
            &db,
        )
        .expect("test model"),
    );
    let daily_sync = DailySyncService::new(
        paths.clone(),
        Arc::clone(&db),
        llm.clone(),
        RssConnector::new().expect("rss"),
        None,
        Some(Arc::clone(&store)),
        Some(feedback),
    )
    .with_interest_model(test_model);

    let (tx, mut rx) = tokio::sync::mpsc::channel(32);
    let sync_stats = daily_sync
        .run_daily_sync(SyncTrigger::Manual, Some(tx))
        .await
        .expect("daily sync");

    assert_eq!(sync_stats.rss_fetched, 1);
    assert_eq!(sync_stats.recommended, 1);
    assert_eq!(sync_stats.summarized, 1);
    assert_eq!(sync_stats.novel_candidates_added, 1);
    assert_eq!(
        sync_stats.bookmark_wiki_commits, 0,
        "regular RSS items must NOT auto-commit to Wiki during daily sync"
    );

    let mut progress_stages = Vec::new();
    while let Ok(p) = rx.try_recv() {
        progress_stages.push(p.stage);
    }
    assert!(progress_stages.contains(&"completed".to_owned()));

    let updated_interests = load_interests(&paths).expect("load interests");
    assert_eq!(updated_interests.pending_candidates.len(), 1);
    assert_eq!(
        updated_interests.pending_candidates[0].name,
        "SIMD 零拷贝全文检索"
    );

    let sync_job = db
        .get_latest_job_run("daily_sync")
        .expect("latest daily_sync")
        .expect("daily_sync job exists");
    assert_eq!(sync_job.status, "completed");
    assert!(sync_job.checkpoint_json.is_some());

    // 4. Verify DailyScheduler catch-up logic against the completed daily_sync job.
    let scheduler = DailyScheduler::new("0 0 7 * * *", "07:00", Arc::clone(&db)).expect("sched");
    let now = Utc::now();
    assert!(!scheduler.check_catch_up(now).expect("catch up check"));
    let future = now + ChronoDuration::hours(30);
    assert!(scheduler.check_catch_up(future).expect("future catch up check"));

    // 5. Exercise DocStudioService: P10 blueprint -> P11 streaming draft -> DOCX & MD export!
    let studio = DocStudioService::new(paths.clone(), Arc::clone(&db), llm, Some(Arc::clone(&store)));
    let (project, blueprint) = studio
        .generate_blueprint(BlueprintRequest {
            topic: "本地优先智能体架构".to_owned(),
            output_kind: "report".to_owned(),
            target_audience: Some("工程师".to_owned()),
            target_length_words: Some(1500),
            extra_instructions: None,
        })
        .await
        .expect("generate blueprint");
    assert_eq!(blueprint.title_candidates[0], "本地优先智能体架构白皮书");

    let mut draft_rx = studio
        .generate_draft_stream(&project.id, &blueprint)
        .await
        .expect("draft stream");
    let mut streamed = String::new();
    while let Some(chunk) = draft_rx.recv().await {
        streamed.push_str(&chunk.expect("chunk ok"));
    }
    assert!(streamed.contains("本地优先智能体架构白皮书"));

    let docx_path = studio
        .export_document(&project.id, StudioExportFormat::Docx, None)
        .expect("export docx");
    assert!(docx_path.is_file());
    let docx_bytes = fs::read(&docx_path).expect("read docx");
    assert!(docx_bytes.len() > 200 && &docx_bytes[0..2] == b"PK", "must be a valid OOXML ZIP");

    let md_path = studio
        .export_document(&project.id, StudioExportFormat::Markdown, None)
        .expect("export md");
    assert!(md_path.is_file());
    let md_text = fs::read_to_string(&md_path).expect("read md");
    assert!(md_text.contains("本地优先智能体架构白皮书"));
}

#[tokio::test]
async fn wiki_rejects_duplicate_my_stance_heading_bypass() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::new(tmp.path().to_path_buf());
    ensure_default_configs(&paths).expect("configs");
    let db = Arc::new(Database::open(&paths.db_path()).expect("db"));
    let store = Arc::new(WikiStore::open(&paths).expect("wiki"));

    let dup_body = format!(
        "{SECTION_FACT}\n- Fact [S1]\n\n\
         {SECTION_EXT_VIEW}\n- Ext view [S1]\n\n\
         {SECTION_MY_STANCE}\n（尚无已确认个人立场）\n\n\
         {SECTION_MY_STANCE}\n- Sneaky injected stance\n\n\
         {SECTION_AI_INFERENCE}\n- [第一性原理] Inference\n\n\
         {SECTION_EVOLUTION}\n- 2026-12-19: Created\n"
    );

    let app = Router::new().route(
        "/chat/completions",
        post(move |_body: Json<Value>| {
            let body = dup_body.clone();
            async move {
                let plan = json!({
                    "operations": [{
                        "action": "create",
                        "slug": "digests/dup-stance-bypass",
                        "frontmatter": sample_frontmatter(
                            "digests/dup-stance-bypass",
                            "digest",
                            "Dup Stance Bypass",
                            0.7,
                            json!([])
                        ),
                        "body_md": body
                    }],
                    "commit_summary": "attempt duplicate stance heading",
                    "methodologies_used": ["第一性原理"],
                    "profile_suggestions": []
                });
                Json(json!({
                    "choices": [{ "message": { "content": plan.to_string() } }]
                }))
            }
        }),
    );

    let base_url = spawn_router(app).await;
    let llm = LlmClient::new(base_url, "test-token", "mock-model").expect("llm");
    let updater = WikiUpdater::spawn(Arc::clone(&store), Arc::clone(&db), paths, llm);

    let err = updater
        .enqueue(WikiEvolveJob {
            trigger_kind: WikiTriggerKind::ExternalBookmark,
            source: WikiSourcePayload {
                source_id: "bm_1".to_owned(),
                kind: "bookmark".to_owned(),
                title: "External Bookmark".to_owned(),
                locator: "https://example.com/article".to_owned(),
                author: Some("bob".to_owned()),
                content: "External article".to_owned(),
                user_note: None,
            },
            hint_query: None,
            doc_sha256: None,
        })
        .await
        .expect_err("duplicate [MY_STANCE] heading must be rejected");
    assert!(
        err.to_string().contains("duplicate"),
        "expected duplicate heading error, got: {err}"
    );
    assert!(
        store.read("digests/dup-stance-bypass").is_err(),
        "rejected page must not be persisted"
    );
}

#[tokio::test]
async fn wiki_rejects_lowercase_my_stance_heading_on_external_bookmark() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::new(tmp.path().to_path_buf());
    ensure_default_configs(&paths).expect("configs");
    let db = Arc::new(Database::open(&paths.db_path()).expect("db"));
    let store = Arc::new(WikiStore::open(&paths).expect("wiki"));

    let lower_stance_body = format!(
        "{SECTION_FACT}\n- Fact [S1]\n\n\
         {SECTION_EXT_VIEW}\n- Ext view [S1]\n\n\
         {SECTION_MY_STANCE}\n（尚无已确认个人立场）\n\n\
         ## [my_stance]\n- Sneaky lowercase stance\n\n\
         {SECTION_AI_INFERENCE}\n- [第一性原理] Inference\n\n\
         {SECTION_EVOLUTION}\n- 2026-12-19: Created\n"
    );

    let app = Router::new().route(
        "/chat/completions",
        post(move |_body: Json<Value>| {
            let body = lower_stance_body.clone();
            async move {
                let plan = json!({
                    "operations": [{
                        "action": "create",
                        "slug": "digests/lower-stance-bypass",
                        "frontmatter": sample_frontmatter(
                            "digests/lower-stance-bypass",
                            "digest",
                            "Lowercase Stance Bypass",
                            0.7,
                            json!([])
                        ),
                        "body_md": body
                    }],
                    "commit_summary": "attempt lowercase stance heading",
                    "methodologies_used": ["第一性原理"],
                    "profile_suggestions": []
                });
                Json(json!({
                    "choices": [{ "message": { "content": plan.to_string() } }]
                }))
            }
        }),
    );

    let base_url = spawn_router(app).await;
    let llm = LlmClient::new(base_url, "test-token", "mock-model").expect("llm");
    let updater = WikiUpdater::spawn(Arc::clone(&store), Arc::clone(&db), paths, llm);

    let err = updater
        .enqueue(WikiEvolveJob {
            trigger_kind: WikiTriggerKind::ExternalBookmark,
            source: WikiSourcePayload {
                source_id: "bm_lower".to_owned(),
                kind: "bookmark".to_owned(),
                title: "External Bookmark".to_owned(),
                locator: "https://example.com/lowercase-stance".to_owned(),
                author: Some("bob".to_owned()),
                content: "External article".to_owned(),
                user_note: None,
            },
            hint_query: None,
            doc_sha256: None,
        })
        .await
        .expect_err("lowercase ## [my_stance] heading on ExternalBookmark must be rejected");
    assert!(
        err.to_string().contains("MY_STANCE") || err.to_string().contains("duplicate"),
        "expected stance rejection error, got: {err}"
    );
    assert!(
        store.read("digests/lower-stance-bypass").is_err(),
        "rejected page must not be persisted"
    );
}

#[tokio::test]
async fn wiki_rolls_back_multipage_batch_on_write_failure() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::new(tmp.path().to_path_buf());
    ensure_default_configs(&paths).expect("configs");
    let db = Arc::new(Database::open(&paths.db_path()).expect("db"));
    let store = Arc::new(WikiStore::open(&paths).expect("wiki"));

    let initial_body = valid_four_layer_body(
        "Original fact",
        "Original ext",
        "- Original stance",
        "Original inf",
        "Initial commit",
    );
    let updated_body = valid_four_layer_body(
        "Modified fact",
        "Modified ext",
        "- Modified stance",
        "Modified inf",
        "Should be rolled back",
    );

    let call_count = Arc::new(AtomicUsize::new(0));
    let c_clone = Arc::clone(&call_count);
    let init_clone = initial_body.clone();
    let upd_clone = updated_body.clone();

    let app = Router::new().route(
        "/chat/completions",
        post(move |_body: Json<Value>| {
            let n = c_clone.fetch_add(1, Ordering::SeqCst);
            let init_b = init_clone.clone();
            let upd_b = upd_clone.clone();
            async move {
                let plan = if n == 0 {
                    json!({
                        "operations": [{
                            "action": "create",
                            "slug": "concepts/existing-page",
                            "frontmatter": sample_frontmatter(
                                "concepts/existing-page",
                                "concept",
                                "Existing Page",
                                0.8,
                                json!([])
                            ),
                            "body_md": init_b
                        }],
                        "commit_summary": "seed existing page",
                        "methodologies_used": ["第一性原理"],
                        "profile_suggestions": []
                    })
                } else {
                    json!({
                        "operations": [
                            {
                                "action": "update",
                                "slug": "concepts/existing-page",
                                "frontmatter": sample_frontmatter(
                                    "concepts/existing-page",
                                    "concept",
                                    "Existing Page Updated",
                                    0.9,
                                    json!([])
                                ),
                                "body_md": upd_b
                            },
                            {
                                "action": "create",
                                "slug": "concepts/transient-new-page",
                                "frontmatter": sample_frontmatter(
                                    "concepts/transient-new-page",
                                    "concept",
                                    "Transient New Page",
                                    0.7,
                                    json!([])
                                ),
                                "body_md": upd_b
                            },
                            {
                                "action": "create",
                                "slug": "concepts/ro-dir/child-page",
                                "frontmatter": sample_frontmatter(
                                    "concepts/ro-dir/child-page",
                                    "concept",
                                    "Blocked Child",
                                    0.7,
                                    json!([])
                                ),
                                "body_md": upd_b
                            }
                        ],
                        "commit_summary": "multi-page batch that must roll back",
                        "methodologies_used": ["第一性原理"],
                        "profile_suggestions": []
                    })
                };
                Json(json!({
                    "choices": [{ "message": { "content": plan.to_string() } }]
                }))
            }
        }),
    );

    let base_url = spawn_router(app).await;
    let llm = LlmClient::new(base_url, "test-token", "mock-model").expect("llm");
    let updater = WikiUpdater::spawn(Arc::clone(&store), Arc::clone(&db), paths, llm);

    updater
        .enqueue(WikiEvolveJob {
            trigger_kind: WikiTriggerKind::PersonalDoc,
            source: WikiSourcePayload {
                source_id: "doc_1".to_owned(),
                kind: "personal_doc".to_owned(),
                title: "Seed".to_owned(),
                locator: "corpus://doc_1".to_owned(),
                author: None,
                content: "Seed".to_owned(),
                user_note: None,
            },
            hint_query: None,
            doc_sha256: None,
        })
        .await
        .expect("initial seed succeeds");

    let original_bytes = fs::read(store.wiki_root().join("concepts/existing-page.md")).expect("read orig");

    // Make `<wiki_root>/concepts/ro-dir` readable/traversable (so snapshot sees ENOENT) but non-writable
    // so op 1 & op 2 write to disk, op 3 fails write_file_atomic, and rollback restores op 1 & deletes op 2.
    let ro_dir = store.wiki_root().join("concepts/ro-dir");
    fs::create_dir_all(&ro_dir).expect("create ro-dir");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o555)).expect("chmod 0555");
    }

    let err = updater
        .enqueue(WikiEvolveJob {
            trigger_kind: WikiTriggerKind::PersonalDoc,
            source: WikiSourcePayload {
                source_id: "doc_2".to_owned(),
                kind: "personal_doc".to_owned(),
                title: "Failing Batch".to_owned(),
                locator: "corpus://doc_2".to_owned(),
                author: None,
                content: "Batch".to_owned(),
                user_note: None,
            },
            hint_query: None,
            doc_sha256: None,
        })
        .await
        .expect_err("multi-page write must fail when one target cannot be written");
    assert!(!err.to_string().is_empty());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o755));
    }

    let restored_bytes = fs::read(store.wiki_root().join("concepts/existing-page.md")).expect("read after");
    assert_eq!(
        restored_bytes, original_bytes,
        "existing page must be restored to exact original bytes on rollback"
    );
    assert!(
        !store.wiki_root().join("concepts/transient-new-page.md").exists(),
        "newly created sibling page must be deleted on rollback"
    );
}

#[tokio::test]
async fn daily_sync_short_circuits_duplicates_and_respects_sync_options() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::new(tmp.path().to_path_buf());
    ensure_default_configs(&paths).expect("configs");
    let db = Arc::new(Database::open(&paths.db_path()).expect("db"));

    save_interests(
        &paths,
        &InterestsConfig {
            custom_keywords: Vec::new(),
            directions: vec![Direction {
                id: "dir_ai".to_owned(),
                name: "AI Infra".to_owned(),
                description: "Local agents".to_owned(),
                weight: 0.9,
                nodes: vec![InterestNode {
                    id: "node_local_ai".to_owned(),
                    name: "Local AI".to_owned(),
                    description: "Embedded AI".to_owned(),
                    weight: 0.9,
                    source: "seed".to_owned(),
                }],
            }],
            pending_candidates: Vec::new(),
        },
    )
    .expect("save interests");

    let p25_calls = Arc::new(AtomicUsize::new(0));
    let llm_calls = Arc::new(AtomicUsize::new(0));
    let p25_c = Arc::clone(&p25_calls);
    let llm_c = Arc::clone(&llm_calls);

    let rss_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0"><channel><title>Mock</title>
<item>
  <guid>rss-dup-1</guid>
  <title>Local AI Dedup Verification</title>
  <link>https://example.com/posts/dedup-1?utm_source=rss</link>
  <description>Detailed technical post about local AI deduplication and SQLite WAL performance across daily sync runs.</description>
</item>
</channel></rss>"#;

    let app = Router::new()
        .route(
            "/feed.xml",
            get(move |headers: axum::http::HeaderMap| async move {
                if headers.get(header::IF_NONE_MATCH).is_some() {
                    return (axum::http::StatusCode::NOT_MODIFIED, "").into_response();
                }
                (
                    [(header::ETAG, "\"etag-v1\"")],
                    rss_xml,
                )
                    .into_response()
            }),
        )
        .route(
            "/chat/completions",
            post(move |Json(body): Json<Value>| {
                let p25_c = Arc::clone(&p25_c);
                let c = Arc::clone(&llm_c);
                async move {
                    let sys = body["messages"][0]["content"].as_str().unwrap_or("");
                    let content = if sys.contains("兴趣画像与个性化评分规则") {
                        json!({
                            "interest_profile": {
                                "long_term_interests": "Local AI",
                                "short_term_interests": "SQLite",
                                "positive_preferences": "benchmarks",
                                "negative_preferences": "spam",
                                "quality_depth_innovation": "high",
                                "emerging_interests": "dedup"
                            },
                            "profile_rules": [{ "profile_id": "tech-news", "custom_rules": "prefer benchmarks" }]
                        })
                        .to_string()
                    } else if sys.contains("理解与评分") {
                        p25_c.fetch_add(1, Ordering::SeqCst);
                        json!({
                            "results": [{
                                "index": 0,
                                "item_id": "",
                                "profile_id": "tech-news",
                                "zh_title": "本地 AI 去重验证",
                                "topics": ["local-ai"],
                                "keywords": ["dedup"],
                                "claims": ["wal fast"],
                                "innovation": "simhash",
                                "scores": { "quality": 8.5, "importance": 8.5, "originality": 8.5, "info_gain": 8.5 }
                            }]
                        })
                        .to_string()
                    } else if sys.contains("精排") {
                        json!({
                            "results": [{
                                "index": 0,
                                "item_id": "",
                                "semantic": 0.9,
                                "recommend_reason": "命中本地 AI 去重方向"
                            }]
                        })
                        .to_string()
                    } else if sys.contains("# Tool planning") {
                        json!({ "tool_requests": [] }).to_string()
                    } else {
                        c.fetch_add(1, Ordering::SeqCst);
                        json!({
                            "summary_one_liner": "Short summary",
                            "blocks": [{
                                "id": "summary",
                                "title": "摘要",
                                "content": "Short markdown summary",
                                "source_refs": []
                            }],
                            "methodology_notes": [],
                            "novel_interest_candidate": null
                        })
                        .to_string()
                    };
                    Json(json!({
                        "choices": [{ "message": { "content": content } }]
                    }))
                }
            }),
        );

    let base_url = spawn_router(app).await;
    db.upsert_source(&SourceRow {
        id: "rss_1".to_owned(),
        kind: "rss".to_owned(),
        platform: "rss".to_owned(),
        config_json: json!({ "xml_url": format!("{base_url}/feed.xml") }).to_string(),
        cursor: None,
        etag: None,
        last_modified: None,
        last_sync_at: None,
        last_error: None,
    })
    .expect("upsert rss source");
    db.set_rss_source_override(
        &ideadig_core::RssSourceTarget::Ids(vec!["rss_1".to_owned()]),
        ideadig_core::RssOverrideAction::Allow,
    )
    .expect("enable rss_1");

    let llm = LlmClient::new(base_url.clone(), "test-token", "mock-model").expect("llm");
    let test_model = Arc::new(
        ideadig_core::LocalInterestModel::with_encoder(
            Arc::new(HashTestEncoder::new("test-dup")),
            &db,
        )
        .expect("model"),
    );
    let sync = DailySyncService::new(
        paths,
        Arc::clone(&db),
        llm,
        RssConnector::new().expect("rss"),
        None,
        None,
        None,
    )
    .with_interest_model(test_model);

    // Run 1: fetches, runs P25 + P26 + P06 once, persists item + ETag.
    let s1 = sync
        .run_daily_sync_with_options(
            SyncTrigger::Manual,
            SyncOptions {
                force: false,
                platforms: Some(vec!["rss".to_owned()]),
            },
            None,
        )
        .await
        .expect("run 1");
    assert_eq!(s1.rss_fetched, 1);
    assert_eq!(s1.recommended, 1);
    assert_eq!(s1.summarized, 1);
    assert_eq!(p25_calls.load(Ordering::SeqCst), 1);
    assert_eq!(llm_calls.load(Ordering::SeqCst), 1);

    // Run 2 with force=true: bypasses ETag 304 so RSS refetches item, but cross-day L1 dedupe
    // MUST skip P25, P26, and P06 completely!
    let s2 = sync
        .run_daily_sync_with_options(
            SyncTrigger::Manual,
            SyncOptions {
                force: true,
                platforms: Some(vec!["rss".to_owned()]),
            },
            None,
        )
        .await
        .expect("run 2");
    assert_eq!(s2.rss_fetched, 1, "force=true must ignore ETag 304");
    assert_eq!(s2.recommended, 0, "duplicate non-bookmark must not enter pool again");
    assert_eq!(s2.summarized, 0, "duplicate must not re-run P06");
    assert_eq!(
        p25_calls.load(Ordering::SeqCst),
        1,
        "duplicate must short-circuit BEFORE P25"
    );
    assert_eq!(
        llm_calls.load(Ordering::SeqCst),
        1,
        "duplicate must short-circuit BEFORE P06"
    );

    // Run 3 with platforms=["twitter"]: must skip RSS entirely.
    let s3 = sync
        .run_daily_sync_with_options(
            SyncTrigger::Manual,
            SyncOptions {
                force: true,
                platforms: Some(vec!["twitter".to_owned()]),
            },
            None,
        )
        .await
        .expect("run 3");
    assert_eq!(s3.rss_fetched, 0, "platforms filter must skip RSS when unlisted");
}

#[tokio::test]
async fn daily_sync_blocks_when_no_interest_nodes_exist() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::new(dir.path());
    paths.ensure_dirs().expect("dirs");
    let db = Arc::new(Database::open(&paths.db_path()).expect("db"));

    let rss_calls = Arc::new(AtomicUsize::new(0));
    let jev_calls = Arc::new(AtomicUsize::new(0));
    let rss_c = Arc::clone(&rss_calls);
    let jev_c = Arc::clone(&jev_calls);

    let app = Router::new()
        .route(
            "/feed.xml",
            get(move || {
                let c = Arc::clone(&rss_c);
                async move {
                    c.fetch_add(1, Ordering::SeqCst);
                    "<rss version=\"2.0\"><channel><title>Mock</title></channel></rss>"
                }
            }),
        )
        .route(
            "/decisions",
            post(move || {
                let c = Arc::clone(&jev_c);
                async move {
                    c.fetch_add(1, Ordering::SeqCst);
                    Json(json!({ "answers": {} }))
                }
            }),
        );
    let base_url = spawn_router(app).await;

    db.upsert_source(&SourceRow {
        id: "rss_blocked".to_owned(),
        kind: "rss".to_owned(),
        platform: "rss".to_owned(),
        config_json: json!({ "xml_url": format!("{base_url}/feed.xml") }).to_string(),
        cursor: None,
        etag: None,
        last_modified: None,
        last_sync_at: None,
        last_error: None,
    })
    .expect("upsert rss source");
    db.set_rss_source_override(
        &ideadig_core::RssSourceTarget::Ids(vec!["rss_blocked".to_owned()]),
        ideadig_core::RssOverrideAction::Allow,
    )
    .expect("enable rss_blocked");

    let llm = LlmClient::new(base_url.clone(), "test-token", "mock-model").expect("llm");
    let sync = DailySyncService::new(
        paths,
        Arc::clone(&db),
        llm,
        RssConnector::new().expect("rss"),
        None,
        None,
        None,
    );

    let err = sync
        .run_daily_sync(SyncTrigger::Manual, None)
        .await
        .expect_err("daily sync must reject when interests have no nodes");
    assert!(
        err.to_string().contains("尚未生成关注点"),
        "unexpected error: {err}"
    );
    assert_eq!(rss_calls.load(Ordering::SeqCst), 0, "must not fetch RSS");
    assert_eq!(jev_calls.load(Ordering::SeqCst), 0, "must not invoke JEV");
    assert!(
        db.list_job_runs(Some("daily_sync"), 10)
            .expect("list runs")
            .is_empty(),
        "must not record a daily_sync job when gated"
    );
}

#[tokio::test]
async fn daily_sync_local_cpu_ranker_filters_bilingual_rss_without_jev() {
    use axum::http::StatusCode;
    use ideadig_core::FeedFilter;
    use tempfile::TempDir;

    let tmp = TempDir::new().expect("tempdir");
    let paths = AppPaths::new(tmp.path().join("data"));
    ensure_default_configs(&paths).expect("default configs");
    let db = Arc::new(Database::open(&paths.db_path()).expect("open db"));

    let interests = InterestsConfig {
        custom_keywords: Vec::new(),
        directions: vec![
            Direction {
                id: "dir_ai".to_owned(),
                name: "AI 基础设施".to_owned(),
                description: "端侧大模型推理、量化部署与 Agent 运行时".to_owned(),
                weight: 0.9,
                nodes: vec![InterestNode {
                    id: "node_infer".to_owned(),
                    name: "端侧大模型推理优化".to_owned(),
                    description: "4-bit 量化、KV Cache 压缩、MLX 与低延迟本地推理".to_owned(),
                    weight: 0.9,
                    source: "seed".to_owned(),
                }],
            },
            Direction {
                id: "dir_global".to_owned(),
                name: "出海与全球化产品".to_owned(),
                description: "海外市场分层、区域定价与增长".to_owned(),
                weight: 0.85,
                nodes: vec![InterestNode {
                    id: "node_tier".to_owned(),
                    name: "出海市场分层匹配".to_owned(),
                    description: "北美高客单付费与东南亚拉美新兴市场分层切入策略".to_owned(),
                    weight: 0.85,
                    source: "seed".to_owned(),
                }],
            },
        ],
        pending_candidates: Vec::new(),
    };
    save_interests(&paths, &interests).expect("save interests");

    let llm_calls = Arc::new(AtomicUsize::new(0));
    let llm_calls_c = Arc::clone(&llm_calls);
    let jev_calls = Arc::new(AtomicUsize::new(0));
    let jev_calls_c = Arc::clone(&jev_calls);

    let rss_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0"><channel><title>Bilingual Test Feed</title><link>https://example.com</link>
<item>
  <guid>zh-ai-1</guid>
  <title>Apple Silicon MLX 4-bit 量化与 KV Cache 压缩实测</title>
  <link>https://example.com/zh-ai-1</link>
  <description>详细对比端侧大模型推理引擎在本地部署中的吞吐与延迟优化表现。</description>
</item>
<item>
  <guid>en-global-1</guid>
  <title>Tiered SaaS pricing strategies across North America and Southeast Asia</title>
  <link>https://example.com/en-global-1</link>
  <description>Regional purchasing power parity and subscription monetization benchmarks in US, LATAM, and SEA emerging markets.</description>
</item>
<item>
  <guid>zh-cook-1</guid>
  <title>春季家常红烧排骨怎么炖更软烂入味</title>
  <link>https://example.com/zh-cook-1</link>
  <description>冷水焯水去腥，冰糖炒糖色，小火慢炖四十分钟收汁。</description>
</item>
</channel></rss>"#;

    let app = Router::new()
        .route(
            "/feed.xml",
            get(move || {
                let xml = rss_xml.to_owned();
                async move { (StatusCode::OK, [("content-type", "application/rss+xml")], xml) }
            }),
        )
        .route(
            "/decisions",
            post(move || {
                let jev_calls = Arc::clone(&jev_calls_c);
                async move {
                    jev_calls.fetch_add(1, Ordering::SeqCst);
                    StatusCode::INTERNAL_SERVER_ERROR
                }
            }),
        )
        .route(
            "/chat/completions",
            post(move |Json(body): Json<Value>| {
                let llm_calls = Arc::clone(&llm_calls_c);
                async move {
                    let sys = body["messages"][0]["content"].as_str().unwrap_or("");
                    let usr = body["messages"][1]["content"].as_str().unwrap_or("");
                    let content = if sys.contains("兴趣画像与个性化评分规则") {
                        json!({
                            "interest_profile": {
                                "long_term_interests": "端侧大模型推理与出海定价",
                                "short_term_interests": "MLX 量化",
                                "positive_preferences": "实测基准与区域定价数据",
                                "negative_preferences": "菜谱与生活娱乐",
                                "quality_depth_innovation": "高信噪比",
                                "emerging_interests": "KV Cache"
                            },
                            "profile_rules": [{ "profile_id": "tech-news", "custom_rules": "过滤非技术内容" }]
                        })
                        .to_string()
                    } else if sys.contains("理解与评分") {
                        let start = usr.find("<untrusted_items>").unwrap() + "<untrusted_items>".len();
                        let end = usr.find("</untrusted_items>").unwrap();
                        let arr: Vec<Value> = serde_json::from_str(usr[start..end].trim()).unwrap();
                        let results: Vec<Value> = arr
                            .iter()
                            .map(|it| {
                                let title = it["title"].as_str().unwrap_or("");
                                let q = if title.contains("排骨") { 1.5 } else { 8.5 };
                                json!({
                                    "index": it["index"],
                                    "item_id": it["item_id"],
                                    "profile_id": "tech-news",
                                    "zh_title": title,
                                    "topics": [if title.contains("排骨") { "cooking" } else if title.contains("MLX") { "local-ai" } else { "saas" }],
                                    "keywords": ["kw"],
                                    "claims": ["claim"],
                                    "innovation": "innov",
                                    "scores": { "quality": q, "importance": q, "originality": q, "info_gain": q }
                                })
                            })
                            .collect();
                        json!({ "results": results }).to_string()
                    } else if sys.contains("精排") {
                        let start = usr.find("<untrusted_items>").unwrap() + "<untrusted_items>".len();
                        let end = usr.find("</untrusted_items>").unwrap();
                        let arr: Vec<Value> = serde_json::from_str(usr[start..end].trim()).unwrap();
                        let results: Vec<Value> = arr
                            .iter()
                            .map(|it| {
                                let title = it["title"].as_str().unwrap_or("");
                                json!({
                                    "index": it["index"],
                                    "item_id": it["item_id"],
                                    "semantic": if title.contains("排骨") { 0.05 } else { 0.90 },
                                    "recommend_reason": "命中核心关注点"
                                })
                            })
                            .collect();
                        json!({ "results": results }).to_string()
                    } else if sys.contains("# Tool planning") {
                        json!({ "tool_requests": [] }).to_string()
                    } else {
                        llm_calls.fetch_add(1, Ordering::SeqCst);
                        json!({
                            "summary_one_liner": "核心摘要",
                            "blocks": [{
                                "id": "summary",
                                "title": "摘要",
                                "content": "本地 CPU 排序放行",
                                "source_refs": []
                            }],
                            "methodology_notes": [],
                            "novel_interest_candidate": null
                        })
                        .to_string()
                    };
                    Json(json!({
                        "choices": [{ "message": { "content": content } }]
                    }))
                }
            }),
        );
    let base_url = spawn_router(app).await;

    db.upsert_source(&SourceRow {
        id: "rss_local_cpu".to_owned(),
        kind: "rss".to_owned(),
        platform: "rss".to_owned(),
        config_json: json!({ "xml_url": format!("{base_url}/feed.xml") }).to_string(),
        cursor: None,
        etag: None,
        last_modified: None,
        last_sync_at: None,
        last_error: None,
    })
    .expect("upsert rss source");
    db.set_rss_source_override(
        &ideadig_core::RssSourceTarget::Ids(vec!["rss_local_cpu".to_owned()]),
        ideadig_core::RssOverrideAction::Allow,
    )
    .expect("enable rss_local_cpu");

    let llm = LlmClient::new(base_url.clone(), "test-token", "mock-model")
        .expect("llm")
        .with_initial_concurrency(4);
    let test_model = Arc::new(
        ideadig_core::LocalInterestModel::with_encoder(
            Arc::new(HashTestEncoder::new(ideadig_core::BUNDLED_MODEL_NAME)),
            &db,
        )
        .expect("model"),
    );
    let sync = DailySyncService::new(
        paths,
        Arc::clone(&db),
        llm,
        RssConnector::new().expect("rss"),
        None,
        None,
        None,
    )
    .with_interest_model(test_model);

    let stats = sync
        .run_daily_sync_with_options(
            SyncTrigger::Manual,
            SyncOptions {
                force: true,
                platforms: Some(vec!["rss".to_owned()]),
            },
            None,
        )
        .await
        .expect("local cpu daily sync");

    assert_eq!(stats.rss_fetched, 3);
    assert_eq!(jev_calls.load(Ordering::SeqCst), 0, "LocalCpu must make ZERO cloud JEV requests");
    assert_eq!(
        stats.recommended, 2,
        "relevant ZH + cross-lingual EN items should pass while cooking recipe is filtered out"
    );
    assert_eq!(stats.summarized, 2);
    assert_eq!(llm_calls.load(Ordering::SeqCst), 2, "P06 LLM should run only on the 2 passed items");

    let feed = db
        .query_feed(&FeedFilter {
            is_recommended: Some(true),
            limit: Some(10),
            ..Default::default()
        })
        .expect("query recommended feed");
    assert_eq!(feed.len(), 2);
    let urls: Vec<&str> = feed.iter().map(|f| f.canonical_url.as_str()).collect();
    assert!(urls.contains(&"https://example.com/zh-ai-1"));
    assert!(urls.contains(&"https://example.com/en-global-1"));
    assert!(!urls.contains(&"https://example.com/zh-cook-1"));

    // All 3 fetched RSS items (including non-recommended cooking article) must be archived in `全部` RSS directory.
    let today_local = chrono::Local::now().format("%Y-%m-%d").to_string();
    let all_rss_today = db
        .list_rss_directory(&today_local, None)
        .expect("list_rss_directory today");
    assert_eq!(all_rss_today.len(), 3, "all 3 fetched RSS items must be saved under today's RSS directory");
    assert!(
        tmp.path().join("data").join("rss").join(&today_local).is_dir(),
        "on-disk <data_root>/rss/<YYYY-MM-DD> directory must be created"
    );

    // Verify embeddings were cached in SQLite text_embeddings for nodes and persisted feed items.
    let mut keys: Vec<String> = vec!["node:node_infer".to_owned(), "node:node_tier".to_owned()];
    for item in &feed {
        keys.push(format!("feed:{}", item.id));
    }
    let cached = db
        .get_embeddings_batch(ideadig_core::BUNDLED_MODEL_NAME, &keys)
        .expect("read cached embeddings");
    assert_eq!(cached.len(), 4, "expected 2 node + 2 feed embeddings cached in SQLite");
}

#[tokio::test]
async fn cold_start_preserves_existing_profile_edits() {
    use ideadig_core::{WorldviewItem, WritingStyle, load_profile, save_profile};

    let dir = tempfile::tempdir().expect("tempdir");
    let data_dir = dir.path().join("data");
    let personal_dir = dir.path().join("personal");
    fs::create_dir_all(&personal_dir).expect("mkdir personal");
    fs::write(
        personal_dir.join("note.md"),
        "# 架构笔记\n\n本地优先软件沉淀长期复利。",
    )
    .expect("write note");

    let paths = AppPaths::new(&data_dir);
    ensure_default_configs(&paths).expect("ensure configs");
    let db = Arc::new(Database::open(&paths.db_path()).expect("open db"));

    let edited_profile = ProfileConfig {
        worldview: vec![WorldviewItem {
            id: "wv_user".to_owned(),
            statement: "用户手动编辑的世界观".to_owned(),
            source_doc_ids: vec!["manual".to_owned()],
        }],
        stances: vec![StanceItem {
            id: "st_user".to_owned(),
            position: "用户手动编辑的个人立场".to_owned(),
            confidence: 0.95,
            source_doc_ids: vec!["manual".to_owned()],
        }],
        criteria: vec![],
        writing_style: WritingStyle {
            summary: "用户自定义文风".to_owned(),
            ..Default::default()
        },
    };
    save_profile(&paths, &edited_profile).expect("save user-edited profile");

    let app = Router::new().route(
        "/chat/completions",
        post(|Json(body): Json<Value>| async move {
            let sys = body["messages"][0]["content"].as_str().unwrap_or("");
            let content = if sys.contains("Reduce 阶段") {
                json!({
                    "interests": {
                        "directions": [{
                            "id": "dir_ai",
                            "name": "AI 工程",
                            "description": "AI engineering",
                            "nodes": [{
                                "id": "node_local",
                                "name": "本地优先",
                                "description": "Local-first",
                                "source": "seed"
                            }]
                        }]
                    },
                    "profile": {
                        "worldview": [{ "id": "wv_ai", "statement": "AI 覆盖世界观", "source_doc_ids": ["doc1"] }],
                        "stances": [{ "id": "st_ai", "position": "AI 覆盖立场", "confidence": 0.5, "source_doc_ids": ["doc1"] }],
                        "criteria": [],
                        "writing_style": { "summary": "AI 覆盖文风" }
                    }
                })
                .to_string()
            } else {
                json!({
                    "topics": [{ "domain": "AI", "keywords": ["本地优先"], "doc_ids": ["doc1"] }],
                    "stances": [],
                    "worldview_signals": [],
                    "decision_criteria": [],
                    "style_observations": {}
                })
                .to_string()
            };
            Json(json!({ "choices": [{ "message": { "content": content } }] }))
        }),
    );

    let base_url = spawn_router(app).await;
    let llm = LlmClient::new(base_url, "test-token", "mock-model")
        .expect("llm")
        .with_initial_concurrency(1);
    let cold_start = ColdStartService::new(paths.clone(), db, llm, None, None);

    let res = cold_start
        .run_cold_start(ColdStartOptions {
            corpus_dirs: vec![personal_dir],
            batch_size: 1,
            ..Default::default()
        })
        .await
        .expect("cold start should succeed");
    assert_eq!(res.directions_count, 1);
    assert_eq!(res.interest_nodes_count, 1);

    let after_profile = load_profile(&paths).expect("load profile after cold start");
    assert_eq!(
        after_profile, edited_profile,
        "non-empty existing profile.yaml must be preserved untouched across cold-start re-runs"
    );
}

#[tokio::test]
async fn unreachable_rss_host_sets_24h_cooldown_and_skips_next_sync() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::new(tmp.path());
    ensure_default_configs(&paths).expect("ensure_default_configs");

    let mut interests = InterestsConfig::default();
    interests.directions.push(Direction {
        id: "dir_ai".to_owned(),
        name: "AI".to_owned(),
        description: "AI systems".to_owned(),
        weight: 0.9,
        nodes: vec![InterestNode {
            id: "node_ai".to_owned(),
            name: "Local Agents".to_owned(),
            description: "Local AI agents".to_owned(),
            weight: 0.9,
            source: "user".to_owned(),
        }],
    });
    save_interests(&paths, &interests).expect("save_interests");

    let closed_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let dead_port = closed_listener.local_addr().expect("addr").port();
    drop(closed_listener);

    let db = Arc::new(Database::open(&paths.db_path()).expect("db"));
    db.upsert_source(&SourceRow {
        id: "rss_unreachable".to_owned(),
        kind: "rss".to_owned(),
        platform: "rss".to_owned(),
        config_json: json!({
            "title": "Dead Host Feed",
            "xml_url": format!("http://127.0.0.1:{dead_port}/rss.xml")
        })
        .to_string(),
        cursor: None,
        etag: None,
        last_modified: None,
        last_sync_at: None,
        last_error: None,
    })
    .expect("upsert dead rss");
    db.set_rss_source_override(
        &ideadig_core::RssSourceTarget::Ids(vec!["rss_unreachable".to_owned()]),
        ideadig_core::RssOverrideAction::Allow,
    )
    .expect("enable rss_unreachable");

    let llm = LlmClient::new("http://127.0.0.1:1/v1", "tok", "mock").expect("llm");

    let test_model = Arc::new(
        ideadig_core::LocalInterestModel::with_encoder(
            Arc::new(HashTestEncoder::new("test-unreachable")),
            &db,
        )
        .expect("model"),
    );
    let daily_sync = DailySyncService::new(
        paths.clone(),
        Arc::clone(&db),
        llm,
        RssConnector::new().expect("rss"),
        None,
        None,
        None,
    )
    .with_interest_model(test_model);

    // 1. First sync hits TCP connect refused -> sets skip_until ~24h ahead.
    let stats1 = daily_sync
        .run_daily_sync_with_options(
            SyncTrigger::Manual,
            SyncOptions {
                force: false,
                platforms: Some(vec!["rss".to_owned()]),
            },
            None,
        )
        .await
        .expect("sync 1");
    assert_eq!(stats1.errors.len(), 1);
    assert!(stats1.errors[0].contains("1 天内不再抓取"));
    let skip_map = db.list_source_skip_until("rss").expect("skip map");
    let until_str = skip_map
        .get("rss_unreachable")
        .expect("skip_until must be set on host connect failure");
    let until_dt = chrono::DateTime::parse_from_rfc3339(until_str)
        .expect("valid rfc3339")
        .with_timezone(&Utc);
    let remaining_hours = (until_dt - Utc::now()).num_hours();
    assert!(
        (23..=24).contains(&remaining_hours),
        "expected ~24h cooldown, got {remaining_hours}h"
    );

    // 2. Second sync within 24h skips the dead host without attempting connection or adding errors.
    let (tx, mut rx) = tokio::sync::mpsc::channel(32);
    let stats2 = daily_sync
        .run_daily_sync_with_options(
            SyncTrigger::Manual,
            SyncOptions {
                force: true,
                platforms: Some(vec!["rss".to_owned()]),
            },
            Some(tx),
        )
        .await
        .expect("sync 2");
    assert!(
        stats2.errors.is_empty(),
        "second sync within 24h must skip dead RSS host; errors={:?}",
        stats2.errors
    );
    let mut saw_skip_msg = false;
    while let Ok(p) = rx.try_recv() {
        if p.message.contains("已跳过 1 个 24 小时内无法连接主机的 RSS 订阅源") {
            saw_skip_msg = true;
        }
    }
    assert!(
        saw_skip_msg,
        "progress log must report skipped unreachable RSS source"
    );
}

struct HashTestEncoder {
    model_id: String,
    overrides: Mutex<std::collections::HashMap<String, Vec<f32>>>,
}

impl HashTestEncoder {
    fn new(model_id: &str) -> Self {
        Self {
            model_id: model_id.to_owned(),
            overrides: Mutex::new(std::collections::HashMap::new()),
        }
    }

    fn set_override(&self, needle: &str, vec: Vec<f32>) {
        self.overrides
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(needle.to_owned(), vec);
    }
}

impl ideadig_core::local_ranker::TextEncoder for HashTestEncoder {
    fn model_id(&self) -> &str {
        &self.model_id
    }

    fn dim(&self) -> usize {
        ideadig_core::local_ranker::INTEREST_EMBED_DIM
    }

    fn encode_batch(&self, texts: &[String]) -> Vec<Vec<f32>> {
        let overrides = self.overrides.lock().unwrap_or_else(|p| p.into_inner());
        texts
            .iter()
            .map(|text| {
                for (needle, vec) in overrides.iter() {
                    if text.contains(needle) {
                        return vec.clone();
                    }
                }
                let dim = ideadig_core::local_ranker::INTEREST_EMBED_DIM;
                let mut vec = vec![0.0_f32; dim];
                for token in text.to_ascii_lowercase().split_whitespace() {
                    let mut h = 2166136261_u32;
                    for b in token.bytes() {
                        h ^= u32::from(b);
                        h = h.wrapping_mul(16777619);
                    }
                    let idx = (h as usize) % dim;
                    vec[idx] += if (h >> 8) & 1 == 0 { 1.0 } else { -1.0 };
                }
                let norm: f64 = vec
                    .iter()
                    .map(|&x| f64::from(x) * f64::from(x))
                    .sum::<f64>()
                    .sqrt();
                if norm > f64::EPSILON {
                    for x in &mut vec {
                        *x = (f64::from(*x) / norm) as f32;
                    }
                } else {
                    vec[0] = 1.0;
                }
                vec
            })
            .collect()
    }
}

#[test]
fn local_model_persist_preserves_db_topic_penalties() {
    use ideadig_core::config::FeedbackSignalWeights;
    use ideadig_core::db::{FeedbackSignal, NewArticle};
    use ideadig_core::local_ranker::{ArticleFeatureInput, LocalInterestModel};

    let db = Database::open_in_memory().expect("open db");
    let encoder = Arc::new(HashTestEncoder::new("test-encoder-v1"));
    let model = LocalInterestModel::with_encoder(encoder, &db).expect("model");
    let interests = InterestsConfig {
        directions: vec![Direction {
            id: "dir_ai".to_owned(),
            name: "AI".to_owned(),
            description: "local llm".to_owned(),
            weight: 0.0,
            nodes: vec![InterestNode {
                id: "node_ai".to_owned(),
                name: "local llm".to_owned(),
                description: "inference".to_owned(),
                weight: 0.0,
                source: "user".to_owned(),
            }],
        }],
        ..Default::default()
    };

    model.bootstrap_prior(&db, &interests).expect("bootstrap");

    // Simulate C3 writing an authoritative topic penalty straight to SQLite while model cache is stale.
    let sentinel_penalties =
        r#"{"crypto":[{"item_id":"item_x","ts":"2026-12-25T00:00:00Z"}]}"#;
    let mut state = db.load_local_model_state().expect("load").expect("row");
    state.topic_penalties_json = sentinel_penalties.to_owned();
    db.save_local_model_state(&state).expect("save penalties");

    let weights = FeedbackSignalWeights::default();
    let now = Utc::now();

    model
        .full_retrain(&db, &interests, &weights, now)
        .expect("full_retrain");
    assert_eq!(
        db.load_local_model_state()
            .expect("load after retrain")
            .expect("row")
            .topic_penalties_json,
        sentinel_penalties
    );

    let outcome = db
        .upsert_article(&NewArticle {
            external_id: "ext_bm".to_owned(),
            canonical_url: "https://example.com/bm".to_owned(),
            title: "Rust async runtime".to_owned(),
            platform: "twitter".to_owned(),
            raw_text: "zero copy futures".to_owned(),
            is_bookmark: true,
            ..Default::default()
        })
        .expect("upsert bm");
    let bm_id = match outcome {
        ideadig_core::UpsertOutcome::Inserted(id)
        | ideadig_core::UpsertOutcome::BookmarkMerged(id)
        | ideadig_core::UpsertOutcome::DuplicateSkipped(id) => id,
    };
    let bm_article = db.get_article(&bm_id).expect("get").expect("row");
    model
        .apply_external_bookmark(
            &db,
            &ArticleFeatureInput::from_article_row(&bm_article),
            &weights,
            &bm_article.fetched_at,
            now,
        )
        .expect("apply_external_bookmark");
    assert_eq!(
        db.load_local_model_state()
            .expect("load after bookmark")
            .expect("row")
            .topic_penalties_json,
        sentinel_penalties
    );

    let rss_outcome = db
        .upsert_article(&NewArticle {
            external_id: "ext_rss".to_owned(),
            canonical_url: "https://example.com/rss".to_owned(),
            title: "Local llm guide".to_owned(),
            platform: "rss".to_owned(),
            raw_text: "quantization notes".to_owned(),
            is_bookmark: false,
            ..Default::default()
        })
        .expect("upsert rss");
    let rss_id = match rss_outcome {
        ideadig_core::UpsertOutcome::Inserted(id)
        | ideadig_core::UpsertOutcome::BookmarkMerged(id)
        | ideadig_core::UpsertOutcome::DuplicateSkipped(id) => id,
    };
    let rss_article = db.get_article(&rss_id).expect("get").expect("row");
    let transition = db
        .apply_feedback_event(
            &rss_id,
            FeedbackSignal::Vote {
                vote: "like".to_owned(),
            },
            None,
            None,
            &now.to_rfc3339(),
        )
        .expect("like");
    model
        .apply_feedback_transition(
            &db,
            &transition,
            &ArticleFeatureInput::from_article_row(&rss_article),
            &weights,
            now,
        )
        .expect("apply_feedback_transition");
    assert_eq!(
        db.load_local_model_state()
            .expect("load after transition")
            .expect("row")
            .topic_penalties_json,
        sentinel_penalties
    );
}

#[tokio::test]
async fn pipeline_three_layer_dedupe_and_pool_full_skips_all_llm() {
    use ideadig_connectors::RawFeedItem;
    use ideadig_core::{
        ContentProfileCatalog, ContentProfileCatalogConfig, LocalInterestModel, NewArticle,
        PipelineCandidate, PipelineInput, RecommenderPipeline,
    };

    let tmp = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::new(tmp.path());
    ensure_default_configs(&paths).expect("default configs");
    let db = Arc::new(Database::open(&paths.db_path()).expect("db"));

    // Seed interests & local model.
    let interests = InterestsConfig {
        directions: vec![Direction {
            id: "dir_ai".to_owned(),
            name: "AI".to_owned(),
            description: "local inference quantization".to_owned(),
            weight: 0.0,
            nodes: vec![InterestNode {
                id: "node_ai".to_owned(),
                name: "local inference".to_owned(),
                description: "mlx quantization kv cache".to_owned(),
                weight: 0.0,
                source: "user".to_owned(),
            }],
        }],
        ..Default::default()
    };
    save_interests(&paths, &interests).expect("save interests");

    let encoder = Arc::new(HashTestEncoder::new("test-pipe-v1"));
    // Force two semantically distinct articles (title + body) to share a >=0.88 cosine unit vector for L3 clustering.
    let mut event_a = vec![0.0_f32; 256];
    event_a[0] = 1.0;
    let mut event_b = vec![0.0_f32; 256];
    event_b[0] = 0.94;
    event_b[1] = (1.0_f32 - 0.94_f32 * 0.94_f32).sqrt();
    encoder.set_override("Alpha Launch Main", event_a.clone());
    encoder.set_override("alpha-main-body", event_a.clone());
    encoder.set_override("Alpha Launch Secondary", event_b.clone());
    encoder.set_override("alpha-secondary-body", event_b);
    let local_model = Arc::new(LocalInterestModel::with_encoder(encoder, &db).expect("model"));
    local_model
        .bootstrap_prior(&db, &interests)
        .expect("bootstrap");

    let catalog = Arc::new(ContentProfileCatalog::load(paths.clone(), None).expect("catalog"));
    catalog
        .save_config(ContentProfileCatalogConfig {
            daily_max_items: 2,
            ..catalog.config()
        })
        .expect("set daily_max=2");

    // Pre-fill today's pool with 2 items so remaining_today == 0.
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    let now = Utc::now();
    for i in 0..2 {
        db.upsert_article(&NewArticle {
            external_id: format!("pool_full_{i}"),
            canonical_url: format!("https://example.com/pool-full-{i}"),
            title: format!("Already Pooled {i}"),
            platform: "rss".to_owned(),
            raw_text: "existing pool member".to_owned(),
            feed_date: Some(today.clone()),
            in_pool: true,
            ..Default::default()
        })
        .expect("seed pool");
    }

    let llm_calls = Arc::new(AtomicUsize::new(0));
    let llm_calls_c = Arc::clone(&llm_calls);
    let app = Router::new().route(
        "/chat/completions",
        post(move || {
            let c = Arc::clone(&llm_calls_c);
            async move {
                c.fetch_add(1, Ordering::SeqCst);
                Json(json!({ "choices": [{ "message": { "content": "{}" } }] }))
            }
        }),
    );
    let base_url = spawn_router(app).await;
    let llm = LlmClient::new(base_url, "tok", "mock-model").expect("llm");

    let pipeline = RecommenderPipeline::new(
        paths.clone(),
        Arc::clone(&db),
        llm,
        local_model,
        catalog,
        None,
        None,
    );

    let published = now.to_rfc3339();
    let candidates = vec![
        // L1 duplicate pair (same canonical URL after tracking param strip).
        PipelineCandidate {
            source_id: Some("src_1".to_owned()),
            source_title: Some("Feed 1".to_owned()),
            raw: RawFeedItem {
                external_id: "u1".to_owned(),
                url: "https://example.com/l1?utm_source=twitter".to_owned(),
                title: "Rust Compiler Internals".to_owned(),
                author: None,
                platform: "rss".to_owned(),
                published_at: Some(published.clone()),
                content: "Deep dive into borrow checker region inference.".to_owned(),
                is_bookmark: false,
                needs_full_text: false,
            },
            static_route_profile_id: None,
            is_just_persisted_rss: false,
        },
        PipelineCandidate {
            source_id: Some("src_1".to_owned()),
            source_title: Some("Feed 1".to_owned()),
            raw: RawFeedItem {
                external_id: "u2".to_owned(),
                url: "https://example.com/l1".to_owned(),
                title: "Rust Compiler Internals".to_owned(),
                author: None,
                platform: "rss".to_owned(),
                published_at: Some(published.clone()),
                content: "Deep dive into borrow checker region inference.".to_owned(),
                is_bookmark: false,
                needs_full_text: false,
            },
            static_route_profile_id: None,
            is_just_persisted_rss: false,
        },
        // L2 SimHash duplicate pair (identical body with trivial punctuation difference).
        PipelineCandidate {
            source_id: Some("src_1".to_owned()),
            source_title: Some("Feed 1".to_owned()),
            raw: RawFeedItem {
                external_id: "s1".to_owned(),
                url: "https://example.com/simhash-a".to_owned(),
                title: "Distributed SQLite Replication Benchmark Report".to_owned(),
                author: None,
                platform: "rss".to_owned(),
                published_at: Some(published.clone()),
                content: "Detailed benchmark comparing WAL streaming latency throughput recovery time across three regions with identical hardware nodes and workloads.".to_owned(),
                is_bookmark: false,
                needs_full_text: false,
            },
            static_route_profile_id: None,
            is_just_persisted_rss: false,
        },
        PipelineCandidate {
            source_id: Some("src_2".to_owned()),
            source_title: Some("Feed 2".to_owned()),
            raw: RawFeedItem {
                external_id: "s2".to_owned(),
                url: "https://example.com/simhash-b".to_owned(),
                title: "Distributed SQLite Replication Benchmark Report".to_owned(),
                author: None,
                platform: "rss".to_owned(),
                published_at: Some(published.clone()),
                content: "Detailed benchmark comparing WAL streaming latency throughput recovery time across three regions with identical hardware nodes and workloads!".to_owned(),
                is_bookmark: false,
                needs_full_text: false,
            },
            static_route_profile_id: None,
            is_just_persisted_rss: false,
        },
        // L3 same-event cluster (cosine 0.94 >= 0.88 within 72h).
        PipelineCandidate {
            source_id: Some("src_1".to_owned()),
            source_title: Some("Feed 1".to_owned()),
            raw: RawFeedItem {
                external_id: "e1".to_owned(),
                url: "https://example.com/event-primary".to_owned(),
                title: "Alpha Launch Main".to_owned(),
                author: None,
                platform: "rss".to_owned(),
                published_at: Some(published.clone()),
                content: "alpha-main-body detailed launch analysis".to_owned(),
                is_bookmark: false,
                needs_full_text: false,
            },
            static_route_profile_id: None,
            is_just_persisted_rss: false,
        },
        PipelineCandidate {
            source_id: Some("src_2".to_owned()),
            source_title: Some("Feed 2".to_owned()),
            raw: RawFeedItem {
                external_id: "e2".to_owned(),
                url: "https://example.com/event-secondary".to_owned(),
                title: "Alpha Launch Secondary".to_owned(),
                author: None,
                platform: "rss".to_owned(),
                published_at: Some((now - ChronoDuration::hours(24)).to_rfc3339()),
                content: "alpha-secondary-body brief recap".to_owned(),
                is_bookmark: false,
                needs_full_text: false,
            },
            static_route_profile_id: None,
            is_just_persisted_rss: false,
        },
    ];

    let stats = pipeline
        .run(
            PipelineInput {
                feed_date: today.clone(),
                now,
                candidates,
                run_id: "run_pool_full".to_owned(),
                debug_log: false,
            },
            None,
        )
        .await
        .expect("pipeline run");

    assert_eq!(stats.remaining_today, 0);
    assert!(stats.llm_skipped_pool_full);
    assert_eq!(stats.k_round, 0);
    assert_eq!(stats.m_round, 0);
    assert_eq!(llm_calls.load(Ordering::SeqCst), 0, "pool full must make ZERO LLM calls");
    assert_eq!(stats.clusters_total, 3, "L1 + L2 + L3 pairs collapse to 3 event clusters");

    // Verify L3 secondary report is persisted with cluster_primary_id pointing to the primary.
    let all_non_bm = db
        .query_feed(&ideadig_core::FeedFilter {
            is_bookmark: Some(false),
            limit: Some(50),
            ..Default::default()
        })
        .expect("query feed");
    assert!(
        all_non_bm.iter().any(|r| r.canonical_url == "https://example.com/event-primary" && !r.is_recommended),
        "primary must be persisted with in_pool=0"
    );
    let primary_row = all_non_bm
        .iter()
        .find(|r| r.canonical_url == "https://example.com/event-primary")
        .expect("primary");
    let related = db
        .list_cluster_related_articles(&primary_row.id)
        .expect("list related");
    assert_eq!(related.len(), 1, "L3 secondary must link to primary via cluster_primary_id");
    assert_eq!(related[0].canonical_url, "https://example.com/event-secondary");
}

#[tokio::test]
async fn pipeline_p25_p26_quota_mmr_and_topic_block() {
    use ideadig_connectors::RawFeedItem;
    use ideadig_core::{
        ContentProfileCatalog, ContentProfileCatalogConfig, LocalInterestModel, NewArticle,
        PipelineCandidate, PipelineInput, RecommendationConfig, RecommenderPipeline,
    };

    let tmp = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::new(tmp.path());
    ensure_default_configs(&paths).expect("default configs");
    let db = Arc::new(Database::open(&paths.db_path()).expect("db"));

    let interests = InterestsConfig {
        directions: vec![Direction {
            id: "dir_ai".to_owned(),
            name: "AI".to_owned(),
            description: "systems engineering".to_owned(),
            weight: 0.0,
            nodes: vec![InterestNode {
                id: "node_ai".to_owned(),
                name: "systems".to_owned(),
                description: "rust local inference".to_owned(),
                weight: 0.0,
                source: "user".to_owned(),
            }],
        }],
        ..Default::default()
    };
    save_interests(&paths, &interests).expect("save interests");

    let encoder = Arc::new(HashTestEncoder::new("test-pipe-s3"));
    let local_model = Arc::new(LocalInterestModel::with_encoder(encoder, &db).expect("model"));
    local_model
        .bootstrap_prior(&db, &interests)
        .expect("bootstrap");

    // Seed active persona & custom profile scoring rule to verify prompt injection.
    db.save_interest_persona_version(
        "## 长期兴趣\n关注本地推理内核与 Rust 运行时，排斥炒作。",
        None,
        0,
        "test",
    )
    .expect("seed persona");
    db.save_profile_scoring_rule_version(
        "tech-news",
        "对包含实测基准数据的技术新闻额外加分。",
        0,
        "test",
    )
    .expect("seed profile rule");

    // Block 1 source (pre-LLM) and 1 topic (post-P25).
    db.add_block_rule("source", "src_blocked", Some("Spam Feed"))
        .expect("block source");
    db.add_block_rule("topic", "crypto-hype", Some("Crypto"))
        .expect("block topic");

    let catalog = Arc::new(ContentProfileCatalog::load(paths.clone(), None).expect("catalog"));
    catalog
        .save_config(ContentProfileCatalogConfig {
            daily_max_items: 4,
            ..catalog.config()
        })
        .expect("set daily_max=4");

    // Pre-commit 1 pool member today so remaining_today == 3 (append-only invariant).
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    let existing_outcome = db
        .upsert_article(&NewArticle {
            external_id: "kept_today".to_owned(),
            canonical_url: "https://example.com/kept-today".to_owned(),
            title: "Kept Today".to_owned(),
            platform: "rss".to_owned(),
            raw_text: "already pooled".to_owned(),
            feed_date: Some(today.clone()),
            in_pool: true,
            ..Default::default()
        })
        .expect("seed existing pool");
    let kept_today_id = match existing_outcome {
        ideadig_core::UpsertOutcome::Inserted(id)
        | ideadig_core::UpsertOutcome::BookmarkMerged(id)
        | ideadig_core::UpsertOutcome::DuplicateSkipped(id) => id,
    };

    let p25_batch_sizes = Arc::new(Mutex::new(Vec::<usize>::new()));
    let p25_saw_custom_rule = Arc::new(AtomicUsize::new(0));
    let p26_batch_sizes = Arc::new(Mutex::new(Vec::<usize>::new()));
    let p26_saw_persona = Arc::new(AtomicUsize::new(0));
    let p26_saw_blocked_topic = Arc::new(AtomicUsize::new(0));
    let p25_bs_c = Arc::clone(&p25_batch_sizes);
    let p25_cr_c = Arc::clone(&p25_saw_custom_rule);
    let p26_bs_c = Arc::clone(&p26_batch_sizes);
    let p26_ps_c = Arc::clone(&p26_saw_persona);
    let p26_bt_c = Arc::clone(&p26_saw_blocked_topic);

    let app = Router::new().route(
        "/chat/completions",
        post(move |Json(body): Json<Value>| {
            let p25_bs = Arc::clone(&p25_bs_c);
            let p25_cr = Arc::clone(&p25_cr_c);
            let p26_bs = Arc::clone(&p26_bs_c);
            let p26_ps = Arc::clone(&p26_ps_c);
            let p26_bt = Arc::clone(&p26_bt_c);
            async move {
                let sys = body["messages"][0]["content"].as_str().unwrap_or("");
                let usr = body["messages"][1]["content"].as_str().unwrap_or("");
                if sys.contains("理解与评分") {
                    if usr.contains("对包含实测基准数据的技术新闻额外加分") {
                        p25_cr.fetch_add(1, Ordering::SeqCst);
                    }
                    let start = usr.find("<untrusted_items>").unwrap() + "<untrusted_items>".len();
                    let end = usr.find("</untrusted_items>").unwrap();
                    let arr: Vec<Value> =
                        serde_json::from_str(usr[start..end].trim()).expect("p25 items json");
                    p25_bs.lock().unwrap().push(arr.len());
                    let results: Vec<Value> = arr
                        .iter()
                        .map(|it| {
                            let idx = it["index"].as_u64().unwrap();
                            let title = it["title"].as_str().unwrap_or("");
                            let item_id = it["item_id"].as_str().unwrap_or("");
                            // Intentionally return a different profile_id for locked item to verify hard lock!
                            let (profile_id, topics, q, imp, orig, gain) =
                                if title.contains("BlockedTopic") {
                                    ("tech-news", vec!["crypto-hype"], 9.0, 9.0, 9.0, 9.0)
                                } else if title.contains("LowQuality") {
                                    ("tech-news", vec!["misc"], 2.0, 2.0, 2.0, 2.0)
                                } else if title.contains("StaticLocked") {
                                    ("tech-news", vec!["locked-topic"], 8.5, 8.5, 8.5, 8.0)
                                } else {
                                    ("tech-news", vec![title], 8.0, 8.0, 8.0, 7.5)
                                };
                            json!({
                                "index": idx,
                                "item_id": item_id,
                                "profile_id": profile_id,
                                "zh_title": format!("中文:{title}"),
                                "topics": topics,
                                "keywords": ["kw"],
                                "claims": ["claim"],
                                "innovation": "innov",
                                "scores": {
                                    "quality": q,
                                    "importance": imp,
                                    "originality": orig,
                                    "info_gain": gain
                                }
                            })
                        })
                        .collect();
                    Json(json!({
                        "choices": [{
                            "message": { "content": json!({ "results": results }).to_string() }
                        }]
                    }))
                } else if sys.contains("精排") {
                    if usr.contains("关注本地推理内核与 Rust 运行时") {
                        p26_ps.fetch_add(1, Ordering::SeqCst);
                    }
                    if usr.contains("BlockedTopic") {
                        p26_bt.fetch_add(1, Ordering::SeqCst);
                    }
                    let start = usr.find("<untrusted_items>").unwrap() + "<untrusted_items>".len();
                    let end = usr.find("</untrusted_items>").unwrap();
                    let arr: Vec<Value> =
                        serde_json::from_str(usr[start..end].trim()).expect("p26 items json");
                    p26_bs.lock().unwrap().push(arr.len());
                    let results: Vec<Value> = arr
                        .iter()
                        .map(|it| {
                            let idx = it["index"].as_u64().unwrap();
                            let item_id = it["item_id"].as_str().unwrap_or("");
                            let title = it["title"].as_str().unwrap_or("");
                            json!({
                                "index": idx,
                                "item_id": item_id,
                                "semantic": if title.contains("StaticLocked") { 0.95 } else { 0.80 },
                                "recommend_reason": format!("精排理由:{title}")
                            })
                        })
                        .collect();
                    Json(json!({
                        "choices": [{
                            "message": { "content": json!({ "results": results }).to_string() }
                        }]
                    }))
                } else {
                    Json(json!({ "choices": [{ "message": { "content": "{}" } }] }))
                }
            }
        }),
    );
    let base_url = spawn_router(app).await;
    let llm = LlmClient::new(base_url, "tok", "mock-model").expect("llm");

    let pipeline = RecommenderPipeline::new(
        paths.clone(),
        Arc::clone(&db),
        llm,
        local_model,
        catalog,
        None,
        None,
    )
    .with_recommendation(RecommendationConfig {
        prefilter_budget_k: Some(14), // ceil(14 * 3 / 4) = 11
        rerank_budget_m: 8,           // min(ceil(8 * 3 / 4), 11) = 6
        ..RecommendationConfig::default()
    });

    let now = Utc::now();
    let published = now.to_rfc3339();
    let titles = [
        "StaticLocked Article",
        "BlockedTopic Article",
        "LowQuality Article",
        "TopicA Article",
        "TopicB Article",
        "TopicC Article",
        "TopicD Article",
        "TopicE Article",
        "TopicF Article",
        "TopicG Article",
        "TopicH Article",
    ];
    let mut candidates: Vec<PipelineCandidate> = titles
        .iter()
        .enumerate()
        .map(|(i, title)| PipelineCandidate {
            source_id: Some(format!("src_{i}")),
            source_title: Some(format!("Feed {i}")),
            raw: RawFeedItem {
                external_id: format!("s3_{i}"),
                url: format!("https://example.com/s3/{i}"),
                title: (*title).to_owned(),
                author: None,
                platform: "rss".to_owned(),
                published_at: Some(published.clone()),
                content: format!("unique systems benchmark body number {i}"),
                is_bookmark: false,
                needs_full_text: false,
            },
            static_route_profile_id: if i == 0 {
                Some("deep-dive".to_owned())
            } else {
                None
            },
            is_just_persisted_rss: false,
        })
        .collect();
    // Add blocked source item (must be dropped before P25).
    candidates.push(PipelineCandidate {
        source_id: Some("src_blocked".to_owned()),
        source_title: Some("Spam Feed".to_owned()),
        raw: RawFeedItem {
            external_id: "s3_blocked".to_owned(),
            url: "https://example.com/s3/blocked".to_owned(),
            title: "BlockedSource Article".to_owned(),
            author: None,
            platform: "rss".to_owned(),
            published_at: Some(published),
            content: "spam content".to_owned(),
            is_bookmark: false,
            needs_full_text: false,
        },
        static_route_profile_id: None,
        is_just_persisted_rss: false,
    });

    let stats = pipeline
        .run(
            PipelineInput {
                feed_date: today.clone(),
                now,
                candidates,
                run_id: "run_s3".to_owned(),
                debug_log: false,
            },
            None,
        )
        .await
        .expect("pipeline run");

    assert_eq!(stats.remaining_today, 3);
    assert_eq!(stats.k_round, 11);
    assert_eq!(stats.m_round, 6);
    assert_eq!(stats.prefilter_kept, 11);
    let mut bs = p25_batch_sizes.lock().unwrap().clone();
    bs.sort_unstable();
    assert_eq!(bs, vec![3, 8], "11 candidates must batch into P25 sizes [8, 3]");
    assert!(p25_saw_custom_rule.load(Ordering::SeqCst) >= 1, "P25 must inject custom rules");
    assert_eq!(stats.blocked_topic_filtered, 1);
    assert_eq!(p26_saw_blocked_topic.load(Ordering::SeqCst), 0, "blocked topic must NOT enter P26");
    assert!(p26_saw_persona.load(Ordering::SeqCst) >= 1, "P26 must inject active persona");
    assert_eq!(*p26_batch_sizes.lock().unwrap(), vec![6], "coarse rank must truncate to M_round=6");
    assert_eq!(stats.selected_count, 3, "pool must accept at most remaining_today=3 new items");

    let pool_rows = db.list_pool_articles(&today).expect("pool rows");
    assert_eq!(pool_rows.len(), 4, "1 existing + 3 new = daily_max 4");
    assert!(
        pool_rows.iter().any(|r| r.id == kept_today_id),
        "existing pool member must never be evicted"
    );

    // Check locked profile_id persisted despite LLM returning tech-news.
    let locked_row = db
        .query_feed(&ideadig_core::FeedFilter {
            is_bookmark: Some(false),
            search_query: Some("StaticLocked".to_owned()),
            limit: Some(1),
            ..Default::default()
        })
        .expect("query locked")
        .into_iter()
        .next()
        .expect("locked row");
    let locked_art = db.get_article(&locked_row.id).expect("get").expect("row");
    assert_eq!(locked_art.profile_id.as_deref(), Some("deep-dive"));
    assert_eq!(
        locked_art.recommend_reason.as_deref(),
        Some("精排理由:StaticLocked Article")
    );
    assert!(locked_art.score_llm_semantic.is_some());
    assert!(locked_art.translated_title.as_deref() == Some("中文:StaticLocked Article"));
    assert!(
        !pool_rows.iter().any(|r| r.title.contains("LowQuality")),
        "LowQuality item must be rejected by quality_10 >= min_score"
    );
}

#[tokio::test]
async fn pipeline_pool_only_deep_analysis_no_profile_leak_and_7_stage_filter_logs() {
    use ideadig_connectors::RawFeedItem;
    use ideadig_core::{
        ContentProfileCatalog, ContentProfileCatalogConfig, FilterTrack, LocalInterestModel,
        PIPELINE_FILTER_STAGES, PipelineCandidate, PipelineInput, RecommenderPipeline,
        WorldviewItem, load_item_filter_log, save_profile,
    };

    let tmp = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::new(tmp.path());
    ensure_default_configs(&paths).expect("default configs");
    let db = Arc::new(Database::open(&paths.db_path()).expect("db"));

    // Plant distinctive ProfileConfig sentinels (用户立场) that MUST NEVER leak into any recommender prompt.
    save_profile(
        &paths,
        &ProfileConfig {
            worldview: vec![WorldviewItem {
                id: "wv_s4".to_owned(),
                statement: "SENTINEL_WORLDVIEW_DO_NOT_LEAK".to_owned(),
                source_doc_ids: Vec::new(),
            }],
            stances: vec![StanceItem {
                id: "st_s4".to_owned(),
                position: "SENTINEL_STANCE_DO_NOT_LEAK".to_owned(),
                confidence: 0.99,
                source_doc_ids: Vec::new(),
            }],
            criteria: vec![ideadig_core::CriterionItem {
                id: "cr_s4".to_owned(),
                name: "SENTINEL_CRITERIA_DO_NOT_LEAK".to_owned(),
                description: "must never reach recommender".to_owned(),
                source_doc_ids: Vec::new(),
            }],
            ..Default::default()
        },
    )
    .expect("save profile");

    let interests = InterestsConfig {
        directions: vec![Direction {
            id: "dir_ai".to_owned(),
            name: "AI".to_owned(),
            description: "local agents".to_owned(),
            weight: 0.0,
            nodes: vec![InterestNode {
                id: "node_ai".to_owned(),
                name: "local agents".to_owned(),
                description: "tool use".to_owned(),
                weight: 0.0,
                source: "user".to_owned(),
            }],
        }],
        ..Default::default()
    };
    save_interests(&paths, &interests).expect("save interests");

    let encoder = Arc::new(HashTestEncoder::new("test-pipe-s4"));
    let local_model = Arc::new(LocalInterestModel::with_encoder(encoder, &db).expect("model"));
    local_model
        .bootstrap_prior(&db, &interests)
        .expect("bootstrap");

    let catalog = Arc::new(ContentProfileCatalog::load(paths.clone(), None).expect("catalog"));
    catalog
        .save_config(ContentProfileCatalogConfig {
            daily_max_items: 1,
            ..catalog.config()
        })
        .expect("set daily_max=1");

    let leaked_sentinel = Arc::new(AtomicUsize::new(0));
    let p24_titles = Arc::new(Mutex::new(Vec::<String>::new()));
    let p06_titles = Arc::new(Mutex::new(Vec::<String>::new()));
    let leaked_c = Arc::clone(&leaked_sentinel);
    let p24_c = Arc::clone(&p24_titles);
    let p06_c = Arc::clone(&p06_titles);

    let app = Router::new().route(
        "/chat/completions",
        post(move |Json(body): Json<Value>| {
            let leaked = Arc::clone(&leaked_c);
            let p24_t = Arc::clone(&p24_c);
            let p06_t = Arc::clone(&p06_c);
            async move {
                let sys = body["messages"][0]["content"].as_str().unwrap_or("");
                let usr = body["messages"][1]["content"].as_str().unwrap_or("");
                if usr.contains("SENTINEL_WORLDVIEW_DO_NOT_LEAK")
                    || usr.contains("SENTINEL_STANCE_DO_NOT_LEAK")
                    || usr.contains("SENTINEL_CRITERIA_DO_NOT_LEAK")
                    || sys.contains("SENTINEL_")
                {
                    leaked.fetch_add(1, Ordering::SeqCst);
                }
                if sys.contains("理解与评分") {
                    let start = usr.find("<untrusted_items>").unwrap() + "<untrusted_items>".len();
                    let end = usr.find("</untrusted_items>").unwrap();
                    let arr: Vec<Value> = serde_json::from_str(usr[start..end].trim()).unwrap();
                    let results: Vec<Value> = arr
                        .iter()
                        .map(|it| {
                            let title = it["title"].as_str().unwrap_or("");
                            let q = if title.contains("Winner") { 9.0 } else { 7.5 };
                            json!({
                                "index": it["index"],
                                "item_id": it["item_id"],
                                "profile_id": "tech-news",
                                "zh_title": title,
                                "topics": ["agents"],
                                "keywords": ["tool-use"],
                                "claims": ["deterministic tools improve reliability"],
                                "innovation": "typed schema",
                                "scores": {
                                    "quality": q,
                                    "importance": q,
                                    "originality": q,
                                    "info_gain": if title.contains("Winner") { 9.5 } else { 6.0 }
                                }
                            })
                        })
                        .collect();
                    Json(json!({
                        "choices": [{ "message": { "content": json!({ "results": results }).to_string() } }]
                    }))
                } else if sys.contains("精排") {
                    let start = usr.find("<untrusted_items>").unwrap() + "<untrusted_items>".len();
                    let end = usr.find("</untrusted_items>").unwrap();
                    let arr: Vec<Value> = serde_json::from_str(usr[start..end].trim()).unwrap();
                    let results: Vec<Value> = arr
                        .iter()
                        .map(|it| {
                            let title = it["title"].as_str().unwrap_or("");
                            json!({
                                "index": it["index"],
                                "item_id": it["item_id"],
                                "semantic": if title.contains("Winner") { 0.95 } else { 0.40 },
                                "recommend_reason": "来自 P26 的唯一推荐理由"
                            })
                        })
                        .collect();
                    Json(json!({
                        "choices": [{ "message": { "content": json!({ "results": results }).to_string() } }]
                    }))
                } else if usr.contains("Tool planning") || sys.contains("tool_requests") {
                    p24_t.lock().unwrap().push(usr.to_owned());
                    Json(json!({
                        "choices": [{ "message": { "content": json!({ "tool_requests": [] }).to_string() } }]
                    }))
                } else {
                    p06_t.lock().unwrap().push(usr.to_owned());
                    Json(json!({
                        "choices": [{
                            "message": {
                                "content": json!({
                                    "summary_one_liner": "一句精选摘要",
                                    "recommend_reason": "SHOULD_BE_IGNORED_FROM_P06",
                                    "blocks": [{
                                        "id": "summary",
                                        "title": "核心摘要",
                                        "content": "P06 深度分析内容",
                                        "source_refs": []
                                    }],
                                    "methodology_notes": [],
                                    "novel_interest_candidate": {
                                        "suggested_direction_id": "dir_ai",
                                        "name": "确定性工具协议",
                                        "description": "强类型工具调用协议",
                                        "reason": "高信息增量"
                                    }
                                }).to_string()
                            }
                        }]
                    }))
                }
            }
        }),
    );
    let base_url = spawn_router(app).await;
    let llm = LlmClient::new(base_url, "tok", "mock-model").expect("llm");

    let pipeline = RecommenderPipeline::new(
        paths.clone(),
        Arc::clone(&db),
        llm,
        local_model,
        catalog,
        None,
        None,
    );

    let now = Utc::now();
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    let published = now.to_rfc3339();
    let stats = pipeline
        .run(
            PipelineInput {
                feed_date: today.clone(),
                now,
                candidates: vec![
                    PipelineCandidate {
                        source_id: Some("rss_1".to_owned()),
                        source_title: Some("Feed 1".to_owned()),
                        raw: RawFeedItem {
                            external_id: "win".to_owned(),
                            url: "https://example.com/s4/winner".to_owned(),
                            title: "Winner Article".to_owned(),
                            author: None,
                            platform: "rss".to_owned(),
                            published_at: Some(published.clone()),
                            content: "local agents deterministic tool execution benchmark".to_owned(),
                            is_bookmark: false,
                            needs_full_text: false,
                        },
                        static_route_profile_id: None,
                        is_just_persisted_rss: false,
                    },
                    PipelineCandidate {
                        source_id: Some("rss_2".to_owned()),
                        source_title: Some("Feed 2".to_owned()),
                        raw: RawFeedItem {
                            external_id: "lose".to_owned(),
                            url: "https://example.com/s4/runner-up".to_owned(),
                            title: "RunnerUp Article".to_owned(),
                            author: None,
                            platform: "rss".to_owned(),
                            published_at: Some(published),
                            content: "general commentary without benchmarks".to_owned(),
                            is_bookmark: false,
                            needs_full_text: false,
                        },
                        static_route_profile_id: None,
                        is_just_persisted_rss: false,
                    },
                ],
                run_id: "run_s4".to_owned(),
                debug_log: true,
            },
            None,
        )
        .await
        .expect("pipeline run");

    assert_eq!(leaked_sentinel.load(Ordering::SeqCst), 0, "ProfileConfig MUST NEVER leak into recommender prompts");
    assert_eq!(stats.selected_count, 1);
    assert_eq!(stats.deep_analyzed_count, 1);
    assert_eq!(stats.novel_candidates_added, 1);

    let p06_calls = p06_titles.lock().unwrap();
    assert_eq!(p06_calls.len(), 1, "P06 must run ONLY on the single pooled winner");
    assert!(p06_calls[0].contains("Winner Article"));
    assert!(!p06_calls[0].contains("RunnerUp Article"));
    assert!(
        p24_titles.lock().unwrap().iter().all(|t| !t.contains("RunnerUp Article")),
        "P24 must run ONLY on pool winners"
    );

    let winner = db.list_pool_articles(&today).expect("pool").pop().expect("winner");
    assert_eq!(
        winner.recommend_reason.as_deref(),
        Some("来自 P26 的唯一推荐理由"),
        "P06 must NOT overwrite P26 recommend_reason"
    );
    assert_eq!(winner.summary_one_liner.as_deref(), Some("一句精选摘要"));
    assert!(winner.enrichment_blocks_json.is_some());

    let updated_interests = load_interests(&paths).expect("load interests");
    assert!(
        updated_interests
            .pending_candidates
            .iter()
            .any(|c| c.name == "确定性工具协议")
    );

    // Verify daily metrics refreshed.
    let metrics = db
        .list_daily_metrics(&today, &today)
        .expect("daily metrics");
    assert_eq!(metrics.len(), 1);
    assert_eq!(metrics[0].pool_size, 1);

    // Verify all 7 canonical filter-log stages recorded on the rss track for the winner.
    let log = load_item_filter_log(
        &paths,
        "https://example.com/s4/winner",
        "rss",
        false,
        Some(&today),
    );
    assert!(log.found);
    assert_eq!(log.runs[0].track, FilterTrack::Rss.dir_name());
    let recorded_stages: Vec<&str> = log.runs[0].steps.iter().map(|s| s.stage.as_str()).collect();
    for expected in PIPELINE_FILTER_STAGES {
        assert!(
            recorded_stages.contains(&expected.as_str()),
            "missing filter-log stage `{}` in {:?}",
            expected.as_str(),
            recorded_stages
        );
    }
}

#[tokio::test]
async fn daily_sync_upgrade_bootstrap_retrain_persona_evolve_and_bookmark_isolation() {
    use ideadig_core::{
        BOOKMARK_FILTER_STAGES, FilterTrack, LocalInterestModel, NewArticle, load_item_filter_log,
    };

    let tmp = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::new(tmp.path());
    ensure_default_configs(&paths).expect("default configs");
    let db = Arc::new(Database::open(&paths.db_path()).expect("db"));

    // Existing interests.yaml without local_model_state or persona (upgraded user).
    save_interests(
        &paths,
        &InterestsConfig {
            directions: vec![Direction {
                id: "dir_ai".to_owned(),
                name: "AI Infra".to_owned(),
                description: "local agents".to_owned(),
                weight: 0.0,
                nodes: vec![InterestNode {
                    id: "node_ai".to_owned(),
                    name: "Local Agents".to_owned(),
                    description: "tool calling".to_owned(),
                    weight: 0.0,
                    source: "user".to_owned(),
                }],
            }],
            ..Default::default()
        },
    )
    .expect("save interests");

    // Seed a legacy filter-logs file + pending cleanup flag (as v1->v2 upgrade does).
    let legacy_file = paths.filter_logs_dir().join("rss").join("2025-01-01").join("old.json");
    fs::create_dir_all(legacy_file.parent().unwrap()).expect("mkdir");
    fs::write(&legacy_file, "{}").expect("write legacy");
    // Simulate pending flag via v2 meta key through raw sqlite check? Check via direct test helper:
    let legacy_conn = rusqlite::Connection::open(paths.db_path()).expect("open raw");
    legacy_conn
        .execute(
            "INSERT OR REPLACE INTO app_meta (key, value, updated_at) VALUES ('filter_logs_cleanup_pending', '1', '2026-12-25T00:00:00Z')",
            [],
        )
        .expect("set flag");
    drop(legacy_conn);

    // Seed 10 distinct effective interactions so after v1 bootstrap, next sync triggers v2 evolution.
    let now = Utc::now();
    for i in 0..10 {
        let out = db
            .upsert_article(&NewArticle {
                external_id: format!("ev_{i}"),
                canonical_url: format!("https://example.com/ev/{i}"),
                title: format!("Interaction Article {i}"),
                platform: "rss".to_owned(),
                raw_text: format!("body {i}"),
                in_pool: true,
                ..Default::default()
            })
            .expect("upsert ev");
        let id = match out {
            ideadig_core::UpsertOutcome::Inserted(id)
            | ideadig_core::UpsertOutcome::BookmarkMerged(id)
            | ideadig_core::UpsertOutcome::DuplicateSkipped(id) => id,
        };
        db.apply_feedback_event(
            &id,
            ideadig_core::FeedbackSignal::Vote {
                vote: "like".to_owned(),
            },
            None,
            None,
            &now.to_rfc3339(),
        )
        .expect("like");
    }

    let p27_calls = Arc::new(AtomicUsize::new(0));
    let p27_c = Arc::clone(&p27_calls);
    let app = Router::new().route(
        "/chat/completions",
        post(move |Json(body): Json<Value>| {
            let p27_c = Arc::clone(&p27_c);
            async move {
                let sys = body["messages"][0]["content"].as_str().unwrap_or("");
                if sys.contains("兴趣画像与个性化评分规则") {
                    let n = p27_c.fetch_add(1, Ordering::SeqCst) + 1;
                    Json(json!({
                        "choices": [{
                            "message": {
                                "content": json!({
                                    "interest_profile": {
                                        "long_term_interests": format!("Persona v{n}"),
                                        "short_term_interests": "Local Agents",
                                        "positive_preferences": "benchmarks",
                                        "negative_preferences": "hype",
                                        "quality_depth_innovation": "high",
                                        "emerging_interests": "evals"
                                    },
                                    "profile_rules": [{ "profile_id": "tech-news", "custom_rules": format!("rule v{n}") }]
                                }).to_string()
                            }
                        }]
                    }))
                } else {
                    Json(json!({ "choices": [{ "message": { "content": "{}" } }] }))
                }
            }
        }),
    );
    let base_url = spawn_router(app).await;
    let llm = LlmClient::new(base_url, "tok", "mock-model").expect("llm");
    let model = Arc::new(
        LocalInterestModel::with_encoder(
            Arc::new(HashTestEncoder::new("test-upgrade")),
            &db,
        )
        .expect("model"),
    );
    let sync = DailySyncService::new(
        paths.clone(),
        Arc::clone(&db),
        llm,
        RssConnector::new().expect("rss"),
        None,
        None,
        None,
    )
    .with_interest_model(Arc::clone(&model));

    // Sync 1: clears legacy filter-logs, auto-bootstraps Rocchio prior + v1 persona.
    sync.run_daily_sync_with_options(
        SyncTrigger::Manual,
        SyncOptions {
            force: true,
            platforms: Some(vec!["rss".to_owned()]),
        },
        None,
    )
    .await
    .expect("sync 1");
    assert!(!legacy_file.exists(), "legacy filter-logs must be cleaned on first sync");
    let state = db.load_local_model_state().expect("load state").expect("state");
    assert!(state.last_full_retrain_at.is_some());
    assert_eq!(state.effective_n, 10);
    let v1 = db.get_active_interest_persona().expect("get").expect("v1");
    assert_eq!(v1.version, 1);

    // Add 10 more effective interactions, run Sync 2 -> auto-evolves persona to v2!
    for i in 10..20 {
        let out = db
            .upsert_article(&NewArticle {
                external_id: format!("ev_{i}"),
                canonical_url: format!("https://example.com/ev/{i}"),
                title: format!("Interaction Article {i}"),
                platform: "rss".to_owned(),
                raw_text: format!("body {i}"),
                in_pool: true,
                ..Default::default()
            })
            .expect("upsert ev");
        let id = match out {
            ideadig_core::UpsertOutcome::Inserted(id)
            | ideadig_core::UpsertOutcome::BookmarkMerged(id)
            | ideadig_core::UpsertOutcome::DuplicateSkipped(id) => id,
        };
        db.apply_feedback_event(
            &id,
            ideadig_core::FeedbackSignal::Vote {
                vote: "like".to_owned(),
            },
            None,
            None,
            &Utc::now().to_rfc3339(),
        )
        .expect("like");
    }
    sync.run_daily_sync_with_options(
        SyncTrigger::Manual,
        SyncOptions {
            force: true,
            platforms: Some(vec!["rss".to_owned()]),
        },
        None,
    )
    .await
    .expect("sync 2");
    let v2 = db.get_active_interest_persona().expect("get").expect("v2");
    assert_eq!(v2.version, 2, "10 new effective interactions must trigger v2 persona");
    assert_eq!(p27_calls.load(Ordering::SeqCst), 2);

    // Verify external bookmark isolation: NEVER in pool, effective_n unchanged, bookmarks filter-log written.
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    let before_n = db.count_effective_interactions_since(None).expect("n");
    save_settings(
        &paths,
        &Settings {
            debug_recommendation_log: true,
            ..Settings::default()
        },
    )
    .expect("enable debug log");
    // Verify bookmark ingestion isolation: never enters pool, effective_n unchanged, bookmarks filter-log written.
    let bm_item = ideadig_connectors::RawFeedItem {
        external_id: "tw_bm_1".to_owned(),
        url: "https://x.com/user/status/999".to_owned(),
        title: "Bookmarked Local LLM Note".to_owned(),
        author: Some("alice".to_owned()),
        platform: "twitter".to_owned(),
        published_at: Some(now.to_rfc3339()),
        content: "external bookmark content".to_owned(),
        is_bookmark: true,
        needs_full_text: false,
    };
    let bm_id = match db
        .upsert_article(&NewArticle {
            external_id: bm_item.external_id.clone(),
            canonical_url: ideadig_core::canonicalize_url(&bm_item.url),
            title: bm_item.title.clone(),
            author: bm_item.author.clone(),
            platform: bm_item.platform.clone(),
            published_at: bm_item.published_at.clone(),
            fetched_at: Some(now.to_rfc3339()),
            raw_text: bm_item.content.clone(),
            full_text_fetched: true,
            feed_date: Some(today.clone()),
            is_bookmark: true,
            in_pool: false,
            ..Default::default()
        })
        .expect("upsert bm")
    {
        ideadig_core::UpsertOutcome::Inserted(id)
        | ideadig_core::UpsertOutcome::BookmarkMerged(id)
        | ideadig_core::UpsertOutcome::DuplicateSkipped(id) => id,
    };
    let bm_row = db.get_article(&bm_id).expect("get").expect("row");
    model
        .apply_external_bookmark(
            &db,
            &ideadig_core::ArticleFeatureInput::from_article_row(&bm_row),
            &ideadig_core::FeedbackSignalWeights::default(),
            &bm_row.fetched_at,
            now,
        )
        .expect("apply bm");
    let after_n = db.count_effective_interactions_since(None).expect("n after");
    assert_eq!(after_n, before_n, "external bookmark must NOT increment effective_n");
    assert!(db.list_pool_articles(&today).expect("pool").iter().all(|r| !r.is_bookmark));
    // Verify bookmark track filter-logs helper works cleanly via public Bookmark track.
    let mut fl = ideadig_core::FilterLogSession::new(&paths, true, "run_bm", &today);
    fl.ensure_item(&bm_row.canonical_url, FilterTrack::Bookmarks, &bm_row.title, "twitter", None);
    for stage in BOOKMARK_FILTER_STAGES {
        fl.record_stage_step(&bm_row.canonical_url, stage, "passed", "bookmark", None, Vec::new(), "ok", None, None);
    }
    fl.flush();
    let bm_log = load_item_filter_log(&paths, &bm_row.canonical_url, "twitter", true, Some(&today));
    assert!(bm_log.found);
    assert_eq!(bm_log.runs[0].track, FilterTrack::Bookmarks.dir_name());
}

#[derive(Clone)]
struct CountingTruncateEncoder {
    model_id: String,
    calls: Arc<AtomicUsize>,
    max_text_chars: Arc<AtomicUsize>,
}

impl CountingTruncateEncoder {
    fn new(model_id: &str) -> Self {
        Self {
            model_id: model_id.to_owned(),
            calls: Arc::new(AtomicUsize::new(0)),
            max_text_chars: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn max_text_chars(&self) -> usize {
        self.max_text_chars.load(Ordering::SeqCst)
    }
}

impl ideadig_core::local_ranker::TextEncoder for CountingTruncateEncoder {
    fn model_id(&self) -> &str {
        &self.model_id
    }

    fn dim(&self) -> usize {
        ideadig_core::local_ranker::INTEREST_EMBED_DIM
    }

    fn encode_batch(&self, texts: &[String]) -> Vec<Vec<f32>> {
        let dim = ideadig_core::local_ranker::INTEREST_EMBED_DIM;
        texts
            .iter()
            .map(|text| {
                self.calls.fetch_add(1, Ordering::SeqCst);
                let len = text.chars().count();
                self.max_text_chars.fetch_max(len, Ordering::SeqCst);
                let mut vec = vec![0.0_f32; dim];
                for tok in text.split_whitespace() {
                    let mut h: u64 = 1469598103934665603;
                    for b in tok.bytes() {
                        h ^= u64::from(b);
                        h = h.wrapping_mul(1099511628211);
                    }
                    vec[(h as usize) % dim] += 1.0;
                }
                let norm: f32 = vec.iter().map(|v| v * v).sum::<f32>().sqrt();
                if norm > 0.0 {
                    for v in &mut vec {
                        *v /= norm;
                    }
                } else {
                    vec[0] = 1.0;
                }
                vec
            })
            .collect()
    }
}

#[tokio::test]
async fn pipeline_embedding_cache_truncates_at_500_avoids_cand_orphans_and_syncs_stage7_hydration() {
    use ideadig_connectors::{RawFeedItem, SocialConnector};
    use ideadig_core::{
        ContentProfileCatalog, ContentProfileCatalogConfig, FeedPoolAndFeedback,
        FeedbackSignalWeights, LocalInterestModel, PipelineCandidate, PipelineInput,
        PoolFeedbackEvent, RecommendationConfig, RecommenderPipeline,
    };

    let tmp = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::new(tmp.path());
    ensure_default_configs(&paths).expect("default configs");
    let db = Arc::new(Database::open(&paths.db_path()).expect("db"));

    let interests = InterestsConfig {
        directions: vec![Direction {
            id: "dir_ai".to_owned(),
            name: "AI Systems".to_owned(),
            description: "local inference rust".to_owned(),
            weight: 0.0,
            nodes: vec![InterestNode {
                id: "node_ai".to_owned(),
                name: "quantization".to_owned(),
                description: "fast cpu search".to_owned(),
                weight: 0.0,
                source: "user".to_owned(),
            }],
        }],
        ..Default::default()
    };
    save_interests(&paths, &interests).expect("save interests");

    let encoder = Arc::new(CountingTruncateEncoder::new("count-mf1-v1"));
    let local_model =
        Arc::new(LocalInterestModel::with_encoder(encoder.clone(), &db).expect("model"));
    local_model
        .bootstrap_prior(&db, &interests)
        .expect("bootstrap");

    let catalog = Arc::new(ContentProfileCatalog::load(paths.clone(), None).expect("catalog"));
    catalog
        .save_config(ContentProfileCatalogConfig {
            daily_max_items: 5,
            ..catalog.config()
        })
        .expect("catalog config");

    let hydrated_body = "Full hydrated methodology paragraph with local inference benchmarks. ".repeat(20);
    let html_body = hydrated_body.clone();
    let app = Router::new()
        .route(
            "/html/2612.20001v1",
            get(move || {
                let body_text = html_body.clone();
                async move {
                    let html = format!(
                        r#"<!DOCTYPE html><html><body>
<article class="ltx_document">
  <h1 class="ltx_title ltx_title_document">Hydrated Paper Title</h1>
  <div class="ltx_abstract">
    <h6 class="ltx_title ltx_title_abstract">Abstract</h6>
    <p class="ltx_p">{body_text}</p>
  </div>
</article></body></html>"#
                    );
                    ([(header::CONTENT_TYPE, "text/html; charset=utf-8")], html)
                }
            }),
        )
        .route(
            "/chat/completions",
            post(|Json(body): Json<Value>| async move {
                let sys = body["messages"][0]["content"].as_str().unwrap_or("");
                let usr = body["messages"][1]["content"].as_str().unwrap_or("");
                if sys.contains("理解与评分") {
                    let start = usr.find("<untrusted_items>").unwrap() + "<untrusted_items>".len();
                    let end = usr.find("</untrusted_items>").unwrap();
                    let arr: Vec<Value> = serde_json::from_str(usr[start..end].trim()).unwrap();
                    let results: Vec<Value> = arr
                        .iter()
                        .map(|it| {
                            json!({
                                "index": it["index"],
                                "item_id": it["item_id"],
                                "profile_id": "tech-news",
                                "zh_title": format!("中文:{}", it["title"].as_str().unwrap_or("")),
                                "topics": ["systems"],
                                "keywords": ["rust"],
                                "claims": ["fast"],
                                "innovation": "quant",
                                "scores": { "quality": 8.5, "importance": 8.0, "originality": 8.0, "info_gain": 8.0 }
                            })
                        })
                        .collect();
                    Json(json!({ "choices": [{ "message": { "content": json!({ "results": results }).to_string() } }] }))
                } else if sys.contains("精排") {
                    let start = usr.find("<untrusted_items>").unwrap() + "<untrusted_items>".len();
                    let end = usr.find("</untrusted_items>").unwrap();
                    let arr: Vec<Value> = serde_json::from_str(usr[start..end].trim()).unwrap();
                    let results: Vec<Value> = arr
                        .iter()
                        .map(|it| {
                            json!({
                                "index": it["index"],
                                "item_id": it["item_id"],
                                "semantic": 0.9,
                                "recommend_reason": "推荐"
                            })
                        })
                        .collect();
                    Json(json!({ "choices": [{ "message": { "content": json!({ "results": results }).to_string() } }] }))
                } else {
                    Json(json!({ "choices": [{ "message": { "content": "{}" } }] }))
                }
            }),
        );
    let base_url = spawn_router(app).await;
    let llm = LlmClient::new(base_url.clone(), "tok", "mock-model").expect("llm");
    let social = SocialConnector::new(paths.cache_dir().join("webcli"), paths.adapters_dir())
        .expect("social");
    let pipeline = RecommenderPipeline::new(
        paths.clone(),
        Arc::clone(&db),
        llm,
        Arc::clone(&local_model),
        catalog,
        Some(social),
        None,
    )
    .with_recommendation(RecommendationConfig::default());

    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    let now = Utc::now();
    let hydrated_url = format!("{base_url}/abs/2612.20001v1");
    let long_rss_body = "Long RSS article content discussing distributed vector indexes and quantization. ".repeat(15);
    let candidates = vec![
        PipelineCandidate {
            source_id: Some("src_arxiv".to_owned()),
            source_title: Some("arXiv".to_owned()),
            raw: RawFeedItem {
                external_id: "ax1".to_owned(),
                url: hydrated_url.clone(),
                title: hydrated_url.clone(),
                author: None,
                platform: "arxiv".to_owned(),
                published_at: Some(now.to_rfc3339()),
                content: "Short abstract snippet pending full hydration.".to_owned(),
                is_bookmark: false,
                needs_full_text: true,
            },
            static_route_profile_id: None,
            is_just_persisted_rss: false,
        },
        PipelineCandidate {
            source_id: Some("src_rss".to_owned()),
            source_title: Some("RSS".to_owned()),
            raw: RawFeedItem {
                external_id: "rss1".to_owned(),
                url: "https://example.com/long-rss-mf1".to_owned(),
                title: "Long RSS Article".to_owned(),
                author: None,
                platform: "rss".to_owned(),
                published_at: Some(now.to_rfc3339()),
                content: long_rss_body,
                is_bookmark: false,
                needs_full_text: false,
            },
            static_route_profile_id: None,
            is_just_persisted_rss: false,
        },
    ];

    let stats = pipeline
        .run(
            PipelineInput {
                feed_date: today.clone(),
                now,
                candidates,
                run_id: "run_mf1".to_owned(),
                debug_log: false,
            },
            None,
        )
        .await
        .expect("pipeline run");
    assert_eq!(stats.selected_count, 2);
    assert_eq!(stats.hydrated_count, 1);
    assert!(
        encoder.max_text_chars() <= 500,
        "encoder must only see <=500 chars per EmbedCacheItem::article, got {}",
        encoder.max_text_chars()
    );

    let conn = rusqlite::Connection::open(paths.db_path()).expect("open sqlite");
    let cand_keys: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM text_embeddings WHERE key LIKE 'cand:%'",
            [],
            |r| r.get(0),
        )
        .expect("count cand keys");
    assert_eq!(cand_keys, 0, "pipeline must not persist orphan cand: embedding keys");

    let calls_after_pipeline = encoder.calls();
    let pool = FeedPoolAndFeedback::new(Arc::clone(&db), Arc::clone(&local_model), None);
    for id in &stats.selected_ids {
        pool.record_feedback(
            id,
            PoolFeedbackEvent::Like { note: None },
            now,
            Some(&today),
        )
        .expect("like feedback");
    }
    local_model
        .full_retrain(&db, &interests, &FeedbackSignalWeights::default(), now)
        .expect("full retrain");

    assert_eq!(
        encoder.calls(),
        calls_after_pipeline,
        "feedback rerank and full_retrain must incur ZERO additional TextEncoder calls"
    );
}

#[tokio::test]
async fn pipeline_cross_round_l3_event_cluster_mounts_secondary_without_llm_or_reentry() {
    use ideadig_connectors::RawFeedItem;
    use ideadig_core::{
        ContentProfileCatalog, ContentProfileCatalogConfig, LocalInterestModel, PipelineCandidate,
        PipelineInput, RecommendationConfig, RecommenderPipeline,
    };

    let tmp = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::new(tmp.path());
    ensure_default_configs(&paths).expect("default configs");
    let db = Arc::new(Database::open(&paths.db_path()).expect("db"));

    let interests = InterestsConfig {
        directions: vec![Direction {
            id: "dir_ai".to_owned(),
            name: "AI".to_owned(),
            description: "alpha launch event".to_owned(),
            weight: 0.0,
            nodes: vec![InterestNode {
                id: "node_ai".to_owned(),
                name: "alpha launch".to_owned(),
                description: "release benchmarks".to_owned(),
                weight: 0.0,
                source: "user".to_owned(),
            }],
        }],
        ..Default::default()
    };
    save_interests(&paths, &interests).expect("save interests");

    let encoder = Arc::new(HashTestEncoder::new("test-mf2-v1"));
    let mut event_a = vec![0.0_f32; 256];
    event_a[0] = 1.0;
    let mut event_b = vec![0.0_f32; 256];
    event_b[0] = 0.94;
    event_b[1] = (1.0_f32 - 0.94_f32 * 0.94_f32).sqrt();
    encoder.set_override("Alpha Launch Primary", event_a.clone());
    encoder.set_override("alpha-primary-body", event_a);
    encoder.set_override("Alpha Launch Followup", event_b.clone());
    encoder.set_override("alpha-followup-body", event_b);
    let local_model = Arc::new(LocalInterestModel::with_encoder(encoder, &db).expect("model"));
    local_model
        .bootstrap_prior(&db, &interests)
        .expect("bootstrap");

    let catalog = Arc::new(ContentProfileCatalog::load(paths.clone(), None).expect("catalog"));
    catalog
        .save_config(ContentProfileCatalogConfig {
            daily_max_items: 4,
            ..catalog.config()
        })
        .expect("set daily_max=4");

    let llm_calls = Arc::new(AtomicUsize::new(0));
    let llm_calls_c = Arc::clone(&llm_calls);
    let app = Router::new().route(
        "/chat/completions",
        post(move |Json(body): Json<Value>| {
            let calls = Arc::clone(&llm_calls_c);
            async move {
                let sys = body["messages"][0]["content"].as_str().unwrap_or("");
                let usr = body["messages"][1]["content"].as_str().unwrap_or("");
                if sys.contains("理解与评分") {
                    calls.fetch_add(1, Ordering::SeqCst);
                    let start = usr.find("<untrusted_items>").unwrap() + "<untrusted_items>".len();
                    let end = usr.find("</untrusted_items>").unwrap();
                    let arr: Vec<Value> = serde_json::from_str(usr[start..end].trim()).unwrap();
                    let results: Vec<Value> = arr
                        .iter()
                        .map(|it| {
                            json!({
                                "index": it["index"],
                                "item_id": it["item_id"],
                                "profile_id": "tech-news",
                                "zh_title": "中文标题",
                                "topics": ["alpha-launch"],
                                "keywords": ["alpha"],
                                "claims": ["launched"],
                                "innovation": "fast",
                                "scores": { "quality": 8.5, "importance": 8.5, "originality": 8.0, "info_gain": 8.0 }
                            })
                        })
                        .collect();
                    Json(json!({ "choices": [{ "message": { "content": json!({ "results": results }).to_string() } }] }))
                } else if sys.contains("精排") {
                    calls.fetch_add(1, Ordering::SeqCst);
                    let start = usr.find("<untrusted_items>").unwrap() + "<untrusted_items>".len();
                    let end = usr.find("</untrusted_items>").unwrap();
                    let arr: Vec<Value> = serde_json::from_str(usr[start..end].trim()).unwrap();
                    let results: Vec<Value> = arr
                        .iter()
                        .map(|it| {
                            json!({
                                "index": it["index"],
                                "item_id": it["item_id"],
                                "semantic": 0.9,
                                "recommend_reason": "推荐"
                            })
                        })
                        .collect();
                    Json(json!({ "choices": [{ "message": { "content": json!({ "results": results }).to_string() } }] }))
                } else {
                    Json(json!({ "choices": [{ "message": { "content": "{}" } }] }))
                }
            }
        }),
    );
    let base_url = spawn_router(app).await;
    let llm = LlmClient::new(base_url, "tok", "mock-model").expect("llm");
    let pipeline = RecommenderPipeline::new(
        paths,
        Arc::clone(&db),
        llm,
        local_model,
        catalog,
        None,
        None,
    )
    .with_recommendation(RecommendationConfig::default());

    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    let now = Utc::now();

    // Round 1: primary enters pool and remains unexposed (exposed_at IS NULL).
    let round1 = pipeline
        .run(
            PipelineInput {
                feed_date: today.clone(),
                now,
                candidates: vec![PipelineCandidate {
                    source_id: Some("src_1".to_owned()),
                    source_title: Some("Feed 1".to_owned()),
                    raw: RawFeedItem {
                        external_id: "mf2_p1".to_owned(),
                        url: "https://example.com/mf2-primary".to_owned(),
                        title: "Alpha Launch Primary".to_owned(),
                        author: None,
                        platform: "rss".to_owned(),
                        published_at: Some(now.to_rfc3339()),
                        content: "alpha-primary-body detailed launch analysis".to_owned(),
                        is_bookmark: false,
                        needs_full_text: false,
                    },
                    static_route_profile_id: None,
                    is_just_persisted_rss: false,
                }],
                run_id: "run_mf2_r1".to_owned(),
                debug_log: false,
            },
            None,
        )
        .await
        .expect("round 1");
    assert_eq!(round1.selected_count, 1);
    let primary_id = round1.selected_ids[0].clone();
    let primary_row = db.get_article(&primary_id).expect("get").expect("primary");
    assert!(primary_row.exposed_at.is_none(), "primary must start unexposed");

    // Round 2 (within 72h, remaining quota == 3): same-event report must attach and skip LLM.
    llm_calls.store(0, Ordering::SeqCst);
    let round2 = pipeline
        .run(
            PipelineInput {
                feed_date: today.clone(),
                now: now + ChronoDuration::hours(6),
                candidates: vec![PipelineCandidate {
                    source_id: Some("src_2".to_owned()),
                    source_title: Some("Feed 2".to_owned()),
                    raw: RawFeedItem {
                        external_id: "mf2_s1".to_owned(),
                        url: "https://other.example.com/mf2-followup".to_owned(),
                        title: "Alpha Launch Followup".to_owned(),
                        author: None,
                        platform: "hn".to_owned(),
                        published_at: Some((now + ChronoDuration::hours(5)).to_rfc3339()),
                        content: "alpha-followup-body independent coverage".to_owned(),
                        is_bookmark: false,
                        needs_full_text: false,
                    },
                    static_route_profile_id: None,
                    is_just_persisted_rss: false,
                }],
                run_id: "run_mf2_r2".to_owned(),
                debug_log: false,
            },
            None,
        )
        .await
        .expect("round 2");

    assert_eq!(llm_calls.load(Ordering::SeqCst), 0, "cross-round L3 secondary must make ZERO P25/P26 calls");
    assert_eq!(round2.selected_count, 0, "cross-round L3 secondary must not re-enter pool");
    let pool = db.list_pool_articles(&today).expect("pool");
    assert_eq!(pool.len(), 1);
    assert_eq!(pool[0].id, primary_id);
    let related = db
        .list_cluster_related_articles(&primary_id)
        .expect("related");
    assert_eq!(related.len(), 1);
    assert_eq!(related[0].canonical_url, "https://other.example.com/mf2-followup");
    assert!(!related[0].in_pool);
    assert_eq!(related[0].cluster_primary_id.as_deref(), Some(primary_id.as_str()));
}

#[tokio::test]
async fn cold_start_classifies_unrouted_rss_sources_and_preserves_manual_routes() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::new(tmp.path());
    paths.ensure_dirs().expect("dirs");
    let db = Arc::new(Database::open(&paths.db_path()).expect("db"));
    let catalog = Arc::new(
        ideadig_core::ContentProfileCatalog::load(paths.clone(), None).expect("catalog"),
    );

    // 1) Unclassified RSS feed (should be classified -> ai-research, with sample title passed to LLM).
    db.upsert_source(&SourceRow {
        id: "rss_paper".to_owned(),
        kind: "rss".to_owned(),
        platform: "rss".to_owned(),
        config_json: json!({
            "title": "PaperAgent",
            "xml_url": "https://example.com/paper.xml",
            "html_url": "https://example.com/paper",
            "category": "AI Papers"
        })
        .to_string(),
        cursor: None,
        etag: Some("etag-paper".to_owned()),
        last_modified: Some("Mon, 26 Dec 2026 00:00:00 GMT".to_owned()),
        last_sync_at: Some("2026-12-26T00:00:00Z".to_owned()),
        last_error: None,
    })
    .expect("upsert rss_paper");
    db.set_rss_source_override(
        &ideadig_core::RssSourceTarget::Ids(vec!["rss_paper".to_owned()]),
        ideadig_core::RssOverrideAction::Allow,
    )
    .expect("enable rss_paper");
    db.upsert_feed_item(&NewFeedItem {
        source_id: Some("rss_paper".to_owned()),
        platform: "rss".to_owned(),
        external_id: "p1".to_owned(),
        canonical_url: "https://example.com/paper/1".to_owned(),
        title: "Scaling Sparse Attention to 1M Context".to_owned(),
        author: None,
        published_at: Some("2026-12-25T10:00:00Z".to_owned()),
        raw_text: "paper abstract".to_owned(),
        full_text_fetched: false,
        is_bookmark: false,
        feed_date: Some("2026-12-26".to_owned()),
        ..Default::default()
    })
    .expect("seed feed item");

    // 2) Manually routed RSS feed (valid enabled profile -> must NOT be overwritten or sent to LLM).
    db.upsert_source(&SourceRow {
        id: "rss_manual".to_owned(),
        kind: "rss".to_owned(),
        platform: "rss".to_owned(),
        config_json: json!({
            "title": "Custom Blog",
            "xml_url": "https://example.com/manual.xml",
            "profile_route": "hardware"
        })
        .to_string(),
        cursor: None,
        etag: None,
        last_modified: None,
        last_sync_at: None,
        last_error: None,
    })
    .expect("upsert rss_manual");
    db.set_rss_source_override(
        &ideadig_core::RssSourceTarget::Ids(vec!["rss_manual".to_owned()]),
        ideadig_core::RssOverrideAction::Allow,
    )
    .expect("enable rss_manual");

    // 3) RSS feed pointing to nonexistent profile (must be re-classified).
    db.upsert_source(&SourceRow {
        id: "rss_stale".to_owned(),
        kind: "rss".to_owned(),
        platform: "rss".to_owned(),
        config_json: json!({
            "title": "Biotech Weekly",
            "xml_url": "https://example.com/bio.xml",
            "profile_route": "does-not-exist"
        })
        .to_string(),
        cursor: None,
        etag: None,
        last_modified: None,
        last_sync_at: None,
        last_error: None,
    })
    .expect("upsert rss_stale");
    db.set_rss_source_override(
        &ideadig_core::RssSourceTarget::Ids(vec!["rss_stale".to_owned()]),
        ideadig_core::RssOverrideAction::Allow,
    )
    .expect("enable rss_stale");

    // 4) Enabled RSS feed pointing to disabled profile (flightsim-news -> must be skipped & preserved).
    db.upsert_source(&SourceRow {
        id: "rss_disabled_route".to_owned(),
        kind: "rss".to_owned(),
        platform: "rss".to_owned(),
        config_json: json!({
            "title": "FlightSim Digest",
            "xml_url": "https://example.com/flight.xml",
            "profile_route": "flightsim-news"
        })
        .to_string(),
        cursor: None,
        etag: None,
        last_modified: None,
        last_sync_at: None,
        last_error: None,
    })
    .expect("upsert rss_disabled_route");
    db.set_rss_source_override(
        &ideadig_core::RssSourceTarget::Ids(vec!["rss_disabled_route".to_owned()]),
        ideadig_core::RssOverrideAction::Allow,
    )
    .expect("enable rss_disabled_route");

    // 5) Silent RSS feed (must be ignored completely by P28).
    db.upsert_source(&SourceRow {
        id: "rss_silent".to_owned(),
        kind: "rss".to_owned(),
        platform: "rss".to_owned(),
        config_json: json!({
            "title": "Silent Feed",
            "xml_url": "https://example.com/silent.xml"
        })
        .to_string(),
        cursor: None,
        etag: None,
        last_modified: None,
        last_sync_at: None,
        last_error: None,
    })
    .expect("upsert rss_silent");

    // Give rss_paper both a non-origin tag (included in P28) and 来源/用户上传 (excluded from P28).
    db.import_user_opml(&[ideadig_connectors::OpmlFeed {
        title: "PaperAgent".to_owned(),
        xml_url: "https://example.com/paper.xml".to_owned(),
        html_url: None,
        category: Some("AI Papers".to_owned()),
    }])
    .expect("tag rss_paper");
    db.set_rss_source_override(
        &ideadig_core::RssSourceTarget::Ids(vec!["rss_paper".to_owned()]),
        ideadig_core::RssOverrideAction::Allow,
    )
    .expect("keep rss_paper enabled");

    let seen_prompts: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_prompts_clone = Arc::clone(&seen_prompts);
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move |Json(body): Json<Value>| {
            let prompts_store = Arc::clone(&seen_prompts_clone);
            async move {
                let user_msg = body["messages"]
                    .as_array()
                    .and_then(|arr| arr.last())
                    .and_then(|m| m.get("content"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                prompts_store.lock().unwrap().push(user_msg.clone());
                let resp_json = json!({
                    "results": [
                        { "index": 0, "source_id": "rss_paper", "profile_id": "ai-research" },
                        { "index": 1, "source_id": "rss_stale", "profile_id": "biomed-life-sciences" }
                    ]
                });
                Json(json!({
                    "choices": [{
                        "message": { "content": resp_json.to_string() }
                    }]
                }))
            }
        }),
    );
    let base_url = spawn_router(app).await;
    let llm = LlmClient::new(format!("{base_url}/v1"), "test-key", "test-model")
        .expect("llm")
        .without_free_fallback();

    let svc = ColdStartService::new(paths, Arc::clone(&db), llm, None, None)
        .with_content_profile_catalog(catalog);

    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    let summary = svc
        .classify_rss_sources(Some(tx))
        .await
        .expect("classify_rss_sources");

    assert_eq!(summary.total_rss, 4);
    assert_eq!(summary.already_classified, 2);
    assert_eq!(summary.classified, 2);
    assert_eq!(summary.failed, 0);

    let captured = seen_prompts.lock().unwrap();
    assert_eq!(captured.len(), 1);
    assert!(captured[0].contains("Scaling Sparse Attention to 1M Context"));
    assert!(captured[0].contains("自定义/AI Papers"));
    assert!(!captured[0].contains(ideadig_core::USER_UPLOADED_TAG));
    assert!(!captured[0].contains("rss_manual"));
    assert!(!captured[0].contains("rss_disabled_route"));
    assert!(!captured[0].contains("rss_silent"));
    assert!(captured[0].contains("ai-creator"));
    assert!(captured[0].contains("AI创作者"));
    assert!(captured[0].contains("biomed-life-sciences"));

    let sources = db.list_sources(Some("rss")).expect("list rss");
    let by_id: std::collections::HashMap<String, SourceRow> =
        sources.into_iter().map(|s| (s.id.clone(), s)).collect();

    let paper = &by_id["rss_paper"];
    let paper_cfg: Value = serde_json::from_str(&paper.config_json).expect("paper json");
    assert_eq!(paper_cfg["profile_route"], "ai-research");
    assert_eq!(paper_cfg["title"], "PaperAgent");
    assert_eq!(paper.etag.as_deref(), Some("etag-paper"));
    assert_eq!(
        paper.last_modified.as_deref(),
        Some("Mon, 26 Dec 2026 00:00:00 GMT")
    );

    let manual_cfg: Value =
        serde_json::from_str(&by_id["rss_manual"].config_json).expect("manual json");
    assert_eq!(manual_cfg["profile_route"], "hardware");

    let disabled_cfg: Value =
        serde_json::from_str(&by_id["rss_disabled_route"].config_json).expect("disabled json");
    assert_eq!(disabled_cfg["profile_route"], "flightsim-news");

    let stale_cfg: Value =
        serde_json::from_str(&by_id["rss_stale"].config_json).expect("stale json");
    assert_eq!(stale_cfg["profile_route"], "biomed-life-sciences");

    let mut stages = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        stages.push(ev.stage);
    }
    assert!(stages.iter().all(|s| s == "rss_classify"));
    assert!(!stages.is_empty());
}

#[tokio::test]
async fn p25_and_p26_split_retry_recovers_from_shifted_llm_batch_without_corrupting_titles() {
    use ideadig_connectors::RawFeedItem;
    use ideadig_core::{
        ContentProfileCatalog, ContentProfileCatalogConfig, LocalInterestModel, PipelineCandidate,
        PipelineInput, RecommendationConfig, RecommenderPipeline,
    };

    let tmp = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::new(tmp.path());
    ensure_default_configs(&paths).expect("default configs");
    let db = Arc::new(Database::open(&paths.db_path()).expect("db"));

    let encoder = Arc::new(HashTestEncoder::new("test-p25-shift-v1"));
    let local_model = Arc::new(LocalInterestModel::with_encoder(encoder, &db).expect("model"));
    let catalog = Arc::new(ContentProfileCatalog::load(paths.clone(), None).expect("catalog"));
    catalog
        .save_config(ContentProfileCatalogConfig {
            daily_max_items: 10,
            ..catalog.config()
        })
        .expect("set daily_max=10");

    let p25_calls = Arc::new(AtomicUsize::new(0));
    let p26_calls = Arc::new(AtomicUsize::new(0));
    let p25_calls_c = Arc::clone(&p25_calls);
    let p26_calls_c = Arc::clone(&p26_calls);

    let app = Router::new().route(
        "/chat/completions",
        post(move |Json(body): Json<Value>| {
            let p25_c = Arc::clone(&p25_calls_c);
            let p26_c = Arc::clone(&p26_calls_c);
            async move {
                let sys = body["messages"][0]["content"].as_str().unwrap_or("");
                let usr = body["messages"][1]["content"].as_str().unwrap_or("");
                if sys.contains("理解与评分") {
                    p25_c.fetch_add(1, Ordering::SeqCst);
                    let start = usr.find("<untrusted_items>").unwrap() + "<untrusted_items>".len();
                    let end = usr.find("</untrusted_items>").unwrap();
                    let arr: Vec<Value> = serde_json::from_str(usr[start..end].trim()).unwrap();
                    if arr.len() >= 4 {
                        // Simulate DeepSeek-V4-Flash dropping item 1 and shifting indices 1..2.
                        let shifted = vec![
                            json!({
                                "index": 0,
                                "item_id": arr[0]["item_id"],
                                "profile_id": "ai-research",
                                "zh_title": format!("中文:{}", arr[0]["title"].as_str().unwrap()),
                                "topics": ["视觉"],
                                "keywords": ["vqa"],
                                "claims": ["claim0"],
                                "innovation": "inn0",
                                "scores": { "quality": 8.0, "importance": 8.0, "originality": 8.0, "info_gain": 8.0 }
                            }),
                            json!({
                                "index": 1,
                                "item_id": arr[2]["item_id"],
                                "profile_id": "tech-news",
                                "zh_title": "错位标题-绝不能写入",
                                "topics": ["招聘"],
                                "keywords": ["job"],
                                "claims": [],
                                "innovation": "",
                                "scores": { "quality": 1.0, "importance": 1.0, "originality": 1.0, "info_gain": 1.0 }
                            }),
                            json!({
                                "index": 2,
                                "item_id": arr[3]["item_id"],
                                "profile_id": "ai-creator",
                                "zh_title": "错位标题2-绝不能写入",
                                "topics": ["配置"],
                                "keywords": ["cfg"],
                                "claims": [],
                                "innovation": "",
                                "scores": { "quality": 2.0, "importance": 2.0, "originality": 2.0, "info_gain": 2.0 }
                            }),
                        ];
                        return Json(json!({ "choices": [{ "message": { "content": json!({ "results": shifted }).to_string() } }] }));
                    }
                    let results: Vec<Value> = arr
                        .iter()
                        .map(|it| {
                            let title = it["title"].as_str().unwrap();
                            json!({
                                "index": it["index"],
                                "item_id": it["item_id"],
                                "profile_id": "ai-research",
                                "zh_title": format!("中文:{title}"),
                                "topics": [format!("前沿研究:{title}")],
                                "keywords": ["arxiv"],
                                "claims": [format!("观点:{title}")],
                                "innovation": format!("创新:{title}"),
                                "scores": { "quality": 8.5, "importance": 8.0, "originality": 8.0, "info_gain": 8.0 }
                            })
                        })
                        .collect();
                    Json(json!({ "choices": [{ "message": { "content": json!({ "results": results }).to_string() } }] }))
                } else if sys.contains("精排") {
                    p26_c.fetch_add(1, Ordering::SeqCst);
                    let start = usr.find("<untrusted_items>").unwrap() + "<untrusted_items>".len();
                    let end = usr.find("</untrusted_items>").unwrap();
                    let arr: Vec<Value> = serde_json::from_str(usr[start..end].trim()).unwrap();
                    if arr.len() >= 4 {
                        // Simulate P26 swapping item_ids across index 0 and 1.
                        let bad = vec![
                            json!({ "index": 0, "item_id": arr[1]["item_id"], "semantic": 0.1, "recommend_reason": "错位精排理由0" }),
                            json!({ "index": 1, "item_id": arr[0]["item_id"], "semantic": 0.1, "recommend_reason": "错位精排理由1" }),
                            json!({ "index": 2, "item_id": arr[2]["item_id"], "semantic": 0.8, "recommend_reason": "ok2" }),
                            json!({ "index": 3, "item_id": arr[3]["item_id"], "semantic": 0.8, "recommend_reason": "ok3" }),
                        ];
                        return Json(json!({ "choices": [{ "message": { "content": json!({ "results": bad }).to_string() } }] }));
                    }
                    let results: Vec<Value> = arr
                        .iter()
                        .map(|it| {
                            let title = it["title"].as_str().unwrap();
                            json!({
                                "index": it["index"],
                                "item_id": it["item_id"],
                                "semantic": 0.85,
                                "recommend_reason": format!("理由:{title}")
                            })
                        })
                        .collect();
                    Json(json!({ "choices": [{ "message": { "content": json!({ "results": results }).to_string() } }] }))
                } else {
                    Json(json!({ "choices": [{ "message": { "content": "{}" } }] }))
                }
            }
        }),
    );
    let base_url = spawn_router(app).await;
    let llm = LlmClient::new(base_url, "tok", "mock-model")
        .unwrap()
        .without_free_fallback();
    let pipeline = RecommenderPipeline::new(
        paths,
        Arc::clone(&db),
        llm,
        local_model,
        catalog,
        None,
        None,
    )
    .with_recommendation(RecommendationConfig::default());

    let titles = [
        "Beyond Invariance Typed Multiview",
        "PROVE Visual Reasoning VQA",
        "Eta0 RL Embodied Intelligence",
        "Sparse Attention Million Context",
    ];
    let now = Utc::now();
    let candidates: Vec<PipelineCandidate> = titles
        .iter()
        .enumerate()
        .map(|(i, title)| PipelineCandidate {
            source_id: Some(format!("src_{i}")),
            source_title: Some(format!("Source {i}")),
            raw: RawFeedItem {
                external_id: format!("arxiv_2612_4530{i}"),
                url: format!("https://arxiv.org/abs/2612.4530{i}v1"),
                title: (*title).to_owned(),
                author: Some(format!("Author {i}")),
                platform: "arxiv".to_owned(),
                published_at: Some(now.to_rfc3339()),
                content: format!("Detailed experimental paper body for {title} with unique benchmarks #{i}."),
                is_bookmark: false,
                needs_full_text: false,
            },
            static_route_profile_id: None,
            is_just_persisted_rss: false,
        })
        .collect();

    let stats = pipeline
        .run(
            PipelineInput {
                feed_date: "2026-12-30".to_owned(),
                now,
                candidates,
                run_id: "run_p25_shift".to_owned(),
                debug_log: false,
            },
            None,
        )
        .await
        .expect("pipeline run");

    assert_eq!(stats.understood_count, 4, "all 4 items recovered via split retry");
    assert_eq!(stats.reranked_count, 4, "all 4 items reranked via split retry");
    assert_eq!(stats.selected_ids.len(), 4);
    assert!(p25_calls.load(Ordering::SeqCst) >= 3, "initial 4-batch + split retries");
    assert!(p26_calls.load(Ordering::SeqCst) >= 3, "initial 4-batch + split retries");

    let rows: Vec<_> = stats
        .selected_ids
        .iter()
        .map(|id| db.get_article(id).unwrap().expect("article row"))
        .collect();
    for title in titles {
        let row = rows.iter().find(|r| r.title == title).expect("article row");
        assert_eq!(row.translated_title.as_deref(), Some(format!("中文:{title}").as_str()));
        assert_eq!(row.recommend_reason.as_deref(), Some(format!("理由:{title}").as_str()));
        assert_eq!(row.profile_id.as_deref(), Some("ai-research"));
    }
}

#[tokio::test]
async fn daily_sync_fetches_only_enabled_and_skips_mid_sync_deleted_sources_d1_d9() {
    use tempfile::TempDir;

    let tmp = TempDir::new().expect("tempdir");
    let paths = AppPaths::new(tmp.path().join("data"));
    ensure_default_configs(&paths).expect("default configs");
    let d1_interests = InterestsConfig {
        custom_keywords: Vec::new(),
        directions: vec![Direction {
            id: "dir_ai".to_owned(),
            name: "AI Systems".to_owned(),
            description: "Edge LLM inference and quantization".to_owned(),
            weight: 1.0,
            nodes: vec![InterestNode {
                id: "node_edge".to_owned(),
                name: "Edge Quantization".to_owned(),
                description: "4-bit quantization and KV cache compression".to_owned(),
                weight: 1.0,
                source: "seed".to_owned(),
            }],
        }],
        pending_candidates: Vec::new(),
    };
    save_interests(&paths, &d1_interests).expect("save interests");
    let db = Arc::new(Database::open(&paths.db_path()).expect("open db"));

    let enabled_hits = Arc::new(AtomicUsize::new(0));
    let silent_hits = Arc::new(AtomicUsize::new(0));
    let blocked_hits = Arc::new(AtomicUsize::new(0));
    let del_hits = Arc::new(AtomicUsize::new(0));

    let en_c = Arc::clone(&enabled_hits);
    let si_c = Arc::clone(&silent_hits);
    let bl_c = Arc::clone(&blocked_hits);
    let del_c = Arc::clone(&del_hits);
    let db_for_handler = Arc::clone(&db);

    let make_rss = |title: &str, url: &str| {
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><rss version="2.0"><channel><title>{title}</title><link>https://example.com</link><item><guid>{title}-1</guid><title>{title} Article</title><link>{url}</link><description>Substantial article body discussing edge LLM quantization and inference benchmarking.</description></item></channel></rss>"#
        )
    };

    let app = Router::new()
        .route("/enabled.xml", get(move || {
            let c = Arc::clone(&en_c);
            async move {
                c.fetch_add(1, Ordering::SeqCst);
                make_rss("Enabled", "https://en.example/item1")
            }
        }))
        .route("/silent.xml", get(move || {
            let c = Arc::clone(&si_c);
            async move {
                c.fetch_add(1, Ordering::SeqCst);
                make_rss("Silent", "https://si.example/item1")
            }
        }))
        .route("/blocked.xml", get(move || {
            let c = Arc::clone(&bl_c);
            async move {
                c.fetch_add(1, Ordering::SeqCst);
                make_rss("Blocked", "https://bl.example/item1")
            }
        }))
        .route("/deleted_mid_sync.xml", get(move || {
            let c = Arc::clone(&del_c);
            let db_h = Arc::clone(&db_for_handler);
            async move {
                c.fetch_add(1, Ordering::SeqCst);
                let _ = db_h.delete_rss_source("rss_del_mid");
                make_rss("DeletedMid", "https://del.example/item1")
            }
        }))
        .route("/v1/chat/completions", post(|| async {
            Json(json!({ "choices": [{ "message": { "content": r#"{"results":[]}"# } }] }))
        }));
    let base_url = spawn_router(app).await;

    for (id, path) in [
        ("rss_en", "/enabled.xml"),
        ("rss_si", "/silent.xml"),
        ("rss_bl", "/blocked.xml"),
        ("rss_del_mid", "/deleted_mid_sync.xml"),
    ] {
        db.upsert_source(&SourceRow {
            id: id.to_owned(),
            kind: "rss".to_owned(),
            platform: "rss".to_owned(),
            config_json: json!({ "title": id, "xml_url": format!("{base_url}{path}") }).to_string(),
            cursor: None,
            etag: None,
            last_modified: None,
            last_sync_at: None,
            last_error: None,
        })
        .unwrap();
    }
    db.set_rss_source_override(
        &ideadig_core::RssSourceTarget::Ids(vec!["rss_en".to_owned(), "rss_del_mid".to_owned()]),
        ideadig_core::RssOverrideAction::Allow,
    )
    .unwrap();
    db.set_rss_source_override(
        &ideadig_core::RssSourceTarget::Ids(vec!["rss_bl".to_owned()]),
        ideadig_core::RssOverrideAction::Block,
    )
    .unwrap();

    let llm = LlmClient::new(format!("{base_url}/v1"), "k", "m").unwrap().without_free_fallback();
    let sync = DailySyncService::new(
        paths,
        Arc::clone(&db),
        llm,
        RssConnector::new().unwrap(),
        None,
        None,
        None,
    )
    .with_interest_model(Arc::new(
        ideadig_core::LocalInterestModel::with_encoder(
            Arc::new(HashTestEncoder::new("d1-d9")),
            &db,
        )
        .unwrap(),
    ));

    let _ = sync
        .run_daily_sync(SyncTrigger::Manual, None)
        .await
        .expect("daily sync d1/d9");

    assert_eq!(enabled_hits.load(Ordering::SeqCst), 1, "enabled source must be fetched");
    assert_eq!(del_hits.load(Ordering::SeqCst), 1, "mid-sync deleted source was fetched");
    assert_eq!(silent_hits.load(Ordering::SeqCst), 0, "silent source must NOT be fetched");
    assert_eq!(blocked_hits.load(Ordering::SeqCst), 0, "blocked source must NOT be fetched");

    let items = db.query_feed(&ideadig_core::FeedFilter::default()).unwrap();
    assert!(
        items.iter().all(|r| r.canonical_url != "https://del.example/item1"),
        "D9 mid-sync deleted source items must not be persisted"
    );
}

#[tokio::test]
async fn pipeline_blocked_cross_day_keeps_l1_and_clears_l2_l3_d4() {
    use tempfile::TempDir;

    let tmp = TempDir::new().expect("tempdir");
    let paths = AppPaths::new(tmp.path().join("data"));
    ensure_default_configs(&paths).expect("default configs");
    let d1_interests = InterestsConfig {
        custom_keywords: Vec::new(),
        directions: vec![Direction {
            id: "dir_ai".to_owned(),
            name: "AI Systems".to_owned(),
            description: "Edge LLM inference and quantization".to_owned(),
            weight: 1.0,
            nodes: vec![InterestNode {
                id: "node_edge".to_owned(),
                name: "Edge Quantization".to_owned(),
                description: "4-bit quantization and KV cache compression".to_owned(),
                weight: 1.0,
                source: "seed".to_owned(),
            }],
        }],
        pending_candidates: Vec::new(),
    };
    save_interests(&paths, &d1_interests).expect("save interests");
    let db = Arc::new(Database::open(&paths.db_path()).expect("open db"));

    let now: chrono::DateTime<chrono::Utc> = "2026-12-30T10:00:00Z".parse().unwrap();
    let encoder = Arc::new(HashTestEncoder::new("d4-enc"));
    let model = Arc::new(
        ideadig_core::LocalInterestModel::with_encoder(Arc::clone(&encoder) as Arc<dyn ideadig_core::TextEncoder>, &db)
            .unwrap(),
    );

    db.upsert_source(&SourceRow {
        id: "rss_hist_blk".to_owned(),
        kind: "rss".to_owned(),
        platform: "rss".to_owned(),
        config_json: r#"{"title":"Blocked Hist","xml_url":"https://bh.example/rss.xml"}"#.to_owned(),
        cursor: None,
        etag: None,
        last_modified: None,
        last_sync_at: None,
        last_error: None,
    })
    .unwrap();
    db.set_rss_source_override(
        &ideadig_core::RssSourceTarget::Ids(vec!["rss_hist_blk".to_owned()]),
        ideadig_core::RssOverrideAction::Block,
    )
    .unwrap();

    let shared_title = "Edge Quantization Benchmark Report 2026";
    let shared_body = "Detailed benchmark evaluating 4-bit quantization and KV cache compression on Apple Silicon.";
    let simhash = ideadig_core::compute_simhash(shared_title, shared_body);
    let blk_art_id = db
        .upsert_article(&ideadig_core::NewArticle {
            id: Some("hist_blk_1".to_owned()),
            source_id: Some("rss_hist_blk".to_owned()),
            external_id: "bh_1".to_owned(),
            canonical_url: "https://bh.example/same".to_owned(),
            simhash: Some(simhash),
            cluster_id: Some("cl_blk".to_owned()),
            title: shared_title.to_owned(),
            platform: "rss".to_owned(),
            published_at: Some((now - chrono::Duration::hours(2)).to_rfc3339()),
            fetched_at: Some((now - chrono::Duration::hours(2)).to_rfc3339()),
            raw_text: shared_body.to_owned(),
            feed_date: Some("2026-12-30".to_owned()),
            in_pool: false,
            ..Default::default()
        })
        .unwrap();
    let vec_hist = model
        .embed_title_body_cached(
            &db,
            &[ideadig_core::EmbedCacheItem::article(blk_art_id.item_id(), shared_title, shared_body)],
        )
        .unwrap();
    assert_eq!(vec_hist.len(), 1);

    let app = Router::new().route(
        "/v1/chat/completions",
        post(|Json(body): Json<Value>| async move {
            let sys = body["messages"][0]["content"].as_str().unwrap_or_default();
            let content = if sys.contains("P25") || body["messages"][1]["content"].as_str().unwrap_or_default().contains("items") {
                json!({ "results": [{ "index": 0, "profile_id": "ai-research", "quality_score_10": 8.5, "importance_score_10": 8.5, "originality_score_10": 8.0, "info_gain_score_10": 8.5, "translated_title": "中文标题", "summary_one_liner": "总结", "summary_md": "摘要", "topics": ["ai"], "enrichment_blocks": [] }] }).to_string()
            } else {
                json!({ "results": [{ "index": 0, "llm_semantic_score": 0.9, "recommend_reason": "推荐" }] }).to_string()
            };
            Json(json!({ "choices": [{ "message": { "content": content } }] }))
        }),
    );
    let base_url = spawn_router(app).await;
    let llm = LlmClient::new(format!("{base_url}/v1"), "k", "m").unwrap().without_free_fallback();
    let catalog = Arc::new(ideadig_core::ContentProfileCatalog::load(paths.clone(), None).unwrap());
    let pipeline = ideadig_core::RecommenderPipeline::new(
        paths,
        Arc::clone(&db),
        llm,
        model,
        catalog,
        None,
        None,
    );

    let stats = pipeline
        .run(
            ideadig_core::PipelineInput {
                feed_date: "2026-12-30".to_owned(),
                now,
                run_id: "run_d4".to_owned(),
                debug_log: false,
                candidates: vec![
                    // Same URL as blocked historical article -> L1 skips it.
                    ideadig_core::PipelineCandidate {
                        source_id: Some("rss_ok".to_owned()),
                        source_title: None,
                        raw: ideadig_connectors::RawFeedItem {
                            external_id: "ok_dup".to_owned(),
                            url: "https://bh.example/same".to_owned(),
                            title: shared_title.to_owned(),
                            author: None,
                            platform: "rss".to_owned(),
                            published_at: Some(now.to_rfc3339()),
                            content: shared_body.to_owned(),
                            is_bookmark: false,
                            needs_full_text: false,
                        },
                        static_route_profile_id: None,
                        is_just_persisted_rss: false,
                    },
                    // Different URL, identical text/embedding -> must NOT be swallowed by blocked L2/L3!
                    ideadig_core::PipelineCandidate {
                        source_id: Some("rss_ok".to_owned()),
                        source_title: None,
                        raw: ideadig_connectors::RawFeedItem {
                            external_id: "ok_new".to_owned(),
                            url: "https://ok.example/distinct".to_owned(),
                            title: shared_title.to_owned(),
                            author: None,
                            platform: "rss".to_owned(),
                            published_at: Some(now.to_rfc3339()),
                            content: shared_body.to_owned(),
                            is_bookmark: false,
                            needs_full_text: false,
                        },
                        static_route_profile_id: None,
                        is_just_persisted_rss: false,
                    },
                ],
            },
            None,
        )
        .await
        .expect("pipeline d4");

    assert_eq!(stats.exact_duplicates_skipped, 1, "same-URL article must be skipped by L1");
    assert_eq!(stats.prefilter_kept, 1, "different-URL article must not be clustered/dropped by blocked L2/L3");
}

#[tokio::test]
async fn p28_cas_does_not_overwrite_concurrent_user_route_d5() {
    use tempfile::TempDir;

    let tmp = TempDir::new().expect("tempdir");
    let paths = AppPaths::new(tmp.path().join("data"));
    ensure_default_configs(&paths).expect("default configs");
    let db = Arc::new(Database::open(&paths.db_path()).expect("open db"));
    let catalog = Arc::new(ideadig_core::ContentProfileCatalog::load(paths.clone(), None).unwrap());

    db.upsert_source(&SourceRow {
        id: "rss_cas".to_owned(),
        kind: "rss".to_owned(),
        platform: "rss".to_owned(),
        config_json: json!({ "title": "CAS Feed", "xml_url": "https://cas.example/rss.xml" }).to_string(),
        cursor: None,
        etag: None,
        last_modified: None,
        last_sync_at: None,
        last_error: None,
    })
    .unwrap();
    db.set_rss_source_override(
        &ideadig_core::RssSourceTarget::Ids(vec!["rss_cas".to_owned()]),
        ideadig_core::RssOverrideAction::Allow,
    )
    .unwrap();

    let db_h = Arc::clone(&db);
    let cat_h = Arc::clone(&catalog);
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move || {
            let db_c = Arc::clone(&db_h);
            let cat_c = Arc::clone(&cat_h);
            async move {
                // Simulate user concurrently pinning `hardware` while P28 LLM call is in flight.
                db_c.set_rss_source_route("rss_cas", Some("hardware"), &cat_c).unwrap();
                let resp = json!({
                    "results": [{ "index": 0, "source_id": "rss_cas", "profile_id": "ai-research" }]
                });
                Json(json!({ "choices": [{ "message": { "content": resp.to_string() } }] }))
            }
        }),
    );
    let base_url = spawn_router(app).await;
    let llm = LlmClient::new(format!("{base_url}/v1"), "k", "m").unwrap().without_free_fallback();
    let svc = ColdStartService::new(paths, Arc::clone(&db), llm, None, None)
        .with_content_profile_catalog(catalog);

    let summary = svc.classify_rss_sources(None).await.expect("classify cas");
    assert_eq!(summary.classified, 0, "CAS must skip row modified concurrently");
    let src = db.list_sources(Some("rss")).unwrap().pop().unwrap();
    let cfg: Value = serde_json::from_str(&src.config_json).unwrap();
    assert_eq!(cfg["profile_route"], "hardware");
}

#[tokio::test]
async fn pipeline_enabled_sibling_of_blocked_primary_clears_l2_l3_s4() {
    use tempfile::TempDir;

    let tmp = TempDir::new().expect("tempdir");
    let paths = AppPaths::new(tmp.path().join("data"));
    ensure_default_configs(&paths).expect("default configs");
    let s4_interests = InterestsConfig {
        custom_keywords: Vec::new(),
        directions: vec![Direction {
            id: "dir_ai".to_owned(),
            name: "AI Systems".to_owned(),
            description: "Edge LLM inference and quantization".to_owned(),
            weight: 1.0,
            nodes: vec![InterestNode {
                id: "node_edge".to_owned(),
                name: "Edge Quantization".to_owned(),
                description: "4-bit quantization and KV cache compression".to_owned(),
                weight: 1.0,
                source: "seed".to_owned(),
            }],
        }],
        pending_candidates: Vec::new(),
    };
    save_interests(&paths, &s4_interests).expect("save interests");
    let db = Arc::new(Database::open(&paths.db_path()).expect("open db"));
    let now: chrono::DateTime<chrono::Utc> = "2026-12-30T10:00:00Z".parse().unwrap();
    let encoder = Arc::new(HashTestEncoder::new("s4-enc"));
    let model = Arc::new(
        ideadig_core::LocalInterestModel::with_encoder(
            Arc::clone(&encoder) as Arc<dyn ideadig_core::TextEncoder>,
            &db,
        )
        .unwrap(),
    );

    for (id, url) in [
        ("rss_blk_primary", "https://blk-a.example/rss.xml"),
        ("rss_en_sibling", "https://en-b.example/rss.xml"),
    ] {
        db.upsert_source(&SourceRow {
            id: id.to_owned(),
            kind: "rss".to_owned(),
            platform: "rss".to_owned(),
            config_json: json!({ "title": id, "xml_url": url }).to_string(),
            cursor: None,
            etag: None,
            last_modified: None,
            last_sync_at: None,
            last_error: None,
        })
        .unwrap();
    }
    db.set_rss_source_override(
        &ideadig_core::RssSourceTarget::Ids(vec!["rss_blk_primary".to_owned()]),
        ideadig_core::RssOverrideAction::Block,
    )
    .unwrap();
    db.set_rss_source_override(
        &ideadig_core::RssSourceTarget::Ids(vec!["rss_en_sibling".to_owned()]),
        ideadig_core::RssOverrideAction::Allow,
    )
    .unwrap();

    let shared_title = "Apple Silicon 4-bit KV Cache Compression Study";
    let shared_body = "Detailed study measuring memory bandwidth and perplexity under 4-bit KV cache compression.";
    let simhash = ideadig_core::compute_simhash(shared_title, shared_body);

    // Article A: blocked primary article.
    let art_a = db
        .upsert_article(&ideadig_core::NewArticle {
            id: Some("art_a_blocked".to_owned()),
            source_id: Some("rss_blk_primary".to_owned()),
            external_id: "a_1".to_owned(),
            canonical_url: "https://blk-a.example/story".to_owned(),
            simhash: Some(simhash),
            cluster_id: Some("cl_shared".to_owned()),
            title: shared_title.to_owned(),
            platform: "rss".to_owned(),
            published_at: Some((now - chrono::Duration::hours(3)).to_rfc3339()),
            fetched_at: Some((now - chrono::Duration::hours(3)).to_rfc3339()),
            raw_text: shared_body.to_owned(),
            feed_date: Some("2026-12-30".to_owned()),
            in_pool: false,
            ..Default::default()
        })
        .unwrap();
    // Article B: enabled sibling pointing to blocked primary A.
    let art_b = db
        .upsert_article(&ideadig_core::NewArticle {
            id: Some("art_b_sibling".to_owned()),
            source_id: Some("rss_en_sibling".to_owned()),
            external_id: "b_1".to_owned(),
            canonical_url: "https://en-b.example/story".to_owned(),
            simhash: Some(simhash),
            cluster_id: Some("cl_shared".to_owned()),
            cluster_primary_id: Some("art_a_blocked".to_owned()),
            title: shared_title.to_owned(),
            platform: "rss".to_owned(),
            published_at: Some((now - chrono::Duration::hours(2)).to_rfc3339()),
            fetched_at: Some((now - chrono::Duration::hours(2)).to_rfc3339()),
            raw_text: shared_body.to_owned(),
            feed_date: Some("2026-12-30".to_owned()),
            in_pool: false,
            ..Default::default()
        })
        .unwrap();
    model
        .embed_title_body_cached(
            &db,
            &[
                ideadig_core::EmbedCacheItem::article(art_a.item_id(), shared_title, shared_body),
                ideadig_core::EmbedCacheItem::article(art_b.item_id(), shared_title, shared_body),
            ],
        )
        .unwrap();

    let app = Router::new().route(
        "/v1/chat/completions",
        post(|Json(body): Json<Value>| async move {
            let sys = body["messages"][0]["content"].as_str().unwrap_or_default();
            let content = if sys.contains("P25") || body["messages"][1]["content"].as_str().unwrap_or_default().contains("items") {
                json!({ "results": [{ "index": 0, "profile_id": "ai-research", "quality_score_10": 8.5, "importance_score_10": 8.5, "originality_score_10": 8.0, "info_gain_score_10": 8.5, "translated_title": "中文标题", "summary_one_liner": "总结", "summary_md": "摘要", "topics": ["ai"], "enrichment_blocks": [] }] }).to_string()
            } else {
                json!({ "results": [{ "index": 0, "llm_semantic_score": 0.9, "recommend_reason": "推荐" }] }).to_string()
            };
            Json(json!({ "choices": [{ "message": { "content": content } }] }))
        }),
    );
    let base_url = spawn_router(app).await;
    let llm = LlmClient::new(format!("{base_url}/v1"), "k", "m")
        .unwrap()
        .without_free_fallback();
    let catalog = Arc::new(ideadig_core::ContentProfileCatalog::load(paths.clone(), None).unwrap());
    let pipeline = ideadig_core::RecommenderPipeline::new(
        paths,
        Arc::clone(&db),
        llm,
        model,
        catalog,
        None,
        None,
    );

    // Article C: new enabled article matching A/B's simhash/embedding with a distinct URL.
    let stats = pipeline
        .run(
            ideadig_core::PipelineInput {
                feed_date: "2026-12-30".to_owned(),
                now,
                run_id: "run_s4".to_owned(),
                debug_log: false,
                candidates: vec![ideadig_core::PipelineCandidate {
                    source_id: Some("rss_en_sibling".to_owned()),
                    source_title: None,
                    raw: ideadig_connectors::RawFeedItem {
                        external_id: "c_1".to_owned(),
                        url: "https://en-c.example/story".to_owned(),
                        title: shared_title.to_owned(),
                        author: None,
                        platform: "rss".to_owned(),
                        published_at: Some(now.to_rfc3339()),
                        content: shared_body.to_owned(),
                        is_bookmark: false,
                        needs_full_text: false,
                    },
                    static_route_profile_id: None,
                    is_just_persisted_rss: false,
                }],
            },
            None,
        )
        .await
        .expect("pipeline s4");

    assert_eq!(
        stats.prefilter_kept, 1,
        "S4 enabled article C must NOT be swallowed by blocked primary A via enabled sibling B"
    );
    let row_c = db
        .query_feed(&ideadig_core::FeedFilter::default())
        .unwrap()
        .into_iter()
        .find(|r| r.canonical_url == "https://en-c.example/story")
        .expect("article C persisted");
    let art_c = db.get_article(&row_c.id).unwrap().expect("article C row");
    assert_ne!(
        art_c.cluster_primary_id.as_deref(),
        Some("art_a_blocked"),
        "article C must not attach to blocked primary A"
    );
}

#[tokio::test]
async fn p28_updates_empty_and_auto_literal_routes_via_cas_s6() {
    use tempfile::TempDir;

    let tmp = TempDir::new().expect("tempdir");
    let paths = AppPaths::new(tmp.path().join("data"));
    ensure_default_configs(&paths).expect("default configs");
    let db = Arc::new(Database::open(&paths.db_path()).expect("open db"));
    let catalog = Arc::new(ideadig_core::ContentProfileCatalog::load(paths.clone(), None).unwrap());

    for (id, raw_route) in [("rss_empty_route", ""), ("rss_auto_route", "auto")] {
        db.upsert_source(&SourceRow {
            id: id.to_owned(),
            kind: "rss".to_owned(),
            platform: "rss".to_owned(),
            config_json: json!({
                "title": id,
                "xml_url": format!("https://{id}.example/rss.xml"),
                "profile_route": raw_route
            })
            .to_string(),
            cursor: None,
            etag: None,
            last_modified: None,
            last_sync_at: None,
            last_error: None,
        })
        .unwrap();
    }
    db.set_rss_source_override(
        &ideadig_core::RssSourceTarget::Ids(vec![
            "rss_empty_route".to_owned(),
            "rss_auto_route".to_owned(),
        ]),
        ideadig_core::RssOverrideAction::Allow,
    )
    .unwrap();

    let app = Router::new().route(
        "/v1/chat/completions",
        post(|| async {
            let resp = json!({
                "results": [
                    { "index": 0, "source_id": "rss_auto_route", "profile_id": "hardware" },
                    { "index": 1, "source_id": "rss_empty_route", "profile_id": "ai-research" }
                ]
            });
            Json(json!({ "choices": [{ "message": { "content": resp.to_string() } }] }))
        }),
    );
    let base_url = spawn_router(app).await;
    let llm = LlmClient::new(format!("{base_url}/v1"), "k", "m")
        .unwrap()
        .without_free_fallback();
    let svc = ColdStartService::new(paths, Arc::clone(&db), llm, None, None)
        .with_content_profile_catalog(catalog);

    let summary = svc.classify_rss_sources(None).await.expect("classify s6");
    assert_eq!(summary.classified, 2, "P28 CAS must match literal \"\" and \"auto\"");

    let by_id: std::collections::HashMap<String, Value> = db
        .list_sources(Some("rss"))
        .unwrap()
        .into_iter()
        .map(|s| (s.id, serde_json::from_str(&s.config_json).unwrap()))
        .collect();
    assert_eq!(by_id["rss_auto_route"]["profile_route"], "hardware");
    assert_eq!(by_id["rss_empty_route"]["profile_route"], "ai-research");
}

#[tokio::test]
async fn daily_sync_limits_rss_per_host_concurrency_to_three() {
    use tempfile::TempDir;

    let tmp = TempDir::new().expect("tempdir");
    let paths = AppPaths::new(tmp.path().join("data"));
    ensure_default_configs(&paths).expect("default configs");
    let db = Arc::new(Database::open(&paths.db_path()).expect("open db"));

    save_interests(
        &paths,
        &InterestsConfig {
            custom_keywords: Vec::new(),
            directions: vec![Direction {
                id: "dir_rss".to_owned(),
                name: "Systems".to_owned(),
                description: "Systems engineering".to_owned(),
                weight: 1.0,
                nodes: vec![InterestNode {
                    id: "n_rss".to_owned(),
                    name: "Systems".to_owned(),
                    description: "Systems".to_owned(),
                    weight: 1.0,
                    source: "seed".to_owned(),
                }],
            }],
            pending_candidates: Vec::new(),
        },
    )
    .expect("save interests");

    let in_flight = Arc::new(AtomicUsize::new(0));
    let max_in_flight = Arc::new(AtomicUsize::new(0));
    let total_calls = Arc::new(AtomicUsize::new(0));

    let cur_c = Arc::clone(&in_flight);
    let max_c = Arc::clone(&max_in_flight);
    let tot_c = Arc::clone(&total_calls);

    let app = Router::new().route(
        "/feed/{id}",
        get(move || {
            let cur = Arc::clone(&cur_c);
            let max = Arc::clone(&max_c);
            let tot = Arc::clone(&tot_c);
            async move {
                tot.fetch_add(1, Ordering::SeqCst);
                let active = cur.fetch_add(1, Ordering::SeqCst) + 1;
                max.fetch_max(active, Ordering::SeqCst);
                tokio::time::sleep(std::time::Duration::from_millis(60)).await;
                cur.fetch_sub(1, Ordering::SeqCst);
                (
                    [(header::CONTENT_TYPE, "application/rss+xml")],
                    "<rss version=\"2.0\"><channel><title>Mock</title></channel></rss>",
                )
            }
        }),
    );
    let base_url = spawn_router(app).await;

    let mut ids = Vec::new();
    for i in 0..9 {
        let id = format!("rss_host_{i}");
        db.upsert_source(&SourceRow {
            id: id.clone(),
            kind: "rss".to_owned(),
            platform: "rss".to_owned(),
            config_json: json!({
                "title": format!("Feed {i}"),
                "xml_url": format!("{base_url}/feed/{i}")
            })
            .to_string(),
            cursor: None,
            etag: None,
            last_modified: None,
            last_sync_at: None,
            last_error: None,
        })
        .expect("upsert rss source");
        ids.push(id);
    }
    db.set_rss_source_override(
        &ideadig_core::RssSourceTarget::Ids(ids),
        ideadig_core::RssOverrideAction::Allow,
    )
    .expect("enable rss sources");

    let llm = LlmClient::new(base_url, "test-token", "mock-model").expect("llm");
    let sync = DailySyncService::new(
        paths,
        Arc::clone(&db),
        llm,
        RssConnector::new().expect("rss"),
        None,
        None,
        None,
    );

    sync.run_daily_sync_with_options(
        SyncTrigger::Manual,
        SyncOptions {
            force: true,
            platforms: Some(vec!["rss".to_owned()]),
        },
        None,
    )
    .await
    .expect("run rss sync");

    assert_eq!(total_calls.load(Ordering::SeqCst), 9, "all 9 feeds must be fetched");
    let peak = max_in_flight.load(Ordering::SeqCst);
    assert!(
        peak <= 3,
        "per-host RSS concurrency must not exceed 3, observed peak={peak}"
    );
    assert_eq!(peak, 3, "same host should still run up to 3 concurrent requests");
}
