use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use chrono::{DateTime, Duration, Utc};
use ideadig_core::config::{
    Direction, FeedbackSignalWeights, InterestNode, InterestsConfig,
};
use ideadig_core::db::{
    ArticleUnderstandingUpdate, Database, FeedbackSignal, LocalModelStateRow, NewArticle,
    NewCorpusDoc,
};
use ideadig_core::local_ranker::{
    ADAGRAD_FEATURE_DIM, ArticleFeatureInput, BUNDLED_MODEL_NAME, EmbedCacheItem,
    INTEREST_EMBED_DIM, LocalInterestModel, SPARSE_FEATURE_DIM, TextEncoder,
    build_adagrad_features, build_sparse_features, canonical_embedding_hash,
};

/// Deterministic 256-dim test encoder that counts how many strings it actually encodes.
struct CountingTestEncoder {
    model_id: String,
    encode_calls: AtomicUsize,
}

impl CountingTestEncoder {
    fn new(model_id: &str) -> Self {
        Self {
            model_id: model_id.to_owned(),
            encode_calls: AtomicUsize::new(0),
        }
    }

    fn encoded_count(&self) -> usize {
        self.encode_calls.load(Ordering::SeqCst)
    }
}

fn deterministic_unit_vec(text: &str) -> Vec<f32> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return vec![0.0; INTEREST_EMBED_DIM];
    }
    let mut vec = vec![0.0_f32; INTEREST_EMBED_DIM];
    let lower = trimmed.to_ascii_lowercase();
    for token in lower.split_whitespace() {
        let mut h = 2166136261_u32;
        for b in token.bytes() {
            h ^= u32::from(b);
            h = h.wrapping_mul(16777619);
        }
        let idx = (h as usize) % INTEREST_EMBED_DIM;
        let sign = if (h >> 8) & 1 == 0 { 1.0 } else { -1.0 };
        vec[idx] += sign;
    }
    let norm: f64 = vec.iter().map(|&x| f64::from(x) * f64::from(x)).sum::<f64>().sqrt();
    if norm > f64::EPSILON {
        for x in &mut vec {
            *x = (f64::from(*x) / norm) as f32;
        }
    }
    vec
}

impl TextEncoder for CountingTestEncoder {
    fn model_id(&self) -> &str {
        &self.model_id
    }

    fn dim(&self) -> usize {
        INTEREST_EMBED_DIM
    }

    fn encode_batch(&self, texts: &[String]) -> Vec<Vec<f32>> {
        self.encode_calls.fetch_add(texts.len(), Ordering::SeqCst);
        texts.iter().map(|t| deterministic_unit_vec(t)).collect()
    }
}

#[test]
fn canonical_hash_and_embedding_cache_reuse_misses_only() {
    let db = Database::open_in_memory().expect("in-memory db");
    let encoder = Arc::new(CountingTestEncoder::new("test-256"));
    let model = LocalInterestModel::with_encoder(encoder.clone(), &db).expect("init model");

    assert_eq!(
        canonical_embedding_hash("feed", "  Rust Async  ", "Tokio runtime\n"),
        canonical_embedding_hash("feed", "Rust Async", "Tokio runtime")
    );
    assert_ne!(
        canonical_embedding_hash("feed", "Rust Async", "Tokio runtime"),
        canonical_embedding_hash("feed", "Rust Async", "Smol runtime")
    );

    let batch = vec![
        EmbedCacheItem::article("a1", "Rust Async", "Tokio runtime deep dive"),
        EmbedCacheItem::article("a2", "GPU Kernels", "CUDA tensor core scheduling"),
    ];

    let first = model
        .embed_title_body_cached(&db, &batch)
        .expect("first embed");
    assert_eq!(first.len(), 2);
    assert_eq!(first[0].len(), INTEREST_EMBED_DIM);
    let norm0: f64 = first[0]
        .iter()
        .map(|&x| f64::from(x) * f64::from(x))
        .sum::<f64>()
        .sqrt();
    assert!((norm0 - 1.0).abs() < 1e-4, "expected unit norm, got {norm0}");
    let encoded_after_first = encoder.encoded_count();
    assert_eq!(encoded_after_first, 4, "2 titles + 2 bodies encoded once");

    // Second call with identical content must hit SQLite cache without invoking encoder.
    let second = model
        .embed_title_body_cached(&db, &batch)
        .expect("cached embed");
    assert_eq!(encoder.encoded_count(), encoded_after_first);
    assert_eq!(first, second);

    // Changing only a2's body must re-encode only a2.
    let updated = vec![
        batch[0].clone(),
        EmbedCacheItem::article("a2", "GPU Kernels", "Metal shader occupancy tuning"),
    ];
    let third = model
        .embed_title_body_cached(&db, &updated)
        .expect("partial miss embed");
    assert_eq!(encoder.encoded_count(), encoded_after_first + 2);
    assert_eq!(third[0], first[0]);
    assert_ne!(third[1], first[1]);
}

