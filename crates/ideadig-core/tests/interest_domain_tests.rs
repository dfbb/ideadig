use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::routing::post;
use axum::{Json, Router};
use ideadig_core::cold_start::{
    ColdStartOptions, ColdStartService, DiffLineKind, DirectionSkeleton, InterestDomain,
    InterestNodeSkeleton, InterestsSkeleton,
};
use ideadig_core::config::{
    CriterionItem, Direction, FeedbackSignalWeights, InterestNode, InterestsConfig,
    NO_INTERESTS_ERROR, PendingInterestCandidate, ProfileConfig, StanceItem, WorldviewItem,
    load_interests, load_profile, save_interests, save_profile,
};
use ideadig_core::content_profile::ContentProfileCatalog;
use ideadig_core::db::{
    ArticleRerankUpdate, Database, FeedbackSignal, NewArticle, NewCorpusDoc,
};
use ideadig_core::error::CoreError;
use ideadig_core::llm::LlmClient;
use ideadig_core::local_ranker::{INTEREST_EMBED_DIM, LocalInterestModel, TextEncoder};
use ideadig_core::paths::AppPaths;
use serde_json::{Value, json};
use tempfile::{TempDir, tempdir};

struct TestEncoder {
    calls: AtomicUsize,
}

impl TestEncoder {
    fn new() -> Self {
        Self {
            calls: AtomicUsize::new(0),
        }
    }
}

fn token_unit_vec(text: &str) -> Vec<f32> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return vec![0.0; INTEREST_EMBED_DIM];
    }
    let mut vec = vec![0.0_f32; INTEREST_EMBED_DIM];
    for token in trimmed.to_ascii_lowercase().split_whitespace() {
        let mut h = 2166136261_u32;
        for b in token.bytes() {
            h ^= u32::from(b);
            h = h.wrapping_mul(16777619);
        }
        let idx = (h as usize) % INTEREST_EMBED_DIM;
        let sign = if (h >> 8) & 1 == 0 { 1.0 } else { -1.0 };
        vec[idx] += sign;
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
    }
    vec
}

impl TextEncoder for TestEncoder {
    fn model_id(&self) -> &str {
        "test-interest-domain-256"
    }

    fn dim(&self) -> usize {
        INTEREST_EMBED_DIM
    }

    fn encode_batch(&self, texts: &[String]) -> Vec<Vec<f32>> {
        self.calls.fetch_add(texts.len(), Ordering::SeqCst);
        texts.iter().map(|t| token_unit_vec(t)).collect()
    }
}

const STANCE_SENTINEL: &str = "SECRET_USER_STANCE_NEVER_IN_RECOMMENDER";

fn seed_profile_yaml(paths: &AppPaths) -> ProfileConfig {
    let profile = ProfileConfig {
        worldview: vec![WorldviewItem {
            id: "wv_1".to_owned(),
            statement: format!("worldview {STANCE_SENTINEL}"),
            source_doc_ids: vec!["doc_1".to_owned()],
        }],
        stances: vec![StanceItem {
            id: "st_1".to_owned(),
            position: format!("stance {STANCE_SENTINEL}"),
            confidence: 0.95,
            source_doc_ids: vec!["doc_1".to_owned()],
        }],
        criteria: vec![CriterionItem {
            id: "cr_1".to_owned(),
            name: "exclusive_profile_criterion".to_owned(),
            description: format!("criterion {STANCE_SENTINEL}"),
            source_doc_ids: vec!["doc_1".to_owned()],
        }],
        ..Default::default()
    };
    save_profile(paths, &profile).expect("save profile.yaml");
    profile
}

struct Harness {
    _tmp: TempDir,
    paths: AppPaths,
    db: Arc<Database>,
    model: Arc<LocalInterestModel>,
    catalog: Arc<ContentProfileCatalog>,
}

fn setup_harness() -> Harness {
    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::new(tmp.path());
    paths.ensure_dirs().expect("ensure dirs");
    let db = Arc::new(Database::open_in_memory().expect("open in-memory db"));
    let encoder = Arc::new(TestEncoder::new());
    let model = Arc::new(LocalInterestModel::with_encoder(encoder, &db).expect("init model"));
    let catalog = Arc::new(ContentProfileCatalog::load(paths.clone(), None).expect("load catalog"));
    Harness {
        _tmp: tmp,
        paths,
        db,
        model,
        catalog,
    }
}

fn make_domain(h: &Harness, base_url: &str) -> InterestDomain {
    let llm = LlmClient::new(base_url, "test-key", "test-model").expect("llm client");
    InterestDomain::new(
        h.paths.clone(),
        Arc::clone(&h.db),
        llm,
        Arc::clone(&h.model),
        Arc::clone(&h.catalog),
    )
}

fn insert_article(
    db: &Database,
    id: &str,
    source_id: &str,
    platform: &str,
    title: &str,
    raw_text: &str,
    is_bookmark: bool,
    in_pool: bool,
    now: &str,
) {
    db.upsert_article(&NewArticle {
        id: Some(id.to_owned()),
        source_id: Some(source_id.to_owned()),
        external_id: id.to_owned(),
        canonical_url: format!("https://example.com/{id}"),
        title: title.to_owned(),
        platform: platform.to_owned(),
        published_at: Some(now.to_owned()),
        fetched_at: Some(now.to_owned()),
        raw_text: raw_text.to_owned(),
        full_text_fetched: true,
        feed_date: Some("2026-12-25".to_owned()),
        is_bookmark,
        in_pool,
        ..Default::default()
    })
    .expect("upsert article");
}

