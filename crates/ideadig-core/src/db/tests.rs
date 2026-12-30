use std::collections::HashSet;

use chrono::{DateTime, Utc};
use rusqlite::Connection;

use super::*;

#[test]
fn test_translation_invalidated_only_when_raw_text_upgraded() {
    let db = Database::open_in_memory().expect("db");
    let id = db
        .upsert_feed_item(&NewFeedItem {
            external_id: "arxiv-1".to_owned(),
            canonical_url: "https://arxiv.org/abs/2612.00001".to_owned(),
            title: "Fast KV Cache Quantization".to_owned(),
            platform: "rss".to_owned(),
            raw_text: "Short abstract.".to_owned(),
            feed_date: Some("2026-12-21".to_owned()),
            ..Default::default()
        })
        .expect("insert")
        .item_id()
        .to_owned();

    assert!(
        db.update_feed_item_translation(
            &id,
            "Short abstract.",
            Some("快速 KV 缓存量化"),
            "简短摘要译文。",
        )
        .expect("save translation")
    );

    // Re-upserting identical raw_text keeps translated_title & translated_text intact.
    db.upsert_feed_item(&NewFeedItem {
        external_id: "arxiv-1".to_owned(),
        canonical_url: "https://arxiv.org/abs/2612.00001".to_owned(),
        title: "Fast KV Cache Quantization".to_owned(),
        platform: "rss".to_owned(),
        raw_text: "Short abstract.".to_owned(),
        feed_date: Some("2026-12-21".to_owned()),
        ..Default::default()
    })
    .expect("re-upsert same");
    let row = db.get_feed_item(&id).unwrap().unwrap();
    assert_eq!(row.translated_title.as_deref(), Some("快速 KV 缓存量化"));
    assert_eq!(row.translated_text.as_deref(), Some("简短摘要译文。"));

    // Upgrading raw_text via upsert_feed_item invalidates stale translated_text.
    db.upsert_feed_item(&NewFeedItem {
        external_id: "arxiv-1".to_owned(),
        canonical_url: "https://arxiv.org/abs/2612.00001".to_owned(),
        title: "Fast KV Cache Quantization".to_owned(),
        platform: "rss".to_owned(),
        raw_text: "Full paper text much longer than the short abstract.".to_owned(),
        full_text_fetched: true,
        feed_date: Some("2026-12-21".to_owned()),
        ..Default::default()
    })
    .expect("upsert upgrade");
    let row = db.get_feed_item(&id).unwrap().unwrap();
    assert_eq!(row.translated_title.as_deref(), Some("快速 KV 缓存量化"));
    assert_eq!(row.translated_text, None);

    // Stale translation write against outdated raw_text is discarded (returns Ok(false)).
    assert!(
        !db.update_feed_item_translation(
            &id,
            "Short abstract.",
            Some("过期标题"),
            "过期摘要译文。",
        )
        .expect("stale guard")
    );
    assert_eq!(db.get_feed_item(&id).unwrap().unwrap().translated_text, None);

    // Save full translation, then confirm update_feed_item_full_text invalidates only on change.
    assert!(
        db.update_feed_item_translation(
            &id,
            "Full paper text much longer than the short abstract.",
            None,
            "完整论文译文。",
        )
        .expect("save full translation")
    );
    db.update_feed_item_full_text(&id, "Full paper text much longer than the short abstract.")
        .expect("same full text");
    assert_eq!(
        db.get_feed_item(&id).unwrap().unwrap().translated_text.as_deref(),
        Some("完整论文译文。")
    );
    db.update_feed_item_full_text(
        &id,
        "Even newer full paper text with updated equations and benchmarks.",
    )
    .expect("changed full text");
    assert_eq!(db.get_feed_item(&id).unwrap().unwrap().translated_text, None);

    // Same check for upsert_raw_rss_batch.
    assert!(
        db.update_feed_item_translation(
            &id,
            "Even newer full paper text with updated equations and benchmarks.",
            None,
            "最新译文。",
        )
        .expect("save translation again")
    );
    db.upsert_raw_rss_batch(&[NewFeedItem {
        external_id: "arxiv-1".to_owned(),
        canonical_url: "https://arxiv.org/abs/2612.00001".to_owned(),
        title: "Fast KV Cache Quantization".to_owned(),
        platform: "rss".to_owned(),
        raw_text: "Even newer full paper text with updated equations and benchmarks."
            .to_owned(),
        feed_date: Some("2026-12-21".to_owned()),
        ..Default::default()
    }])
    .expect("batch same");
    assert_eq!(
        db.get_feed_item(&id).unwrap().unwrap().translated_text.as_deref(),
        Some("最新译文。")
    );
    db.upsert_raw_rss_batch(&[NewFeedItem {
        external_id: "arxiv-1".to_owned(),
        canonical_url: "https://arxiv.org/abs/2612.00001".to_owned(),
        title: "Fast KV Cache Quantization".to_owned(),
        platform: "rss".to_owned(),
        raw_text: "Expanded full paper text from RSS batch that is even longer than before."
            .to_owned(),
        feed_date: Some("2026-12-21".to_owned()),
        ..Default::default()
    }])
    .expect("batch upgrade");
    assert_eq!(db.get_feed_item(&id).unwrap().unwrap().translated_text, None);
}

