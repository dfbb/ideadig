use std::collections::HashMap;

use chrono::{TimeZone, Utc};
use ideadig_core::config::GlobalRankWeights;
use ideadig_core::content_profile::{ContentProfilePolicy, ProfileQuotaRules, ProfileToolRules};
use ideadig_core::dedupe::{
    DedupeLayer, EVENT_EMBEDDING_DIM, ExistingArticleRef, ThreeLayerCandidate, compute_simhash,
    dedupe_and_cluster_three_layer, is_simhash_duplicate, simhash_hamming_distance,
};
use ideadig_core::filter_log::{
    BOOKMARK_FILTER_STAGES, FilterBatchArtifact, FilterLogSession, FilterScoreEntry, FilterStage,
    FilterTrack, PIPELINE_FILTER_STAGES, clear_track_filter_logs, load_item_filter_log,
};
use ideadig_core::paths::AppPaths;
use ideadig_core::ranking::{
    ExistingPoolMember, PoolOrderItem, PoolQuotaPolicy, PoolRejectStage, PoolSelectionCandidate,
    PoolSelectionDecision, SimilarityHistoryRef, TopicPenaltyEvent, UnifiedRankInput,
    compute_info_gain, compute_max_history_similarity, compute_prefilter_score, compute_quality_10,
    compute_topic_penalty, compute_unified_rank_score, is_repeat_event_cluster, order_pool,
    select_pool_candidates,
};

fn basis_vec(hot: usize, bleed_idx: usize, bleed: f32) -> Vec<f32> {
    let mut v = vec![0.0_f32; EVENT_EMBEDDING_DIM];
    v[hot] = 1.0;
    v[bleed_idx] = bleed;
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    for x in &mut v {
        *x /= norm;
    }
    v
}