#[test]
fn skeleton_edits_and_candidate_promotion_preserve_opaque_weights_and_ignore_profile_yaml() {
    let h = setup_harness();
    let profile_before = seed_profile_yaml(&h.paths);

    // Seed legacy interests.yaml carrying distinct opaque weights and two pending candidates.
    save_interests(
        &h.paths,
        &InterestsConfig {
            custom_keywords: vec![InterestNode {
                id: "kw_1".to_owned(),
                name: "Rust Systems".to_owned(),
                description: "Memory safe systems".to_owned(),
                weight: 0.33,
                source: "user".to_owned(),
            }],
            directions: vec![Direction {
                id: "dir_ai".to_owned(),
                name: "AI Infra".to_owned(),
                description: "Inference and runtimes".to_owned(),
                weight: 0.17,
                nodes: vec![InterestNode {
                    id: "node_runtime".to_owned(),
                    name: "Local Runtime".to_owned(),
                    description: "On-device execution".to_owned(),
                    weight: 0.89,
                    source: "seed".to_owned(),
                }],
            }],
            pending_candidates: vec![
                PendingInterestCandidate {
                    id: "cand_accept".to_owned(),
                    suggested_direction_id: Some("dir_ai".to_owned()),
                    name: "Speculative Decoding".to_owned(),
                    description: "Fast token generation".to_owned(),
                    reason: "repeated topic".to_owned(),
                    source_item_id: None,
                    created_at: "2026-12-25T00:00:00Z".to_owned(),
                },
                PendingInterestCandidate {
                    id: "cand_reject".to_owned(),
                    suggested_direction_id: None,
                    name: "Celebrity Gossip".to_owned(),
                    description: "noise".to_owned(),
                    reason: "outlier".to_owned(),
                    source_item_id: None,
                    created_at: "2026-12-25T00:00:00Z".to_owned(),
                },
            ],
        },
    )
    .expect("save interests");

    let domain = make_domain(&h, "http://127.0.0.1:9");

    // Full skeleton replacement preserves opaque weights, pending candidates, and missing descriptions.
    let replaced = domain
        .replace_skeleton(InterestsSkeleton {
            custom_keywords: vec![InterestNodeSkeleton {
                id: "kw_1".to_owned(),
                name: "Rust Systems".to_owned(),
                description: String::new(),
                source: "user".to_owned(),
            }],
            directions: vec![DirectionSkeleton {
                id: "dir_ai".to_owned(),
                name: "AI Infrastructure".to_owned(),
                description: "Updated desc".to_owned(),
                nodes: vec![InterestNodeSkeleton {
                    id: "node_runtime".to_owned(),
                    name: "Local LLM Runtime".to_owned(),
                    description: String::new(),
                    source: "seed".to_owned(),
                }],
            }],
            pending_candidates: Vec::new(),
        })
        .expect("replace skeleton");
    assert_eq!(replaced.directions[0].name, "AI Infrastructure");
    assert_eq!(replaced.directions[0].nodes[0].name, "Local LLM Runtime");
    assert_eq!(replaced.directions[0].nodes[0].source, "user");
    assert_eq!(
        replaced.directions[0].nodes[0].description,
        "On-device execution"
    );
    assert_eq!(replaced.pending_candidates.len(), 2);

    let on_disk = load_interests(&h.paths).expect("load interests");
    assert!((on_disk.custom_keywords[0].weight - 0.33).abs() < 1e-9);
    assert!((on_disk.directions[0].weight - 0.17).abs() < 1e-9);
    assert!((on_disk.directions[0].nodes[0].weight - 0.89).abs() < 1e-9);

    // Direction & node CRUD.
    let after_dir = domain
        .add_direction("Compilers", "IR and optimization")
        .expect("add direction");
    let compilers_id = after_dir
        .directions
        .iter()
        .find(|d| d.name == "Compilers")
        .expect("compilers dir")
        .id
        .clone();
    let after_node = domain
        .add_node(Some(&compilers_id), "LLVM Passes", "Optimization passes", "user")
        .expect("add node");
    let llvm_node_id = after_node
        .directions
        .iter()
        .find(|d| d.id == compilers_id)
        .expect("compilers dir")
        .nodes[0]
        .id
        .clone();
    domain
        .update_direction(&compilers_id, "Compilers & IR", "Updated IR desc")
        .expect("update direction");
    domain
        .update_node(&llvm_node_id, "MLIR & LLVM", "Updated pass desc")
        .expect("update node");
    let after_edit = domain.skeleton().expect("skeleton");
    let edited_dir = after_edit
        .directions
        .iter()
        .find(|d| d.id == compilers_id)
        .expect("edited dir");
    assert_eq!(edited_dir.name, "Compilers & IR");
    assert_eq!(edited_dir.nodes[0].name, "MLIR & LLVM");

    // Accept one candidate into dir_ai, reject the other.
    domain
        .accept_candidate("cand_accept", true, None)
        .expect("accept candidate");
    let after_cands = domain
        .accept_candidate("cand_reject", false, None)
        .expect("reject candidate");
    assert!(after_cands.pending_candidates.is_empty());
    let ai_dir = after_cands
        .directions
        .iter()
        .find(|d| d.id == "dir_ai")
        .expect("ai dir");
    assert!(
        ai_dir
            .nodes
            .iter()
            .any(|n| n.name == "Speculative Decoding" && n.source == "discovered")
    );
    assert!(
        !after_cands
            .directions
            .iter()
            .flat_map(|d| d.nodes.iter())
            .any(|n| n.name == "Celebrity Gossip")
    );

    // Delete node and direction.
    domain.delete_node(&llvm_node_id).expect("delete node");
    let final_skel = domain
        .delete_direction(&compilers_id)
        .expect("delete direction");
    assert!(!final_skel.directions.iter().any(|d| d.id == compilers_id));

    // Opaque weights of surviving legacy entries remain untouched.
    let final_disk = load_interests(&h.paths).expect("load final interests");
    assert!((final_disk.custom_keywords[0].weight - 0.33).abs() < 1e-9);
    assert!((final_disk.directions[0].weight - 0.17).abs() < 1e-9);
    assert!((final_disk.directions[0].nodes[0].weight - 0.89).abs() < 1e-9);

    // profile.yaml must remain untouched.
    let profile_after = load_profile(&h.paths).expect("load profile");
    assert_eq!(profile_after, profile_before);
}

