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
    FeedbackService, InterestNode, InterestsConfig, JevClient, JevMode, LlmClient, NewFeedItem,
    ProfileConfig, RankInput, RankedFeedItem, SECTION_AI_INFERENCE, SECTION_EVOLUTION,
    SECTION_EXT_VIEW, SECTION_FACT, SECTION_MY_STANCE, Settings, SourceRow, StanceItem,
    StudioExportFormat, SyncOptions, SyncTrigger, WikiEvolveJob, WikiSourcePayload, WikiStore,
    WikiTriggerKind, WikiUpdater, compute_rank_score, ensure_default_configs, load_interests,
    mmr_rerank, save_interests, save_settings,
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
    let today_input = RankInput {
        jev_relevant: 0.8,
        node_weight: 0.9,
        age_hours: 0.0,
        platform: "rss".to_owned(),
        is_long_form: false,
        jev_info_gain: 0.8,
        wiki_max_similarity: 0.2,
        history_score: 0.5,
    };

    let expected_r = 0.8 * 0.9;
    let expected_g = 0.7 * 0.8 + 0.3 * (1.0 - 0.2);
    let expected_f = 0.5;
    let expected_today = (0.35 * expected_r + 0.25 * expected_g + 0.20 * expected_f) / 0.80;

    let actual_today = compute_rank_score(&today_input);
    assert!(
        (actual_today - expected_today).abs() < 1e-9,
        "expected {expected_today}, got {actual_today}"
    );

    // 7 days old -> demoted by 50% (0.50x of today's score).
    let seven_days = compute_rank_score(&RankInput {
        age_hours: 7.0 * 24.0,
        ..today_input.clone()
    });
    assert!(
        (seven_days - expected_today * 0.50).abs() < 1e-9,
        "7-day-old score ({seven_days}) must be 50% of today ({expected_today})"
    );

    // 1 month (30 days) old -> demoted to 20% (0.20x of today's score).
    let one_month = compute_rank_score(&RankInput {
        age_hours: 30.0 * 24.0,
        ..today_input
    });
    assert!(
        (one_month - expected_today * 0.20).abs() < 1e-9,
        "30-day-old score ({one_month}) must be 20% of today ({expected_today})"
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
                    // Deliberately attempt a `[MY_STANCE]` violation on external_bookmark to prove hard-block!
                    let stance = if is_bm {
                        "- 我非常认同这个外部收藏的结论（违规测试）"
                    } else {
                        "- 支持本地优先架构，减少云端同步冲突。"
                    };
                    let plan = json!({
                        "commit_summary": "wiki(feedback): test update",
                        "methodologies_used": ["第一性原理 First Principles"],
                        "operations": [{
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
                        }],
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
            jev_matched_node: Some("node_agent".to_owned()),
            jev_info_gain: Some(gain),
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

    // 1. agree: +0.08 -> 0.58, entity +1.0, writes Wiki
    let res_agree = feedback
        .apply_feedback(&id_agree, FeedbackAction::Agree { note: None })
        .await
        .expect("agree");
    assert!((res_agree.updated_node_weight.unwrap() - 0.58).abs() < 1e-9);
    assert!(res_agree.wiki_report.is_some());
    assert_eq!(db.get_feed_item(&id_agree).unwrap().unwrap().read_state, "agreed");

    // 2. disagree: +0.03 -> 0.61, NO source penalty, writes Wiki
    let weights_before_disagree = db.get_entity_weight_map().unwrap();
    let src_delta_before = weights_before_disagree["source:src_hn"].weight_delta;
    let res_disagree = feedback
        .apply_feedback(&id_disagree, FeedbackAction::Disagree { note: Some("反例存在".to_owned()) })
        .await
        .expect("disagree");
    assert!((res_disagree.updated_node_weight.unwrap() - 0.61).abs() < 1e-9);
    assert!(res_disagree.wiki_report.is_some());
    let src_delta_after_disagree = db.get_entity_weight_map().unwrap()["source:src_hn"].weight_delta;
    assert!((src_delta_after_disagree - src_delta_before).abs() < 1e-9);

    // 3. useless: -0.04 -> 0.57, entity -1.5, MUST NEVER invoke WikiUpdater!
    let calls_before_useless = wiki_calls.load(Ordering::SeqCst);
    let res_useless = feedback
        .apply_feedback(&id_useless, FeedbackAction::Useless)
        .await
        .expect("useless");
    assert!((res_useless.updated_node_weight.unwrap() - 0.57).abs() < 1e-9);
    assert!(res_useless.wiki_report.is_none());
    assert_eq!(
        wiki_calls.load(Ordering::SeqCst),
        calls_before_useless,
        "useless must NEVER call WikiUpdater"
    );
    let src_delta_after_useless = db.get_entity_weight_map().unwrap()["source:src_hn"].weight_delta;
    assert!((src_delta_after_useless - (src_delta_before - 1.5)).abs() < 1e-9);

    // 4. low-gain read (< 0.75): marks read, does NOT write Wiki
    let calls_before_read = wiki_calls.load(Ordering::SeqCst);
    let res_read = feedback
        .apply_feedback(&id_read_low, FeedbackAction::Read { dwell_secs: Some(30) })
        .await
        .expect("read");
    assert!(res_read.wiki_report.is_none());
    assert_eq!(wiki_calls.load(Ordering::SeqCst), calls_before_read);
    assert_eq!(db.get_feed_item(&id_read_low).unwrap().unwrap().read_state, "read");

    // 5. external_bookmark: weight +0.06 -> 0.63, entity +0.5, AND hard-blocks `[MY_STANCE]` edit!
    let bm_err = feedback
        .apply_feedback(&id_bm, FeedbackAction::ExternalBookmark)
        .await
        .expect_err("external_bookmark attempting to alter [MY_STANCE] must be hard-rejected");
    assert!(
        bm_err.to_string().contains("MY_STANCE") || bm_err.to_string().contains("个人立场"),
        "unexpected error: {bm_err}"
    );
    let reloaded = load_interests(&paths).expect("reload interests");
    assert!((reloaded.find_node("node_agent").unwrap().weight - 0.63).abs() < 1e-9);
    let src_delta_after_bm = db.get_entity_weight_map().unwrap()["source:src_hn"].weight_delta;
    assert!((src_delta_after_bm - (src_delta_after_useless + 0.5)).abs() < 1e-9);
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

                    // P06 Daily item summarize & novel interest candidate
                    if sys.contains("精读分析器") {
                        let p06_json = json!({
                            "summary_one_liner": "Rust 零拷贝内嵌索引结合 SIMD 显著降低桌面端检索延迟。",
                            "summary_md": "本文展示了 Tantivy 零拷贝索引与中文分词在桌面端的一手性能数据。",
                            "recommend_reason": "命中「本地优先 Agent」，包含一手零拷贝索引基准数据。",
                            "entities": ["Tantivy", "SIMD"],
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
    let jev = JevClient::new(
        JevMode::OpenRouterDecisions {
            base_url: base_url.clone(),
            model: "cloudflare/clef-flash".to_owned(),
        },
        Some("test-token".to_owned()),
    )
    .expect("jev");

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
        enabled: true,
        last_sync_at: None,
        last_error: None,
    })
    .expect("insert rss source");

    let feedback = FeedbackService::new(paths.clone(), Arc::clone(&db), Some(updater));
    let daily_sync = DailySyncService::new(
        paths.clone(),
        Arc::clone(&db),
        llm.clone(),
        jev,
        RssConnector::new().expect("rss"),
        None,
        Some(Arc::clone(&store)),
        Some(feedback),
    );

    let (tx, mut rx) = tokio::sync::mpsc::channel(32);
    let sync_stats = daily_sync
        .run_daily_sync(SyncTrigger::Manual, Some(tx))
        .await
        .expect("daily sync");

    assert_eq!(sync_stats.rss_fetched, 1);
    assert_eq!(sync_stats.jev_passed, 1);
    assert!(!sync_stats.jev_degraded);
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
                        "slug": "dup-stance-bypass",
                        "frontmatter": sample_frontmatter(
                            "dup-stance-bypass",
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
        })
        .await
        .expect_err("duplicate [MY_STANCE] heading must be rejected");
    assert!(
        err.to_string().contains("duplicate"),
        "expected duplicate heading error, got: {err}"
    );
    assert!(
        store.read("dup-stance-bypass").is_err(),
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
                        "slug": "lower-stance-bypass",
                        "frontmatter": sample_frontmatter(
                            "lower-stance-bypass",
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
        })
        .await
        .expect_err("lowercase ## [my_stance] heading on ExternalBookmark must be rejected");
    assert!(
        err.to_string().contains("MY_STANCE") || err.to_string().contains("duplicate"),
        "expected stance rejection error, got: {err}"
    );
    assert!(
        store.read("lower-stance-bypass").is_err(),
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
                            "slug": "existing-page",
                            "frontmatter": sample_frontmatter(
                                "existing-page",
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
                                "slug": "existing-page",
                                "frontmatter": sample_frontmatter(
                                    "existing-page",
                                    "concept",
                                    "Existing Page Updated",
                                    0.9,
                                    json!([])
                                ),
                                "body_md": upd_b
                            },
                            {
                                "action": "create",
                                "slug": "transient-new-page",
                                "frontmatter": sample_frontmatter(
                                    "transient-new-page",
                                    "concept",
                                    "Transient New Page",
                                    0.7,
                                    json!([])
                                ),
                                "body_md": upd_b
                            },
                            {
                                "action": "create",
                                "slug": "ro-dir/child-page",
                                "frontmatter": sample_frontmatter(
                                    "ro-dir/child-page",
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
        })
        .await
        .expect("initial seed succeeds");

    let original_bytes = fs::read(store.wiki_root().join("existing-page.md")).expect("read orig");

    // Make `<wiki_root>/ro-dir` readable/traversable (so snapshot sees ENOENT) but non-writable
    // so op 1 & op 2 write to disk, op 3 fails write_file_atomic, and rollback restores op 1 & deletes op 2.
    let ro_dir = store.wiki_root().join("ro-dir");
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
        })
        .await
        .expect_err("multi-page write must fail when one target cannot be written");
    assert!(!err.to_string().is_empty());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o755));
    }

    let restored_bytes = fs::read(store.wiki_root().join("existing-page.md")).expect("read after");
    assert_eq!(
        restored_bytes, original_bytes,
        "existing page must be restored to exact original bytes on rollback"
    );
    assert!(
        !store.wiki_root().join("transient-new-page.md").exists(),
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

    let jev_calls = Arc::new(AtomicUsize::new(0));
    let llm_calls = Arc::new(AtomicUsize::new(0));
    let jev_c = Arc::clone(&jev_calls);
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
            "/decisions",
            post(move || {
                let c = Arc::clone(&jev_c);
                async move {
                    c.fetch_add(1, Ordering::SeqCst);
                    Json(json!({
                        "answers": {
                            "is_relevant": { "noul": 0.90 },
                            "matched_node": { "choice": "node_local_ai" },
                            "info_gain": { "score": 3.4 },
                            "novel_topic_signal": { "noul": 0.20 }
                        }
                    }))
                }
            }),
        )
        .route(
            "/chat/completions",
            post(move |_body: Json<Value>| {
                let c = Arc::clone(&llm_c);
                async move {
                    c.fetch_add(1, Ordering::SeqCst);
                    let content = json!({
                        "summary_one_liner": "Short summary",
                        "summary_md": "Short markdown summary",
                        "recommend_reason": "Relevant",
                        "methodology_notes": [],
                        "novel_interest_candidate": null
                    })
                    .to_string();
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
        enabled: true,
        last_sync_at: None,
        last_error: None,
    })
    .expect("upsert rss source");

    let llm = LlmClient::new(base_url.clone(), "test-token", "mock-model").expect("llm");
    let jev = JevClient::new(
        JevMode::OpenRouterDecisions {
            base_url: base_url.clone(),
            model: "cloudflare/clef-flash".to_owned(),
        },
        Some("test-token".to_owned()),
    )
    .expect("jev");
    let sync = DailySyncService::new(
        paths,
        Arc::clone(&db),
        llm,
        jev,
        RssConnector::new().expect("rss"),
        None,
        None,
        None,
    );

    // Run 1: fetches, runs JEV + P06 once, persists item + ETag.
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
    assert_eq!(s1.jev_passed, 1);
    assert_eq!(s1.summarized, 1);
    assert_eq!(jev_calls.load(Ordering::SeqCst), 1);
    assert_eq!(llm_calls.load(Ordering::SeqCst), 1);

    // Run 2 with force=true: bypasses ETag 304 so RSS refetches item, but DB duplicate short-circuit
    // MUST skip JEV and P06 completely!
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
    assert_eq!(s2.jev_passed, 0, "duplicate non-bookmark must not pass again");
    assert_eq!(s2.summarized, 0, "duplicate must not re-run P06");
    assert_eq!(
        jev_calls.load(Ordering::SeqCst),
        1,
        "duplicate must short-circuit BEFORE JEV"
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
        enabled: true,
        last_sync_at: None,
        last_error: None,
    })
    .expect("upsert rss source");

    let llm = LlmClient::new(base_url.clone(), "test-token", "mock-model").expect("llm");
    let jev = JevClient::new(
        JevMode::OpenRouterDecisions {
            base_url: base_url.clone(),
            model: "cloudflare/clef-flash".to_owned(),
        },
        Some("test-token".to_owned()),
    )
    .expect("jev");
    let sync = DailySyncService::new(
        paths,
        Arc::clone(&db),
        llm,
        jev,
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
            post(move |Json(_body): Json<Value>| {
                let llm_calls = Arc::clone(&llm_calls_c);
                async move {
                    llm_calls.fetch_add(1, Ordering::SeqCst);
                    let content = json!({
                        "summary_one_liner": "核心摘要",
                        "summary_md": "## 要点\n- 本地 CPU 排序放行",
                        "recommend_reason": "命中核心关注点",
                        "methodology_notes": [],
                        "novel_interest_candidate": null
                    })
                    .to_string();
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
        enabled: true,
        last_sync_at: None,
        last_error: None,
    })
    .expect("upsert rss source");

    let llm = LlmClient::new(base_url.clone(), "test-token", "mock-model")
        .expect("llm")
        .with_initial_concurrency(4);
    let jev = JevClient::local_cpu().expect("local_cpu client");
    let sync = DailySyncService::new(
        paths,
        Arc::clone(&db),
        llm,
        jev,
        RssConnector::new().expect("rss"),
        None,
        None,
        None,
    );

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
    assert!(!stats.jev_degraded, "LocalCpu must not mark jev_degraded");
    assert_eq!(
        stats.jev_passed, 2,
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
        enabled: true,
        last_sync_at: None,
        last_error: None,
    })
    .expect("upsert dead rss");

    let llm = LlmClient::new("http://127.0.0.1:1/v1", "tok", "mock").expect("llm");
    let jev = JevClient::new(
        JevMode::LocalCpu {
            model_name: ideadig_core::BUNDLED_MODEL_NAME.to_owned(),
        },
        None,
    )
    .expect("jev");

    let daily_sync = DailySyncService::new(
        paths.clone(),
        Arc::clone(&db),
        llm,
        jev,
        RssConnector::new().expect("rss"),
        None,
        None,
        None,
    );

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