#[test]
fn three_layer_dedupe_handles_l1_url_l2_simhash_l3_event_cluster_and_cross_day() {
    let now = Utc.with_ymd_and_hms(2026, 12, 25, 12, 0, 0).unwrap();

    // L2 SimHash sanity: identical / tiny edit duplicates (Hamming <= 3), unrelated diverges.
    let base_body = (0..40)
        .map(|i| format!("rust compiler optimizer benchmark latency metric token{i}"))
        .collect::<Vec<_>>()
        .join(" ");
    let near_dup_body = format!("{base_body} summary");
    let unrelated_body = (0..40)
        .map(|i| format!("quantum superconductivity lattice phonon crystal phase{i}"))
        .collect::<Vec<_>>()
        .join(" ");
    let h_base = compute_simhash("Rust compiler latency update", &base_body);
    let h_near = compute_simhash("Rust compiler latency update", &near_dup_body);
    let h_diff = compute_simhash("Quantum lattice report", &unrelated_body);
    assert_ne!(h_base, 0);
    assert!(simhash_hamming_distance(h_base, h_near) <= 3);
    assert!(is_simhash_duplicate(h_base, h_near));
    assert!(!is_simhash_duplicate(h_base, h_diff));
    assert!(!is_simhash_duplicate(0, 0));

    // Shared event direction vectors: cos(v_primary, v_close) > 0.88; cos(v_primary, v_far) < 0.88.
    let v_primary = basis_vec(0, 1, 0.0);
    let v_close = basis_vec(0, 1, 0.35); // cos ≈ 0.9438 >= 0.88
    let v_far = basis_vec(0, 1, 0.8); // cos ≈ 0.7808 < 0.88
    let v_hist = basis_vec(10, 11, 0.0);
    let v_hist_close = basis_vec(10, 11, 0.25); // cos ≈ 0.9701 >= 0.88

    let existing = vec![
        ExistingArticleRef {
            article_id: "hist-l1".to_owned(),
            canonical_url: "https://example.com/already-seen".to_owned(),
            platform: "rss".to_owned(),
            external_id: "ext-l1".to_owned(),
            simhash: Some(0x1111),
            cluster_id: Some("evt-hist-l1".to_owned()),
            cluster_primary_id: None,
            published_at: Some("2026-12-24T12:00:00Z".to_owned()),
            fetched_at: Some("2026-12-24T12:00:00Z".to_owned()),
            embedding: None,
        },
        ExistingArticleRef {
            article_id: "hist-l2".to_owned(),
            canonical_url: "https://example.com/hist-simhash".to_owned(),
            platform: "rss".to_owned(),
            external_id: "ext-l2".to_owned(),
            simhash: Some(h_base ^ 0b111), // Hamming distance = 3
            cluster_id: Some("evt-hist-l2".to_owned()),
            cluster_primary_id: None,
            published_at: Some("2026-12-23T12:00:00Z".to_owned()),
            fetched_at: Some("2026-12-23T12:00:00Z".to_owned()),
            embedding: None,
        },
        ExistingArticleRef {
            article_id: "hist-evt-member".to_owned(),
            canonical_url: "https://example.com/hist-event".to_owned(),
            platform: "hn".to_owned(),
            external_id: "ext-evt".to_owned(),
            simhash: Some(0x9999),
            cluster_id: Some("evt-hist-10".to_owned()),
            cluster_primary_id: Some("hist-evt-primary".to_owned()),
            published_at: Some("2026-12-22T12:00:00Z".to_owned()), // exactly 72h ago
            fetched_at: Some("2026-12-22T12:00:00Z".to_owned()),
            embedding: Some(v_hist),
        },
    ];

    let candidates = vec![
        // Matches existing via L1 after stripping tracking params.
        ThreeLayerCandidate {
            key: "c-hist-l1".to_owned(),
            canonical_url: "https://example.com/already-seen/?utm_source=x&fbclid=123".to_owned(),
            platform: "rss".to_owned(),
            external_id: "new-l1".to_owned(),
            title: "Already seen".to_owned(),
            content: "Different body".to_owned(),
            published_at: Some("2026-12-25T10:00:00Z".to_owned()),
            fetched_at: Some("2026-12-25T12:00:00Z".to_owned()),
            prefilter_score: 0.99,
            embedding: None,
            simhash: Some(0x2222),
        },
        // Matches existing via L2 (Hamming distance 3).
        ThreeLayerCandidate {
            key: "c-hist-l2".to_owned(),
            canonical_url: "https://mirror.example.org/repost".to_owned(),
            platform: "rss".to_owned(),
            external_id: "new-l2".to_owned(),
            title: "Rust compiler latency update".to_owned(),
            content: base_body.clone(),
            published_at: Some("2026-12-25T10:00:00Z".to_owned()),
            fetched_at: Some("2026-12-25T12:00:00Z".to_owned()),
            prefilter_score: 0.95,
            embedding: None,
            simhash: Some(h_base),
        },
        // Matches existing event cluster via L3 (72h boundary inclusive, cos >= 0.88).
        ThreeLayerCandidate {
            key: "c-hist-l3".to_owned(),
            canonical_url: "https://news.example.com/followup".to_owned(),
            platform: "rss".to_owned(),
            external_id: "new-l3".to_owned(),
            title: "Follow-up coverage".to_owned(),
            content: unrelated_body.clone(),
            published_at: Some("2026-12-25T12:00:00Z".to_owned()),
            fetched_at: Some("2026-12-25T12:00:00Z".to_owned()),
            prefilter_score: 0.90,
            embedding: Some(v_hist_close.clone()),
            simhash: Some(0x3333),
        },
        // Same embedding as hist-evt-member, but 73h later -> must NOT merge with existing event!
        ThreeLayerCandidate {
            key: "c-hist-l3-too-old".to_owned(),
            canonical_url: "https://news.example.com/later-story".to_owned(),
            platform: "rss".to_owned(),
            external_id: "new-l3-old".to_owned(),
            title: "Next week angle".to_owned(),
            content: "Distinct text alpha beta gamma delta".to_owned(),
            published_at: Some("2026-12-25T13:00:00Z".to_owned()), // 73h after 2026-12-22T12:00Z
            fetched_at: Some("2026-12-25T13:00:00Z".to_owned()),
            prefilter_score: 0.50,
            embedding: Some(v_hist_close),
            simhash: Some(0x4444),
        },
        // New event cluster: c-evt-related has LOWER prefilter score, c-evt-primary has HIGHER.
        ThreeLayerCandidate {
            key: "c-evt-related".to_owned(),
            canonical_url: "https://a.example.com/event".to_owned(),
            platform: "rss".to_owned(),
            external_id: "e1".to_owned(),
            title: "Event report A".to_owned(),
            content: "Report A content".to_owned(),
            published_at: Some("2026-12-25T06:00:00Z".to_owned()),
            fetched_at: Some("2026-12-25T12:00:00Z".to_owned()),
            prefilter_score: 0.62,
            embedding: Some(v_close),
            simhash: Some(0x5555),
        },
        ThreeLayerCandidate {
            key: "c-evt-primary".to_owned(),
            canonical_url: "https://b.example.com/event".to_owned(),
            platform: "rss".to_owned(),
            external_id: "e2".to_owned(),
            title: "Event primary report".to_owned(),
            content: "Event primary report full text".to_owned(),
            published_at: Some("2026-12-25T08:00:00Z".to_owned()),
            fetched_at: Some("2026-12-25T12:00:00Z".to_owned()),
            prefilter_score: 0.88,
            embedding: Some(v_primary.clone()),
            simhash: Some(0x6666),
        },
        // Exact L1 duplicate of c-evt-primary within the same batch (lower score -> merged).
        ThreeLayerCandidate {
            key: "c-evt-primary-l1-dup".to_owned(),
            canonical_url: "https://b.example.com/event?utm_medium=rss".to_owned(),
            platform: "rss".to_owned(),
            external_id: "e2-dup".to_owned(),
            title: "Event primary report".to_owned(),
            content: "Short".to_owned(),
            published_at: Some("2026-12-25T08:00:00Z".to_owned()),
            fetched_at: Some("2026-12-25T12:00:00Z".to_owned()),
            prefilter_score: 0.40,
            embedding: Some(v_primary),
            simhash: Some(0x7777),
        },
        // Same window as c-evt-primary, cosine 0.78 < 0.88 -> separate cluster.
        ThreeLayerCandidate {
            key: "c-separate-low-cos".to_owned(),
            canonical_url: "https://c.example.com/distinct".to_owned(),
            platform: "rss".to_owned(),
            external_id: "e3".to_owned(),
            title: "Distinct angle".to_owned(),
            content: "Completely separate topic".to_owned(),
            published_at: Some("2026-12-25T08:30:00Z".to_owned()),
            fetched_at: Some("2026-12-25T12:00:00Z".to_owned()),
            prefilter_score: 0.70,
            embedding: Some(v_far),
            simhash: Some(0x8888),
        },
    ];

    let report = dedupe_and_cluster_three_layer(&candidates, &existing, now);
    assert_eq!(report.simhashes.len(), candidates.len());

    let find_hist = |k: &str| report.existing_matches.iter().find(|m| m.candidate_key == k);
    assert_eq!(find_hist("c-hist-l1").map(|m| &m.layer), Some(&DedupeLayer::L1CanonicalUrl));
    assert_eq!(find_hist("c-hist-l1").map(|m| m.existing_article_id.as_str()), Some("hist-l1"));
    assert_eq!(find_hist("c-hist-l2").map(|m| &m.layer), Some(&DedupeLayer::L2SimHash));
    assert_eq!(find_hist("c-hist-l2").and_then(|m| m.hamming_distance), Some(3));
    let l3 = find_hist("c-hist-l3").expect("c-hist-l3 must match existing event cluster");
    assert_eq!(l3.layer, DedupeLayer::L3EventCluster);
    assert_eq!(l3.cluster_id.as_deref(), Some("evt-hist-10"));
    assert_eq!(l3.cluster_primary_id.as_deref(), Some("hist-evt-primary"));
    assert!(l3.cosine_similarity.unwrap() >= 0.88);
    assert!(find_hist("c-hist-l3-too-old").is_none());

    // Remaining 3 clusters: c-evt-primary (+related c-evt-related, +L1 dup c-evt-primary-l1-dup),
    // c-separate-low-cos, c-hist-l3-too-old.
    assert_eq!(report.clusters.len(), 3);
    let evt_cluster = report
        .clusters
        .iter()
        .find(|c| c.primary_key == "c-evt-primary")
        .expect("highest prefilter score must be chosen as primary");
    assert_eq!(evt_cluster.related_keys, vec!["c-evt-related".to_owned()]);
    assert_eq!(
        evt_cluster.exact_duplicates,
        vec![(
            "c-evt-primary-l1-dup".to_owned(),
            "c-evt-primary".to_owned(),
            DedupeLayer::L1CanonicalUrl
        )]
    );
}