#[test]
fn test_query_feed_preview_omits_translated_text_and_searches_translated_title() {
    let db = Database::open_in_memory().expect("db");
    let rss_id = db
        .upsert_feed_item(&NewFeedItem {
            external_id: "yt-1".to_owned(),
            canonical_url: "https://www.youtube.com/watch?v=abc12345678".to_owned(),
            title: "Building Fast Rust Audio Pipelines".to_owned(),
            platform: "rss".to_owned(),
            raw_text: "English transcript body".to_owned(),
            feed_date: Some("2026-12-21".to_owned()),
            is_recommended: Some(true),
            ..Default::default()
        })
        .expect("insert rss")
        .item_id()
        .to_owned();
    db.update_feed_item_translation(
        &rss_id,
        "English transcript body",
        Some("构建极速 Rust 音频流水线"),
        "完整中文转写译文正文",
    )
    .expect("translate rss");

    let bm_id = db
        .upsert_feed_item(&NewFeedItem {
            external_id: "tw-1".to_owned(),
            canonical_url: "https://x.com/user/status/999".to_owned(),
            title: "Thread on Agent Memory".to_owned(),
            platform: "twitter".to_owned(),
            raw_text: "English tweet thread".to_owned(),
            is_bookmark: true,
            ..Default::default()
        })
        .expect("insert bm")
        .item_id()
        .to_owned();
    db.update_feed_item_translation(
        &bm_id,
        "English tweet thread",
        Some("关于智能体记忆的长推"),
        "长推中文译文",
    )
    .expect("translate bm");

    // preview_only keeps translated_title but omits translated_text, while searching translated_title.
    let preview_rows = db
        .query_feed(&FeedFilter {
            preview_only: true,
            search_query: Some("极速 Rust 音频".to_owned()),
            ..Default::default()
        })
        .expect("query preview");
    assert_eq!(preview_rows.len(), 1);
    assert_eq!(
        preview_rows[0].translated_title.as_deref(),
        Some("构建极速 Rust 音频流水线")
    );
    assert_eq!(preview_rows[0].translated_text, None);

    // Full query returns translated_text and matches translated_text search.
    let full_rows = db
        .query_feed(&FeedFilter {
            preview_only: false,
            search_query: Some("完整中文转写译文".to_owned()),
            ..Default::default()
        })
        .expect("query full");
    assert_eq!(full_rows.len(), 1);
    assert_eq!(
        full_rows[0].translated_text.as_deref(),
        Some("完整中文转写译文正文")
    );

    // Directory & bookmark trees project and search translated_title.
    let rss_dir = db
        .list_rss_directory("2026-12-21", Some("音频流水线"))
        .expect("rss dir");
    assert_eq!(rss_dir.len(), 1);
    assert_eq!(
        rss_dir[0].translated_title.as_deref(),
        Some("构建极速 Rust 音频流水线")
    );

    let bm_tree = db
        .list_bookmark_tree(Some("智能体记忆"))
        .expect("bm tree");
    assert_eq!(bm_tree.len(), 1);
    assert_eq!(
        bm_tree[0].translated_title.as_deref(),
        Some("关于智能体记忆的长推")
    );
}

#[test]
fn test_list_rss_directory_includes_url_and_quiet_read_preserves_feedback() {
    let db = Database::open_in_memory().expect("db");
    let id = db
        .upsert_feed_item(&NewFeedItem {
            external_id: "rss-quiet-1".to_owned(),
            canonical_url: "https://example.com/post-1".to_owned(),
            title: "Quiet Read Test".to_owned(),
            platform: "rss".to_owned(),
            raw_text: "body".to_owned(),
            feed_date: Some("2026-12-21".to_owned()),
            ..Default::default()
        })
        .expect("insert")
        .item_id()
        .to_owned();

    let rows = db
        .list_rss_directory("2026-12-21", None)
        .expect("list_rss_directory");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].url, "https://example.com/post-1");

    assert!(
        db.mark_feed_item_read_if_unread(&id)
            .expect("first quiet read")
    );
    assert_eq!(
        db.get_feed_item(&id).unwrap().unwrap().read_state,
        "read"
    );
    assert!(
        !db.mark_feed_item_read_if_unread(&id)
            .expect("second quiet read")
    );

    db.update_feed_item_read_state(&id, "agreed")
        .expect("set agreed");
    assert!(
        !db.mark_feed_item_read_if_unread(&id)
            .expect("quiet read after agreed")
    );
    assert_eq!(
        db.get_feed_item(&id).unwrap().unwrap().read_state,
        "agreed"
    );

    let missing = db.mark_feed_item_read_if_unread("missing-id");
    assert!(matches!(missing, Err(CoreError::NotFound(_))));
}

#[test]
fn test_sidebar_counts_excludes_blocked_source_rules() {
    let db = Database::open_in_memory().expect("db");
    for (ext, src) in [("rss-allowed", "src_allowed"), ("rss-blocked", "src_blocked")] {
        db.upsert_feed_item(&NewFeedItem {
            source_id: Some(src.to_owned()),
            external_id: ext.to_owned(),
            canonical_url: format!("https://example.com/{ext}"),
            title: format!("Item {ext}"),
            platform: "rss".to_owned(),
            raw_text: "body".to_owned(),
            feed_date: Some("2026-12-21".to_owned()),
            is_recommended: Some(true),
            read_state: Some("unread".to_owned()),
            ..Default::default()
        })
        .expect("insert item");
    }
    assert_eq!(db.sidebar_counts().expect("counts before block").1, 2);

    db.add_block_rule("source", "src_blocked", None)
        .expect("add source block rule");
    assert_eq!(db.sidebar_counts().expect("counts after block").1, 1);
}

