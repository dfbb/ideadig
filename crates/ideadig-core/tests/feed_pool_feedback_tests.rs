use std::sync::Arc;

use chrono::{DateTime, Duration, Utc};
use ideadig_core::db::{
    ArticleRerankUpdate, ArticleUnderstandingUpdate, Database, NewArticle, UpsertOutcome,
};
use ideadig_core::feedback::{
    BlockRuleKind, FeedPoolAndFeedback, FeedView, FeedViewQuery, PoolFeedbackEvent,
};
use ideadig_core::local_ranker::{INTEREST_EMBED_DIM, LocalInterestModel, TextEncoder};
use ideadig_core::wiki::WikiTriggerKind;
use serde_json::json;

struct DeterministicEncoder;

fn unit_vec(text: &str) -> Vec<f32> {
    let mut vec = vec![0.0_f32; INTEREST_EMBED_DIM];
    for token in text.to_ascii_lowercase().split_whitespace() {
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

impl TextEncoder for DeterministicEncoder {
    fn model_id(&self) -> &str {
        "test-256-c3"
    }

    fn dim(&self) -> usize {
        INTEREST_EMBED_DIM
    }

    fn encode_batch(&self, texts: &[String]) -> Vec<Vec<f32>> {
        texts.iter().map(|t| unit_vec(t)).collect()
    }
}

fn seed_pool_article(
    db: &Database,
    id: &str,
    source_id: &str,
    platform: &str,
    title: &str,
    raw_text: &str,
    feed_date: &str,
    topics: &[&str],
    info_gain_norm: f64,
    quality_10: f64,
    llm_semantic: f64,
    rank_score: f64,
    cluster_id: Option<&str>,
    score_penalty: f64,
) {
    let fetched_at = format!("{feed_date}T08:00:00Z");
    let outcome = db
        .upsert_article(&NewArticle {
            id: Some(id.to_owned()),
            source_id: Some(source_id.to_owned()),
            external_id: format!("ext_{id}"),
            canonical_url: format!("https://example.com/{id}"),
            cluster_id: cluster_id.map(str::to_owned),
            cluster_primary_id: None,
            simhash: None,
            title: title.to_owned(),
            author: Some("alice".to_owned()),
            platform: platform.to_owned(),
            published_at: Some(fetched_at.clone()),
            fetched_at: Some(fetched_at),
            raw_text: raw_text.to_owned(),
            full_text_fetched: true,
            translated_title: None,
            translated_text: None,
            feed_date: Some(feed_date.to_owned()),
            is_bookmark: false,
            in_pool: true,
            read_state: Some("unread".to_owned()),
        })
        .expect("upsert article");
    assert!(matches!(outcome, UpsertOutcome::Inserted(_)));
    db.update_article_understanding(
        id,
        &ArticleUnderstandingUpdate {
            profile_id: Some("tech-blog".to_owned()),
            translated_title: None,
            features_json: Some(json!({ "topics": topics }).to_string()),
            tags_json: Some(json!(topics).to_string()),
            quality_score_10: Some(quality_10),
            importance_score_10: Some(quality_10),
            originality_score_10: Some(quality_10),
            info_gain_score_10: Some(info_gain_norm * 10.0),
            quality_10: Some(quality_10),
        },
    )
    .expect("update understanding");
    db.update_article_rerank(
        id,
        &ArticleRerankUpdate {
            score_quality: quality_10 / 10.0,
            score_local_interest: 0.5,
            score_llm_semantic: llm_semantic,
            score_info_gain: info_gain_norm,
            score_explore: 0.8,
            score_freshness: 1.0,
            score_penalty,
            rank_score,
            recommend_reason: Some("推荐理由".to_owned()),
        },
    )
    .expect("update rerank");
}

fn new_service() -> (Arc<Database>, Arc<LocalInterestModel>, FeedPoolAndFeedback) {
    let db = Arc::new(Database::open_in_memory().expect("in-memory db"));
    let model = Arc::new(
        LocalInterestModel::with_encoder(Arc::new(DeterministicEncoder), &db).expect("model"),
    );
    let svc = FeedPoolAndFeedback::new(Arc::clone(&db), Arc::clone(&model), None);
    (db, model, svc)
}

#[test]
fn records_merges_feedback_isolates_widget_and_persists_topic_penalties() {
    let (db, _model, svc) = new_service();
    let now: DateTime<Utc> = "2026-12-25T10:00:00Z".parse().expect("now");
    let date = "2026-12-25";

    seed_pool_article(
        &db,
        "a_exp",
        "src_1",
        "rss",
        "rust kernel systems",
        "deep systems notes",
        date,
        &["rust"],
        0.5,
        8.0,
        0.7,
        0.7,
        None,
        0.0,
    );
    seed_pool_article(
        &db,
        "a_widget",
        "src_1",
        "twitter",
        "rust async runtime",
        "widget article body",
        "2026-12-01",
        &["rust"],
        0.5,
        8.0,
        0.7,
        0.7,
        None,
        0.0,
    );
    seed_pool_article(
        &db,
        "a_read",
        "src_1",
        "rss",
        "sqlite storage engine",
        "wal checkpointing notes",
        date,
        &["database"],
        0.5,
        8.0,
        0.7,
        0.7,
        None,
        0.0,
    );
    seed_pool_article(
        &db,
        "a_vote",
        "src_1",
        "rss",
        "crypto token hype",
        "speculative coin pitch",
        date,
        &["Crypto", "DeFi"],
        0.5,
        7.0,
        0.6,
        0.6,
        None,
        0.0,
    );
    seed_pool_article(
        &db,
        "a_other",
        "src_2",
        "rss",
        "ai compiler passes",
        "mlir optimization",
        date,
        &["Compiler"],
        0.5,
        7.0,
        0.6,
        0.6,
        None,
        0.0,
    );

    // Sub-second exposure ignored; >= 1s recorded once per day without model update.
    let sub = svc
        .record_feedback(
            "a_exp",
            PoolFeedbackEvent::Exposure {
                date: Some(date.to_owned()),
                visible_secs: 0.9,
            },
            now,
            Some(date),
        )
        .expect("sub-second exposure");
    assert!(!sub.recorded);
    assert!(db.get_feedback_item_state("a_exp").unwrap().is_none());

    let exp1 = svc
        .record_feedback(
            "a_exp",
            PoolFeedbackEvent::Exposure {
                date: Some(date.to_owned()),
                visible_secs: 1.5,
            },
            now,
            Some(date),
        )
        .expect("first exposure");
    assert!(exp1.recorded);
    assert!(!exp1.model_updated);
    assert!(!exp1.reordered);

    let exp2 = svc
        .record_feedback(
            "a_exp",
            PoolFeedbackEvent::Exposure {
                date: Some(date.to_owned()),
                visible_secs: 3.0,
            },
            now,
            Some(date),
        )
        .expect("duplicate same-day exposure");
    assert!(!exp2.recorded);
    assert_eq!(db.load_local_model_state().unwrap(), None);

    // Widget click sets widget_clicked, updates local model as weak positive, keeps read_state unread,
    // does not increment effective_n, and exempts 7-day unread active search pruning.
    let wres = svc
        .record_feedback("a_widget", PoolFeedbackEvent::WidgetClick, now, Some(date))
        .expect("widget click");
    assert!(wres.recorded);
    assert!(wres.model_updated);
    let w_row = db.get_article("a_widget").unwrap().unwrap();
    assert!(w_row.widget_clicked);
    assert_eq!(w_row.read_state, "unread");
    assert_eq!(db.count_effective_interactions_since(None).unwrap(), 0);
    let pruned = db
        .prune_expired_unread_active_search_items(now + Duration::days(10))
        .expect("prune");
    assert_eq!(pruned, 0);
    assert!(db.get_article("a_widget").unwrap().is_some());

    // Reading progress ignored when unfocused or hidden.
    let unfocused = svc
        .record_feedback(
            "a_read",
            PoolFeedbackEvent::ReadingProgress {
                dwell_secs: 60.0,
                scroll_progress: 0.9,
                estimated_read_secs: Some(60.0),
                window_focused: false,
                page_visible: true,
            },
            now,
            Some(date),
        )
        .expect("unfocused");
    assert!(!unfocused.recorded);

    // Focused visible progress below both thresholds persists max values without effective_read.
    let partial = svc
        .record_feedback(
            "a_read",
            PoolFeedbackEvent::ReadingProgress {
                dwell_secs: 10.0,
                scroll_progress: 0.4,
                estimated_read_secs: Some(100.0),
                window_focused: true,
                page_visible: true,
            },
            now,
            Some(date),
        )
        .expect("partial");
    assert!(partial.recorded);
    assert!(!partial.effective_read);
    assert_eq!(db.count_effective_interactions_since(None).unwrap(), 0);

    // Scroll >= 0.60 flips effective_read while keeping max(dwell_secs) = 10.0.
    let eff = svc
        .record_feedback(
            "a_read",
            PoolFeedbackEvent::ReadingProgress {
                dwell_secs: 4.0,
                scroll_progress: 0.65,
                estimated_read_secs: Some(100.0),
                window_focused: true,
                page_visible: true,
            },
            now,
            Some(date),
        )
        .expect("effective via scroll");
    assert!(eff.effective_read);
    assert!(eff.model_updated);
    let r_state = db.get_feedback_item_state("a_read").unwrap().unwrap();
    assert_eq!(r_state.dwell_secs, 10.0);
    assert_eq!(r_state.scroll_progress, 0.65);
    assert!(r_state.effective_read);
    assert_eq!(db.count_effective_interactions_since(None).unwrap(), 1);

    // NotInterested writes normalized LLM topics into local_model_state.topic_penalties_json.
    svc.record_feedback(
        "a_vote",
        PoolFeedbackEvent::NotInterested { note: None },
        now,
        Some(date),
    )
    .expect("not_interested");
    let penalties_json = db
        .load_local_model_state()
        .unwrap()
        .unwrap()
        .topic_penalties_json;
    let parsed: serde_json::Value = serde_json::from_str(&penalties_json).expect("valid json");
    assert_eq!(parsed["crypto"].as_array().unwrap().len(), 1);
    assert_eq!(parsed["defi"].as_array().unwrap().len(), 1);

    // Another article's Dislike must NOT wipe existing topic penalties.
    svc.record_feedback(
        "a_other",
        PoolFeedbackEvent::Dislike { note: None },
        now,
        Some(date),
    )
    .expect("dislike other");
    let after_other = db
        .load_local_model_state()
        .unwrap()
        .unwrap()
        .topic_penalties_json;
    let parsed_other: serde_json::Value = serde_json::from_str(&after_other).expect("valid json");
    assert_eq!(parsed_other["crypto"].as_array().unwrap().len(), 1);
    assert_eq!(parsed_other["defi"].as_array().unwrap().len(), 1);

    // Switching a_vote from NotInterested -> Disagree keeps weak positive vote and removes its topic penalties.
    svc.record_feedback(
        "a_vote",
        PoolFeedbackEvent::Disagree {
            note: Some("不同意".to_owned()),
        },
        now,
        Some(date),
    )
    .expect("switch to disagree");
    let after_switch = db
        .load_local_model_state()
        .unwrap()
        .unwrap()
        .topic_penalties_json;
    let parsed_switch: serde_json::Value = serde_json::from_str(&after_switch).expect("valid json");
    assert!(parsed_switch.get("crypto").is_none());
    assert!(parsed_switch.get("defi").is_none());
    assert_eq!(db.get_article("a_vote").unwrap().unwrap().read_state, "disagree");
}

#[test]
fn block_rules_crud_and_exclude_blocked_articles_from_training() {
    let (db, _model, svc) = new_service();
    let now: DateTime<Utc> = "2026-12-25T10:00:00Z".parse().expect("now");
    let date = "2026-12-25";

    seed_pool_article(
        &db,
        "b_src",
        "src_blocked",
        "rss",
        "noisy source post",
        "clickbait content",
        date,
        &["tech"],
        0.5,
        7.0,
        0.5,
        0.5,
        None,
        0.0,
    );
    seed_pool_article(
        &db,
        "b_topic",
        "src_ok",
        "rss",
        "gambling ad post",
        "casino tips",
        date,
        &["Gambling", "News"],
        0.5,
        7.0,
        0.5,
        0.5,
        None,
        0.0,
    );

    let r_src = FeedPoolAndFeedback::add_block_rule(
        &db,
        BlockRuleKind::Source,
        "src_blocked",
        Some("屏蔽源"),
    )
    .expect("add source block");
    let r_topic = FeedPoolAndFeedback::add_block_rule(
        &db,
        BlockRuleKind::Topic,
        "  GAMBLING  ",
        Some("屏蔽话题"),
    )
    .expect("add topic block");
    assert_eq!(r_topic.value, "gambling");

    let all_rules = FeedPoolAndFeedback::list_block_rules(&db, None).expect("list all");
    assert_eq!(all_rules.len(), 2);
    assert_eq!(
        FeedPoolAndFeedback::list_block_rules(&db, Some(BlockRuleKind::Topic))
            .unwrap()
            .len(),
        1
    );

    // Feedback on blocked source or blocked topic must never enter model training or topic penalties.
    let res_src = svc
        .record_feedback("b_src", PoolFeedbackEvent::Like { note: None }, now, Some(date))
        .expect("like blocked source");
    assert!(!res_src.model_updated);
    assert!(!res_src.reordered);
    assert!(db.load_local_model_state().unwrap().is_none());

    let res_topic = svc
        .record_feedback(
            "b_topic",
            PoolFeedbackEvent::NotInterested { note: None },
            now,
            Some(date),
        )
        .expect("not_interested blocked topic");
    assert!(!res_topic.model_updated);
    assert!(!res_topic.reordered);
    assert!(db.load_local_model_state().unwrap().is_none());

    // Removing by id and target re-enables training for non-blocked items.
    assert!(FeedPoolAndFeedback::remove_block_rule(&db, &r_src.id).unwrap());
    assert!(
        FeedPoolAndFeedback::remove_block_rule_by_target(
            &db,
            BlockRuleKind::Topic,
            "Gambling"
        )
        .unwrap()
    );
    assert!(FeedPoolAndFeedback::list_block_rules(&db, None).unwrap().is_empty());

    let after_unblock = svc
        .record_feedback("b_src", PoolFeedbackEvent::Like { note: None }, now, Some(date))
        .expect("like unblocked source");
    assert!(after_unblock.model_updated);
    assert!(db.load_local_model_state().unwrap().is_some());
}

#[test]
fn live_reorder_preserves_pool_membership_frozen_fields_and_wiki_thresholds() {
    let (db, _model, svc) = new_service();
    let now: DateTime<Utc> = "2026-12-25T10:00:00Z".parse().expect("now");
    let date = "2026-12-25";

    seed_pool_article(
        &db,
        "p_rust_1",
        "src_1",
        "rss",
        "rust async runtime scheduler",
        "tokio work stealing scheduler design",
        date,
        &["rust"],
        0.75,
        8.0,
        0.7,
        0.70,
        None,
        0.0,
    );
    seed_pool_article(
        &db,
        "p_rust_2",
        "src_1",
        "rss",
        "rust async runtime internals",
        "tokio work stealing executor benchmark",
        date,
        &["rust"],
        0.80,
        7.5,
        0.65,
        0.60,
        Some("c_dup"),
        0.20,
    );
    seed_pool_article(
        &db,
        "p_cook_1",
        "src_2",
        "rss",
        "french pastry baking guide",
        "butter croissant lamination temperature",
        date,
        &["cooking"],
        0.74,
        7.5,
        0.65,
        0.62,
        None,
        0.0,
    );
    seed_pool_article(
        &db,
        "p_crypto_1",
        "src_3",
        "rss",
        "crypto meme coin launch",
        "defi yield farm tokenomics",
        date,
        &["crypto"],
        0.40,
        7.0,
        0.60,
        0.65,
        None,
        0.0,
    );
    seed_pool_article(
        &db,
        "p_crypto_2",
        "src_3",
        "rss",
        "crypto futures arbitrage",
        "leverage trading strategies",
        date,
        &["crypto"],
        0.50,
        7.5,
        0.65,
        0.68,
        None,
        0.0,
    );

    // Non-pool article must never enter the pool during reorder.
    db.upsert_article(&NewArticle {
        id: Some("non_pool".to_owned()),
        source_id: Some("src_1".to_owned()),
        external_id: "ext_non_pool".to_owned(),
        canonical_url: "https://example.com/non_pool".to_owned(),
        title: "rust non pool article".to_owned(),
        platform: "rss".to_owned(),
        published_at: Some(format!("{date}T08:00:00Z")),
        fetched_at: Some(format!("{date}T08:00:00Z")),
        raw_text: "tokio work stealing".to_owned(),
        full_text_fetched: true,
        feed_date: Some(date.to_owned()),
        is_bookmark: false,
        in_pool: false,
        read_state: Some("unread".to_owned()),
        ..Default::default()
    })
    .expect("seed non-pool");

    // External bookmark must trigger ExternalBookmark once and never count toward effective_n.
    db.upsert_article(&NewArticle {
        id: Some("ext_bm".to_owned()),
        source_id: None,
        external_id: "bm_1".to_owned(),
        canonical_url: "https://example.com/bm_1".to_owned(),
        title: "saved systems essay".to_owned(),
        platform: "twitter".to_owned(),
        published_at: Some(format!("{date}T07:00:00Z")),
        fetched_at: Some(format!("{date}T07:00:00Z")),
        raw_text: "systems architecture lessons".to_owned(),
        full_text_fetched: true,
        feed_date: Some(date.to_owned()),
        is_bookmark: true,
        in_pool: false,
        read_state: Some("unread".to_owned()),
        ..Default::default()
    })
    .expect("seed bookmark");

    let before_ids: Vec<String> = db
        .list_pool_articles(date)
        .unwrap()
        .into_iter()
        .map(|r| r.id)
        .collect();

    // Liking p_rust_1 updates model, reorders unread pool, boosts p_rust_2 over p_cook_1,
    // freezes LLM scores + repeat_event_cluster penalty, and emits FeedbackAgree trigger.
    let like_res = svc
        .record_feedback("p_rust_1", PoolFeedbackEvent::Like { note: None }, now, Some(date))
        .expect("like rust_1");
    assert!(like_res.reordered);
    assert_eq!(like_res.wiki_trigger, Some(WikiTriggerKind::FeedbackAgree));

    let after_ids: Vec<String> = db
        .list_pool_articles(date)
        .unwrap()
        .into_iter()
        .map(|r| r.id)
        .collect();
    let mut b_sorted = before_ids.clone();
    let mut a_sorted = after_ids.clone();
    b_sorted.sort();
    a_sorted.sort();
    assert_eq!(b_sorted, a_sorted);
    assert!(!db.get_article("non_pool").unwrap().unwrap().in_pool);

    let r2 = db.get_article("p_rust_2").unwrap().unwrap();
    let cook = db.get_article("p_cook_1").unwrap().unwrap();
    assert_eq!(r2.quality_10, Some(7.5));
    assert_eq!(r2.score_llm_semantic, Some(0.65));
    assert_eq!(r2.score_info_gain, Some(0.80));
    assert!(r2.score_penalty.unwrap() >= 0.20 - 1e-6);
    assert!(r2.score_local_interest.unwrap() > cook.score_local_interest.unwrap());

    // Duplicate Like must not emit another Wiki trigger.
    let dup_like = svc
        .record_feedback("p_rust_1", PoolFeedbackEvent::Like { note: None }, now, Some(date))
        .expect("dup like");
    assert_eq!(dup_like.wiki_trigger, None);

    // NotInterested on p_crypto_1 penalizes p_crypto_2 and emits no Wiki trigger.
    let c2_before = db.get_article("p_crypto_2").unwrap().unwrap().rank_score;
    let ni_res = svc
        .record_feedback(
            "p_crypto_1",
            PoolFeedbackEvent::NotInterested { note: None },
            now,
            Some(date),
        )
        .expect("not interested");
    assert!(ni_res.reordered);
    assert_eq!(ni_res.wiki_trigger, None);
    let c2_after = db.get_article("p_crypto_2").unwrap().unwrap();
    assert!(c2_after.score_penalty.unwrap() >= 0.15 - 1e-6);
    assert!(c2_after.rank_score < c2_before);

    // Bookmark, Click, Dislike emit no Wiki trigger; Disagree emits FeedbackDisagree.
    let bm_res = svc
        .record_feedback("p_cook_1", PoolFeedbackEvent::Bookmark, now, Some(date))
        .expect("bookmark");
    assert_eq!(bm_res.wiki_trigger, None);

    let dis_res = svc
        .record_feedback(
            "p_crypto_2",
            PoolFeedbackEvent::Dislike { note: None },
            now,
            Some(date),
        )
        .expect("dislike");
    assert_eq!(dis_res.wiki_trigger, None);

    let dg_res = svc
        .record_feedback(
            "p_crypto_2",
            PoolFeedbackEvent::Disagree {
                note: Some("不同观点".to_owned()),
            },
            now,
            Some(date),
        )
        .expect("disagree");
    assert_eq!(dg_res.wiki_trigger, Some(WikiTriggerKind::FeedbackDisagree));

    // Effective read triggers DailyHighGainRead iff normalized score_info_gain >= 0.75 (and only once).
    let low_gain_read = svc
        .record_feedback(
            "p_cook_1",
            PoolFeedbackEvent::ReadingProgress {
                dwell_secs: 20.0,
                scroll_progress: 0.7,
                estimated_read_secs: Some(30.0),
                window_focused: true,
                page_visible: true,
            },
            now,
            Some(date),
        )
        .expect("low gain read");
    assert!(low_gain_read.effective_read);
    assert_eq!(low_gain_read.wiki_trigger, None);

    let high_gain_read = svc
        .record_feedback(
            "p_rust_2",
            PoolFeedbackEvent::ReadingProgress {
                dwell_secs: 20.0,
                scroll_progress: 0.7,
                estimated_read_secs: Some(30.0),
                window_focused: true,
                page_visible: true,
            },
            now,
            Some(date),
        )
        .expect("high gain read");
    assert!(high_gain_read.effective_read);
    assert_eq!(
        high_gain_read.wiki_trigger,
        Some(WikiTriggerKind::DailyHighGainRead)
    );
    let repeat_read = svc
        .record_feedback(
            "p_rust_2",
            PoolFeedbackEvent::ReadingProgress {
                dwell_secs: 45.0,
                scroll_progress: 0.95,
                estimated_read_secs: Some(30.0),
                window_focused: true,
                page_visible: true,
            },
            now,
            Some(date),
        )
        .expect("repeat high gain read");
    assert_eq!(repeat_read.wiki_trigger, None);

    // External bookmark triggers ExternalBookmark once and keeps effective_n unaffected.
    let eff_before = db.count_effective_interactions_since(None).unwrap();
    let ext1 = svc
        .record_external_bookmark("ext_bm", now)
        .expect("ext bookmark 1");
    assert_eq!(ext1.wiki_trigger, Some(WikiTriggerKind::ExternalBookmark));
    let ext2 = svc
        .record_external_bookmark("ext_bm", now)
        .expect("ext bookmark 2");
    assert_eq!(ext2.wiki_trigger, None);
    assert_eq!(db.count_effective_interactions_since(None).unwrap(), eff_before);
}

#[test]
fn authoritative_views_respect_blocks_and_effectiveness_metrics_aggregate_windows() {
    let (db, _model, svc) = new_service();
    let day_prev = "2026-12-20";
    let day_curr = "2026-12-25";
    let now_prev: DateTime<Utc> = "2026-12-20T10:00:00Z".parse().expect("prev");
    let now_curr: DateTime<Utc> = "2026-12-25T10:00:00Z".parse().expect("curr");

    // Current day pool: 3 items, 2 distinct topics across 3 topic occurrences (dedup ratio = 2/3).
    seed_pool_article(
        &db,
        "v_1",
        "src_a",
        "rss",
        "alpha beta gamma",
        "orthogonal topic one",
        day_curr,
        &["ai"],
        0.82,
        8.5,
        0.8,
        0.85,
        None,
        0.0,
    );
    seed_pool_article(
        &db,
        "v_2",
        "src_a",
        "rss",
        "alpha beta gamma",
        "orthogonal topic one",
        day_curr,
        &["ai"],
        0.75,
        8.0,
        0.7,
        0.72,
        None,
        0.0,
    );
    seed_pool_article(
        &db,
        "v_3",
        "src_b",
        "twitter",
        "delta epsilon zeta",
        "different topic two",
        day_curr,
        &["rust"],
        0.60,
        7.5,
        0.6,
        0.65,
        None,
        0.0,
    );
    seed_pool_article(
        &db,
        "v_blocked",
        "src_spam",
        "rss",
        "spammy content",
        "ads everywhere",
        day_curr,
        &["spam"],
        0.95,
        9.0,
        0.9,
        0.99,
        None,
        0.0,
    );
    // Non-pool RSS item (visible in AllRss, excluded from Recommended).
    db.upsert_article(&NewArticle {
        id: Some("v_rss_nonpool".to_owned()),
        source_id: Some("src_a".to_owned()),
        external_id: "ext_rss_np".to_owned(),
        canonical_url: "https://example.com/rss_np".to_owned(),
        title: "non pool rss".to_owned(),
        platform: "rss".to_owned(),
        published_at: Some(format!("{day_curr}T08:00:00Z")),
        fetched_at: Some(format!("{day_curr}T08:00:00Z")),
        raw_text: "body".to_owned(),
        full_text_fetched: true,
        feed_date: Some(day_curr.to_owned()),
        is_bookmark: false,
        in_pool: false,
        read_state: Some("unread".to_owned()),
        ..Default::default()
    })
    .expect("seed non-pool rss");
    // Prior day pool item for 7d vs 30d window contrast.
    seed_pool_article(
        &db,
        "v_old",
        "src_a",
        "rss",
        "old essay",
        "older systems note",
        day_prev,
        &["systems"],
        0.80,
        8.0,
        0.7,
        0.70,
        None,
        0.0,
    );
    // External bookmark from blocked source remains visible in Bookmarks view.
    db.upsert_article(&NewArticle {
        id: Some("v_bm".to_owned()),
        source_id: Some("src_spam".to_owned()),
        external_id: "ext_bm_v".to_owned(),
        canonical_url: "https://example.com/bm_v".to_owned(),
        title: "saved bookmark".to_owned(),
        platform: "zhihu".to_owned(),
        published_at: Some(format!("{day_curr}T07:00:00Z")),
        fetched_at: Some(format!("{day_curr}T07:00:00Z")),
        raw_text: "bookmark text".to_owned(),
        full_text_fetched: true,
        feed_date: Some(day_curr.to_owned()),
        is_bookmark: true,
        in_pool: false,
        read_state: Some("unread".to_owned()),
        ..Default::default()
    })
    .expect("seed bm");

    // Add block rule for src_spam.
    FeedPoolAndFeedback::add_block_rule(&db, BlockRuleKind::Source, "src_spam", None)
        .expect("block spam");

    // Views filter out blocked sources (except Bookmarks) and honor authoritative pool/gain boundaries.
    let rec = FeedPoolAndFeedback::query_view(
        &db,
        &FeedViewQuery {
            view: FeedView::Recommended,
            feed_date: Some(day_curr.to_owned()),
            ..Default::default()
        },
    )
    .expect("recommended");
    let rec_ids: Vec<&str> = rec.iter().map(|r| r.article.id.as_str()).collect();
    assert_eq!(rec_ids, vec!["v_1", "v_2", "v_3"]);

    let all_rss = FeedPoolAndFeedback::query_view(
        &db,
        &FeedViewQuery {
            view: FeedView::AllRss,
            feed_date: Some(day_curr.to_owned()),
            ..Default::default()
        },
    )
    .expect("all rss");
    let rss_ids: Vec<&str> = all_rss.iter().map(|r| r.article.id.as_str()).collect();
    assert!(rss_ids.contains(&"v_rss_nonpool"));
    assert!(rss_ids.contains(&"v_1"));
    assert!(!rss_ids.contains(&"v_3"));
    assert!(!rss_ids.contains(&"v_blocked"));

    let active = FeedPoolAndFeedback::query_view(
        &db,
        &FeedViewQuery {
            view: FeedView::ActiveSearch,
            feed_date: Some(day_curr.to_owned()),
            ..Default::default()
        },
    )
    .expect("active search");
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].article.id, "v_3");

    let high_gain = FeedPoolAndFeedback::query_view(
        &db,
        &FeedViewQuery {
            view: FeedView::HighGain,
            feed_date: Some(day_curr.to_owned()),
            ..Default::default()
        },
    )
    .expect("high gain");
    let hg_ids: Vec<&str> = high_gain.iter().map(|r| r.article.id.as_str()).collect();
    assert_eq!(hg_ids, vec!["v_1", "v_2"]);

    let bms = FeedPoolAndFeedback::query_view(
        &db,
        &FeedViewQuery {
            view: FeedView::Bookmarks,
            ..Default::default()
        },
    )
    .expect("bookmarks");
    assert_eq!(bms.len(), 1);
    assert_eq!(bms[0].article.id, "v_bm");

    // Record exposures + feedback across two dates, then verify standalone Bookmark feedback filter.
    svc.record_feedback(
        "v_old",
        PoolFeedbackEvent::Exposure {
            date: Some(day_prev.to_owned()),
            visible_secs: 2.0,
        },
        now_prev,
        Some(day_prev),
    )
    .unwrap();
    svc.record_feedback(
        "v_old",
        PoolFeedbackEvent::Like { note: None },
        now_prev,
        Some(day_prev),
    )
    .unwrap();
    svc.refresh_daily_metrics(day_prev).unwrap();

    for id in ["v_1", "v_2", "v_3"] {
        svc.record_feedback(
            id,
            PoolFeedbackEvent::Exposure {
                date: Some(day_curr.to_owned()),
                visible_secs: 2.0,
            },
            now_curr,
            Some(day_curr),
        )
        .unwrap();
    }
    svc.record_feedback("v_1", PoolFeedbackEvent::Like { note: None }, now_curr, Some(day_curr))
        .unwrap();
    svc.record_feedback(
        "v_1",
        PoolFeedbackEvent::Bookmark,
        now_curr,
        Some(day_curr),
    )
    .unwrap();
    svc.record_feedback(
        "v_2",
        PoolFeedbackEvent::Dislike { note: None },
        now_curr,
        Some(day_curr),
    )
    .unwrap();
    svc.record_feedback(
        "v_3",
        PoolFeedbackEvent::ReadingProgress {
            dwell_secs: 30.0,
            scroll_progress: 0.7,
            estimated_read_secs: Some(30.0),
            window_focused: true,
            page_visible: true,
        },
        now_curr,
        Some(day_curr),
    )
    .unwrap();

    // Feedback filter matches standalone in-app Bookmark even when vote_state is "like".
    let fav_only = FeedPoolAndFeedback::query_view(
        &db,
        &FeedViewQuery {
            view: FeedView::AllNonBookmark,
            feedback: Some("bookmark".to_owned()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(fav_only.len(), 1);
    assert_eq!(fav_only[0].article.id, "v_1");
    assert!(fav_only[0].bookmarked_in_app);

    let day_metrics = svc.refresh_daily_metrics(day_curr).expect("daily metrics");
    assert_eq!(day_metrics.exposures, 3);
    assert_eq!(day_metrics.likes, 1);
    assert_eq!(day_metrics.dislikes, 1);
    assert_eq!(day_metrics.effective_reads, 1);
    assert_eq!(day_metrics.bookmarks, 1);
    // Blocked source `v_blocked` is excluded from pool/daily metrics (spec.md §7.2):
    // visible pool has 3 items (v_1: ai, v_2: ai, v_3: rust) -> 2 unique / 3 total = 2/3.
    assert!((day_metrics.topic_dedup_ratio - (2.0 / 3.0)).abs() < 1e-6);
    assert!(day_metrics.avg_pairwise_cosine_distance > 0.0);

    let s7 = svc.effectiveness(7, day_curr).expect("7d summary");
    assert_eq!(s7.exposures, 4);
    assert_eq!(s7.likes, 2);
    assert_eq!(s7.dislikes, 1);
    assert_eq!(s7.effective_reads, 1);
    assert!((s7.like_rate - 0.5).abs() < 1e-6);
    assert!((s7.dislike_rate - 0.25).abs() < 1e-6);
    assert!((s7.effective_read_rate - 0.25).abs() < 1e-6);
    assert_eq!(s7.daily.len(), 2);

    let s30 = svc.effectiveness(30, day_curr).expect("30d summary");
    assert_eq!(s30.days, 30);
    assert_eq!(s30.exposures, 4);
}

#[test]
fn query_view_all_dates_unread_returns_more_than_1000_pool_items_sorted_by_rank() {
    let (db, _model, _svc) = new_service();
    let dates = ["2026-12-23", "2026-12-24", "2026-12-25"];
    for idx in 0..1050usize {
        let id = format!("bulk_{idx:04}");
        let date = dates[idx % dates.len()];
        let score = 1.0 - (idx as f64) * 0.0005;
        seed_pool_article(
            &db,
            &id,
            "src_bulk",
            "rss",
            &format!("bulk title {idx}"),
            "bulk body",
            date,
            &["rust"],
            0.6,
            8.0,
            0.7,
            score,
            None,
            0.0,
        );
    }

    // Excluded records: read pool item, non-pool unread item, bookmark, and blocked-source pool item.
    seed_pool_article(
        &db,
        "excl_read",
        "src_bulk",
        "rss",
        "read item",
        "body",
        dates[0],
        &["rust"],
        0.6,
        8.0,
        0.7,
        2.0,
        None,
        0.0,
    );
    db.update_feed_item_read_state("excl_read", "read")
        .expect("mark read");

    db.upsert_article(&NewArticle {
        id: Some("excl_non_pool".to_owned()),
        source_id: Some("src_bulk".to_owned()),
        external_id: "ext_excl_non_pool".to_owned(),
        canonical_url: "https://example.com/excl_non_pool".to_owned(),
        cluster_id: None,
        cluster_primary_id: None,
        simhash: None,
        title: "non pool".to_owned(),
        author: Some("alice".to_owned()),
        platform: "rss".to_owned(),
        published_at: Some("2026-12-25T08:00:00Z".to_owned()),
        fetched_at: Some("2026-12-25T08:00:00Z".to_owned()),
        raw_text: "body".to_owned(),
        full_text_fetched: true,
        translated_title: None,
        translated_text: None,
        feed_date: Some(dates[2].to_owned()),
        is_bookmark: false,
        in_pool: false,
        read_state: Some("unread".to_owned()),
    })
    .expect("upsert non-pool");

    db.upsert_article(&NewArticle {
        id: Some("excl_bookmark".to_owned()),
        source_id: Some("src_bulk".to_owned()),
        external_id: "ext_excl_bookmark".to_owned(),
        canonical_url: "https://example.com/excl_bookmark".to_owned(),
        cluster_id: None,
        cluster_primary_id: None,
        simhash: None,
        title: "bookmark".to_owned(),
        author: Some("alice".to_owned()),
        platform: "twitter".to_owned(),
        published_at: Some("2026-12-25T08:00:00Z".to_owned()),
        fetched_at: Some("2026-12-25T08:00:00Z".to_owned()),
        raw_text: "body".to_owned(),
        full_text_fetched: true,
        translated_title: None,
        translated_text: None,
        feed_date: Some(dates[2].to_owned()),
        is_bookmark: true,
        in_pool: false,
        read_state: Some("unread".to_owned()),
    })
    .expect("upsert bookmark");

    seed_pool_article(
        &db,
        "excl_blocked",
        "src_blocked",
        "rss",
        "blocked item",
        "body",
        dates[1],
        &["rust"],
        0.6,
        8.0,
        0.7,
        2.5,
        None,
        0.0,
    );
    FeedPoolAndFeedback::add_block_rule(&db, BlockRuleKind::Source, "src_blocked", None)
        .expect("block source");

    let results = FeedPoolAndFeedback::query_view(
        &db,
        &FeedViewQuery {
            view: FeedView::Recommended,
            feed_date: None,
            unread_only: true,
            limit: 1200,
            offset: 0,
            ..Default::default()
        },
    )
    .expect("query_view all-dates unread");

    assert_eq!(results.len(), 1050);
    assert!(
        results
            .iter()
            .all(|r| r.article.in_pool && !r.article.is_bookmark && r.article.read_state == "unread")
    );
    assert!(results.iter().all(|r| {
        !["excl_read", "excl_non_pool", "excl_bookmark", "excl_blocked"]
            .contains(&r.article.id.as_str())
    }));
    assert!((results[0].article.rank_score - 1.0).abs() < 1e-9);
    assert!((results[1049].article.rank_score - (1.0 - 1049.0 * 0.0005)).abs() < 1e-9);
    for pair in results.windows(2) {
        assert!(
            pair[0].article.rank_score >= pair[1].article.rank_score,
            "expected descending rank_score: {} ({}) before {} ({})",
            pair[0].article.id,
            pair[0].article.rank_score,
            pair[1].article.id,
            pair[1].article.rank_score
        );
    }
}

#[test]
fn click_persists_read_state_across_multiple_clicks_and_clear_vote_without_breaking_widget_isolation() {
    let (db, _model, svc) = new_service();
    let now: DateTime<Utc> = "2026-12-25T10:00:00Z".parse().expect("now");
    let date = "2026-12-25";

    for (id, score) in [("a1", 0.9), ("a2", 0.8), ("a3", 0.7), ("a_widget", 0.6)] {
        seed_pool_article(
            &db,
            id,
            "src_rss",
            "rss",
            &format!("Title {id}"),
            &format!("Body {id}"),
            date,
            &["rust"],
            score,
            8.0,
            0.7,
            2.0,
            None,
            0.0,
        );
    }

    // 1. Single click on a1 must persist read_state = "read" in SQLite and outcome
    //    without marking effective_read or incrementing effective_n.
    let click1 = svc
        .record_feedback("a1", PoolFeedbackEvent::Click, now, Some(date))
        .expect("click a1");
    assert!(click1.recorded);
    assert_eq!(click1.read_state, "read");
    assert!(!click1.effective_read);
    assert_eq!(db.get_article("a1").unwrap().unwrap().read_state, "read");
    assert_eq!(db.count_effective_interactions_since(None).unwrap(), 0);

    // 2. Subsequent single clicks on a2 and a3 must keep all previously clicked items "read"
    //    in the queried pool (which feeds `pool_order` to the UI).
    let click2 = svc
        .record_feedback("a2", PoolFeedbackEvent::Click, now, Some(date))
        .expect("click a2");
    assert_eq!(click2.read_state, "read");
    let click3 = svc
        .record_feedback("a3", PoolFeedbackEvent::Click, now, Some(date))
        .expect("click a3");
    assert_eq!(click3.read_state, "read");

    let pool_after_clicks = FeedPoolAndFeedback::query_view(
        &db,
        &FeedViewQuery {
            view: FeedView::Recommended,
            feed_date: Some(date.to_owned()),
            limit: 50,
            ..Default::default()
        },
    )
    .expect("query recommended pool");
    let states: std::collections::HashMap<String, String> = pool_after_clicks
        .into_iter()
        .map(|row| (row.article.id, row.article.read_state))
        .collect();
    assert_eq!(states.get("a1").map(String::as_str), Some("read"));
    assert_eq!(states.get("a2").map(String::as_str), Some("read"));
    assert_eq!(states.get("a3").map(String::as_str), Some("read"));
    assert_eq!(states.get("a_widget").map(String::as_str), Some("unread"));

    // 3. Clicking an already-voted item must NOT clobber its explicit vote_state/read_state;
    //    clearing the vote on a clicked item must return to "read" (not "unread").
    let liked = svc
        .record_feedback("a1", PoolFeedbackEvent::Like { note: None }, now, Some(date))
        .expect("like a1");
    assert_eq!(liked.read_state, "like");
    let reclick_liked = svc
        .record_feedback("a1", PoolFeedbackEvent::Click, now, Some(date))
        .expect("reclick liked a1");
    assert_eq!(reclick_liked.read_state, "like");
    let cleared = svc
        .record_feedback("a1", PoolFeedbackEvent::ClearVote, now, Some(date))
        .expect("clear vote a1");
    assert_eq!(cleared.read_state, "read");
    assert_eq!(db.get_article("a1").unwrap().unwrap().read_state, "read");

    // 4. Desktop WidgetClick must remain strictly isolated and keep read_state = "unread".
    let wclick = svc
        .record_feedback("a_widget", PoolFeedbackEvent::WidgetClick, now, Some(date))
        .expect("widget click");
    assert_eq!(wclick.read_state, "unread");
    assert_eq!(db.get_article("a_widget").unwrap().unwrap().read_state, "unread");
}

#[test]
fn feed_article_projection_hydrates_clusters_rss_titles_tags_fallback_and_o1_query_count() {
    use ideadig_core::{RssSourceConfig, SourceRow, encode_rss_source_config};

    let (db, _model, svc) = new_service();
    let date = "2026-12-25";

    db.upsert_source(&SourceRow {
        id: "rss_a".to_owned(),
        kind: "rss".to_owned(),
        platform: "rss".to_owned(),
        config_json: encode_rss_source_config(&RssSourceConfig {
            title: "Feed Alpha".to_owned(),
            xml_url: "https://alpha.example/rss.xml".to_owned(),
            html_url: None,
            profile_route: None,
        }),
        cursor: None,
        etag: None,
        last_modified: None,
        last_sync_at: None,
        last_error: None,
    })
    .expect("seed rss_a");
    db.upsert_source(&SourceRow {
        id: "rss_b".to_owned(),
        kind: "rss".to_owned(),
        platform: "rss".to_owned(),
        config_json: encode_rss_source_config(&RssSourceConfig {
            title: "Feed Beta".to_owned(),
            xml_url: "https://beta.example/rss.xml".to_owned(),
            html_url: None,
            profile_route: None,
        }),
        cursor: None,
        etag: None,
        last_modified: None,
        last_sync_at: None,
        last_error: None,
    })
    .expect("seed rss_b");

    // Seed 50 RSS pool articles so limit=5 vs limit=50 verifies O(1) batched SQL queries.
    for i in 0..50 {
        let id = format!("p_{i:02}");
        db.upsert_article(&NewArticle {
            id: Some(id.clone()),
            source_id: Some("rss_a".to_owned()),
            external_id: id.clone(),
            canonical_url: format!("https://alpha.example/{id}"),
            title: format!("Deep Systems Essay {i}"),
            platform: "rss".to_owned(),
            raw_text: "A sufficiently long English article body explaining database batching and projection design in detail for reader translation eligibility.".to_owned(),
            full_text_fetched: true,
            feed_date: Some(date.to_owned()),
            in_pool: true,
            ..Default::default()
        })
        .expect("seed pool article");
        db.update_article_understanding(
            &id,
            &ArticleUnderstandingUpdate {
                tags_json: Some(r#"["TagFallback","Rust"]"#.to_owned()),
                features_json: if i == 0 {
                    Some(r#"{"topics":[],"keywords":["batch"],"claims":["O(1)"],"innovation":"SQL join"}"#.to_owned())
                } else {
                    Some(r#"{"topics":["Systems"]}"#.to_owned())
                },
                ..Default::default()
            },
        )
        .expect("understand");
        db.update_article_rerank(
            &id,
            &ArticleRerankUpdate {
                rank_score: 1.0 - (i as f64) * 0.01,
                ..Default::default()
            },
        )
        .expect("rerank");
    }

    // Add cluster sibling from rss_b attached to p_00.
    db.upsert_article(&NewArticle {
        id: Some("p_00_sib".to_owned()),
        source_id: Some("rss_b".to_owned()),
        external_id: "p_00_sib".to_owned(),
        canonical_url: "https://beta.example/p_00_sib".to_owned(),
        cluster_primary_id: Some("p_00".to_owned()),
        title: "Companion Coverage".to_owned(),
        platform: "rss".to_owned(),
        raw_text: "Companion article body".to_owned(),
        full_text_fetched: true,
        feed_date: Some(date.to_owned()),
        in_pool: false,
        ..Default::default()
    })
    .expect("seed sibling");

    let (page_5, count_5) = db
        .count_sql_statements(|| {
            FeedPoolAndFeedback::query_view(
                &db,
                &FeedViewQuery {
                    view: FeedView::Recommended,
                    feed_date: Some(date.to_owned()),
                    limit: 5,
                    ..Default::default()
                },
            )
            .expect("query 5")
        })
        .expect("count 5");
    let (page_50, count_50) = db
        .count_sql_statements(|| {
            FeedPoolAndFeedback::query_view(
                &db,
                &FeedViewQuery {
                    view: FeedView::Recommended,
                    feed_date: Some(date.to_owned()),
                    limit: 50,
                    ..Default::default()
                },
            )
            .expect("query 50")
        })
        .expect("count 50");

    assert_eq!(page_5.len(), 5);
    assert_eq!(page_50.len(), 50);
    assert_eq!(
        count_5, count_50,
        "query count must be O(1) independent of limit (limit=5: {count_5}, limit=50: {count_50})"
    );
    assert!(
        count_50 <= 4,
        "expected <= 4 queries (1 block_rules + 3 batched read queries), got {count_50}"
    );

    let first = &page_50[0];
    assert_eq!(first.article.id, "p_00");
    assert_eq!(first.source_title.as_deref(), Some("Feed Alpha"));
    assert_eq!(first.topics, vec!["TagFallback", "Rust"]);
    assert_eq!(first.keywords, vec!["batch"]);
    assert_eq!(first.claims, vec!["O(1)"]);
    assert_eq!(first.innovation.as_deref(), Some("SQL join"));
    assert!(first.can_translate);
    assert_eq!(first.cluster_related.len(), 1);
    assert_eq!(first.cluster_related[0].id, "p_00_sib");
    assert_eq!(first.cluster_related[0].source_title.as_deref(), Some("Feed Beta"));
    assert_eq!(first.cluster_sources, vec!["Feed Alpha", "Feed Beta"]);

    let detail = svc
        .get_article_projection("p_00")
        .expect("detail")
        .expect("exists");
    assert_eq!(detail.article.id, "p_00");
    assert_eq!(detail.cluster_sources, vec!["Feed Alpha", "Feed Beta"]);
    assert!(svc.get_article_projection("missing").expect("missing").is_none());
}

#[test]
fn record_feedback_with_pool_falls_back_to_article_feed_date_for_historical_reorder() {
    let (db, _model, svc) = new_service();
    let hist_date = "2026-12-20";
    let today_date = "2026-12-25";
    let now: DateTime<Utc> = "2026-12-25T10:00:00Z".parse().expect("now");

    seed_pool_article(
        &db,
        "h_1",
        "src_1",
        "rss",
        "Rust DB",
        "rust db notes",
        hist_date,
        &["rust", "db"],
        0.5,
        8.0,
        0.5,
        0.9,
        None,
        0.0,
    );
    seed_pool_article(
        &db,
        "h_2",
        "src_2",
        "rss",
        "AI LLM",
        "ai llm notes",
        hist_date,
        &["ai", "llm"],
        0.5,
        8.0,
        0.5,
        0.8,
        None,
        0.0,
    );
    seed_pool_article(
        &db,
        "t_1",
        "src_3",
        "rss",
        "Today AI",
        "ai llm today",
        today_date,
        &["ai", "llm"],
        0.5,
        8.0,
        0.5,
        0.9,
        None,
        0.0,
    );
    seed_pool_article(
        &db,
        "t_2",
        "src_4",
        "rss",
        "Today Rust",
        "rust db today",
        today_date,
        &["rust", "db"],
        0.5,
        8.0,
        0.5,
        0.8,
        None,
        0.0,
    );

    let (outcome, pool_opt) = svc
        .record_feedback_with_pool(
            "h_2",
            PoolFeedbackEvent::NotInterested { note: None },
            now,
            None,
        )
        .expect("record feedback with pool");

    assert!(outcome.recorded);
    assert!(outcome.reordered);
    assert_eq!(outcome.feed_date.as_deref(), Some(hist_date));
    let pool = pool_opt.expect("reordered historical pool must be returned");
    assert!(
        pool.iter().all(|p| p.article.feed_date.as_deref() == Some(hist_date)),
        "pool_date=None must reorder article.feed_date ({hist_date}), not today ({today_date})"
    );
    assert!(pool.iter().any(|p| p.article.id == "h_1"));
}

#[test]
fn downstream_effective_blocks_cover_d1_d2_d3_d7_d8() {
    use ideadig_core::{
        ListRssSourcesQuery, RssOverrideAction, RssSourceFilter, RssSourceTarget, RssTagEffect,
        SourceRow,
    };
    use ideadig_connectors::OpmlFeed;

    let (db, _model, _svc) = new_service();
    let date = "2026-12-26";

    // Seed enabled, silent, and tag-blocked RSS sources.
    db.import_user_opml(&[
        OpmlFeed {
            title: "Enabled Feed".to_owned(),
            xml_url: "https://en.example/rss.xml".to_owned(),
            html_url: None,
            category: Some("Keep".to_owned()),
        },
        OpmlFeed {
            title: "Silent Feed".to_owned(),
            xml_url: "https://si.example/rss.xml".to_owned(),
            html_url: None,
            category: Some("Quiet".to_owned()),
        },
        OpmlFeed {
            title: "Blocked Feed".to_owned(),
            xml_url: "https://bl.example/rss.xml".to_owned(),
            html_url: None,
            category: Some("Mute".to_owned()),
        },
    ])
    .expect("import feeds");
    let find_id = |sub: &str| -> String {
        db.list_rss_sources(&ListRssSourcesQuery {
            filter: RssSourceFilter {
                query: Some(sub.to_owned()),
                ..Default::default()
            },
            offset: 0,
            limit: 10,
        })
        .unwrap()
        .items[0]
            .id
            .clone()
    };
    let en_id = find_id("en.example");
    let si_id = find_id("si.example");
    let bl_id = find_id("bl.example");

    // Make Silent Feed silent (`Follow` + remove `来源/用户上传` enable rule, keep Enabled via single_allow).
    db.set_rss_tag_rule(ideadig_core::USER_UPLOADED_TAG, RssTagEffect::Neutral)
        .unwrap();
    db.set_rss_source_override(&RssSourceTarget::Ids(vec![en_id.clone()]), RssOverrideAction::Allow)
        .unwrap();
    db.set_rss_tag_rule("自定义/Mute", RssTagEffect::Blocked)
        .unwrap();

    // Seed primary visible article + secondary blocked cluster article + silent + D2 NULL source_id search article + D8 bookmark.
    seed_pool_article(&db, "art_en", &en_id, "rss", "Enabled Essay", "systems", date, &["ai"], 0.8, 8.0, 0.7, 0.9, None, 0.0);
    seed_pool_article(&db, "art_si", &si_id, "rss", "Silent Essay", "systems", date, &["ai"], 0.7, 7.0, 0.6, 0.8, None, 0.0);
    seed_pool_article(&db, "art_bl", &bl_id, "rss", "Blocked Essay", "spam", date, &["ai"], 0.9, 9.0, 0.8, 0.95, None, 0.0);
    db.upsert_article(&NewArticle {
        id: Some("art_bl_rel".to_owned()),
        source_id: Some(bl_id.clone()),
        external_id: "bl_rel".to_owned(),
        canonical_url: "https://bl.example/rel".to_owned(),
        cluster_primary_id: Some("art_en".to_owned()),
        title: "Blocked Related".to_owned(),
        platform: "rss".to_owned(),
        raw_text: "blocked related body".to_owned(),
        feed_date: Some(date.to_owned()),
        in_pool: false,
        ..Default::default()
    })
    .unwrap();
    db.upsert_article(&NewArticle {
        id: Some("art_hn_null".to_owned()),
        source_id: None,
        external_id: "hn_null".to_owned(),
        canonical_url: "https://news.ycombinator.com/item?id=1".to_owned(),
        title: "Active Search Null Source".to_owned(),
        platform: "hn".to_owned(),
        raw_text: "search body".to_owned(),
        feed_date: Some(date.to_owned()),
        in_pool: true,
        ..Default::default()
    })
    .unwrap();
    db.upsert_article(&NewArticle {
        id: Some("bm_from_bl".to_owned()),
        source_id: Some(bl_id.clone()),
        external_id: "bm_bl".to_owned(),
        canonical_url: "https://bl.example/bm".to_owned(),
        title: "Bookmarked From Blocked".to_owned(),
        platform: "twitter".to_owned(),
        raw_text: "saved bookmark body".to_owned(),
        feed_date: Some(date.to_owned()),
        is_bookmark: true,
        in_pool: false,
        ..Default::default()
    })
    .unwrap();

    // D1 + D2: query_view, list_rss_directory, sidebar_counts, cluster related, get_projection.
    let rec_ids: Vec<String> = FeedPoolAndFeedback::query_view(
        &db,
        &FeedViewQuery {
            view: FeedView::Recommended,
            feed_date: Some(date.to_owned()),
            limit: 50,
            ..Default::default()
        },
    )
    .unwrap()
    .into_iter()
    .map(|p| p.article.id)
    .collect();
    assert!(rec_ids.contains(&"art_en".to_owned()));
    assert!(rec_ids.contains(&"art_si".to_owned()));
    assert!(rec_ids.contains(&"art_hn_null".to_owned()), "D2 NULL source_id must remain visible");
    assert!(!rec_ids.contains(&"art_bl".to_owned()));

    let dir_ids: Vec<String> = db
        .list_rss_directory(date, None)
        .unwrap()
        .into_iter()
        .map(|r| r.id)
        .collect();
    assert!(dir_ids.contains(&"art_en".to_owned()));
    assert!(dir_ids.contains(&"art_si".to_owned()));
    assert!(!dir_ids.contains(&"art_bl".to_owned()));

    assert_eq!(db.sidebar_counts().unwrap().1, 3, "en + si + hn_null unread, excluding bl");
    assert!(
        db.list_cluster_related_articles_batch(&["art_en".to_owned()])
            .unwrap()
            .get("art_en")
            .is_none_or(|rows| rows.is_empty()),
        "blocked secondary coverage must be filtered out"
    );
    assert!(FeedPoolAndFeedback::get_projection(&db, "art_bl").unwrap().is_none());
    assert!(FeedPoolAndFeedback::get_projection(&db, "art_si").unwrap().is_some());

    // D7: quota rows exclude blocked sources so remaining quota recovers.
    let quota_before = db.list_recommended_quota_rows(date).unwrap().len();
    assert_eq!(quota_before, 3, "en + si + hn_null counted, bl excluded");
    db.set_rss_source_override(&RssSourceTarget::Ids(vec![en_id.clone()]), RssOverrideAction::Block)
        .unwrap();
    assert_eq!(db.list_recommended_quota_rows(date).unwrap().len(), 2);
    db.set_rss_source_override(&RssSourceTarget::Ids(vec![en_id.clone()]), RssOverrideAction::Allow)
        .unwrap();

    // D8: external bookmark from blocked source stays visible in Bookmarks view and detail projection.
    let bm_ids: Vec<String> = FeedPoolAndFeedback::query_view(
        &db,
        &FeedViewQuery {
            view: FeedView::Bookmarks,
            limit: 50,
            ..Default::default()
        },
    )
    .unwrap()
    .into_iter()
    .map(|p| p.article.id)
    .collect();
    assert!(bm_ids.contains(&"bm_from_bl".to_owned()));
    assert!(FeedPoolAndFeedback::get_projection(&db, "bm_from_bl").unwrap().is_some());

    // D3: >1000 newer articles from a blocked source must NOT starve older visible AllRss items.
    db.upsert_source(&SourceRow {
        id: "rss_flood".to_owned(),
        kind: "rss".to_owned(),
        platform: "rss".to_owned(),
        config_json: r#"{"title":"Flood","xml_url":"https://flood.example/rss.xml"}"#.to_owned(),
        cursor: None,
        etag: None,
        last_modified: None,
        last_sync_at: None,
        last_error: None,
    })
    .unwrap();
    db.set_rss_source_override(
        &RssSourceTarget::Ids(vec!["rss_flood".to_owned()]),
        RssOverrideAction::Block,
    )
    .unwrap();
    for i in 0..1050 {
        db.upsert_article(&NewArticle {
            id: Some(format!("flood_{i}")),
            source_id: Some("rss_flood".to_owned()),
            external_id: format!("fl_{i}"),
            canonical_url: format!("https://flood.example/{i}"),
            title: format!("Flood {i}"),
            platform: "rss".to_owned(),
            raw_text: "spam".to_owned(),
            fetched_at: Some("2026-12-31T00:00:00Z".to_owned()),
            feed_date: Some("2026-12-31".to_owned()),
            in_pool: false,
            ..Default::default()
        })
        .unwrap();
    }
    let all_rss_ids: Vec<String> = FeedPoolAndFeedback::query_view(
        &db,
        &FeedViewQuery {
            view: FeedView::AllRss,
            limit: 50,
            ..Default::default()
        },
    )
    .unwrap()
    .into_iter()
    .map(|p| p.article.id)
    .collect();
    assert!(all_rss_ids.contains(&"art_en".to_owned()), "D3 older visible RSS article must survive SQL pushdown");
}