#[test]
fn unified_rank_formula_handles_quality_info_gain_coarse_penalties_and_prefilter() {
    let q10 = compute_quality_10(9.0, 6.0, 9.0);
    assert!((q10 - 8.0).abs() < 1e-12);

    // Build deterministic unit vectors for similarity exclusion check.
    let e_self = basis_vec(0, 1, 0.0);
    let mut e_wiki = vec![0.0_f32; EVENT_EMBEDDING_DIM];
    e_wiki[0] = 0.6;
    e_wiki[1] = 0.8;
    let mut e_hist = vec![0.0_f32; EVENT_EMBEDDING_DIM];
    e_hist[0] = 0.2;
    e_hist[2] = (1.0_f32 - 0.04_f32).sqrt();

    let history = [
        SimilarityHistoryRef {
            article_id: "cand-1",
            cluster_id: Some("evt-1"),
            embedding: &e_self,
        },
        SimilarityHistoryRef {
            article_id: "same-cluster-peer",
            cluster_id: Some("evt-1"),
            embedding: &e_self,
        },
        SimilarityHistoryRef {
            article_id: "hist-other",
            cluster_id: Some("evt-2"),
            embedding: &e_hist,
        },
    ];
    let max_sim = compute_max_history_similarity(
        "cand-1",
        Some("evt-1"),
        &e_self,
        &[e_wiki.as_slice()],
        &history,
    );
    assert!((max_sim - 0.6).abs() < 1e-6);

    // Negative cosine clamps to 0.0 so info_gain stays within [0, 1].
    let e_neg = vec![-1.0_f32; EVENT_EMBEDDING_DIM];
    let max_sim_neg = compute_max_history_similarity(
        "cand-1",
        Some("evt-1"),
        &e_self,
        &[e_neg.as_slice()],
        &[],
    );
    assert_eq!(max_sim_neg, 0.0);

    let info_gain = compute_info_gain(8.0, max_sim);
    assert!((info_gain - 0.6).abs() < 1e-6);

    // Prefilter: (0.75 * 0.8 + 0.25 * 0.4) * 0.5 (at 7d with 7d half-life) = 0.35.
    let prefilter = compute_prefilter_score(0.8, 0.4, 7.0 * 24.0, 7.0);
    assert!((prefilter - 0.35).abs() < 1e-9);

    // Topic penalty decay + 0.30 cap.
    let single_30d = compute_topic_penalty(
        &["AI".to_owned(), "ai".to_owned()],
        &[TopicPenaltyEvent {
            topic: "ai".to_owned(),
            age_days: 30.0,
        }],
    );
    assert!((single_30d - 0.075).abs() < 1e-12);

    let capped = compute_topic_penalty(
        &["AI".to_owned(), "LLM".to_owned()],
        &[
            TopicPenaltyEvent {
                topic: "ai".to_owned(),
                age_days: 0.0,
            },
            TopicPenaltyEvent {
                topic: "llm".to_owned(),
                age_days: 30.0,
            },
            TopicPenaltyEvent {
                topic: "ai".to_owned(),
                age_days: 0.0,
            },
        ],
    );
    assert!((capped - 0.30).abs() < 1e-12);

    // Repeat-event cluster strictly excludes self.
    assert!(!is_repeat_event_cluster(
        "cand-1",
        Some("evt-1"),
        &[("cand-1", Some("evt-1"))],
    ));
    assert!(is_repeat_event_cluster(
        "cand-1",
        Some("evt-1"),
        &[("cand-1", Some("evt-1")), ("hist-9", Some("evt-1"))],
    ));

    let weights = GlobalRankWeights::default();
    let coarse = compute_unified_rank_score(&UnifiedRankInput {
        quality_10: q10,
        local_interest: 0.7,
        llm_semantic: None,
        info_gain,
        explore: 0.4,
        age_hours: 0.0,
        half_life_days: 7.0,
        topic_penalty: 0.0,
        repeat_event_cluster: false,
        weights,
    });
    assert!(coarse.is_coarse);
    assert_eq!(coarse.llm_semantic, 0.0);
    assert!((coarse.final_score - 0.68).abs() < 1e-6);

    let full_penalized = compute_unified_rank_score(&UnifiedRankInput {
        quality_10: q10,
        local_interest: 0.7,
        llm_semantic: Some(0.9),
        info_gain,
        explore: 0.4,
        age_hours: 0.0,
        half_life_days: 7.0,
        topic_penalty: capped,
        repeat_event_cluster: true,
        weights,
    });
    assert!(!full_penalized.is_coarse);
    assert!((full_penalized.pre_decay_score - 0.735).abs() < 1e-6);
    assert!((full_penalized.total_penalty - 0.50).abs() < 1e-12);
    assert!((full_penalized.final_score - 0.235).abs() < 1e-6);

    // Penalty larger than decayed score floors cleanly at 0.0.
    let floored = compute_unified_rank_score(&UnifiedRankInput {
        quality_10: 1.0,
        local_interest: 0.1,
        llm_semantic: Some(0.1),
        info_gain: 0.1,
        explore: 0.1,
        age_hours: 7.0 * 24.0,
        half_life_days: 7.0,
        topic_penalty: 0.30,
        repeat_event_cluster: true,
        weights,
    });
    assert_eq!(floored.final_score, 0.0);
}