#[test]
fn rank_nodes_for_search_follows_local_model_not_node_weight_or_profile_yaml() {
    let h = setup_harness();
    // Put crypto terms inside profile.yaml stances/criteria to verify zero leakage.
    save_profile(
        &h.paths,
        &ProfileConfig {
            worldview: vec![WorldviewItem {
                id: "wv_1".to_owned(),
                statement: "crypto nft speculative yield".to_owned(),
                source_doc_ids: vec!["doc_1".to_owned()],
            }],
            stances: vec![StanceItem {
                id: "st_1".to_owned(),
                position: "crypto nft tokenomics".to_owned(),
                confidence: 0.99,
                source_doc_ids: vec!["doc_1".to_owned()],
            }],
            criteria: vec![CriterionItem {
                id: "cr_1".to_owned(),
                name: "crypto hype".to_owned(),
                description: "crypto nft hype".to_owned(),
                source_doc_ids: vec!["doc_1".to_owned()],
            }],
            ..Default::default()
        },
    )
    .expect("save profile");

    let interests = InterestsConfig {
        custom_keywords: Vec::new(),
        directions: vec![Direction {
            id: "dir_mix".to_owned(),
            name: "Mixed".to_owned(),
            description: String::new(),
            weight: 0.5,
            nodes: vec![
                InterestNode {
                    id: "node_crypto".to_owned(),
                    name: "crypto nft tokenomics".to_owned(),
                    description: "crypto hype cycles".to_owned(),
                    weight: 0.99,
                    source: "seed".to_owned(),
                },
                InterestNode {
                    id: "node_rust".to_owned(),
                    name: "rust compiler llvm".to_owned(),
                    description: "systems compiler optimization".to_owned(),
                    weight: 0.05,
                    source: "seed".to_owned(),
                },
            ],
        }],
        pending_candidates: Vec::new(),
    };
    save_interests(&h.paths, &interests).expect("save interests");

    let now = chrono::Utc::now().to_rfc3339();
    insert_article(
        &h.db,
        "art_pos",
        "src_a",
        "rss",
        "rust compiler llvm optimization",
        "rust compiler llvm pass systems",
        false,
        true,
        &now,
    );
    insert_article(
        &h.db,
        "art_neg",
        "src_b",
        "rss",
        "crypto nft tokenomics hype",
        "crypto nft hype cycles tokenomics",
        false,
        true,
        &now,
    );
    h.db.apply_feedback_event(
        "art_pos",
        FeedbackSignal::Vote {
            vote: "like".to_owned(),
        },
        None,
        None,
        &now,
    )
    .expect("like pos");
    h.db.apply_feedback_event(
        "art_neg",
        FeedbackSignal::Vote {
            vote: "dislike".to_owned(),
        },
        None,
        None,
        &now,
    )
    .expect("dislike neg");

    h.model
        .full_retrain(
            &h.db,
            &interests,
            &FeedbackSignalWeights::default(),
            chrono::Utc::now(),
        )
        .expect("retrain");

    let domain = make_domain(&h, "http://127.0.0.1:9");
    let ranked = domain.rank_nodes_for_search(2).expect("rank nodes");
    assert_eq!(ranked.len(), 2);
    assert_eq!(ranked[0].node_id, "node_rust");
    assert_eq!(ranked[1].node_id, "node_crypto");
    assert!(ranked[0].score.local_interest > ranked[1].score.local_interest);
    assert_eq!(domain.rank_nodes_for_search(1).expect("top 1").len(), 1);
    assert!(domain.rank_nodes_for_search(0).expect("top 0").is_empty());
}