#[test]
fn test_list_rss_directory_returns_rank_score() {
    let db = Database::open_in_memory().expect("db");
    let high_id = db
        .upsert_feed_item(&NewFeedItem {
            external_id: "rss-rank-high".to_owned(),
            canonical_url: "https://example.com/rank-high".to_owned(),
            title: "High Score".to_owned(),
            platform: "rss".to_owned(),
            raw_text: "body".to_owned(),
            feed_date: Some("2026-12-21".to_owned()),
            ..Default::default()
        })
        .expect("insert high")
        .item_id()
        .to_owned();
    db.update_feed_item_rank(&high_id, 0.87)
        .expect("set high rank_score");

    let default_id = db
        .upsert_feed_item(&NewFeedItem {
            external_id: "rss-rank-default".to_owned(),
            canonical_url: "https://example.com/rank-default".to_owned(),
            title: "Default Score".to_owned(),
            platform: "rss".to_owned(),
            raw_text: "body".to_owned(),
            feed_date: Some("2026-12-21".to_owned()),
            ..Default::default()
        })
        .expect("insert default")
        .item_id()
        .to_owned();

    let rows = db
        .list_rss_directory("2026-12-21", None)
        .expect("list_rss_directory");
    assert_eq!(rows.len(), 2);
    let high = rows.iter().find(|r| r.id == high_id).expect("high row");
    let default = rows
        .iter()
        .find(|r| r.id == default_id)
        .expect("default row");
    assert!((high.rank_score - 0.87).abs() < 1e-9);
    assert!((default.rank_score - 0.0).abs() < 1e-9);
}

#[test]
fn test_clear_generated_profile_db_preserves_uploaded_and_bookmarks() {
    let db = Database::open_in_memory().expect("db");

    db.upsert_corpus_doc(&NewCorpusDoc {
        id: Some("doc_watched".to_owned()),
        path: "/tmp/watched/a.md".to_owned(),
        sha256: "sha_w".to_owned(),
        format: "markdown".to_owned(),
        origin: "watched_dir".to_owned(),
        title: "Watched Note".to_owned(),
        extracted_text: "watched content".to_owned(),
        word_count: 2,
        ingested_at: None,
        status: Some("active".to_owned()),
    })
    .expect("watched doc");
    db.upsert_corpus_doc(&NewCorpusDoc {
        id: Some("doc_uploaded".to_owned()),
        path: "/tmp/uploads/b.md".to_owned(),
        sha256: "sha_u".to_owned(),
        format: "markdown".to_owned(),
        origin: "uploaded".to_owned(),
        title: "Uploaded Essay".to_owned(),
        extracted_text: "uploaded content".to_owned(),
        word_count: 2,
        ingested_at: None,
        status: Some("active".to_owned()),
    })
    .expect("uploaded doc");

    let bm_id = db
        .upsert_feed_item(&NewFeedItem {
            external_id: "bm-1".to_owned(),
            canonical_url: "https://x.com/u/status/1".to_owned(),
            title: "Saved Tweet".to_owned(),
            platform: "twitter".to_owned(),
            raw_text: "bookmark body".to_owned(),
            is_bookmark: true,
            ..Default::default()
        })
        .expect("bookmark")
        .item_id()
        .to_owned();

    db.record_feedback(&NewFeedbackEvent {
        id: None,
        item_id: bm_id.clone(),
        action: "agreed".to_owned(),
        matched_node: None,
        author_key: None,
        created_at: None,
        wiki_synced: true,
    })
    .expect("feedback");

    db.insert_profile_suggestion(&NewProfileSuggestion {
        id: None,
        kind: "stance".to_owned(),
        payload_json: "{}".to_owned(),
        source_ref: "wiki".to_owned(),
        created_at: None,
    })
    .expect("suggestion");

    db.upsert_job_run(&JobRunRow {
        id: "cs_1".to_owned(),
        job_kind: "cold_start".to_owned(),
        checkpoint_json: None,
        started_at: Utc::now().to_rfc3339(),
        finished_at: None,
        status: "running".to_owned(),
        stats_json: None,
        error_summary: None,
    })
    .expect("cs job");
    db.upsert_job_run(&JobRunRow {
        id: "sync_1".to_owned(),
        job_kind: "daily_sync".to_owned(),
        checkpoint_json: None,
        started_at: Utc::now().to_rfc3339(),
        finished_at: None,
        status: "running".to_owned(),
        stats_json: None,
        error_summary: None,
    })
    .expect("sync job");

    // Cancel running daily_sync jobs first and verify status/error_summary.
    let cancelled = db
        .cancel_running_job_runs_by_kind("daily_sync", "用户手动中断")
        .expect("cancel");
    assert_eq!(cancelled, 1);
    let sync_job = db.get_latest_job_run("daily_sync").unwrap().unwrap();
    assert_eq!(sync_job.status, "cancelled");
    assert_eq!(sync_job.error_summary.as_deref(), Some("用户手动中断"));

    // Clear generated profile DB state.
    let deleted = db.clear_generated_profile_db_state().expect("clear");
    assert_eq!(deleted, 1);

    let docs = db.list_corpus_docs(None).expect("list docs");
    assert_eq!(docs.len(), 1);
    assert_eq!(docs[0].id, "doc_uploaded");
    assert_eq!(docs[0].origin, "uploaded");

    assert!(db.get_feed_item(&bm_id).unwrap().is_some());
    assert!(db.list_profile_suggestions(None).unwrap().is_empty());
    assert!(db.list_job_runs(Some("cold_start"), 10).unwrap().is_empty());
    assert_eq!(db.list_job_runs(Some("daily_sync"), 10).unwrap().len(), 1);
    let events = db.list_feedback_events(Some(&bm_id), 10).unwrap();
    assert_eq!(events.len(), 1);
    assert!(!events[0].wiki_synced);
}

