use std::collections::HashSet;

use ideadig_core::{
    AppPaths, ContentProfileCatalog, Database, ListRssSourcesQuery, RssOverrideAction,
    RssSourceFilter, RssSourceReason, RssSourceStatus, RssSourceTarget, RssTagEffect, SourceRow,
    USER_UPLOADED_TAG, rss_url_key,
};
use rusqlite::{Connection, params};

fn open_temp_db() -> (tempfile::TempDir, Database, std::path::PathBuf) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::new(tmp.path());
    paths.ensure_dirs().expect("ensure_dirs");
    let db_path = paths.db_path();
    let db = Database::open(&db_path).expect("open db");
    (tmp, db, db_path)
}

fn seed_rss(db: &Database, id: &str, title: &str, xml_url: &str) {
    db.upsert_source(&SourceRow {
        id: id.to_owned(),
        kind: "rss".to_owned(),
        platform: "rss".to_owned(),
        config_json: serde_json::json!({
            "title": title,
            "xml_url": xml_url,
        })
        .to_string(),
        cursor: None,
        etag: None,
        last_modified: None,
        last_sync_at: None,
        last_error: None,
    })
    .expect("seed rss");
}

fn add_tag(db_path: &std::path::Path, source_id: &str, tag: &str, origin: &str) {
    let conn = Connection::open(db_path).expect("open raw");
    conn.execute(
        "INSERT OR IGNORE INTO rss_source_tags (source_id, tag, origin) VALUES (?1, ?2, ?3)",
        params![source_id, tag, origin],
    )
    .expect("insert tag");
}

fn add_exempt(db_path: &std::path::Path, source_id: &str, tag: &str) {
    let conn = Connection::open(db_path).expect("open raw");
    conn.execute(
        "INSERT OR IGNORE INTO rss_allow_overrides (source_id, tag) VALUES (?1, ?2)",
        params![source_id, tag],
    )
    .expect("insert override");
}

fn get_source(db: &Database, id: &str) -> ideadig_core::RssSourceRecord {
    db.list_rss_sources(&ListRssSourcesQuery {
        filter: RssSourceFilter::default(),
        offset: 0,
        limit: 200,
    })
    .expect("list")
    .items
    .into_iter()
    .find(|r| r.id == id)
    .expect("source present")
}

#[test]
fn rss_url_key_normalization_matrix() {
    let base = rss_url_key("https://example.com/Feed?b=2&a=1").expect("base");
    assert_eq!(base, "https://example.com/Feed?b=2&a=1");

    // Equal cases: scheme http/https, host case, default ports 80/443, trailing slash, fragment.
    assert_eq!(
        rss_url_key("  http://EXAMPLE.COM:80/Feed/?b=2&a=1#section  "),
        Some(base.clone())
    );
    assert_eq!(
        rss_url_key("https://example.com:443/Feed///?b=2&a=1#top"),
        Some(base.clone())
    );
    assert_eq!(
        rss_url_key("http://example.com/"),
        rss_url_key("https://example.com")
    );
    assert_eq!(
        rss_url_key("https://example.com:8443/feed/"),
        Some("https://example.com:8443/feed".to_owned())
    );

    // Distinct cases: path case, www., query order, channel_id.
    assert_ne!(
        rss_url_key("https://example.com/feed?b=2&a=1"),
        Some(base.clone())
    );
    assert_ne!(
        rss_url_key("https://www.example.com/Feed?b=2&a=1"),
        Some(base.clone())
    );
    assert_ne!(
        rss_url_key("https://example.com/Feed?a=1&b=2"),
        Some(base)
    );
    assert_ne!(
        rss_url_key("https://www.youtube.com/feeds/videos.xml?channel_id=AAA"),
        rss_url_key("https://www.youtube.com/feeds/videos.xml?channel_id=BBB")
    );
    // Cross-scheme non-default ports are distinct from scheme-default ports.
    assert_ne!(
        rss_url_key("https://example.com:80/feed"),
        rss_url_key("https://example.com/feed")
    );
    assert_ne!(
        rss_url_key("http://example.com:443/feed"),
        rss_url_key("http://example.com/feed")
    );
    assert_eq!(
        rss_url_key("https://example.com:80/feed"),
        Some("https://example.com:80/feed".to_owned())
    );
    assert_eq!(
        rss_url_key("http://example.com:443/feed"),
        Some("https://example.com:443/feed".to_owned())
    );

    // Invalid / unsupported schemes -> None.
    assert_eq!(rss_url_key("ftp://example.com/feed.xml"), None);
    assert_eq!(rss_url_key(""), None);
    assert_eq!(rss_url_key("   "), None);
    assert_eq!(rss_url_key("not a url"), None);
}