fn make_interests(rust_weight: f64, cooking_weight: f64) -> InterestsConfig {
    InterestsConfig {
        custom_keywords: vec![],
        directions: vec![Direction {
            id: "d1".to_owned(),
            name: "Core".to_owned(),
            description: "Main topics".to_owned(),
            weight: 1.0,
            nodes: vec![
                InterestNode {
                    id: "n_rust".to_owned(),
                    name: "Rust Systems".to_owned(),
                    description: "compilers memory safety async".to_owned(),
                    weight: rust_weight,
                    source: "manual".to_owned(),
                },
                InterestNode {
                    id: "n_cook".to_owned(),
                    name: "French Baking".to_owned(),
                    description: "sourdough croissant pastry".to_owned(),
                    weight: cooking_weight,
                    source: "manual".to_owned(),
                },
            ],
        }],
        pending_candidates: vec![],
    }
}

#[test]
fn sparse_features_scale_by_inv_sqrt_k_and_bootstrap_excludes_bookmarks_and_node_weights() {
    // 1. Sparse feature construction: zero when empty, 1/sqrt(k) and unit norm when active.
    let empty_h = build_sparse_features(None, "", None);
    assert_eq!(empty_h.len(), SPARSE_FEATURE_DIM);
    assert!(empty_h.iter().all(|&v| v == 0.0));

    let h = build_sparse_features(Some("src-hn"), "hackernews", Some("Alice"));
    let active: Vec<f32> = h.iter().copied().filter(|&v| v > 0.0).collect();
    assert!((1..=3).contains(&active.len()));
    let expected = 1.0 / (active.len() as f32).sqrt();
    for val in active {
        assert!((val - expected).abs() < 1e-6);
    }
    let h_norm_sq: f32 = h.iter().map(|v| v * v).sum();
    assert!((h_norm_sq - 1.0).abs() < 1e-5);
    assert_eq!(
        h,
        build_sparse_features(Some("src-hn"), "HackerNews", Some(" alice "))
    );

    let x = build_adagrad_features(&vec![0.5_f32; INTEREST_EMBED_DIM], Some("src-hn"), "hn", None);
    assert_eq!(x.len(), ADAGRAD_FEATURE_DIM);
    assert_eq!(&x[..INTEREST_EMBED_DIM], &vec![0.5_f32; INTEREST_EMBED_DIM][..]);

    // 2. Bootstrap S_0 uses interest nodes + active corpus_docs, excludes external bookmarks,
    //    and ignores retired node.weight fields.
    let db = Database::open_in_memory().expect("in-memory db");
    db.upsert_corpus_doc(&NewCorpusDoc {
        id: None,
        path: "/tmp/rust-note.md".to_owned(),
        sha256: "sha1".to_owned(),
        format: "md".to_owned(),
        origin: "local".to_owned(),
        title: "Rust Systems Note".to_owned(),
        extracted_text: "compilers memory safety async ownership".to_owned(),
        word_count: 5,
        ingested_at: None,
        status: None,
    })
    .expect("corpus doc");
    // External bookmark must NOT enter S_0.
    db.upsert_article(&NewArticle {
        id: Some("bm_cooking".to_owned()),
        external_id: "ext-bm-1".to_owned(),
        canonical_url: "https://example.com/baking".to_owned(),
        title: "French Baking Masterclass".to_owned(),
        platform: "twitter".to_owned(),
        raw_text: "sourdough croissant pastry butter flour".to_owned(),
        is_bookmark: true,
        in_pool: false,
        ..Default::default()
    })
    .expect("insert bookmark");

    let encoder = Arc::new(CountingTestEncoder::new("test-256"));
    let model_a = LocalInterestModel::with_encoder(encoder.clone(), &db).expect("model a");
    let state_a = model_a
        .bootstrap_prior(&db, &make_interests(1.0, 0.05))
        .expect("bootstrap a");

    let model_b = LocalInterestModel::with_encoder(encoder.clone(), &db).expect("model b");
    let state_b = model_b
        .bootstrap_prior(&db, &make_interests(0.05, 1.0))
        .expect("bootstrap b");

    assert_eq!(state_a.rocchio_s_pos, state_b.rocchio_s_pos);
    assert_eq!(state_a.rocchio_prototype, state_b.rocchio_prototype);
    assert_eq!(state_a.effective_n, 0);
    assert!(state_a.rocchio_s_neg.iter().all(|&v| v == 0.0));

    // Verify cold-start scoring: r == 0, explore == 1.0 (A_0 = I_256), Rust > Cooking (corpus tipped balance).
    let rust_score = model_a.score_text("Rust Systems", "compilers memory safety async");
    let cook_score = model_a.score_text("French Baking", "sourdough croissant pastry");
    assert_eq!(rust_score.blend_ratio, 0.0);
    assert!((rust_score.local_interest - rust_score.rocchio).abs() < 1e-6);
    assert!((rust_score.explore - 1.0).abs() < 1e-5);
    assert!((0.0..=1.0).contains(&rust_score.rocchio));
    assert!(
        rust_score.local_interest > cook_score.local_interest,
        "expected Rust ({}) > Cooking ({}) with Rust corpus doc and bookmark excluded from S_0",
        rust_score.local_interest,
        cook_score.local_interest
    );

    // Independent check: compare against S_0 computed with NO bookmark in DB.
    let db_no_bm = Database::open_in_memory().expect("db no bm");
    db_no_bm
        .upsert_corpus_doc(&NewCorpusDoc {
            id: None,
            path: "/tmp/rust-note.md".to_owned(),
            sha256: "sha1".to_owned(),
            format: "md".to_owned(),
            origin: "local".to_owned(),
            title: "Rust Systems Note".to_owned(),
            extracted_text: "compilers memory safety async ownership".to_owned(),
            word_count: 5,
            ingested_at: None,
            status: None,
        })
        .expect("corpus doc");
    let model_no_bm = LocalInterestModel::with_encoder(encoder, &db_no_bm).expect("model no bm");
    let state_no_bm = model_no_bm
        .bootstrap_prior(&db_no_bm, &make_interests(1.0, 1.0))
        .expect("bootstrap no bm");
    assert_eq!(state_a.rocchio_s_pos, state_no_bm.rocchio_s_pos);

    // Verify P03 node ranking orders nodes by local_interest descending regardless of node.weight.
    let ranked = model_a
        .rank_interest_nodes(&db, &make_interests(0.01, 1.0))
        .expect("rank nodes");
    assert_eq!(ranked.len(), 2);
    assert_eq!(ranked[0].node_id, "n_rust");
    assert_eq!(ranked[1].node_id, "n_cook");
    assert!(ranked[0].score.local_interest > ranked[1].score.local_interest);
}