#[test]
fn test_initial_active_search_flag_and_clear_preservation() {
    // Brand-new empty DB starts with initial 30d window not yet completed.
    let fresh = Database::open_in_memory().expect("fresh db");
    assert!(!fresh.has_completed_initial_active_search().expect("flag"));

    // Mark completed, then clear active search items: flag must persist.
    fresh
        .upsert_feed_item(&NewFeedItem {
            external_id: "hn_1".to_owned(),
            canonical_url: "https://example.com/hn-1".to_owned(),
            title: "Initial search hit".to_owned(),
            platform: "hackernews".to_owned(),
            raw_text: "body".to_owned(),
            ..Default::default()
        })
        .expect("insert hn");
    fresh
        .mark_initial_active_search_completed()
        .expect("mark done");
    assert!(fresh.has_completed_initial_active_search().expect("flag"));
    assert_eq!(fresh.clear_fetched_active_search_items().expect("clear"), 1);
    assert!(
        fresh.has_completed_initial_active_search().expect("flag"),
        "clearing fetched active search items must preserve initial 30d flag"
    );
}

#[test]
fn test_prune_expired_unread_active_search_items_retention() {
    let db = Database::open_in_memory().expect("db");
    let now = DateTime::parse_from_rfc3339("2026-12-22T12:00:00Z")
        .expect("now")
        .with_timezone(&Utc);
    let old_ts = (now - chrono::Duration::days(8)).to_rfc3339();
    let fresh_ts = (now - chrono::Duration::days(6)).to_rfc3339();

    let expired_unread_id = db
        .upsert_feed_item(&NewFeedItem {
            external_id: "exp_1".to_owned(),
            canonical_url: "https://example.com/exp-unread".to_owned(),
            title: "Expired unread search".to_owned(),
            platform: "hackernews".to_owned(),
            fetched_at: Some(old_ts.clone()),
            read_state: Some("unread".to_owned()),
            ..Default::default()
        })
        .expect("insert")
        .item_id()
        .to_owned();
    db.upsert_embeddings_batch(
        "blink-multilingual-64M-int8",
        &[(
            format!("feed:{expired_unread_id}"),
            "hash1".to_owned(),
            vec![0.1_f32, 0.2_f32],
        )],
    )
    .expect("embed");

    let expired_read_id = db
        .upsert_feed_item(&NewFeedItem {
            external_id: "exp_read".to_owned(),
            canonical_url: "https://example.com/exp-read".to_owned(),
            title: "Expired read search".to_owned(),
            platform: "reddit".to_owned(),
            fetched_at: Some(old_ts.clone()),
            read_state: Some("read".to_owned()),
            ..Default::default()
        })
        .expect("insert")
        .item_id()
        .to_owned();

    let expired_fb_id = db
        .upsert_feed_item(&NewFeedItem {
            external_id: "exp_fb".to_owned(),
            canonical_url: "https://example.com/exp-fb".to_owned(),
            title: "Expired feedback search".to_owned(),
            platform: "arxiv".to_owned(),
            fetched_at: Some(old_ts.clone()),
            read_state: Some("unread".to_owned()),
            ..Default::default()
        })
        .expect("insert")
        .item_id()
        .to_owned();
    db.record_feedback(&NewFeedbackEvent {
        id: None,
        item_id: expired_fb_id.clone(),
        action: "agreed".to_owned(),
        matched_node: None,
        author_key: None,
        created_at: None,
        wiki_synced: false,
    })
    .expect("feedback");

    let fresh_unread_id = db
        .upsert_feed_item(&NewFeedItem {
            external_id: "fresh_1".to_owned(),
            canonical_url: "https://example.com/fresh-unread".to_owned(),
            title: "Fresh unread search".to_owned(),
            platform: "youtube".to_owned(),
            fetched_at: Some(fresh_ts),
            read_state: Some("unread".to_owned()),
            ..Default::default()
        })
        .expect("insert")
        .item_id()
        .to_owned();

    let old_rss_id = db
        .upsert_feed_item(&NewFeedItem {
            external_id: "rss_old".to_owned(),
            canonical_url: "https://example.com/rss-old".to_owned(),
            title: "Old unread RSS".to_owned(),
            platform: "rss".to_owned(),
            fetched_at: Some(old_ts.clone()),
            read_state: Some("unread".to_owned()),
            ..Default::default()
        })
        .expect("insert")
        .item_id()
        .to_owned();

    let old_bm_id = db
        .upsert_feed_item(&NewFeedItem {
            external_id: "bm_old".to_owned(),
            canonical_url: "https://example.com/bm-old".to_owned(),
            title: "Old unread bookmark".to_owned(),
            platform: "twitter".to_owned(),
            fetched_at: Some(old_ts),
            read_state: Some("unread".to_owned()),
            is_bookmark: true,
            ..Default::default()
        })
        .expect("insert")
        .item_id()
        .to_owned();

    let pruned = db
        .prune_expired_unread_active_search_items(now)
        .expect("prune");
    assert_eq!(pruned, 1);

    assert!(db.get_feed_item(&expired_unread_id).unwrap().is_none());
    assert!(db.get_feed_item(&expired_read_id).unwrap().is_some());
    assert!(db.get_feed_item(&expired_fb_id).unwrap().is_some());
    assert!(db.get_feed_item(&fresh_unread_id).unwrap().is_some());
    assert!(db.get_feed_item(&old_rss_id).unwrap().is_some());
    assert!(db.get_feed_item(&old_bm_id).unwrap().is_some());

    let emb = db
        .get_embeddings_batch(
            "blink-multilingual-64M-int8",
            &[format!("feed:{expired_unread_id}")],
        )
        .expect("get emb");
    assert!(emb.is_empty(), "deleted item embedding must be cleaned up");

    let snapshots = db
        .list_cross_day_dedup_snapshots("2026-12-01", 10)
        .expect("snapshots");
    let snap_ids: HashSet<String> = snapshots.into_iter().map(|s| s.0).collect();
    assert!(!snap_ids.contains(&expired_unread_id));
    assert!(snap_ids.contains(&expired_read_id));
    assert!(snap_ids.contains(&expired_fb_id));
    assert!(snap_ids.contains(&fresh_unread_id));
    assert!(snap_ids.contains(&old_rss_id));
    assert!(!snap_ids.contains(&old_bm_id));
}