fn policy_with(
    min_score: f64,
    max_daily_items: usize,
    max_per_source: usize,
) -> ContentProfilePolicy {
    ContentProfilePolicy {
        enabled: true,
        min_score: Some(min_score),
        decay_half_life_days: 7.0,
        tools: ProfileToolRules {
            web_search: false,
            history_search: false,
            max_requests: 0,
        },
        quota: ProfileQuotaRules {
            max_daily_items: Some(max_daily_items),
            max_per_source: Some(max_per_source),
            max_topic_ratio: None,
        },
    }
}

#[test]
fn select_pool_candidates_applies_min_score_four_quotas_and_mmr() {
    let mut profile_policies = HashMap::new();
    profile_policies.insert("tech".to_owned(), policy_with(6.0, 3, 2));
    profile_policies.insert("paper".to_owned(), policy_with(7.0, 3, 2));

    let policy = PoolQuotaPolicy {
        daily_max_items: 5,
        default_max_topic_ratio: 0.4, // ceil(5 * 0.4) = 2 per topic
        profile_policies,
    };
    let existing_today = vec![ExistingPoolMember {
        profile_id: "tech".to_owned(),
        source_key: "src-a".to_owned(),
        topics: vec!["ai".to_owned()],
    }];

    let v_sys = basis_vec(0, 1, 0.0);
    let v_ai = basis_vec(2, 3, 0.0);
    let v_bio = basis_vec(4, 5, 0.0);

    let candidates = vec![
        PoolSelectionCandidate {
            id: "low-q".to_owned(),
            title: "Low quality".to_owned(),
            snippet: "Filtered out".to_owned(),
            profile_id: "tech".to_owned(),
            source_key: "src-z".to_owned(),
            cluster_id: None,
            topics: vec!["other".to_owned()],
            quality_10: 5.9,
            final_score: 0.99,
            embedding: Some(basis_vec(6, 7, 0.0)),
        },
        PoolSelectionCandidate {
            id: "src-a-1".to_owned(),
            title: "Kernel scheduler".to_owned(),
            snippet: "Linux scheduler deep dive".to_owned(),
            profile_id: "tech".to_owned(),
            source_key: "src-a".to_owned(),
            cluster_id: Some("evt-a1".to_owned()),
            topics: vec!["systems".to_owned()],
            quality_10: 8.0,
            final_score: 0.95,
            embedding: Some(v_sys.clone()),
        },
        PoolSelectionCandidate {
            id: "src-a-2".to_owned(),
            title: "Database WAL".to_owned(),
            snippet: "Storage engine note".to_owned(),
            profile_id: "tech".to_owned(),
            source_key: "src-a".to_owned(),
            cluster_id: None,
            topics: vec!["db".to_owned()],
            quality_10: 8.0,
            final_score: 0.92,
            embedding: Some(basis_vec(8, 9, 0.0)),
        },
        PoolSelectionCandidate {
            id: "topic-ai-1".to_owned(),
            title: "Inference serving".to_owned(),
            snippet: "Quantization benchmarks".to_owned(),
            profile_id: "tech".to_owned(),
            source_key: "src-b".to_owned(),
            cluster_id: None,
            topics: vec!["AI".to_owned()],
            quality_10: 8.0,
            final_score: 0.90,
            embedding: Some(v_ai),
        },
        PoolSelectionCandidate {
            id: "tech-over".to_owned(),
            title: "LLVM passes".to_owned(),
            snippet: "Compiler note".to_owned(),
            profile_id: "tech".to_owned(),
            source_key: "src-c".to_owned(),
            cluster_id: None,
            topics: vec!["compilers".to_owned()],
            quality_10: 8.0,
            final_score: 0.88,
            embedding: Some(basis_vec(10, 11, 0.0)),
        },
        PoolSelectionCandidate {
            id: "topic-ai-2".to_owned(),
            title: "Scaling laws".to_owned(),
            snippet: "Theoretical bounds".to_owned(),
            profile_id: "paper".to_owned(),
            source_key: "src-d".to_owned(),
            cluster_id: None,
            topics: vec!["ai".to_owned(), "math".to_owned()],
            quality_10: 8.5,
            final_score: 0.86,
            embedding: Some(basis_vec(12, 13, 0.0)),
        },
        PoolSelectionCandidate {
            id: "paper-sim".to_owned(),
            title: "Kernel scheduler variant".to_owned(),
            snippet: "Nearly identical vector to src-a-1".to_owned(),
            profile_id: "paper".to_owned(),
            source_key: "src-e".to_owned(),
            cluster_id: None,
            topics: vec!["robotics".to_owned()],
            quality_10: 8.5,
            final_score: 0.84,
            embedding: Some(v_sys),
        },
        PoolSelectionCandidate {
            id: "paper-div".to_owned(),
            title: "Protein folding".to_owned(),
            snippet: "Wet-lab validation".to_owned(),
            profile_id: "paper".to_owned(),
            source_key: "src-f".to_owned(),
            cluster_id: None,
            topics: vec!["bio".to_owned()],
            quality_10: 8.5,
            final_score: 0.82,
            embedding: Some(v_bio),
        },
        PoolSelectionCandidate {
            id: "global-over".to_owned(),
            title: "Grid battery".to_owned(),
            snippet: "Solid state electrolytes".to_owned(),
            profile_id: "paper".to_owned(),
            source_key: "src-g".to_owned(),
            cluster_id: None,
            topics: vec!["energy".to_owned()],
            quality_10: 9.0,
            final_score: 0.75,
            embedding: Some(basis_vec(14, 15, 0.0)),
        },
    ];

    let result = select_pool_candidates(&candidates, &existing_today, &policy);
    assert_eq!(
        result.selected_ids,
        vec![
            "src-a-1".to_owned(),
            "topic-ai-1".to_owned(),
            "paper-div".to_owned(),
            "paper-sim".to_owned(),
        ]
    );
    assert!(matches!(
        result.decisions.get("low-q"),
        Some(PoolSelectionDecision::Rejected {
            stage: PoolRejectStage::MinQualityScore,
            ..
        })
    ));
    assert!(matches!(
        result.decisions.get("src-a-2"),
        Some(PoolSelectionDecision::Rejected {
            stage: PoolRejectStage::SourceDailyCap,
            ..
        })
    ));
    assert!(matches!(
        result.decisions.get("tech-over"),
        Some(PoolSelectionDecision::Rejected {
            stage: PoolRejectStage::ProfileQuotaCap,
            ..
        })
    ));
    assert!(matches!(
        result.decisions.get("topic-ai-2"),
        Some(PoolSelectionDecision::Rejected {
            stage: PoolRejectStage::TopicShareCap,
            ..
        })
    ));
    assert!(matches!(
        result.decisions.get("global-over"),
        Some(PoolSelectionDecision::Rejected {
            stage: PoolRejectStage::DailyGlobalCap,
            ..
        })
    ));
    assert_eq!(
        result.decisions.get("src-a-1"),
        Some(&PoolSelectionDecision::Selected {
            rank: 2,
            total_cap: 5
        })
    );
}