#[test]
fn rule_engine_priority_matrix_r1_to_r10() {
    let (_tmp, db, db_path) = open_temp_db();

    // R10 on empty DB: 来源/用户上传 always present with count 0, toggleable; unknown tag rejected.
    let ov0 = db.get_rss_overview().expect("empty overview");
    assert_eq!(ov0.total, 0);
    let user_tag = ov0
        .tags
        .iter()
        .find(|t| t.tag == USER_UPLOADED_TAG)
        .expect("来源/用户上传 always present");
    assert_eq!(user_tag.total, 0);
    assert_eq!(user_tag.effect, RssTagEffect::Enabled);
    db.set_rss_tag_rule(USER_UPLOADED_TAG, RssTagEffect::Blocked)
        .expect("block user tag on empty db");
    db.set_rss_tag_rule(USER_UPLOADED_TAG, RssTagEffect::Neutral)
        .expect("neutral user tag on empty db");
    db.set_rss_tag_rule(USER_UPLOADED_TAG, RssTagEffect::Enabled)
        .expect("re-enable user tag on empty db");
    assert!(
        db.set_rss_tag_rule("主题/不存在", RssTagEffect::Blocked)
            .is_err()
    );

    // Seed sources for R1..R6 & R8.
    for id in ["r1", "r2", "r3", "r4", "r5", "r6", "r8a", "r8b"] {
        let url = if id.starts_with("r8") {
            format!("https://wechat2rss.bestblogs.dev/{id}.xml")
        } else {
            format!("https://{id}.example/feed.xml")
        };
        seed_rss(&db, id, &format!("Title {id}"), &url);
    }

    for id in ["r1", "r2", "r3", "r4", "r5"] {
        add_tag(&db_path, id, "主题/AI", "builtin");
    }
    for id in ["r1", "r2", "r3", "r4"] {
        add_tag(&db_path, id, "平台/公众号", "builtin");
    }
    add_tag(&db_path, "r4", "平台/推特", "builtin");

    db.set_rss_tag_rule("主题/AI", RssTagEffect::Enabled).unwrap();
    db.set_rss_tag_rule("平台/公众号", RssTagEffect::Blocked).unwrap();
    db.set_rss_tag_rule("平台/推特", RssTagEffect::Blocked).unwrap();

    // R1: single_block + tag='' allow + blocked tag + enabled tag -> single_block
    db.set_rss_source_override(&RssSourceTarget::Ids(vec!["r1".into()]), RssOverrideAction::Allow)
        .unwrap();
    db.set_rss_source_override(&RssSourceTarget::Ids(vec!["r1".into()]), RssOverrideAction::Block)
        .unwrap();
    let r1 = get_source(&db, "r1");
    assert_eq!((r1.status, r1.reason), (RssSourceStatus::Blocked, RssSourceReason::SingleBlock));
    assert!(r1.matched_tags.is_empty());

    // R2: single_allow + blocked tag + enabled tag -> single_allow
    db.set_rss_source_override(&RssSourceTarget::Ids(vec!["r2".into()]), RssOverrideAction::Allow)
        .unwrap();
    let r2 = get_source(&db, "r2");
    assert_eq!((r2.status, r2.reason), (RssSourceStatus::Enabled, RssSourceReason::SingleAllow));
    assert!(r2.matched_tags.is_empty());

    // R3: all matched blocked tags exempted -> upload_allow
    add_exempt(&db_path, "r3", "平台/公众号");
    let r3 = get_source(&db, "r3");
    assert_eq!((r3.status, r3.reason), (RssSourceStatus::Enabled, RssSourceReason::UploadAllow));
    assert!(r3.matched_tags.is_empty());

    // R4: partial exemption -> blocked_tag, matched_tags lists only unexempted blocked tag
    add_exempt(&db_path, "r4", "平台/公众号");
    let r4 = get_source(&db, "r4");
    assert_eq!((r4.status, r4.reason), (RssSourceStatus::Blocked, RssSourceReason::BlockedTag));
    assert_eq!(r4.matched_tags, vec!["平台/推特".to_owned()]);

    // R5: enabled tag only -> enabled_tag
    let r5 = get_source(&db, "r5");
    assert_eq!((r5.status, r5.reason), (RssSourceStatus::Enabled, RssSourceReason::EnabledTag));
    assert_eq!(r5.matched_tags, vec!["主题/AI".to_owned()]);

    // R6: no matching rule -> default_silent
    let r6 = get_source(&db, "r6");
    assert_eq!((r6.status, r6.reason), (RssSourceStatus::Silent, RssSourceReason::DefaultSilent));
    assert!(r6.matched_tags.is_empty());

    // R7: single_allow -> reader block -> undo restores single_allow
    let rule = db.add_block_rule("source", "r2", Some("Title r2")).unwrap();
    assert_eq!(get_source(&db, "r2").reason, RssSourceReason::SingleBlock);
    assert!(db.remove_block_rule(&rule.id).unwrap());
    assert_eq!(get_source(&db, "r2").reason, RssSourceReason::SingleAllow);

    // R8: two sources sharing host wechat2rss.bestblogs.dev; block one, other unaffected
    db.set_rss_source_override(&RssSourceTarget::Ids(vec!["r8a".into()]), RssOverrideAction::Block)
        .unwrap();
    assert_eq!(get_source(&db, "r8a").status, RssSourceStatus::Blocked);
    assert_eq!(get_source(&db, "r8b").status, RssSourceStatus::Silent);

    // R9: block_rules(source) referencing non-existent source_id stays in load_effective_block_sets
    db.add_block_rule("source", "rss_deleted_ghost", Some("Ghost")).unwrap();
    let ((blocked_sources, _), stmt_count) = db
        .count_sql_statements(|| db.load_effective_block_sets().expect("block sets"))
        .expect("count sql");
    assert_eq!(stmt_count, 1, "load_effective_block_sets must execute 1 SQL statement");
    let expected_blocked: HashSet<String> = ["r1", "r4", "r8a", "rss_deleted_ghost"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    assert_eq!(blocked_sources, expected_blocked);
}

#[test]
fn list_filter_bulk_override_and_route_validation() {
    let (tmp, db, db_path) = open_temp_db();
    let paths = AppPaths::new(tmp.path());
    let catalog = ContentProfileCatalog::load(paths, None).expect("catalog");

    for i in 0..6 {
        let id = format!("f_{i}");
        seed_rss(&db, &id, &format!("Feed {i}"), &format!("https://f{i}.example/rss.xml"));
        if i % 2 == 0 {
            add_tag(&db_path, &id, "主题/AI", "builtin");
        } else {
            add_tag(&db_path, &id, "主题/编程", "builtin");
        }
        if i < 4 {
            add_tag(&db_path, &id, "语言/英文", "builtin");
        } else {
            add_tag(&db_path, &id, "语言/中文", "builtin");
        }
    }

    // Intra-dimension OR + cross-dimension AND + pagination total independent of limit/offset.
    let filter = RssSourceFilter {
        query: Some("feed".to_owned()),
        tags: vec!["主题/AI".into(), "主题/编程".into(), "语言/英文".into()],
        status: Some(RssSourceStatus::Silent),
    };
    let page = db
        .list_rss_sources(&ListRssSourcesQuery {
            filter: filter.clone(),
            offset: 1,
            limit: 2,
        })
        .expect("list page");
    assert_eq!(page.total, 4);
    assert_eq!(page.items.len(), 2);
    assert_eq!(page.items[0].id, "f_1");
    assert_eq!(page.items[1].id, "f_2");

    // expected_count mismatch aborts with zero writes.
    assert!(
        db.set_rss_source_override(
            &RssSourceTarget::Filter {
                filter: filter.clone(),
                expected_count: 99,
            },
            RssOverrideAction::Allow,
        )
        .is_err()
    );
    assert_eq!(db.count_enabled_rss_sources().unwrap(), 0);

    // Filter bulk with status condition acts on ALL matching rows across pages without dropping mid-tx.
    let affected = db
        .set_rss_source_override(
            &RssSourceTarget::Filter {
                filter,
                expected_count: 4,
            },
            RssOverrideAction::Allow,
        )
        .expect("bulk allow");
    assert_eq!(affected, 4);
    assert_eq!(db.count_enabled_rss_sources().unwrap(), 4);

    // set_rss_source_route rejects unknown profile_route and preserves valid route.
    assert!(
        db.set_rss_source_route("f_0", Some("nonexistent-profile"), &catalog)
            .is_err()
    );
    db.set_rss_source_route("f_0", Some("tech-news"), &catalog)
        .expect("set valid route");
    assert_eq!(get_source(&db, "f_0").profile_route.as_deref(), Some("tech-news"));
    db.set_rss_source_route("f_0", None, &catalog)
        .expect("clear route");
    assert_eq!(get_source(&db, "f_0").profile_route, None);
}

fn opml_doc(outlines: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<opml version="2.0">
  <head><title>Test</title></head>
  <body>
{outlines}
  </body>
</opml>"#
    )
}