#[test]
fn test_query_feed_merge_retained_active_search_and_exclude_platform() {
    let db = Database::open_in_memory().expect("db");
    db.upsert_feed_item(&NewFeedItem {
        external_id: "rss_y".to_owned(),
        canonical_url: "https://example.com/rss-y".to_owned(),
        title: "Yesterday RSS".to_owned(),
        platform: "rss".to_owned(),
        feed_date: Some("2026-12-21".to_owned()),
        ..Default::default()
    })
    .expect("insert");
    db.upsert_feed_item(&NewFeedItem {
        external_id: "rss_t".to_owned(),
        canonical_url: "https://example.com/rss-t".to_owned(),
        title: "Today RSS".to_owned(),
        platform: "rss".to_owned(),
        feed_date: Some("2026-12-22".to_owned()),
        ..Default::default()
    })
    .expect("insert");
    db.upsert_feed_item(&NewFeedItem {
        external_id: "hn_y".to_owned(),
        canonical_url: "https://example.com/hn-y".to_owned(),
        title: "Yesterday HN".to_owned(),
        platform: "hackernews".to_owned(),
        feed_date: Some("2026-12-21".to_owned()),
        ..Default::default()
    })
    .expect("insert");
    db.upsert_feed_item(&NewFeedItem {
        external_id: "tw_t".to_owned(),
        canonical_url: "https://example.com/tw-t".to_owned(),
        title: "Today Twitter".to_owned(),
        platform: "twitter".to_owned(),
        feed_date: Some("2026-12-22".to_owned()),
        ..Default::default()
    })
    .expect("insert");

    // Strict date view (merge_retained_active_search = false)
    let strict = db
        .query_feed(&FeedFilter {
            feed_date: Some("2026-12-22".to_owned()),
            ..Default::default()
        })
        .expect("strict query");
    let strict_ids: HashSet<&str> = strict.iter().map(|r| r.external_id.as_str()).collect();
    assert_eq!(strict_ids, HashSet::from(["rss_t", "tw_t"]));

    // Merged view (merge_retained_active_search = true)
    let merged = db
        .query_feed(&FeedFilter {
            feed_date: Some("2026-12-22".to_owned()),
            merge_retained_active_search: true,
            ..Default::default()
        })
        .expect("merged query");
    let merged_ids: HashSet<&str> = merged.iter().map(|r| r.external_id.as_str()).collect();
    assert_eq!(merged_ids, HashSet::from(["rss_t", "hn_y", "tw_t"]));

    // Active-search-only via exclude_platform = "rss"
    let non_rss = db
        .query_feed(&FeedFilter {
            feed_date: Some("2026-12-22".to_owned()),
            merge_retained_active_search: true,
            exclude_platform: Some("rss".to_owned()),
            ..Default::default()
        })
        .expect("exclude rss query");
    let non_rss_ids: HashSet<&str> = non_rss.iter().map(|r| r.external_id.as_str()).collect();
    assert_eq!(non_rss_ids, HashSet::from(["hn_y", "tw_t"]));
}