#[test]
fn order_pool_preserves_all_members_freezes_llm_scores_and_reranks_with_mmr() {
    let v_shared = basis_vec(0, 1, 0.0);
    let v_other = basis_vec(2, 3, 0.0);

    // Every item intentionally keeps quality_10 very low or shares topics so any accidental
    // hard filter or quota check would drop members.
    let items = vec![
        PoolOrderItem {
            id: "a-penalized".to_owned(),
            title: "Crypto market note".to_owned(),
            snippet: "Token volume".to_owned(),
            cluster_id: Some("evt-dup".to_owned()),
            topics: vec!["crypto".to_owned()],
            embedding: Some(v_shared.clone()),
            quality_10: 8.0,
            score_llm_semantic: 0.80,
            score_info_gain: 0.60,
            repeat_event_cluster: false,
            local_interest: 0.90,
            explore: 0.50,
            age_hours: 0.0,
            half_life_days: 7.0,
        },
        PoolOrderItem {
            id: "b-rising".to_owned(),
            title: "Rust async runtime".to_owned(),
            snippet: "Zero-copy IO scheduler".to_owned(),
            cluster_id: Some("evt-b".to_owned()),
            topics: vec!["rust".to_owned()],
            embedding: Some(v_shared.clone()),
            quality_10: 8.0,
            score_llm_semantic: 0.70,
            score_info_gain: 0.60,
            repeat_event_cluster: false,
            local_interest: 0.95,
            explore: 0.60,
            age_hours: 0.0,
            half_life_days: 7.0,
        },
        PoolOrderItem {
            id: "c-clone-of-b".to_owned(),
            title: "Rust async runtime followup".to_owned(),
            snippet: "Nearly identical vector to b".to_owned(),
            cluster_id: Some("evt-c".to_owned()),
            topics: vec!["rust".to_owned()],
            embedding: Some(v_shared),
            quality_10: 8.0,
            score_llm_semantic: 0.70,
            score_info_gain: 0.60,
            repeat_event_cluster: false,
            local_interest: 0.90,
            explore: 0.60,
            age_hours: 0.0,
            half_life_days: 7.0,
        },
        PoolOrderItem {
            id: "d-low-q-diverse".to_owned(),
            title: "Hardware lithography".to_owned(),
            snippet: "EUV optics note".to_owned(),
            cluster_id: Some("evt-d".to_owned()),
            topics: vec!["optics".to_owned()],
            embedding: Some(v_other),
            quality_10: 2.0, // far below typical min_score; must NOT be evicted
            score_llm_semantic: 0.80,
            score_info_gain: 0.80,
            repeat_event_cluster: true,
            local_interest: 0.95,
            explore: 0.80,
            age_hours: 0.0,
            half_life_days: 7.0,
        },
    ];

    let penalties = vec![TopicPenaltyEvent {
        topic: "crypto".to_owned(),
        age_days: 0.0,
    }];
    let ordered = order_pool(&items, &penalties, GlobalRankWeights::default());
    assert_eq!(ordered.len(), items.len());

    // Exact member set preserved.
    let mut out_ids: Vec<&str> = ordered.iter().map(|i| i.id.as_str()).collect();
    out_ids.sort();
    assert_eq!(
        out_ids,
        vec!["a-penalized", "b-rising", "c-clone-of-b", "d-low-q-diverse"]
    );

    // Worked final scores (default weights 0.25/0.30/0.25/0.10/0.10, age 0):
    // b-rising: 0.25*0.8 + 0.30*0.95 + 0.25*0.70 + 0.10*0.60 + 0.10*0.60 = 0.780
    // a-penalized: 0.25*0.8 + 0.30*0.90 + 0.25*0.80 + 0.10*0.60 + 0.10*0.50 - 0.15 = 0.630
    // c-clone-of-b: 0.25*0.8 + 0.30*0.90 + 0.25*0.70 + 0.10*0.60 + 0.10*0.60 = 0.765 (but cos=1.0 to b!)
    // d-low-q-diverse: 0.25*0.2 + 0.30*0.95 + 0.25*0.80 + 0.10*0.80 + 0.10*0.80 - 0.20 = 0.495 (orthogonal!)
    let b = ordered.iter().find(|i| i.id == "b-rising").unwrap();
    assert!((b.breakdown.final_score - 0.780).abs() < 1e-6);
    assert_eq!(b.breakdown.llm_semantic, 0.70);
    assert_eq!(b.breakdown.quality_norm, 0.80);
    assert_eq!(b.breakdown.info_gain, 0.60);

    let a = ordered.iter().find(|i| i.id == "a-penalized").unwrap();
    assert!((a.breakdown.topic_penalty - 0.15).abs() < 1e-12);
    assert!((a.breakdown.final_score - 0.630).abs() < 1e-6);

    let d = ordered.iter().find(|i| i.id == "d-low-q-diverse").unwrap();
    assert!((d.breakdown.cluster_penalty - 0.20).abs() < 1e-12);
    assert!((d.breakdown.final_score - 0.495).abs() < 1e-6);

    // Seed is b-rising (0.780). Next MMR scores (λ = 0.75):
    // d-low-q-diverse (orthogonal): 0.75 * 0.495 - 0 = 0.37125
    // c-clone-of-b (cos=1.0 to b): 0.75 * 0.765 - 0.25 * 1.0 = 0.32375
    // a-penalized (cos=1.0 to b): 0.75 * 0.630 - 0.25 * 1.0 = 0.2225
    let ids_in_order: Vec<&str> = ordered.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(
        ids_in_order,
        vec!["b-rising", "d-low-q-diverse", "c-clone-of-b", "a-penalized"]
    );
}