async fn spawn_p27_stub(
    captured_requests: Arc<Mutex<Vec<String>>>,
    response_body_fn: impl Fn(usize, &Value) -> Value + Send + Sync + 'static,
) -> (String, tokio::task::JoinHandle<()>) {
    let counter = Arc::new(AtomicUsize::new(0));
    let responder = Arc::new(response_body_fn);
    let app = Router::new().route(
        "/v1/chat/completions",
        post({
            let captured = Arc::clone(&captured_requests);
            let counter = Arc::clone(&counter);
            let responder = Arc::clone(&responder);
            move |Json(payload): Json<Value>| {
                let captured = Arc::clone(&captured);
                let counter = Arc::clone(&counter);
                let responder = Arc::clone(&responder);
                async move {
                    let seq = counter.fetch_add(1, Ordering::SeqCst);
                    captured
                        .lock()
                        .unwrap()
                        .push(serde_json::to_string(&payload).unwrap());
                    let body = responder(seq, &payload);
                    Json(json!({
                        "choices": [{
                            "finish_reason": "stop",
                            "message": { "content": body.to_string() }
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
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}/v1"), handle)
}

#[tokio::test]
async fn sync_bootstrap_rejects_empty_interests_and_bootstraps_upgrade_users() {
    let h = setup_harness();
    seed_profile_yaml(&h.paths);

    // Disable one built-in profile so we verify only enabled profiles enter P27.
    let mut cfg = h.catalog.config();
    let mut disabled_policy = cfg.policy_for("flightsim-news");
    disabled_policy.enabled = false;
    cfg.profiles
        .insert("flightsim-news".to_owned(), disabled_policy);
    h.catalog.save_config(cfg).expect("save catalog config");
    let enabled_ids: Vec<String> = h
        .catalog
        .snapshot()
        .profiles
        .into_iter()
        .map(|p| p.definition.id)
        .filter(|id| h.catalog.policy_for(id).enabled)
        .collect();
    assert!(!enabled_ids.contains(&"flightsim-news".to_owned()));
    assert!(!enabled_ids.is_empty());

    let captured = Arc::new(Mutex::new(Vec::new()));
    let enabled_for_stub = enabled_ids.clone();
    let (base_url, server) = spawn_p27_stub(Arc::clone(&captured), move |_seq, _payload| {
        let rules: Vec<Value> = enabled_for_stub
            .iter()
            .map(|id| {
                json!({
                    "profile_id": id,
                    "custom_rules": format!("优先 {id} 深度工程实践")
                })
            })
            .collect();
        json!({
            "interest_profile": {
                "long_term_interests": "Rust 本地 AI 系统",
                "short_term_interests": "推理量化与 KV 压缩",
                "positive_preferences": "可复现实验与架构分析",
                "negative_preferences": "营销通稿与空洞预测",
                "quality_depth_innovation": "偏好有基准数据的一手工程内容",
                "emerging_interests": "形式化验证"
            },
            "profile_rules": rules
        })
    })
    .await;

    let domain = make_domain(&h, &base_url);

    // Case A: No interest directions -> reject with NO_INTERESTS_ERROR and zero LLM calls.
    let err = domain
        .ensure_bootstrapped_for_sync()
        .await
        .expect_err("empty interests must fail");
    match err {
        CoreError::InvalidInput(msg) => assert_eq!(msg, NO_INTERESTS_ERROR),
        other => panic!("expected InvalidInput(NO_INTERESTS_ERROR), got {other:?}"),
    }
    assert!(captured.lock().unwrap().is_empty());
    assert!(h.db.load_local_model_state().expect("load").is_none());
    assert!(
        h.db.get_active_interest_persona()
            .expect("persona")
            .is_none()
    );

    // Case B: Upgrade user (interests.yaml present, model & persona tables empty).
    save_interests(
        &h.paths,
        &InterestsConfig {
            custom_keywords: Vec::new(),
            directions: vec![Direction {
                id: "dir_sys".to_owned(),
                name: "Systems".to_owned(),
                description: "Low-level systems".to_owned(),
                weight: 0.42,
                nodes: vec![InterestNode {
                    id: "node_kv".to_owned(),
                    name: "kv cache quantization".to_owned(),
                    description: "memory efficient llm inference".to_owned(),
                    weight: 0.42,
                    source: "seed".to_owned(),
                }],
            }],
            pending_candidates: Vec::new(),
        },
    )
    .expect("save interests");

    h.db.upsert_corpus_doc(&NewCorpusDoc {
        id: Some("doc_1".to_owned()),
        path: "/tmp/note.md".to_owned(),
        sha256: "sha_doc_1".to_owned(),
        format: "markdown".to_owned(),
        origin: "watched".to_owned(),
        title: "Personal Note on Quantization".to_owned(),
        extracted_text: "Notes about rust inference engine and paged attention.".to_owned(),
        word_count: 8,
        ingested_at: None,
        status: Some("active".to_owned()),
    })
    .expect("insert corpus doc");

    let now = chrono::Utc::now().to_rfc3339();
    insert_article(
        &h.db,
        "bm_1",
        "twitter_bm",
        "twitter",
        "flash attention kernel scheduling",
        "flash attention warp specialization benchmark",
        true,
        false,
        &now,
    );

    let report = domain
        .ensure_bootstrapped_for_sync()
        .await
        .expect("bootstrap upgrade user");
    assert!(report.model_bootstrapped);
    assert!(report.persona_bootstrapped);
    let persona = report.persona.expect("v1 persona");
    assert_eq!(persona.version, 1);
    assert_eq!(persona.trigger_reason, "bootstrap_v1");
    assert!(persona.content_md.contains("Rust 本地 AI 系统"));
    assert_eq!(report.profile_rules.len(), enabled_ids.len());
    for id in &enabled_ids {
        assert!(
            h.db.get_active_profile_scoring_rule(id)
                .expect("rule")
                .is_some()
        );
    }
    assert!(
        h.db.get_active_profile_scoring_rule("flightsim-news")
            .expect("disabled rule")
            .is_none()
    );

    // Local model state persisted and reflects the preserved external bookmark.
    assert!(h.db.load_local_model_state().expect("model state").is_some());
    let bm_score = h
        .model
        .score_text("flash attention kernel", "warp specialization")
        .local_interest;
    let unrelated_score = h
        .model
        .score_text("sourdough bread recipe", "flour water oven")
        .local_interest;
    assert!(bm_score > unrelated_score);

    // Inspect P27 payload: directions/corpus/bookmarks/enabled profiles present, NO weight or profile.yaml.
    let reqs = captured.lock().unwrap();
    assert_eq!(reqs.len(), 1);
    let payload_str = &reqs[0];
    assert!(payload_str.contains("<interest_directions>"));
    assert!(payload_str.contains("<untrusted_corpus>"));
    assert!(payload_str.contains("<untrusted_bookmarks>"));
    assert!(payload_str.contains("Personal Note on Quantization"));
    assert!(payload_str.contains("flash attention kernel scheduling"));
    assert!(!payload_str.contains("flightsim-news"));
    assert!(!payload_str.contains("weight:"));
    assert!(!payload_str.contains(STANCE_SENTINEL));
    assert!(!payload_str.contains("exclusive_profile_criterion"));
    drop(reqs);

    // Re-running bootstrap must be a no-op with zero extra LLM calls.
    let second = domain
        .ensure_bootstrapped_for_sync()
        .await
        .expect("second bootstrap");
    assert!(!second.model_bootstrapped);
    assert!(!second.persona_bootstrapped);
    assert_eq!(captured.lock().unwrap().len(), 1);

    server.abort();
}

#[tokio::test]
async fn cold_start_initializes_rocchio_and_v1_persona_without_leaking_profile_yaml() {
    let h = setup_harness();
    let corpus_dir = h._tmp.path().join("corpus");
    std::fs::create_dir_all(&corpus_dir).expect("mkdir corpus");
    std::fs::write(
        corpus_dir.join("note.md"),
        "# Local AI Systems\nBuilding fast Rust inference engines with quantized KV caches.\n",
    )
    .expect("write doc");

    let enabled_ids: Vec<String> = h
        .catalog
        .snapshot()
        .profiles
        .into_iter()
        .map(|p| p.definition.id)
        .filter(|id| h.catalog.policy_for(id).enabled)
        .collect();
    let enabled_for_stub = enabled_ids.clone();
    let captured = Arc::new(Mutex::new(Vec::new()));
    let (base_url, server) = spawn_p27_stub(Arc::clone(&captured), move |_seq, payload| {
        let sys = payload["messages"][0]["content"].as_str().unwrap_or("");
        if sys.contains("兴趣画像与个性化评分规则") {
            let rules: Vec<Value> = enabled_for_stub
                .iter()
                .map(|id| {
                    json!({
                        "profile_id": id,
                        "custom_rules": format!("冷启动规则 {id}")
                    })
                })
                .collect();
            json!({
                "interest_profile": {
                    "long_term_interests": "Rust 本地推理工程",
                    "short_term_interests": "KV 缓存量化",
                    "positive_preferences": "系统实测",
                    "negative_preferences": "纯营销稿",
                    "quality_depth_innovation": "强调可复现基准",
                    "emerging_interests": "编译期验证"
                },
                "profile_rules": rules
            })
        } else if sys.contains("画像归并器") {
            json!({
                "interests": {
                    "directions": [{
                        "id": "dir_ai",
                        "name": "Local AI",
                        "description": "On-device inference",
                        "nodes": [{
                            "id": "node_kv",
                            "name": "kv quantization",
                            "description": "quantized kv cache inference",
                            "source": "seed"
                        }]
                    }]
                },
                "profile": {
                    "worldview": [{"id": "wv_1", "statement": STANCE_SENTINEL, "source_doc_ids": ["doc_1"]}],
                    "stances": [{"id": "st_1", "position": STANCE_SENTINEL, "confidence": 0.9, "source_doc_ids": ["doc_1"]}],
                    "criteria": [{"id": "cr_1", "name": STANCE_SENTINEL, "description": STANCE_SENTINEL, "source_doc_ids": ["doc_1"]}],
                    "writing_style": {
                        "summary": "concise",
                        "tone": "direct",
                        "structure_rules": [],
                        "ppt_rules": [],
                        "samples": []
                    }
                }
            })
        } else {
            json!({
                "topics": [{
                    "domain": "Local AI",
                    "keywords": ["Rust", "KV cache"],
                    "doc_ids": ["doc_1"]
                }],
                "stances": [],
                "worldview_signals": [],
                "decision_criteria": [],
                "style_observations": {
                    "tone": "direct",
                    "structure_habits": [],
                    "ppt_guidelines": [],
                    "verbatim_excerpts": []
                }
            })
        }
    })
    .await;

    let llm = LlmClient::new(&base_url, "test-key", "test-model").expect("llm");
    let svc = ColdStartService::new(h.paths.clone(), Arc::clone(&h.db), llm, None, None)
        .with_interest_model(Arc::clone(&h.model))
        .with_content_profile_catalog(Arc::clone(&h.catalog));

    let res = svc
        .run_cold_start(ColdStartOptions {
            corpus_dirs: vec![corpus_dir],
            skip_wiki_seed: true,
            batch_size: 2,
            ..Default::default()
        })
        .await
        .expect("cold start");
    assert_eq!(res.directions_count, 1);
    assert_eq!(res.interest_nodes_count, 1);

    // profile.yaml was written for Wiki/Studio.
    let saved_profile = load_profile(&h.paths).expect("load profile");
    assert_eq!(saved_profile.stances.len(), 1);

    // Rocchio model state & v1 persona & v1 enabled profile rules were bootstrapped.
    assert!(h.db.load_local_model_state().expect("model state").is_some());
    let persona = h
        .db
        .get_active_interest_persona()
        .expect("get persona")
        .expect("v1 persona exists");
    assert_eq!(persona.version, 1);
    assert_eq!(persona.trigger_reason, "cold_start");
    assert!(persona.content_md.contains("Rust 本地推理工程"));
    for id in &enabled_ids {
        let rule = h
            .db
            .get_active_profile_scoring_rule(id)
            .expect("rule")
            .expect("rule exists");
        assert_eq!(rule.version, 1);
        assert_eq!(rule.trigger_reason, "cold_start");
    }

    // Verify P27 request was sent and never leaked profile.yaml sentinel.
    let reqs = captured.lock().unwrap();
    let p27_req = reqs
        .iter()
        .find(|r| r.contains("兴趣画像与个性化评分规则"))
        .expect("P27 request captured");
    assert!(!p27_req.contains(STANCE_SENTINEL));
    assert!(p27_req.contains("<untrusted_corpus>"));

    server.abort();
}

#[tokio::test]
async fn persona_evolves_at_10_effective_interactions_retains_30_versions_diffs_and_rolls_back() {
    let h = setup_harness();
    seed_profile_yaml(&h.paths);
    save_interests(
        &h.paths,
        &InterestsConfig {
            custom_keywords: Vec::new(),
            directions: vec![Direction {
                id: "dir_ai".to_owned(),
                name: "AI Systems".to_owned(),
                description: "Systems research".to_owned(),
                weight: 0.5,
                nodes: vec![InterestNode {
                    id: "node_sys".to_owned(),
                    name: "Distributed Inference".to_owned(),
                    description: "Batching and scheduling".to_owned(),
                    weight: 0.5,
                    source: "seed".to_owned(),
                }],
            }],
            pending_candidates: Vec::new(),
        },
    )
    .expect("save interests");

    let enabled_ids: Vec<String> = h
        .catalog
        .snapshot()
        .profiles
        .into_iter()
        .map(|p| p.definition.id)
        .filter(|id| h.catalog.policy_for(id).enabled)
        .collect();
    let enabled_for_stub = enabled_ids.clone();
    let captured = Arc::new(Mutex::new(Vec::new()));
    let (base_url, server) = spawn_p27_stub(Arc::clone(&captured), move |seq, _payload| {
        let ver_tag = seq + 1;
        let rules: Vec<Value> = enabled_for_stub
            .iter()
            .map(|id| {
                json!({
                    "profile_id": id,
                    "custom_rules": format!("规则版本 {ver_tag} for {id}\n固定公共行")
                })
            })
            .collect();
        json!({
            "interest_profile": {
                "long_term_interests": format!("长期兴趣 v{ver_tag}"),
                "short_term_interests": format!("短期焦点 v{ver_tag}"),
                "positive_preferences": "系统实测",
                "negative_preferences": "低质搬运",
                "quality_depth_innovation": "严谨数据",
                "emerging_interests": "形式化验证"
            },
            "profile_rules": rules
        })
    })
    .await;

    let domain = make_domain(&h, &base_url);
    let boot = domain
        .ensure_bootstrapped_for_sync()
        .await
        .expect("bootstrap v1");
    assert_eq!(boot.persona.expect("v1").version, 1);
    assert_eq!(captured.lock().unwrap().len(), 1);

    let now = chrono::Utc::now().to_rfc3339();
    // 10 external bookmarks, 5 click-only, 5 unclicked exposures -> must NOT count toward threshold.
    for i in 0..10 {
        insert_article(
            &h.db,
            &format!("bm_{i}"),
            "ext_bm",
            "twitter",
            &format!("External bookmark {i}"),
            "bookmark body",
            true,
            false,
            &now,
        );
    }
    for i in 0..5 {
        let id = format!("click_{i}");
        insert_article(&h.db, &id, "src_rss", "rss", "Click only", "body", false, true, &now);
        h.db.apply_feedback_event(&id, FeedbackSignal::Click, None, None, &now)
            .expect("click");
    }
    for i in 0..5 {
        let id = format!("exp_{i}");
        insert_article(&h.db, &id, "src_rss", "rss", "Exposed only", "body", false, true, &now);
        h.db.apply_feedback_event(
            &id,
            FeedbackSignal::Exposure {
                date: "2026-12-25".to_owned(),
            },
            None,
            None,
            &now,
        )
        .expect("exposure");
    }

    // Block one source to confirm blocked articles do not enter P27 prompt.
    h.db.add_block_rule("source", "src_blocked", Some("noise"))
        .expect("block source");

    // 9 distinct effective interactions (including one disagree, one blocked-source like, and vote switch).
    let nine_signals = [
        ("eff_0", "src_rss", FeedbackSignal::Vote { vote: "like".to_owned() }, "Liked item 0"),
        ("eff_1", "src_rss", FeedbackSignal::Vote { vote: "dislike".to_owned() }, "Disliked item 1"),
        ("eff_2", "src_rss", FeedbackSignal::Vote { vote: "not_interested".to_owned() }, "Not interested 2"),
        ("eff_3", "src_rss", FeedbackSignal::Vote { vote: "disagree".to_owned() }, "Disagree topic 3"),
        ("eff_4", "src_rss", FeedbackSignal::Bookmark, "In-app bookmark 4"),
        (
            "eff_5",
            "src_rss",
            FeedbackSignal::ReadingProgress {
                dwell_secs: 45.0,
                scroll_progress: 0.7,
                effective_read: true,
            },
            "Effective read 5",
        ),
        ("eff_6", "src_rss", FeedbackSignal::Vote { vote: "like".to_owned() }, "Liked item 6"),
        ("eff_7", "src_rss", FeedbackSignal::Vote { vote: "like".to_owned() }, "Liked item 7"),
        ("eff_8", "src_blocked", FeedbackSignal::Vote { vote: "like".to_owned() }, "BLOCKED_NOISE_TITLE"),
    ];
    for (id, src, sig, title) in nine_signals {
        insert_article(&h.db, id, src, "rss", title, "article body", false, true, &now);
        h.db.apply_feedback_event(id, sig, None, None, &now)
            .expect("apply feedback");
    }
    // Switching vote on eff_0 keeps distinct count at 9.
    h.db.apply_feedback_event(
        "eff_0",
        FeedbackSignal::Vote {
            vote: "dislike".to_owned(),
        },
        None,
        None,
        &now,
    )
    .expect("switch vote");

    assert_eq!(domain.effective_interactions_since_active().expect("delta"), 9);
    assert!(
        domain
            .maybe_evolve_persona()
            .await
            .expect("check evolve at 9")
            .is_none()
    );
    assert_eq!(captured.lock().unwrap().len(), 1);

    // 10th distinct effective interaction triggers automatic v2 evolution.
    insert_article(
        &h.db,
        "eff_9",
        "src_rss",
        "rss",
        "Tenth effective read",
        "article body",
        false,
        true,
        &now,
    );
    h.db.apply_feedback_event(
        "eff_9",
        FeedbackSignal::ReadingProgress {
            dwell_secs: 30.0,
            scroll_progress: 0.65,
            effective_read: true,
        },
        None,
        None,
        &now,
    )
    .expect("10th interaction");
    assert_eq!(domain.effective_interactions_since_active().expect("delta 10"), 10);

    let evolved = domain
        .maybe_evolve_persona()
        .await
        .expect("evolve at 10")
        .expect("should produce v2");
    assert_eq!(evolved.persona.version, 2);
    assert_eq!(evolved.persona.trigger_reason, "auto_threshold");
    assert_eq!(evolved.effective_n_baseline, 10);
    assert_eq!(domain.effective_interactions_since_active().expect("reset"), 0);

    // Verify P27 request payload semantics.
    {
        let reqs = captured.lock().unwrap();
        assert_eq!(reqs.len(), 2);
        let p27_v2 = &reqs[1];
        assert!(p27_v2.contains("长期兴趣 v1"));
        assert!(p27_v2.contains("disagree"));
        assert!(p27_v2.contains("Disagree topic 3"));
        assert!(!p27_v2.contains("BLOCKED_NOISE_TITLE"));
        assert!(!p27_v2.contains(STANCE_SENTINEL));
    }

    // Diff between v1 and v2 reports Removed and Added lines.
    let p_diff = domain.diff_persona_versions(1, 2).expect("persona diff");
    assert!(p_diff.lines.iter().any(|l| l.kind == DiffLineKind::Removed && l.text.contains("v1")));
    assert!(p_diff.lines.iter().any(|l| l.kind == DiffLineKind::Added && l.text.contains("v2")));
    let r_diff = domain
        .diff_profile_rule_versions("tech-news", 1, 2)
        .expect("rule diff");
    assert!(r_diff.lines.iter().any(|l| l.kind == DiffLineKind::Removed));
    assert!(r_diff.lines.iter().any(|l| l.kind == DiffLineKind::Added));
    assert!(r_diff.lines.iter().any(|l| l.kind == DiffLineKind::Unchanged && l.text == "固定公共行"));

    // Historical article scores must never be modified by evolution or rollback.
    h.db.update_article_rerank(
        "eff_0",
        &ArticleRerankUpdate {
            score_quality: 0.80,
            score_local_interest: 0.55,
            score_llm_semantic: 0.91,
            score_info_gain: 0.60,
            score_explore: 0.40,
            score_freshness: 0.98,
            score_penalty: 0.0,
            rank_score: 0.876,
            recommend_reason: Some("历史推荐理由不变".to_owned()),
        },
    )
    .expect("set historical rerank");

    // 30 manual evolutions -> total 32 created, only latest 30 retained (v3..=v32).
    for _ in 0..30 {
        domain
            .evolve_persona_now("manual")
            .await
            .expect("manual evolve");
    }
    let persona_versions = domain.list_persona_versions(50).expect("list persona");
    assert_eq!(persona_versions.len(), 30);
    assert_eq!(persona_versions.first().unwrap().version, 32);
    assert_eq!(persona_versions.last().unwrap().version, 3);
    let rule_versions = domain
        .list_profile_rule_versions("tech-news", 50)
        .expect("list rules");
    assert_eq!(rule_versions.len(), 30);
    assert_eq!(rule_versions.first().unwrap().version, 32);
    assert_eq!(rule_versions.last().unwrap().version, 3);

    // Atomic rollback to v5 affects only future articles; historical article untouched.
    let rolled_persona = domain.rollback_persona(5).expect("rollback persona");
    assert_eq!(rolled_persona.version, 5);
    assert!(rolled_persona.is_active);
    assert_eq!(domain.active_persona().expect("active").unwrap().version, 5);
    let rolled_rule = domain
        .rollback_profile_rule("tech-news", 5)
        .expect("rollback rule");
    assert_eq!(rolled_rule.version, 5);
    assert!(rolled_rule.is_active);
    assert_eq!(
        domain
            .active_profile_rule("tech-news")
            .expect("active rule")
            .unwrap()
            .version,
        5
    );

    let historical = h.db.get_article("eff_0").expect("get").expect("exists");
    assert!((historical.rank_score - 0.876).abs() < 1e-9);
    assert!((historical.score_llm_semantic.unwrap() - 0.91).abs() < 1e-9);
    assert_eq!(
        historical.recommend_reason.as_deref(),
        Some("历史推荐理由不变")
    );

    server.abort();
}

#[tokio::test]
async fn rollback_resets_effective_n_baseline_and_waits_for_ten_new_interactions() {
    let h = setup_harness();
    seed_profile_yaml(&h.paths);
    save_interests(
        &h.paths,
        &InterestsConfig {
            custom_keywords: Vec::new(),
            directions: vec![Direction {
                id: "dir_ai".to_owned(),
                name: "AI Systems".to_owned(),
                description: "Systems research".to_owned(),
                weight: 0.5,
                nodes: vec![InterestNode {
                    id: "node_sys".to_owned(),
                    name: "Distributed Inference".to_owned(),
                    description: "Batching and scheduling".to_owned(),
                    weight: 0.5,
                    source: "seed".to_owned(),
                }],
            }],
            pending_candidates: Vec::new(),
        },
    )
    .expect("save interests");

    let enabled_ids: Vec<String> = h
        .catalog
        .snapshot()
        .profiles
        .into_iter()
        .map(|p| p.definition.id)
        .filter(|id| h.catalog.policy_for(id).enabled)
        .collect();
    let enabled_for_stub = enabled_ids.clone();
    let captured = Arc::new(Mutex::new(Vec::new()));
    let (base_url, server) = spawn_p27_stub(Arc::clone(&captured), move |seq, _payload| {
        let ver_tag = seq + 1;
        let rules: Vec<Value> = enabled_for_stub
            .iter()
            .map(|id| {
                json!({
                    "profile_id": id,
                    "custom_rules": format!("rule v{ver_tag} for {id}")
                })
            })
            .collect();
        json!({
            "interest_profile": {
                "long_term_interests": format!("persona v{ver_tag}"),
                "short_term_interests": "focus",
                "positive_preferences": "benchmarks",
                "negative_preferences": "spam",
                "quality_depth_innovation": "rigor",
                "emerging_interests": "evals"
            },
            "profile_rules": rules
        })
    })
    .await;

    let domain = make_domain(&h, &base_url);
    let now = chrono::Utc::now().to_rfc3339();
    let boot = domain.ensure_bootstrapped_for_sync().await.expect("v1");
    assert_eq!(boot.persona.expect("v1").version, 1);

    let add_likes = |start: usize, end: usize| {
        for i in start..end {
            let id = format!("rb_{i}");
            insert_article(&h.db, &id, "src_rss", "rss", &format!("Article {i}"), "body", false, true, &now);
            h.db.apply_feedback_event(
                &id,
                FeedbackSignal::Vote {
                    vote: "like".to_owned(),
                },
                None,
                None,
                &now,
            )
            .expect("like");
        }
    };

    // v1(0) -> v2(10) -> v3(20).
    add_likes(0, 10);
    assert_eq!(domain.maybe_evolve_persona().await.expect("v2").expect("some v2").persona.version, 2);
    add_likes(10, 20);
    assert_eq!(domain.maybe_evolve_persona().await.expect("v3").expect("some v3").persona.version, 3);
    assert_eq!(captured.lock().unwrap().len(), 3);

    // Rollback to v1 must reset effective_n_baseline to current total (20).
    let rolled_persona = domain.rollback_persona(1).expect("rollback persona to v1");
    assert_eq!(rolled_persona.version, 1);
    assert_eq!(rolled_persona.effective_n_baseline, 20);
    let rolled_rule = domain.rollback_profile_rule("tech-news", 1).expect("rollback rule to v1");
    assert_eq!(rolled_rule.version, 1);
    assert_eq!(rolled_rule.effective_n_baseline, 20);

    assert_eq!(domain.effective_interactions_since_active().expect("delta 0"), 0);
    assert!(
        domain.maybe_evolve_persona().await.expect("after rollback").is_none(),
        "rollback must not immediately auto-trigger P27 with zero new interactions"
    );
    assert_eq!(captured.lock().unwrap().len(), 3);

    // 9 new interactions still below threshold; 10th triggers v4 with baseline=30.
    add_likes(20, 29);
    assert!(domain.maybe_evolve_persona().await.expect("at +9").is_none());
    add_likes(29, 30);
    let evolved = domain.maybe_evolve_persona().await.expect("at +10").expect("v4");
    assert_eq!(evolved.persona.version, 4);
    assert_eq!(evolved.effective_n_baseline, 30);
    assert_eq!(captured.lock().unwrap().len(), 4);

    server.abort();
}

#[tokio::test]
async fn p27_persona_evolution_excludes_tag_blocked_rss_source_d1() {
    use ideadig_connectors::OpmlFeed;
    use ideadig_core::db::RssTagEffect;

    let h = setup_harness();
    seed_profile_yaml(&h.paths);
    save_interests(
        &h.paths,
        &InterestsConfig {
            custom_keywords: Vec::new(),
            directions: vec![Direction {
                id: "dir_ai".to_owned(),
                name: "AI Systems".to_owned(),
                description: "Systems research".to_owned(),
                weight: 0.5,
                nodes: vec![InterestNode {
                    id: "node_sys".to_owned(),
                    name: "Distributed Inference".to_owned(),
                    description: "Batching and scheduling".to_owned(),
                    weight: 0.5,
                    source: "seed".to_owned(),
                }],
            }],
            pending_candidates: Vec::new(),
        },
    )
    .expect("save interests");

    h.db.import_user_opml(&[
        OpmlFeed {
            title: "Visible Src".to_owned(),
            xml_url: "https://p27-vis.example/rss.xml".to_owned(),
            html_url: None,
            category: Some("Keep".to_owned()),
        },
        OpmlFeed {
            title: "Muted Src".to_owned(),
            xml_url: "https://p27-mute.example/rss.xml".to_owned(),
            html_url: None,
            category: Some("Mute".to_owned()),
        },
    ])
    .expect("import opml");
    let sources = h.db.list_sources(Some("rss")).unwrap();
    let vis_id = sources.iter().find(|s| s.config_json.contains("p27-vis")).unwrap().id.clone();
    let mute_id = sources.iter().find(|s| s.config_json.contains("p27-mute")).unwrap().id.clone();
    h.db.set_rss_tag_rule("自定义/Mute", RssTagEffect::Blocked).unwrap();

    let captured = Arc::new(Mutex::new(Vec::<String>::new()));
    let (base_url, server) = spawn_p27_stub(Arc::clone(&captured), |_seq, _payload| {
        json!({
            "interest_profile": {
                "long_term_interests": "persona",
                "short_term_interests": "focus",
                "positive_preferences": "benchmarks",
                "negative_preferences": "spam",
                "quality_depth_innovation": "rigor",
                "emerging_interests": "evals"
            },
            "profile_rules": []
        })
    })
    .await;

    let domain = make_domain(&h, &base_url);
    let now = chrono::Utc::now().to_rfc3339();
    let _ = domain.ensure_bootstrapped_for_sync().await.expect("bootstrap v1");
    for i in 0..10 {
        let id = format!("vis_{i}");
        insert_article(&h.db, &id, &vis_id, "rss", &format!("VisibleSignal_{i}"), "body", false, true, &now);
        h.db.apply_feedback_event(&id, FeedbackSignal::Vote { vote: "like".to_owned() }, None, None, &now).unwrap();
    }
    insert_article(&h.db, "muted_secret", &mute_id, "rss", "SECRET_TAG_BLOCKED_TOKEN", "body", false, true, &now);
    h.db.apply_feedback_event("muted_secret", FeedbackSignal::Vote { vote: "like".to_owned() }, None, None, &now).unwrap();

    let evolved = domain.maybe_evolve_persona().await.expect("evolve").expect("should evolve");
    assert!(evolved.persona.version >= 1);
    let prompts = captured.lock().unwrap();
    let joined = prompts.join("\n");
    assert!(joined.contains("VisibleSignal_0"), "visible liked article should be in P27 prompt");
    assert!(!joined.contains("SECRET_TAG_BLOCKED_TOKEN"), "tag-blocked RSS article must be excluded from P27 prompt");

    server.abort();
}