#[test]
fn test_widget_clicked_isolated_from_read_state_and_pruning_and_em_cleanup() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("widget_clicked.db");
    let now = DateTime::parse_from_rfc3339("2026-12-22T12:00:00Z")
        .expect("now")
        .with_timezone(&Utc);
    let old_ts = (now - chrono::Duration::days(10)).to_rfc3339();

    let (rss_id, search_id) = {
        let db = Database::open(&db_path).expect("open db");
        let rss_id = db
            .upsert_feed_item(&NewFeedItem {
                external_id: "rss_w".to_owned(),
                canonical_url: "https://example.com/rss-w".to_owned(),
                title: "Widget RSS".to_owned(),
                platform: "rss".to_owned(),
                feed_date: Some("2026-12-22".to_owned()),
                read_state: Some("unread".to_owned()),
                ..Default::default()
            })
            .expect("insert rss")
            .item_id()
            .to_owned();
        let search_id = db
            .upsert_feed_item(&NewFeedItem {
                external_id: "zh_w".to_owned(),
                canonical_url: "https://zhihu.com/question/1".to_owned(),
                title: "Widget Zhihu".to_owned(),
                author: Some("<em>Ai</em>虎哥".to_owned()),
                platform: "zhihu".to_owned(),
                fetched_at: Some(old_ts),
                feed_date: Some("2026-12-12".to_owned()),
                read_state: Some("unread".to_owned()),
                ..Default::default()
            })
            .expect("insert zhihu")
            .item_id()
            .to_owned();
        (rss_id, search_id)
    };

    // Re-open keeps author unmodified (legacy `<em>` repair stripped from storage).
    let db = Database::open(&db_path).expect("reopen");
    let search_before = db.get_feed_item(&search_id).expect("get").expect("exists");
    assert_eq!(search_before.author.as_deref(), Some("<em>Ai</em>虎哥"));
    assert!(!search_before.widget_clicked);
    assert_eq!(search_before.read_state, "unread");

    assert!(db.mark_feed_item_widget_clicked(&rss_id).expect("click rss"));
    assert!(!db.mark_feed_item_widget_clicked(&rss_id).expect("re-click rss"));
    assert!(db.mark_feed_item_widget_clicked(&search_id).expect("click search"));
    assert!(db.mark_feed_item_widget_clicked("missing_id").is_err());

    let rss_after = db.get_feed_item(&rss_id).expect("get rss").expect("exists");
    assert!(rss_after.widget_clicked);
    assert_eq!(rss_after.read_state, "unread");

    let dir_rows = db.list_rss_directory("2026-12-22", None).expect("dir");
    assert_eq!(dir_rows.len(), 1);
    assert!(dir_rows[0].widget_clicked);
    assert_eq!(dir_rows[0].read_state, "unread");

    // Re-upsert must preserve widget_clicked.
    db.upsert_feed_item(&NewFeedItem {
        external_id: "zh_w".to_owned(),
        canonical_url: "https://zhihu.com/question/1".to_owned(),
        title: "Widget Zhihu".to_owned(),
        platform: "zhihu".to_owned(),
        raw_text: "longer updated body".to_owned(),
        ..Default::default()
    })
    .expect("re-upsert");

    let search_after = db.get_feed_item(&search_id).expect("get").expect("exists");
    assert!(search_after.widget_clicked);
    assert_eq!(search_after.read_state, "unread");

    // Widget-clicked active-search item older than 7d must survive pruning.
    let pruned = db
        .prune_expired_unread_active_search_items(now)
        .expect("prune");
    assert_eq!(pruned, 0);
    assert!(db.get_feed_item(&search_id).expect("get").is_some());
}

#[test]
fn test_deferred_initial_active_search_30d_survives_db_reopen() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("deferred.db");
    {
        let db = Database::open(&db_path).expect("open");
        db.defer_initial_active_search_completed()
            .expect("defer flag");
        db.upsert_feed_item(&NewFeedItem {
            external_id: "hn_only_1".to_owned(),
            canonical_url: "https://news.ycombinator.com/item?id=1".to_owned(),
            title: "HN item while Chrome offline".to_owned(),
            platform: "hackernews".to_owned(),
            raw_text: "body".to_owned(),
            ..Default::default()
        })
        .expect("insert hn");
        assert!(!db.has_completed_initial_active_search().expect("still false"));
    }
    let reopened = Database::open(&db_path).expect("reopen");
    assert!(
        !reopened
            .has_completed_initial_active_search()
            .expect("reopened still false"),
        "deferred '0' flag must survive DB reopen migration"
    );
    // Once completed, deferring must not revert '1' back to '0'.
    reopened
        .mark_initial_active_search_completed()
        .expect("mark done");
    reopened
        .defer_initial_active_search_completed()
        .expect("defer after done");
    assert!(
        reopened
            .has_completed_initial_active_search()
            .expect("remains true")
    );
}

#[test]
fn test_interest_inputs_dirty_defaults_true_and_tracks_latest_started_at_across_all_statuses() {
    let db = Database::open_in_memory().expect("db");
    assert!(db.is_interest_inputs_dirty().expect("missing defaults true"));
    db.set_interest_inputs_dirty(false).expect("set false");
    assert!(!db.is_interest_inputs_dirty().expect("is false"));
    db.set_interest_inputs_dirty(true).expect("set true");
    assert!(db.is_interest_inputs_dirty().expect("is true"));

    let statuses = [
        ("r1", "completed", "2026-12-22T01:00:00Z"),
        ("r2", "running", "2026-12-22T02:00:00Z"),
        ("r3", "failed", "2026-12-22T03:00:00Z"),
        ("r4", "cancelled", "2026-12-22T04:00:00Z"),
    ];
    for (id, status, started_at) in statuses {
        db.upsert_job_run(&JobRunRow {
            id: id.to_owned(),
            job_kind: "active_search".to_owned(),
            checkpoint_json: None,
            started_at: started_at.to_owned(),
            finished_at: None,
            status: status.to_owned(),
            stats_json: None,
            error_summary: None,
        })
        .expect("upsert run");
    }
    let latest = db
        .latest_track_run_timestamp("active_search")
        .expect("latest")
        .expect("some timestamp");
    assert_eq!(latest.to_rfc3339(), "2026-12-22T04:00:00+00:00");
    assert_eq!(
        db.fail_running_job_runs_by_kind("active_search", "boom")
            .expect("fail running"),
        1
    );
    let r2 = db
        .list_job_runs(Some("active_search"), 10)
        .expect("list")
        .into_iter()
        .find(|r| r.id == "r2")
        .expect("r2");
    assert_eq!(r2.status, "failed");
    assert_eq!(r2.error_summary.as_deref(), Some("boom"));
    assert!(r2.finished_at.is_some());
}