#[test]
fn incremental_feedback_switches_rocchio_updates_linucb_once_and_respects_n_and_blocks() {
    let db = Database::open_in_memory().expect("in-memory db");
    let now: DateTime<Utc> = "2026-12-25T10:00:00Z".parse().unwrap();
    let now_s = now.to_rfc3339();
    let weights = FeedbackSignalWeights::default();

    let insert = |id: &str, src: &str, title: &str, text: &str, is_bm: bool| {
        db.upsert_article(&NewArticle {
            id: Some(id.to_owned()),
            source_id: Some(src.to_owned()),
            external_id: format!("ext-{id}"),
            canonical_url: format!("https://example.com/{id}"),
            title: title.to_owned(),
            author: Some("author-1".to_owned()),
            platform: "rss".to_owned(),
            fetched_at: Some(now_s.clone()),
            raw_text: text.to_owned(),
            is_bookmark: is_bm,
            in_pool: !is_bm,
            ..Default::default()
        })
        .expect("insert article");
        ArticleFeatureInput {
            item_id: id.to_owned(),
            source_id: Some(src.to_owned()),
            platform: "rss".to_owned(),
            author: Some("author-1".to_owned()),
            title: title.to_owned(),
            content: text.to_owned(),
        }
    };

    let art_a = insert("a1", "src-good", "Quantum Compilers", "qubit gate synthesis optimization", false);
    let art_click = insert("a2", "src-good", "Compiler IR", "ssa graph dominance frontier", false);
    let art_bm = insert("bm1", "src-ext", "External Bookmark Topic", "category theory monad functors", true);
    let art_blocked = insert("a_blk", "src-blocked", "Blocked Spam", "clickbait hype token airdrop", false);
    db.add_block_rule("source", "src-blocked", Some("Spam")).expect("add block rule");

    let encoder = Arc::new(CountingTestEncoder::new("test-256"));
    let model = LocalInterestModel::with_encoder(encoder.clone(), &db).expect("init model");
    let prior_state = model.bootstrap_prior(&db, &make_interests(1.0, 1.0)).expect("bootstrap");

    // Seed topic_penalties_json and ensure incremental updates preserve it verbatim.
    let seeded = LocalModelStateRow {
        topic_penalties_json: r#"{"crypto":[{"ts":"2026-12-24T00:00:00Z"}]}"#.to_owned(),
        ..prior_state.clone()
    };
    db.save_local_model_state(&seeded).expect("seed topic penalties");
    let model = LocalInterestModel::with_encoder(encoder.clone(), &db).expect("reload seeded");

    // 1. Exposure alone must not change model or effective_n.
    let tr_exp = db
        .apply_feedback_event("a1", FeedbackSignal::Exposure { date: "2026-12-25".to_owned() }, None, None, &now_s)
        .unwrap();
    model.apply_feedback_transition(&db, &tr_exp, &art_a, &weights, now).unwrap();
    let after_exp = db.load_local_model_state().unwrap().unwrap();
    assert_eq!(after_exp.rocchio_s_pos, prior_state.rocchio_s_pos);
    assert_eq!(after_exp.effective_n, 0);

    // 2. Click-only updates LinUCB once and Rocchio (+0.2), does NOT increment effective_n.
    let tr_click = db.apply_feedback_event("a2", FeedbackSignal::Click, None, None, &now_s).unwrap();
    let s_click = model.apply_feedback_transition(&db, &tr_click, &art_click, &weights, now).unwrap();
    assert_eq!(s_click.effective_n, 0);
    assert_eq!(s_click.blend_ratio, 0.0);

    // 3. External bookmark adds positive signal, updates LinUCB once, does NOT increment effective_n.
    let s_bm1 = model.apply_external_bookmark(&db, &art_bm, &weights, &now_s, now).unwrap();
    let a_inv_after_bm1 = db.load_local_model_state().unwrap().unwrap().linucb_a_inv;
    assert_eq!(s_bm1.effective_n, 0);
    let s_bm2 = model.apply_external_bookmark(&db, &art_bm, &weights, &now_s, now).unwrap();
    let a_inv_after_bm2 = db.load_local_model_state().unwrap().unwrap().linucb_a_inv;
    assert_eq!(a_inv_after_bm1, a_inv_after_bm2, "external bookmark must update LinUCB at most once");
    assert!((s_bm1.explore - s_bm2.explore).abs() < 1e-6);

    // 4. Effective read + vote switching on art_a:
    //    effective_read (n=1, w=0.6) -> like (w=1.0) -> dislike (y=0, w=1.0) -> clear_vote (falls back to w=0.6).
    let base_s_pos = db.load_local_model_state().unwrap().unwrap().rocchio_s_pos;
    let base_s_neg = db.load_local_model_state().unwrap().unwrap().rocchio_s_neg;
    let (before_a, _) = model.score_article(&db, &art_a).unwrap();
    assert!(
        before_a.explore > 0.85 && before_a.explore <= 1.0,
        "expected unvisited item uncertainty in (0.85, 1.0], got {}",
        before_a.explore
    );

    let tr_read = db
        .apply_feedback_event(
            "a1",
            FeedbackSignal::ReadingProgress { dwell_secs: 45.0, scroll_progress: 0.7, effective_read: true },
            None,
            None,
            &now_s,
        )
        .unwrap();
    let s_read = model.apply_feedback_transition(&db, &tr_read, &art_a, &weights, now).unwrap();
    assert_eq!(s_read.effective_n, 1);
    assert!((s_read.blend_ratio - (1.0 / 21.0)).abs() < 1e-6);
    assert!(s_read.explore < before_a.explore, "LinUCB uncertainty must shrink after first label");
    let a_inv_after_first_label = db.load_local_model_state().unwrap().unwrap().linucb_a_inv;

    let tr_like = db
        .apply_feedback_event("a1", FeedbackSignal::Vote { vote: "like".to_owned() }, None, None, &now_s)
        .unwrap();
    let s_like = model.apply_feedback_transition(&db, &tr_like, &art_a, &weights, now).unwrap();
    assert!(s_like.rocchio >= s_read.rocchio);
    assert_eq!(db.load_local_model_state().unwrap().unwrap().linucb_a_inv, a_inv_after_first_label);

    let tr_dislike = db
        .apply_feedback_event("a1", FeedbackSignal::Vote { vote: "dislike".to_owned() }, None, None, &now_s)
        .unwrap();
    let s_dislike = model.apply_feedback_transition(&db, &tr_dislike, &art_a, &weights, now).unwrap();
    let after_dislike = db.load_local_model_state().unwrap().unwrap();
    assert_eq!(after_dislike.linucb_a_inv, a_inv_after_first_label, "vote switch must not update LinUCB again");
    assert_eq!(after_dislike.effective_n, 1);
    assert!(s_dislike.rocchio < s_like.rocchio, "switching like -> dislike must lower Rocchio");
    let max_s_pos_drift: f32 = after_dislike
        .rocchio_s_pos
        .iter()
        .zip(base_s_pos.iter())
        .map(|(x, y)| (x - y).abs())
        .fold(0.0, f32::max);
    assert!(max_s_pos_drift < 1e-5, "old like contribution must be subtracted cleanly, drift={max_s_pos_drift}");

    let tr_clear = db.apply_feedback_event("a1", FeedbackSignal::ClearVote, None, None, &now_s).unwrap();
    let s_clear = model.apply_feedback_transition(&db, &tr_clear, &art_a, &weights, now).unwrap();
    let after_clear = db.load_local_model_state().unwrap().unwrap();
    let max_s_neg_drift: f32 = after_clear
        .rocchio_s_neg
        .iter()
        .zip(base_s_neg.iter())
        .map(|(x, y)| (x - y).abs())
        .fold(0.0, f32::max);
    assert!(max_s_neg_drift < 1e-5, "old dislike contribution must be subtracted cleanly, drift={max_s_neg_drift}");
    assert!(s_clear.rocchio > s_dislike.rocchio, "clearing dislike falls back to effective_read positive");
    assert_eq!(after_clear.topic_penalties_json, seeded.topic_penalties_json);

    // 5. Blocked source is excluded from training updates and filtered by filter_blocked_sources.
    let before_blk = db.load_local_model_state().unwrap().unwrap();
    let tr_blk = db
        .apply_feedback_event("a_blk", FeedbackSignal::Vote { vote: "like".to_owned() }, None, None, &now_s)
        .unwrap();
    model.apply_feedback_transition(&db, &tr_blk, &art_blocked, &weights, now).unwrap();
    let after_blk = db.load_local_model_state().unwrap().unwrap();
    assert_eq!(after_blk.rocchio_s_pos, before_blk.rocchio_s_pos);
    assert_eq!(after_blk.adagrad_weights, before_blk.adagrad_weights);
    assert_eq!(after_blk.linucb_a_inv, before_blk.linucb_a_inv);

    let kept = model
        .filter_blocked_sources(&db, vec![art_a.clone(), art_blocked.clone()], |a| a.source_id.as_deref())
        .unwrap();
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].item_id, "a1");

    // 6. Reloading from SQLite reproduces exact score and parameters.
    let reloaded = LocalInterestModel::with_encoder(encoder, &db).unwrap();
    let (reloaded_score, _) = reloaded.score_article(&db, &art_a).unwrap();
    let (live_score, _) = model.score_article(&db, &art_a).unwrap();
    assert_eq!(reloaded_score, live_score);
}