#[test]
fn builtin_opml_sync_matrix_s1_to_s7() {
    use ideadig_core::{BuiltinSyncOutcome, NewFeedItem, STARTER_BUNDLE_TAG};

    let (tmp, db, db_path) = open_temp_db();
    let catalog = ContentProfileCatalog::load(AppPaths::new(tmp.path()), None).expect("catalog");

    let bundle_v1 = opml_doc(
        r#"    <outline text="A" title="Alpha Old" xmlUrl="https://alpha.example/feed.xml" category="合集/精选入门包,主题/AI" />
    <outline text="Del" title="Drop Me" xmlUrl="https://drop.example/feed.xml" category="主题/AI" />
    <outline text="Art" title="Has Article" xmlUrl="https://art.example/feed.xml" category="主题/AI" />
    <outline text="Usr" title="Has User Tag" xmlUrl="https://usr.example/feed.xml" category="主题/AI" />
    <outline text="Blk" title="Has Block" xmlUrl="https://blk.example/feed.xml" category="主题/AI" />
    <outline text="Alw" title="Has Allow" xmlUrl="https://alw.example/feed.xml" category="主题/AI" />
    <outline text="Rte" title="Has Route" xmlUrl="https://rte.example/feed.xml" category="主题/AI" />"#,
    );

    // First sync inserts all 7.
    let first = db.sync_builtin_opml(&bundle_v1).expect("sync v1");
    assert_eq!(
        first,
        BuiltinSyncOutcome::Synced {
            inserted: 7,
            updated: 0,
            retained: 0,
            deleted: 0,
        }
    );

    // S1: Identical XML returns Unchanged with zero SQL write statements (1 read query).
    let (second, stmt_count) = db
        .count_sql_statements(|| db.sync_builtin_opml(&bundle_v1).expect("sync v1 again"))
        .expect("count sql");
    assert_eq!(second, BuiltinSyncOutcome::Unchanged);
    assert_eq!(stmt_count, 1, "Unchanged sync should only read app_meta hash");

    // Look up IDs by URL.
    let id_of = |url: &str| -> String {
        db.list_rss_sources(&ListRssSourcesQuery {
            filter: RssSourceFilter {
                query: Some(url.to_owned()),
                ..Default::default()
            },
            offset: 0,
            limit: 10,
        })
        .unwrap()
        .items
        .into_iter()
        .find(|r| r.xml_url == url)
        .unwrap()
        .id
    };

    let alpha_id = id_of("https://alpha.example/feed.xml");
    let art_id = id_of("https://art.example/feed.xml");
    let usr_id = id_of("https://usr.example/feed.xml");
    let blk_id = id_of("https://blk.example/feed.xml");
    let alw_id = id_of("https://alw.example/feed.xml");
    let rte_id = id_of("https://rte.example/feed.xml");
    let drop_id = id_of("https://drop.example/feed.xml");

    // Prepare S2: set user_title_set=1 on Alpha (with text equal to old builtin title),
    // add user tag, set route, and override.
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute(
            "UPDATE sources SET user_title_set = 1 WHERE id = ?1",
            params![&alpha_id],
        )
        .unwrap();
    }
    add_tag(&db_path, &alpha_id, "自定义/MyAlpha", "user");
    db.set_rss_source_route(&alpha_id, Some("tech-news"), &catalog)
        .unwrap();
    db.set_rss_source_override(
        &RssSourceTarget::Ids(vec![alpha_id.clone()]),
        RssOverrideAction::Allow,
    )
    .unwrap();

    // Prepare S3 retention cases: one distinct reason per source.
    db.upsert_feed_item(&NewFeedItem {
        source_id: Some(art_id.clone()),
        platform: "rss".to_owned(),
        external_id: "e1".to_owned(),
        canonical_url: "https://art.example/1".to_owned(),
        title: "Saved Art".to_owned(),
        raw_text: "body".to_owned(),
        ..Default::default()
    })
    .unwrap();
    add_tag(&db_path, &usr_id, USER_UPLOADED_TAG, "user");
    db.set_rss_source_override(
        &RssSourceTarget::Ids(vec![blk_id.clone()]),
        RssOverrideAction::Block,
    )
    .unwrap();
    db.set_rss_source_override(
        &RssSourceTarget::Ids(vec![alw_id.clone()]),
        RssOverrideAction::Allow,
    )
    .unwrap();
    db.set_rss_source_route(&rte_id, Some("hardware"), &catalog)
        .unwrap();

    // Prepare S7: block a tag before sync introduces a new source with that tag.
    db.set_rss_tag_rule("主题/AI", RssTagEffect::Blocked)
        .unwrap();

    let bundle_v2 = opml_doc(
        r#"    <outline text="A" title="Alpha Renamed" xmlUrl="https://alpha.example/feed.xml" category="合集/精选入门包,主题/编程" />
    <outline text="N" title="New Blocked" xmlUrl="https://new.example/feed.xml" category="主题/AI" />"#,
    );
    let sync2 = db.sync_builtin_opml(&bundle_v2).expect("sync v2");
    assert_eq!(
        sync2,
        BuiltinSyncOutcome::Synced {
            inserted: 1,
            updated: 1,
            retained: 5,
            deleted: 1,
        }
    );

    // S2 assertions: Alpha keeps user title ("Alpha Old"), user tag, route, override; builtin tags updated.
    let alpha = get_source(&db, &alpha_id);
    assert_eq!(alpha.title, "Alpha Old");
    assert_eq!(alpha.profile_route.as_deref(), Some("tech-news"));
    assert_eq!(alpha.reason, RssSourceReason::SingleAllow);
    assert!(alpha.tags.contains(&"自定义/MyAlpha".to_owned()));
    assert!(alpha.tags.contains(&"主题/编程".to_owned()));
    assert!(!alpha.tags.contains(&"主题/AI".to_owned()));
    assert!(alpha.is_builtin);

    // S3 assertions: drop_id deleted; all 5 retained with is_builtin=false and tags intact.
    let all_ids: HashSet<String> = db
        .list_rss_sources(&ListRssSourcesQuery {
            filter: RssSourceFilter::default(),
            offset: 0,
            limit: 50,
        })
        .unwrap()
        .items
        .into_iter()
        .map(|r| r.id)
        .collect();
    assert!(!all_ids.contains(&drop_id));
    for rid in [&art_id, &usr_id, &blk_id, &alw_id, &rte_id] {
        let rec = get_source(&db, rid);
        assert!(!rec.is_builtin, "retained source {rid} must clear builtin_title");
        assert!(rec.tags.contains(&"主题/AI".to_owned()), "retained source {rid} keeps tags");
    }
    assert_eq!(get_source(&db, &blk_id).reason, RssSourceReason::SingleBlock);
    assert_eq!(get_source(&db, &alw_id).reason, RssSourceReason::SingleAllow);
    assert_eq!(get_source(&db, &rte_id).profile_route.as_deref(), Some("hardware"));

    // S7: newly inserted source carrying blocked tag evaluates immediately to blocked_tag.
    let new_id = id_of("https://new.example/feed.xml");
    assert_eq!(get_source(&db, &new_id).reason, RssSourceReason::BlockedTag);

    // S4: previously retained source reappears -> reuses same ID and restores is_builtin=true.
    let bundle_v3 = opml_doc(
        r#"    <outline text="A" title="Alpha Renamed" xmlUrl="https://alpha.example/feed.xml" category="合集/精选入门包,主题/编程" />
    <outline text="Art" title="Has Article Restored" xmlUrl="https://art.example/feed.xml" category="主题/编程" />"#,
    );
    db.sync_builtin_opml(&bundle_v3).expect("sync v3");
    let art_restored = get_source(&db, &art_id);
    assert!(art_restored.is_builtin);
    assert_eq!(art_restored.title, "Has Article Restored");
    assert!(art_restored.tags.contains(&"主题/编程".to_owned()));

    // S5: empty, malformed, and truncated XML leave rows & hash intact.
    let hash_before: String = Connection::open(&db_path)
        .unwrap()
        .query_row(
            "SELECT value FROM app_meta WHERE key = 'builtin_opml_sha256'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let count_before = db.get_rss_overview().unwrap().total;
    assert!(db.sync_builtin_opml(&opml_doc("")).is_err());
    assert!(db.sync_builtin_opml("<opml><broken").is_err());
    assert!(
        db.sync_builtin_opml(
            r#"<?xml version="1.0"?><opml version="2.0"><body><outline text="X" xmlUrl="https://x.example/f.xml"/>"#
        )
        .is_err()
    );
    let hash_after: String = Connection::open(&db_path)
        .unwrap()
        .query_row(
            "SELECT value FROM app_meta WHERE key = 'builtin_opml_sha256'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(hash_after, hash_before);
    assert_eq!(db.get_rss_overview().unwrap().total, count_before);

    // S6: upgraded v2 DB runs first builtin sync -> newly inserted starter sources stay silent.
    let upg_path = tmp.path().join("s6_upg.db");
    {
        let conn = Connection::open(&upg_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE platform_search_usage (
                platform TEXT NOT NULL, hour_bucket TEXT NOT NULL,
                search_count INTEGER NOT NULL DEFAULT 0, last_search_at TEXT,
                PRIMARY KEY (platform, hour_bucket)
            );
            INSERT INTO platform_search_usage VALUES ('hn','2026-12-20T10',1,'2026-12-20T10:00:00Z');",
        )
        .unwrap();
    }
    let upg_db = Database::open(&upg_path).unwrap();
    let s6_xml = opml_doc(&format!(
        r#"    <outline text="S" title="Starter" xmlUrl="https://starter.example/feed.xml" category="{STARTER_BUNDLE_TAG}" />"#
    ));
    upg_db.sync_builtin_opml(&s6_xml).unwrap();
    let s6_items = upg_db
        .list_rss_sources(&ListRssSourcesQuery {
            filter: RssSourceFilter::default(),
            offset: 0,
            limit: 10,
        })
        .unwrap()
        .items;
    assert_eq!(s6_items.len(), 1);
    assert_eq!(s6_items[0].reason, RssSourceReason::DefaultSilent);
}

#[test]
fn user_opml_upload_merge_exemptions_and_delete_revert_u1_to_u14() {
    use ideadig_connectors::OpmlFeed;
    use ideadig_core::{NewFeedItem, RssDeleteOutcome};

    let (tmp, db, db_path) = open_temp_db();
    let catalog = ContentProfileCatalog::load(AppPaths::new(tmp.path()), None).expect("catalog");

    let bundle = opml_doc(
        r#"    <outline text="B1" title="Builtin One" xmlUrl="https://b1.example/feed.xml" category="平台/微信公众号" />
    <outline text="B2" title="Builtin Two" xmlUrl="https://b2.example/feed.xml" category="平台/微信公众号" />
    <outline text="B3" title="Builtin Pure" xmlUrl="https://b3.example/feed.xml" category="主题/AI" />"#,
    );
    db.sync_builtin_opml(&bundle).unwrap();
    db.set_rss_tag_rule("平台/微信公众号", RssTagEffect::Blocked)
        .unwrap();

    let find_id = |url_sub: &str| -> String {
        db.list_rss_sources(&ListRssSourcesQuery {
            filter: RssSourceFilter {
                query: Some(url_sub.to_owned()),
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
    let b1_id = find_id("b1.example");
    let b2_id = find_id("b2.example");
    let b3_id = find_id("b3.example");

    // Pre-block B2 individually for U7.
    db.set_rss_source_override(
        &RssSourceTarget::Ids(vec![b2_id.clone()]),
        RssOverrideAction::Block,
    )
    .unwrap();

    // U1 + U2 (placeholder title preserves builtin title) + U3 (auto_allowed) + U7 (still_blocked) + U9 (forged dim).
    let upload1 = vec![
        OpmlFeed {
            title: "Empty Attr".to_owned(),
            xml_url: "".to_owned(),
            html_url: None,
            category: None,
        },
        OpmlFeed {
            title: "http://b1.example/feed.xml/".to_owned(), // placeholder == xml_url
            xml_url: "http://b1.example/feed.xml/".to_owned(),
            html_url: None,
            category: Some("合集/精选入门包, /MyGroup".to_owned()),
        },
        OpmlFeed {
            title: "User B2".to_owned(),
            xml_url: "https://b2.example/feed.xml".to_owned(),
            html_url: None,
            category: None,
        },
        OpmlFeed {
            title: "Bad".to_owned(),
            xml_url: "ftp://invalid.example/rss".to_owned(),
            html_url: None,
            category: None,
        },
    ];
    let s1 = db.import_user_opml(&upload1).expect("import 1");
    assert_eq!(s1.added, 0);
    assert_eq!(s1.merged, 2);
    assert_eq!(s1.already_uploaded, 0);
    assert_eq!(s1.invalid, 2);
    assert_eq!(s1.auto_allowed, 1);
    assert_eq!(s1.still_blocked, 1);
    assert_eq!(s1.silent, 0);
    assert_eq!(s1.total_sources, 3);

    let b1 = get_source(&db, &b1_id);
    assert_eq!(b1.title, "Builtin One"); // U2 placeholder kept builtin title
    assert_eq!(b1.reason, RssSourceReason::UploadAllow); // U3
    assert!(b1.tags.contains(&"自定义/合集/精选入门包".to_owned())); // U9
    assert!(!b1.tags.contains(&"合集/精选入门包".to_owned()));
    assert!(b1.tags.contains(&"自定义/MyGroup".to_owned()));
    assert!(b1.is_user_uploaded && b1.is_builtin);

    let b2 = get_source(&db, &b2_id);
    assert_eq!(b2.title, "User B2"); // U2 non-empty title wins
    assert_eq!(b2.reason, RssSourceReason::SingleBlock); // U7

    // U4: block 来源/用户上传 -> blocked_tag; unblock -> restores upload_allow.
    db.set_rss_tag_rule(USER_UPLOADED_TAG, RssTagEffect::Blocked)
        .unwrap();
    assert_eq!(get_source(&db, &b1_id).reason, RssSourceReason::BlockedTag);
    db.set_rss_tag_rule(USER_UPLOADED_TAG, RssTagEffect::Enabled)
        .unwrap();
    assert_eq!(get_source(&db, &b1_id).reason, RssSourceReason::UploadAllow);

    // U6: re-setting already-blocked tag (no-op) keeps upload_allow.
    db.set_rss_tag_rule("平台/微信公众号", RssTagEffect::Blocked)
        .unwrap();
    assert_eq!(get_source(&db, &b1_id).reason, RssSourceReason::UploadAllow);

    // U13: re-upload adds another blocked tag -> blocked_tag & still_blocked=1.
    add_tag(&db_path, &b3_id, "主题/AI", "builtin");
    db.set_rss_tag_rule("主题/AI", RssTagEffect::Blocked).unwrap();
    let s_u13 = db
        .import_user_opml(&[OpmlFeed {
            title: "".to_owned(),
            xml_url: "https://b1.example/feed.xml".to_owned(),
            html_url: None,
            category: Some("CustomBlock".to_owned()),
        }])
        .unwrap();
    assert_eq!(s_u13.already_uploaded, 1);
    let _ = s_u13;
    db.set_rss_tag_rule("自定义/CustomBlock", RssTagEffect::Blocked)
        .unwrap();
    let s_u13b = db
        .import_user_opml(&[OpmlFeed {
            title: "".to_owned(),
            xml_url: "https://b1.example/feed.xml".to_owned(),
            html_url: None,
            category: Some("CustomBlock".to_owned()),
        }])
        .unwrap();
    assert_eq!(s_u13b.already_uploaded, 1);
    assert_eq!(s_u13b.still_blocked, 1);
    assert_eq!(get_source(&db, &b1_id).reason, RssSourceReason::BlockedTag);
    db.set_rss_tag_rule("自定义/CustomBlock", RssTagEffect::Neutral)
        .unwrap();
    assert_eq!(get_source(&db, &b1_id).reason, RssSourceReason::UploadAllow);

    // U14 + U8: unblock tag clears exemption (default_silent since no enabled tag matches);
    // re-uploading same file does NOT recreate exemption; re-blocking tag yields blocked_tag.
    db.set_rss_tag_rule("平台/微信公众号", RssTagEffect::Neutral)
        .unwrap();
    assert_eq!(get_source(&db, &b1_id).reason, RssSourceReason::EnabledTag);
    let s_u8 = db
        .import_user_opml(&[OpmlFeed {
            title: "".to_owned(),
            xml_url: "https://b1.example/feed.xml".to_owned(),
            html_url: None,
            category: None,
        }])
        .unwrap();
    assert_eq!(s_u8.already_uploaded, 1);
    assert_eq!(s_u8.auto_allowed, 0);
    db.set_rss_tag_rule("平台/微信公众号", RssTagEffect::Blocked)
        .unwrap();
    assert_eq!(get_source(&db, &b1_id).reason, RssSourceReason::BlockedTag);

    // U5: single_allow beats tag blocks.
    db.set_rss_source_override(
        &RssSourceTarget::Ids(vec![b1_id.clone()]),
        RssOverrideAction::Allow,
    )
    .unwrap();
    assert_eq!(get_source(&db, &b1_id).reason, RssSourceReason::SingleAllow);
    db.set_rss_tag_rule("自定义/MyGroup", RssTagEffect::Blocked)
        .unwrap();
    assert_eq!(get_source(&db, &b1_id).reason, RssSourceReason::SingleAllow);

    // U10: deleting pure builtin fails with zero DB changes.
    assert!(db.delete_rss_source(&b3_id).is_err());
    assert_eq!(get_source(&db, &b3_id).id, b3_id);

    // U11: reverting fused source restores builtin title & drops user tags/auto-allow,
    // keeping profile_route, single_allow/single_block, and feed_items.
    db.set_rss_source_route(&b2_id, Some("tech-news"), &catalog)
        .unwrap();
    let b2_art_id = db
        .upsert_feed_item(&NewFeedItem {
            source_id: Some(b2_id.clone()),
            platform: "rss".to_owned(),
            external_id: "b2_1".to_owned(),
            canonical_url: "https://b2.example/1".to_owned(),
            title: "B2 Art".to_owned(),
            raw_text: "body".to_owned(),
            ..Default::default()
        })
        .unwrap()
        .item_id()
        .to_owned();
    assert_eq!(db.delete_rss_source(&b2_id).unwrap(), RssDeleteOutcome::Reverted);
    let b2_rev = get_source(&db, &b2_id);
    assert_eq!(b2_rev.title, "Builtin Two");
    assert!(!b2_rev.is_user_uploaded);
    assert!(b2_rev.is_builtin);
    assert_eq!(b2_rev.profile_route.as_deref(), Some("tech-news"));
    assert_eq!(b2_rev.reason, RssSourceReason::SingleBlock);
    assert!(db.get_feed_item(&b2_art_id).unwrap().is_some());
    let b2_auto_left: i64 = Connection::open(&db_path)
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM rss_allow_overrides WHERE source_id = ?1 AND tag <> ''",
            params![&b2_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(b2_auto_left, 0);

    // Revert b1 too to verify single_allow (`tag = ''`) survives revert.
    assert_eq!(db.delete_rss_source(&b1_id).unwrap(), RssDeleteOutcome::Reverted);
    let b1_rev = get_source(&db, &b1_id);
    assert_eq!(b1_rev.title, "Builtin One");
    assert!(!b1_rev.is_user_uploaded);
    assert_eq!(b1_rev.reason, RssSourceReason::SingleAllow);

    // U12: deleting a tag-blocked user source solidifies block_rules(source) so even
    // subsequently inserted articles stay blocked until the block rule is removed.
    let s_u12 = db
        .import_user_opml(&[OpmlFeed {
            title: "Pure User Blocked".to_owned(),
            xml_url: "https://pure.example/feed.xml".to_owned(),
            html_url: None,
            category: Some("MyGroup".to_owned()),
        }])
        .unwrap();
    assert_eq!(s_u12.added, 1);
    assert_eq!(s_u12.auto_allowed, 1);
    let pure_id = find_id("pure.example");
    // Remove exemption by unblocking/reblocking 自定义/MyGroup so it is blocked_tag.
    db.set_rss_tag_rule("自定义/MyGroup", RssTagEffect::Neutral).unwrap();
    db.set_rss_tag_rule("自定义/MyGroup", RssTagEffect::Blocked).unwrap();
    assert_eq!(get_source(&db, &pure_id).reason, RssSourceReason::BlockedTag);
    assert_eq!(db.delete_rss_source(&pure_id).unwrap(), RssDeleteOutcome::Deleted);
    let (blocked_after_del, _) = db.load_effective_block_sets().unwrap();
    assert!(blocked_after_del.contains(&pure_id));
    let rules = db.list_block_rules(Some("source")).unwrap();
    let rule = rules.into_iter().find(|r| r.value == pure_id).unwrap();
    db.remove_block_rule(&rule.id).unwrap();
    let (blocked_after_unblock, _) = db.load_effective_block_sets().unwrap();
    assert!(!blocked_after_unblock.contains(&pure_id));
}