#[test]
fn test_content_profile_columns_idempotent_migration() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let db_path = tmp.path().join("legacy_profile_cols.db");
    {
        let conn = Connection::open(&db_path).expect("open raw");
        conn.execute_batch(
            "CREATE TABLE feed_items (
                id TEXT PRIMARY KEY,
                source_id TEXT,
                external_id TEXT NOT NULL,
                canonical_url TEXT NOT NULL UNIQUE,
                cluster_id TEXT,
                title TEXT NOT NULL,
                author TEXT,
                platform TEXT NOT NULL,
                published_at TEXT,
                fetched_at TEXT NOT NULL,
                raw_text TEXT NOT NULL,
                full_text_fetched INTEGER NOT NULL DEFAULT 0,
                summary_md TEXT,
                recommend_reason TEXT,
                methodology_notes_json TEXT,
                jev_relevant REAL,
                jev_info_gain REAL,
                jev_matched_node TEXT,
                jev_novel_signal REAL,
                jev_degraded INTEGER NOT NULL DEFAULT 0,
                rank_score REAL NOT NULL DEFAULT 0.0,
                is_bookmark INTEGER NOT NULL DEFAULT 0,
                read_state TEXT NOT NULL DEFAULT 'unread'
            );",
        )
        .expect("create legacy table");
    }

    let expected = [
        "profile_id",
        "profile_score",
        "profile_reason",
        "tags_json",
        "enrichment_blocks_json",
        "summary_one_liner",
    ];
    for _ in 0..2 {
        let db = Database::open(&db_path).expect("reopen migrated");
        let conn = db.lock_conn().expect("lock");
        let mut stmt = conn.prepare("PRAGMA table_info(feed_items)").expect("pragma");
        let cols: HashSet<String> = stmt
            .query_map([], |r| r.get::<_, String>(1))
            .expect("cols")
            .filter_map(std::result::Result::ok)
            .collect();
        for col in expected {
            assert!(cols.contains(col), "missing column {col}");
        }
    }
}