#[test]
fn full_retrain_applies_30d_decay_48h_exposures_bookmarks_once_and_excludes_blocks() {
    let db = Database::open_in_memory().expect("in-memory db");
    let now: DateTime<Utc> = "2026-12-25T12:00:00Z".parse().unwrap();
    let t_0d = now.to_rfc3339();
    let t_30d = (now - Duration::days(30)).to_rfc3339();
    let t_49h = (now - Duration::hours(49)).to_rfc3339();
    let t_24h = (now - Duration::hours(24)).to_rfc3339();
    let weights = FeedbackSignalWeights::default();

    let insert = |id: &str, src: &str, title: &str, text: &str, fetched_at: &str, is_bm: bool| {
        db.upsert_article(&NewArticle {
            id: Some(id.to_owned()),
            source_id: Some(src.to_owned()),
            external_id: format!("ext-{id}"),
            canonical_url: format!("https://example.com/{id}"),
            title: title.to_owned(),
            author: Some("auth".to_owned()),
            platform: "rss".to_owned(),
            fetched_at: Some(fetched_at.to_owned()),
            raw_text: text.to_owned(),
            is_bookmark: is_bm,
            in_pool: !is_bm,
            ..Default::default()
        })
        .expect("insert article");
        ArticleFeatureInput {
            item_id: id.to_owned(),
            source_id: Some(src.to_owned()),
            platform: "rss".to_owned(),
            author: Some("auth".to_owned()),
            title: title.to_owned(),
            content: text.to_owned(),
        }
    };

    let fresh_like = insert("fl", "s1", "Alpha Distributed Consensus", "raft paxos quorum", &t_0d, false);
    let old_dislike = insert("od", "s1", "Beta Celebrity Gossip", "tabloid scandal rumor", &t_30d, false);
    let old_bm = insert("bm", "s_ext", "Gamma Database Storage", "lsm tree compaction wal", &t_30d, true);
    let exp_49h = insert("e49", "s2", "Delta Ignored Headline", "boring press release", &t_49h, false);
    let exp_24h = insert("e24", "s2", "Epsilon Fresh Headline", "unseen recent item", &t_24h, false);
    let blk_src = insert("bs", "blocked-src", "Zeta Blocked Source", "spam token", &t_0d, false);
    let blk_topic = insert("bt", "s1", "Eta Blocked Topic", "casino jackpot", &t_0d, false);
    db.update_article_understanding(
        "bt",
        &ArticleUnderstandingUpdate {
            features_json: Some(r#"{"topics":["Gambling","News"]}"#.to_owned()),
            ..Default::default()
        },
    )
    .expect("set topics");
    db.add_block_rule("source", "blocked-src", None).unwrap();
    db.add_block_rule("topic", "gambling", None).unwrap();

    db.apply_feedback_event("fl", FeedbackSignal::Vote { vote: "like".to_owned() }, None, None, &t_0d).unwrap();
    db.apply_feedback_event("od", FeedbackSignal::Vote { vote: "dislike".to_owned() }, None, None, &t_30d).unwrap();
    db.apply_feedback_event("e49", FeedbackSignal::Exposure { date: "2026-12-23".to_owned() }, None, None, &t_49h).unwrap();
    db.apply_feedback_event("e24", FeedbackSignal::Exposure { date: "2026-12-24".to_owned() }, None, None, &t_24h).unwrap();
    db.apply_feedback_event("bs", FeedbackSignal::Vote { vote: "like".to_owned() }, None, None, &t_0d).unwrap();
    db.apply_feedback_event("bt", FeedbackSignal::Vote { vote: "like".to_owned() }, None, None, &t_0d).unwrap();

    let encoder = Arc::new(CountingTestEncoder::new("test-256"));
    let model = LocalInterestModel::with_encoder(encoder.clone(), &db).unwrap();
    let interests = make_interests(1.0, 1.0);
    let s0_state = model.bootstrap_prior(&db, &interests).unwrap();
    let seeded_penalties = r#"{"gambling":[{"ts":"2026-12-25T00:00:00Z"}]}"#.to_owned();
    db.save_local_model_state(&LocalModelStateRow {
        rocchio_s_pos: vec![9.0; INTEREST_EMBED_DIM], // deliberately corrupted drift
        topic_penalties_json: seeded_penalties.clone(),
        ..s0_state.clone()
    })
    .unwrap();
    let model = LocalInterestModel::with_encoder(encoder, &db).unwrap();

    // First ensure external bookmark exists cleanly as a strong positive (called via sync or retrain).
    let report = model
        .full_retrain(&db, &interests, &weights, now)
        .expect("full retrain");

    assert_eq!(report.bookmark_samples, 1);
    assert_eq!(report.ignored_exposure_samples, 1, "only >=48h unclicked exposure enters retrain");
    assert_eq!(report.skipped_blocked_samples, 2, "blocked source + blocked topic skipped");
    assert_eq!(report.last_full_retrain_at, t_0d);

    let state = db.load_local_model_state().unwrap().unwrap();
    assert_eq!(state.topic_penalties_json, seeded_penalties);
    assert_eq!(state.last_full_retrain_at.as_deref(), Some(t_0d.as_str()));

    // Independent closed-form verification of S+ and S-:
    let vecs = model
        .embed_title_body_cached(
            &db,
            &[
                EmbedCacheItem::article(&fresh_like.item_id, &fresh_like.title, &fresh_like.content),
                EmbedCacheItem::article(&old_dislike.item_id, &old_dislike.title, &old_dislike.content),
                EmbedCacheItem::article(&old_bm.item_id, &old_bm.title, &old_bm.content),
                EmbedCacheItem::article(&exp_49h.item_id, &exp_49h.title, &exp_49h.content),
                EmbedCacheItem::article(&exp_24h.item_id, &exp_24h.title, &exp_24h.content),
                EmbedCacheItem::article(&blk_src.item_id, &blk_src.title, &blk_src.content),
                EmbedCacheItem::article(&blk_topic.item_id, &blk_topic.title, &blk_topic.content),
            ],
        )
        .unwrap();
    let (e_fl, e_od, e_bm, e_49) = (&vecs[0], &vecs[1], &vecs[2], &vecs[3]);
    let d_49 = 0.5_f64.powf((49.0 / 24.0) / 30.0);

    for i in 0..INTEREST_EMBED_DIM {
        let expected_pos = f64::from(s0_state.rocchio_s_pos[i])
            + 1.0 * 1.0 * f64::from(e_fl[i])
            + 1.0 * 0.5 * f64::from(e_bm[i]);
        let expected_neg =
            1.0 * 0.5 * f64::from(e_od[i]) + 0.05 * d_49 * f64::from(e_49[i]);
        assert!(
            (f64::from(state.rocchio_s_pos[i]) - expected_pos).abs() < 1e-4,
            "S+[{i}] mismatch: got {}, expected {}",
            state.rocchio_s_pos[i],
            expected_pos
        );
        assert!(
            (f64::from(state.rocchio_s_neg[i]) - expected_neg).abs() < 1e-4,
            "S-[{i}] mismatch: got {}, expected {}",
            state.rocchio_s_neg[i],
            expected_neg
        );
    }

    // AdaGrad LR & LinUCB checks.
    let (s_fl, _) = model.score_article(&db, &fresh_like).unwrap();
    let (s_od, _) = model.score_article(&db, &old_dislike).unwrap();
    let (s_bm, _) = model.score_article(&db, &old_bm).unwrap();
    assert!(s_fl.logistic > 0.55, "expected positive LR on fresh like, got {}", s_fl.logistic);
    assert!(s_od.logistic < 0.45, "expected negative LR on old dislike, got {}", s_od.logistic);
    assert!(s_fl.explore > 0.0 && s_fl.explore < s_bm.explore, "fresh like (w*d=1.0) shrinks uncertainty more than 30d bookmark (w*d=0.5)");
    assert!(s_bm.explore > 0.0 && s_bm.explore <= 1.0);
}

#[test]
fn bundled_blink_encoder_smoke_test_loads_256_dim_and_scores_cross_lingually() {
    let db = Database::open_in_memory().expect("in-memory db");
    let model = LocalInterestModel::load_bundled(&db, None, None)
        .expect("bundled blink-multilingual-64M-int8 must load in workspace");
    assert_eq!(model.model_id(), BUNDLED_MODEL_NAME);
    assert_eq!(model.dim(), INTEREST_EMBED_DIM);

    // Second construction reuses process-cached weights without reloading 64MB from disk.
    let _resident_clone = LocalInterestModel::load_bundled(&db, None, None)
        .expect("cached blink reuse");

    let vecs = model
        .embed_title_body_cached(
            &db,
            &[
                EmbedCacheItem::article(
                    "zh",
                    "本地大模型推理优化与量化",
                    "在 CPU 上高效运行静态向量模型",
                ),
                EmbedCacheItem::article(
                    "en",
                    "Local LLM inference optimization and quantization",
                    "Running static embedding models efficiently on CPU",
                ),
            ],
        )
        .expect("embed bilingual pair");
    assert_eq!(vecs[0].len(), INTEREST_EMBED_DIM);
    assert_eq!(vecs[1].len(), INTEREST_EMBED_DIM);
    let norm: f64 = vecs[0]
        .iter()
        .map(|&x| f64::from(x) * f64::from(x))
        .sum::<f64>()
        .sqrt();
    assert!((norm - 1.0).abs() < 1e-4, "expected unit norm, got {norm}");
    let cos: f64 = vecs[0]
        .iter()
        .zip(vecs[1].iter())
        .map(|(&a, &b)| f64::from(a) * f64::from(b))
        .sum();
    assert!(cos > 0.25, "expected positive cross-lingual cosine, got {cos}");

    let interests = InterestsConfig {
        custom_keywords: vec![],
        directions: vec![Direction {
            id: "ai".to_owned(),
            name: "AI Systems".to_owned(),
            description: "Local inference and vector models".to_owned(),
            weight: 1.0,
            nodes: vec![InterestNode {
                id: "n_inf".to_owned(),
                name: "LLM Inference".to_owned(),
                description: "quantization CPU runtime embeddings".to_owned(),
                weight: 1.0,
                source: "manual".to_owned(),
            }],
        }],
        pending_candidates: vec![],
    };
    model.bootstrap_prior(&db, &interests).expect("bootstrap with blink");
    let relevant = model.score_text("大模型量化加速", "本地推理引擎性能优化");
    let unrelated = model.score_text("法式甜点烘焙教程", "黄油可颂面包发酵技巧");
    assert!(
        relevant.local_interest > unrelated.local_interest,
        "expected relevant ({}) > unrelated ({})",
        relevant.local_interest,
        unrelated.local_interest
    );
    assert!((relevant.explore - 1.0).abs() < 1e-5);
}

#[test]
fn full_retrain_and_filter_exclude_tag_blocked_rss_source_d1() {
    use ideadig_core::db::{RssTagEffect, SourceRow};
    use ideadig_connectors::OpmlFeed;

    let db = Database::open_in_memory().expect("db");
    let now: DateTime<Utc> = "2026-12-30T10:00:00Z".parse().unwrap();
    let weights = FeedbackSignalWeights::default();

    db.import_user_opml(&[
        OpmlFeed {
            title: "Visible Feed".to_owned(),
            xml_url: "https://vis.example/rss.xml".to_owned(),
            html_url: None,
            category: Some("KeepTag".to_owned()),
        },
        OpmlFeed {
            title: "TagBlocked Feed".to_owned(),
            xml_url: "https://tblk.example/rss.xml".to_owned(),
            html_url: None,
            category: Some("MuteTag".to_owned()),
        },
    ])
    .expect("import opml");
    let sources: Vec<SourceRow> = db.list_sources(Some("rss")).unwrap();
    let vis_id = sources.iter().find(|s| s.config_json.contains("vis.example")).unwrap().id.clone();
    let tblk_id = sources.iter().find(|s| s.config_json.contains("tblk.example")).unwrap().id.clone();
    db.set_rss_tag_rule("自定义/MuteTag", RssTagEffect::Blocked)
        .expect("block tag");

    for (id, sid, title) in [
        ("v1", &vis_id, "Visible Like"),
        ("b1", &tblk_id, "TagBlocked Like"),
    ] {
        db.upsert_article(&NewArticle {
            id: Some(id.to_owned()),
            source_id: Some(sid.clone()),
            external_id: id.to_owned(),
            canonical_url: format!("https://example.com/{id}"),
            title: title.to_owned(),
            platform: "rss".to_owned(),
            fetched_at: Some(now.to_rfc3339()),
            raw_text: "body".to_owned(),
            in_pool: true,
            ..Default::default()
        })
        .unwrap();
        db.apply_feedback_event(
            id,
            FeedbackSignal::Vote {
                vote: "like".to_owned(),
            },
            None,
            None,
            &now.to_rfc3339(),
        )
        .unwrap();
    }

    let model = LocalInterestModel::with_encoder(Arc::new(CountingTestEncoder::new("d1-tag-blk")), &db).unwrap();
    let report = model
        .full_retrain(&db, &InterestsConfig::default(), &weights, now)
        .expect("retrain");
    assert_eq!(report.skipped_blocked_samples, 1, "tag-blocked RSS source must be excluded from full_retrain");
    assert_eq!(report.positive_samples, 1);

    let kept = model
        .filter_blocked_sources(
            &db,
            vec![Some(vis_id.clone()), Some(tblk_id)],
            |s| s.as_deref(),
        )
        .unwrap();
    assert_eq!(kept, vec![Some(vis_id)]);
}