#[test]
fn filter_logs_record_seven_pipeline_stages_bookmarks_track_and_score_entries() {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::new(dir.path());
    let feed_date = "2026-12-25";

    assert_eq!(PIPELINE_FILTER_STAGES.len(), 7);
    assert_eq!(BOOKMARK_FILTER_STAGES.len(), 2);

    let breakdown = compute_unified_rank_score(&UnifiedRankInput {
        quality_10: 8.0,
        local_interest: 0.7,
        llm_semantic: Some(0.9),
        info_gain: 0.6,
        explore: 0.4,
        age_hours: 0.0,
        half_life_days: 7.0,
        topic_penalty: 0.15,
        repeat_event_cluster: true,
        weights: GlobalRankWeights::default(),
    });
    let rank_entries = breakdown.to_score_entries();
    assert!(rank_entries.iter().any(|e| e.key == "quality" && e.value == "0.800"));
    assert!(rank_entries.iter().any(|e| e.key == "llm_semantic" && e.value == "0.900"));
    assert!(rank_entries.iter().any(|e| e.key == "topic_penalty" && e.value == "-0.150"));
    assert!(rank_entries.iter().any(|e| e.key == "cluster_penalty" && e.value == "-0.200"));
    assert!(rank_entries.iter().any(|e| e.key == "final_score" && e.value == "0.385"));

    let rss_url = "https://example.com/pipeline-rss";
    let search_url = "https://news.ycombinator.com/item?id=999";
    let bm_url = "https://x.com/alice/status/42";

    let mut rss = FilterLogSession::new(&paths, true, "run-rss", feed_date);
    rss.ensure_item(rss_url, FilterTrack::Rss, "RSS Deep Read", "rss", Some("Example Feed"));
    rss.write_batch_artifact(
        &[FilterTrack::Rss],
        &FilterBatchArtifact {
            batch_id: "p25_batch_0".to_owned(),
            stage: FilterStage::UnderstandScore.as_str().to_owned(),
            model: Some("gpt-test".to_owned()),
            algorithm: "P25".to_owned(),
            prompt_system: Some("sys p25".to_owned()),
            prompt_user: Some("usr p25".to_owned()),
            raw_output: Some("{\"scores\":{}}".to_owned()),
            retried: false,
            error: None,
            created_at: "2026-12-25T08:00:00Z".to_owned(),
        },
    );
    for stage in PIPELINE_FILTER_STAGES {
        let (batch_ref, scores, model) = match stage {
            FilterStage::UnderstandScore => (
                Some("p25_batch_0".to_owned()),
                vec![FilterScoreEntry::new("quality_10", "质量均值", "8.00")],
                Some("gpt-test".to_owned()),
            ),
            FilterStage::CoarseRank | FilterStage::LlmRerank => (
                None,
                rank_entries.clone(),
                matches!(stage, FilterStage::LlmRerank).then(|| "gpt-test".to_owned()),
            ),
            _ => (None, Vec::new(), None),
        };
        rss.record_stage_step(
            rss_url,
            stage,
            "passed",
            format!("algo:{}", stage.as_str()),
            model,
            scores,
            format!("ok:{}", stage.label()),
            batch_ref,
            Some(5),
        );
    }
    rss.set_final(rss_url, "in_pool", "selected", Some("tech-news"), Some(breakdown.final_score));
    rss.flush();

    // Active-search track stores independently.
    let mut search = FilterLogSession::new(&paths, true, "run-search", feed_date);
    search.ensure_item(search_url, FilterTrack::ActiveSearch, "HN Thread", "hn", None);
    search.record_stage_step(
        search_url,
        FilterStage::DedupeCluster,
        "passed",
        "three-layer-dedupe",
        None,
        Vec::new(),
        "new primary",
        None,
        Some(2),
    );
    search.set_final(search_url, "filtered_out", "prefilter cap", None, None);
    search.flush();

    // Bookmark track stores ingest + positive sample injection only.
    let mut bm = FilterLogSession::new(&paths, true, "run-bm", feed_date);
    bm.ensure_item(bm_url, FilterTrack::Bookmarks, "Saved Tweet", "twitter", None);
    for stage in BOOKMARK_FILTER_STAGES {
        bm.record_stage_step(
            bm_url,
            stage,
            "passed",
            "bookmark-pipeline",
            None,
            vec![FilterScoreEntry::new("weight", "正样本权重", "1.0")],
            stage.label(),
            None,
            Some(1),
        );
    }
    bm.set_final(bm_url, "bookmark_ingested", "injected", None, None);
    bm.flush();

    // Verify all 7 stages + hydrated batch prompt/output on RSS track.
    let rss_log = load_item_filter_log(&paths, rss_url, "rss", false, Some(feed_date));
    assert!(rss_log.found);
    let stages: Vec<&str> = rss_log.runs[0]
        .steps
        .iter()
        .map(|s| s.stage.as_str())
        .collect();
    assert_eq!(
        stages,
        vec![
            "dedupe_cluster",
            "vector_prefilter",
            "understand_score",
            "coarse_rank",
            "llm_rerank",
            "select_quota_mmr",
            "deep_analysis",
        ]
    );
    let p25 = &rss_log.runs[0].steps[2];
    assert_eq!(p25.stage_label, "理解与评分");
    assert_eq!(p25.prompt_system.as_deref(), Some("sys p25"));
    assert_eq!(p25.raw_output.as_deref(), Some("{\"scores\":{}}"));
    assert_eq!(p25.model.as_deref(), Some("gpt-test"));

    // Verify duplicate-only dedupe_cluster skip run is suppressed when item already has history.
    let mut rss_dup = FilterLogSession::new(&paths, true, "run-rss-dup", feed_date);
    rss_dup.ensure_item(rss_url, FilterTrack::Rss, "RSS Deep Read", "rss", Some("Example Feed"));
    rss_dup.record_stage_step(
        rss_url,
        FilterStage::DedupeCluster,
        "skipped",
        "three-layer-dedupe",
        None,
        Vec::new(),
        "L1 duplicate",
        None,
        Some(1),
    );
    rss_dup.set_final(rss_url, "skipped", "L1 duplicate", None, None);
    rss_dup.flush();
    assert_eq!(
        load_item_filter_log(&paths, rss_url, "rss", false, Some(feed_date)).runs.len(),
        1
    );

    // Clearing RSS track leaves active-search and bookmarks intact.
    clear_track_filter_logs(&paths, FilterTrack::Rss);
    assert!(!load_item_filter_log(&paths, rss_url, "rss", false, Some(feed_date)).found);
    assert!(load_item_filter_log(&paths, search_url, "hn", false, Some(feed_date)).found);
    let bm_log = load_item_filter_log(&paths, bm_url, "twitter", true, Some(feed_date));
    assert!(bm_log.found);
    assert_eq!(
        bm_log.runs[0]
            .steps
            .iter()
            .map(|s| s.stage.as_str())
            .collect::<Vec<_>>(),
        vec!["bookmark_ingest", "bookmark_positive_sample"]
    );
}