#[test]
fn test_update_feed_item_enrichment_profile_fields_coalesce() {
    let db = Database::open_in_memory().expect("db");
    let id = db
        .upsert_feed_item(&NewFeedItem {
            external_id: "p1".to_owned(),
            canonical_url: "https://example.com/p1".to_owned(),
            title: "Profile test".to_owned(),
            platform: "rss".to_owned(),
            feed_date: Some("2026-12-24".to_owned()),
            ..Default::default()
        })
        .expect("upsert")
        .item_id()
        .to_owned();

    db.update_feed_item_enrichment(
        &id,
        &FeedEnrichmentUpdate {
            profile_id: Some("tech-blog".to_owned()),
            profile_score: Some(8.5),
            profile_reason: Some("深度工程复盘".to_owned()),
            tags_json: Some(r#"["rust","sqlite"]"#.to_owned()),
            enrichment_blocks_json: Some(r#"{"blocks":[{"id":"summary"}]}"#.to_owned()),
            summary_one_liner: Some("一句话摘要".to_owned()),
            ..Default::default()
        },
    )
    .expect("update all");

    db.update_feed_item_enrichment(
        &id,
        &FeedEnrichmentUpdate {
            profile_score: Some(9.0),
            ..Default::default()
        },
    )
    .expect("partial update");

    let full = db.get_feed_item(&id).expect("get").expect("row");
    assert_eq!(full.profile_id.as_deref(), Some("tech-blog"));
    assert_eq!(full.profile_score, Some(9.0));
    assert_eq!(full.profile_reason.as_deref(), Some("深度工程复盘"));
    assert_eq!(full.tags_json.as_deref(), Some(r#"["rust","sqlite"]"#));
    assert_eq!(
        full.enrichment_blocks_json.as_deref(),
        Some(r#"{"blocks":[{"id":"summary"}]}"#)
    );
    assert_eq!(full.summary_one_liner.as_deref(), Some("一句话摘要"));

    let preview = db
        .query_feed(&FeedFilter {
            preview_only: true,
            feed_date: Some("2026-12-24".to_owned()),
            ..Default::default()
        })
        .expect("preview");
    assert_eq!(preview.len(), 1);
    assert_eq!(preview[0].profile_id.as_deref(), Some("tech-blog"));
    assert!(preview[0].enrichment_blocks_json.is_none());
}

#[test]
fn test_list_cross_day_dedup_snapshots_filters_recommended_and_date() {
    let db = Database::open_in_memory().expect("db");
    let rec_in_range = db
        .upsert_feed_item(&NewFeedItem {
            external_id: "r1".to_owned(),
            canonical_url: "https://example.com/r1".to_owned(),
            title: "Recommended RSS".to_owned(),
            platform: "rss".to_owned(),
            is_recommended: Some(true),
            feed_date: Some("2026-12-20".to_owned()),
            ..Default::default()
        })
        .expect("r1")
        .item_id()
        .to_owned();
    let unrec_in_range = db
        .upsert_feed_item(&NewFeedItem {
            external_id: "r2".to_owned(),
            canonical_url: "https://example.com/r2".to_owned(),
            title: "Unrecommended RSS".to_owned(),
            platform: "rss".to_owned(),
            is_recommended: Some(false),
            feed_date: Some("2026-12-21".to_owned()),
            ..Default::default()
        })
        .expect("r2")
        .item_id()
        .to_owned();
    let rec_old = db
        .upsert_feed_item(&NewFeedItem {
            external_id: "r3".to_owned(),
            canonical_url: "https://example.com/r3".to_owned(),
            title: "Old RSS".to_owned(),
            platform: "rss".to_owned(),
            is_recommended: Some(true),
            feed_date: Some("2026-12-10".to_owned()),
            ..Default::default()
        })
        .expect("r3")
        .item_id()
        .to_owned();
    let bm = db
        .upsert_feed_item(&NewFeedItem {
            external_id: "bm1".to_owned(),
            canonical_url: "https://example.com/bm1".to_owned(),
            title: "Bookmark".to_owned(),
            platform: "twitter".to_owned(),
            is_bookmark: true,
            is_recommended: Some(true),
            feed_date: Some("2026-12-22".to_owned()),
            ..Default::default()
        })
        .expect("bm1")
        .item_id()
        .to_owned();

    let ids: HashSet<String> = db
        .list_cross_day_dedup_snapshots("2026-12-15", 50)
        .expect("snaps")
        .into_iter()
        .map(|r| r.0)
        .collect();
    assert!(ids.contains(&rec_in_range));
    assert!(!ids.contains(&unrec_in_range));
    assert!(!ids.contains(&rec_old));
    assert!(!ids.contains(&bm));
}

#[test]
fn test_commit_daily_quota_selection_atomic() {
    let db = Database::open_in_memory().expect("db");
    let existing = db
        .upsert_feed_item(&NewFeedItem {
            source_id: Some("src-1".to_owned()),
            external_id: "q0".to_owned(),
            canonical_url: "https://example.com/q0".to_owned(),
            title: "Already selected".to_owned(),
            platform: "rss".to_owned(),
            is_recommended: Some(true),
            feed_date: Some("2026-12-24".to_owned()),
            matched_node: Some("node-a".to_owned()),
            ..Default::default()
        })
        .expect("q0")
        .item_id()
        .to_owned();
    db.update_feed_item_enrichment(
        &existing,
        &FeedEnrichmentUpdate {
            profile_id: Some("tech-news".to_owned()),
            tags_json: Some(r#"["ai"]"#.to_owned()),
            ..Default::default()
        },
    )
    .expect("enrich q0");

    let cand1 = db
        .upsert_feed_item(&NewFeedItem {
            external_id: "q1".to_owned(),
            canonical_url: "https://example.com/q1".to_owned(),
            title: "Candidate 1".to_owned(),
            platform: "rss".to_owned(),
            is_recommended: Some(false),
            feed_date: Some("2026-12-24".to_owned()),
            ..Default::default()
        })
        .expect("q1")
        .item_id()
        .to_owned();
    let cand2 = db
        .upsert_feed_item(&NewFeedItem {
            external_id: "q2".to_owned(),
            canonical_url: "https://example.com/q2".to_owned(),
            title: "Candidate 2".to_owned(),
            platform: "hackernews".to_owned(),
            is_recommended: Some(false),
            feed_date: Some("2026-12-24".to_owned()),
            ..Default::default()
        })
        .expect("q2")
        .item_id()
        .to_owned();

    let selected = db
        .commit_daily_pool_selection("2026-12-24", |rows| {
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].profile_id.as_deref(), Some("tech-news"));
            assert_eq!(rows[0].matched_node.as_deref(), Some("node-a"));
            assert_eq!(rows[0].source_id.as_deref(), Some("src-1"));
            vec![cand1.clone()]
        })
        .expect("commit");
    assert_eq!(selected, vec![cand1.clone()]);
    assert!(db.get_feed_item(&cand1).unwrap().unwrap().is_recommended);
    assert!(!db.get_feed_item(&cand2).unwrap().unwrap().is_recommended);

    let updated_rows = db
        .list_recommended_quota_rows("2026-12-24")
        .expect("quota rows");
    assert_eq!(updated_rows.len(), 2);
}

#[test]
fn test_list_history_candidates_filters_and_coalesces_text() {
    let db = Database::open_in_memory().expect("db");
    let id_old_rec = db
        .upsert_feed_item(&NewFeedItem {
            external_id: "h1".to_owned(),
            canonical_url: "https://example.com/h1".to_owned(),
            title: "Older recommended".to_owned(),
            platform: "rss".to_owned(),
            raw_text: "raw fallback".to_owned(),
            summary_md: Some("summary md fallback".to_owned()),
            is_recommended: Some(true),
            feed_date: Some("2026-12-20".to_owned()),
            ..Default::default()
        })
        .expect("h1")
        .item_id()
        .to_owned();
    db.update_feed_item_enrichment(
        &id_old_rec,
        &FeedEnrichmentUpdate {
            summary_one_liner: Some("one liner wins".to_owned()),
            ..Default::default()
        },
    )
    .expect("enrich h1");

    db.upsert_feed_item(&NewFeedItem {
        external_id: "h2".to_owned(),
        canonical_url: "https://example.com/h2".to_owned(),
        title: "Same day".to_owned(),
        platform: "rss".to_owned(),
        is_recommended: Some(true),
        feed_date: Some("2026-12-24".to_owned()),
        ..Default::default()
    })
    .expect("h2");
    db.upsert_feed_item(&NewFeedItem {
        external_id: "h3".to_owned(),
        canonical_url: "https://example.com/self".to_owned(),
        title: "Excluded URL".to_owned(),
        platform: "rss".to_owned(),
        is_recommended: Some(true),
        feed_date: Some("2026-12-22".to_owned()),
        ..Default::default()
    })
    .expect("h3");
    db.upsert_feed_item(&NewFeedItem {
        external_id: "h4".to_owned(),
        canonical_url: "https://example.com/h4".to_owned(),
        title: "Unrecommended".to_owned(),
        platform: "rss".to_owned(),
        is_recommended: Some(false),
        feed_date: Some("2026-12-22".to_owned()),
        ..Default::default()
    })
    .expect("h4");

    let rows = db
        .list_history_candidates("2026-12-24", "2026-12-15", "https://example.com/self", 10)
        .expect("history");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, id_old_rec);
    assert_eq!(rows[0].text, "one liner wins");
}
