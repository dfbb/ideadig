use std::fs;

use ideadig_core::content_profile::{
    ContentProfileCatalog, ContentProfileCatalogConfig, ContentProfileOrigin, ContentProfilePolicy,
    ProfileQuotaRules, ProfileToolRules,
};
use ideadig_core::paths::AppPaths;
use tempfile::tempdir;

#[test]
fn catalog_loads_caches_ignores_legacy_toml_and_serves_half_life_and_tool_policy() {
    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::new(tmp.path());
    paths.ensure_dirs().expect("ensure dirs");

    // Legacy content_profiles.toml carrying deprecated weights & dedupe (even invalid zero weights).
    let legacy_toml = r#"
default_profile = "tech-news"
daily_max_items = 40
max_topic_ratio = 0.25

[profiles.tech-news]
enabled = true
min_score = 7.5
decay_half_life_days = 4.0

[profiles.tech-news.weights]
interest = 0.0
quality = 0.0
novelty = 0.0
history = 0.0

[profiles.tech-news.dedupe]
topic_llm = true
cross_day_vector = true
cross_day_days = 0

[profiles.tech-news.tools]
web_search = true
history_search = false
max_requests = 3

[profiles.tech-news.quota]
max_daily_items = 15
"#;
    fs::write(paths.content_profiles_config_path(), legacy_toml).expect("write legacy toml");

    let catalog = ContentProfileCatalog::load(paths.clone(), None).expect("load catalog");
    let snap = catalog.snapshot();
    assert!(snap.load_errors.is_empty(), "errors: {:?}", snap.load_errors);
    assert_eq!(snap.profiles.len(), 12);
    assert!(snap.profiles.iter().all(|p| p.origin == ContentProfileOrigin::Builtin));
    assert_eq!(
        snap.profiles
            .iter()
            .find(|p| p.definition.id == "ai-creator")
            .unwrap()
            .definition
            .display_name(),
        "AI创作者"
    );

    // Single source of truth for half-life (override, built-ins, None/unknown default 7.0).
    assert_eq!(catalog.half_life_days(Some("tech-news")), 4.0);
    assert_eq!(catalog.half_life_days(Some("tech-blog")), 21.0);
    assert_eq!(catalog.half_life_days(Some("finance-news")), 2.0);
    assert_eq!(catalog.half_life_days(Some("ai-creator")), 5.0);
    assert_eq!(catalog.half_life_days(Some("ai-research")), 14.0);
    assert_eq!(catalog.half_life_days(Some("open-source")), 10.0);
    assert_eq!(catalog.half_life_days(Some("content-industry")), 7.0);
    assert_eq!(catalog.half_life_days(Some("hardware")), 7.0);
    assert_eq!(catalog.half_life_days(Some("biomed-life-sciences")), 14.0);
    assert_eq!(catalog.half_life_days(Some("politics-economy")), 3.0);
    assert_eq!(catalog.half_life_days(Some("world-news")), 2.0);
    assert_eq!(catalog.half_life_days(Some("flightsim-news")), 7.0);
    assert_eq!(catalog.half_life_days(None), 7.0);
    assert_eq!(catalog.half_life_days(Some("does-not-exist")), 7.0);

    // Tool policy respects enabled flag and configured switches.
    assert_eq!(
        catalog.tool_policy("tech-news"),
        ProfileToolRules {
            web_search: true,
            history_search: false,
            max_requests: 3,
        }
    );
    assert_eq!(
        catalog.tool_policy("flightsim-news"),
        ProfileToolRules {
            web_search: false,
            history_search: false,
            max_requests: 0,
        }
    );
    assert_eq!(
        catalog.tool_policy("does-not-exist"),
        ProfileToolRules {
            web_search: false,
            history_search: false,
            max_requests: 0,
        }
    );

    // Saving clean config strips legacy weights/dedupe and validates bounds.
    let mut cfg: ContentProfileCatalogConfig = catalog.config();
    cfg.profiles.insert(
        "tech-blog".to_owned(),
        ContentProfilePolicy {
            enabled: true,
            min_score: Some(6.0),
            decay_half_life_days: 14.0,
            tools: ProfileToolRules {
                web_search: false,
                history_search: false,
                max_requests: 0,
            },
            quota: ProfileQuotaRules::default(),
        },
    );
    let saved = catalog.save_config(cfg.clone()).expect("save clean config");
    assert_eq!(saved.config.profiles["tech-blog"].decay_half_life_days, 14.0);
    let raw_saved = fs::read_to_string(paths.content_profiles_config_path()).expect("read saved");
    assert!(!raw_saved.contains("weights"), "saved toml must drop weights: {raw_saved}");
    assert!(!raw_saved.contains("dedupe"), "saved toml must drop dedupe: {raw_saved}");
    assert!(!raw_saved.contains("topic_llm"), "saved toml must drop topic_llm: {raw_saved}");

    // Out-of-range min_score (> 10.0) and disabled default_profile must be rejected.
    let mut bad_score = cfg.clone();
    bad_score.profiles.get_mut("tech-blog").unwrap().min_score = Some(10.5);
    assert!(catalog.save_config(bad_score).is_err());
    let mut bad_default = cfg.clone();
    bad_default.default_profile = "flightsim-news".to_owned();
    assert!(catalog.save_config(bad_default).is_err());

    // Cache stays stable until explicit reload().
    let external_toml = raw_saved.replace("decay_half_life_days = 14.0", "decay_half_life_days = 30.0");
    fs::write(paths.content_profiles_config_path(), external_toml).expect("modify disk toml");
    assert_eq!(catalog.half_life_days(Some("tech-blog")), 14.0);
    catalog.reload().expect("reload cache");
    assert_eq!(catalog.half_life_days(Some("tech-blog")), 30.0);
}

#[test]
fn catalog_crud_override_clone_import_and_path_traversal_guards() {
    use ideadig_core::db::Database;
    use std::path::Path;

    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::new(tmp.path());
    paths.ensure_dirs().expect("ensure dirs");
    let db = Database::open(&paths.db_path()).expect("open db");
    let catalog = ContentProfileCatalog::load(paths.clone(), None).expect("load catalog");

    // Reject invalid profile IDs on save/clone/delete.
    assert!(catalog.save_profile("../evil", "m", "a", "e").is_err());
    assert!(catalog.clone_profile("tech-news", "BadId", "Bad").is_err());
    assert!(catalog.clone_profile("tech-news", "valid-id", "   ").is_err());
    assert!(catalog.delete_profile("../evil", &db).is_err());

    // Saving a built-in creates a user Override without altering built-ins; deleting restores Builtin.
    let saved_override = catalog
        .save_profile("tech-news", "custom match", "custom analysis", "custom enrich")
        .expect("save override");
    let tn = saved_override.profiles.iter().find(|p| p.definition.id == "tech-news").unwrap();
    assert_eq!(tn.origin, ContentProfileOrigin::Override);
    assert_eq!(tn.match_md, "custom match");
    let restored = catalog.delete_profile("tech-news", &db).expect("restore builtin");
    let tn_restored = restored.profiles.iter().find(|p| p.definition.id == "tech-news").unwrap();
    assert_eq!(tn_restored.origin, ContentProfileOrigin::Builtin);
    assert_ne!(tn_restored.match_md, "custom match");

    // Cloning creates an enabled Custom profile and rejects duplicate ID.
    let cloned = catalog
        .clone_profile("tech-blog", "deep-essay", "深度长文")
        .expect("clone profile");
    let de = cloned.profiles.iter().find(|p| p.definition.id == "deep-essay").unwrap();
    assert_eq!(de.origin, ContentProfileOrigin::Custom);
    assert_eq!(de.definition.name, "深度长文");
    assert!(catalog.policy_for("deep-essay").enabled);
    assert!(catalog.clone_profile("tech-blog", "deep-essay", "重复").is_err());

    // Import rejects path traversal via `../secret.md` and symlink escape.
    let secret = tmp.path().join("secret.md");
    fs::write(&secret, "top secret").expect("write secret");
    let write_import_dir = |dir: &Path, id: &str, match_ref: &str| {
        fs::create_dir_all(dir).expect("mkdir import");
        let json = format!(
            r#"{{
  "id": "{id}",
  "name": "Imported",
  "match": "{match_ref}",
  "analysis": "analysis.md",
  "enrichment": {{
    "prompt": "enrichment.md",
    "blocks": [{{ "id": "summary", "type": "section", "primary": true }}]
  }}
}}"#
        );
        fs::write(dir.join("profile.json"), json).expect("write profile.json");
        fs::write(dir.join("analysis.md"), "analysis ok").expect("write analysis");
        fs::write(dir.join("enrichment.md"), "enrich ok").expect("write enrich");
    };

    let bad_traversal = tmp.path().join("import-traversal");
    write_import_dir(&bad_traversal, "bad-trav", "../secret.md");
    assert!(catalog.import_profile(&bad_traversal).is_err());
    assert!(catalog.get("bad-trav").is_none());

    #[cfg(unix)]
    {
        let bad_symlink = tmp.path().join("import-symlink");
        write_import_dir(&bad_symlink, "bad-sym", "match.md");
        std::os::unix::fs::symlink(&secret, bad_symlink.join("match.md")).expect("symlink");
        assert!(catalog.import_profile(&bad_symlink).is_err());
        assert!(catalog.get("bad-sym").is_none());
    }

    // Valid import succeeds and persists in cache.
    let good_import = tmp.path().join("import-good");
    write_import_dir(&good_import, "ext-digest", "match.md");
    fs::write(good_import.join("match.md"), "imported match").expect("write match");
    let imported = catalog.import_profile(&good_import).expect("import valid profile");
    let ext = imported.profiles.iter().find(|p| p.definition.id == "ext-digest").unwrap();
    assert_eq!(ext.origin, ContentProfileOrigin::Custom);
    assert_eq!(ext.match_md, "imported match");
    assert!(catalog.policy_for("ext-digest").enabled);
}

#[test]
fn catalog_resolves_validates_routes_and_cascades_delete_cleanup() {
    use ideadig_core::config::{Settings, load_settings, save_settings};
    use ideadig_core::content_profile::parse_profile_route;
    use ideadig_core::db::{Database, SourceRow};
    use serde_json::json;

    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::new(tmp.path());
    paths.ensure_dirs().expect("ensure dirs");
    let db = Database::open(&paths.db_path()).expect("open db");
    let catalog = ContentProfileCatalog::load(paths.clone(), None).expect("load catalog");

    // Static route resolution degrades auto/null/empty/unknown/disabled to None.
    assert_eq!(catalog.resolve_route(None), None);
    assert_eq!(catalog.resolve_route(Some(&json!(null))), None);
    assert_eq!(catalog.resolve_route(Some(&json!(""))), None);
    assert_eq!(catalog.resolve_route(Some(&json!("auto"))), None);
    assert_eq!(catalog.resolve_route(Some(&json!("missing"))), None);
    assert_eq!(catalog.resolve_route(Some(&json!("flightsim-news"))), None);
    assert_eq!(
        catalog.resolve_route(Some(&json!("tech-news"))),
        Some("tech-news".to_owned())
    );

    // Route validation rejects empty/"auto"/unknown and allows None or disabled known profile.
    assert!(catalog.validate_route(None).is_ok());
    assert!(catalog.validate_route(Some("flightsim-news")).is_ok());
    assert!(catalog.validate_route(Some("tech-news")).is_ok());
    assert!(catalog.validate_route(Some("")).is_err());
    assert!(catalog.validate_route(Some("auto")).is_err());
    assert!(catalog.validate_route(Some("unknown-profile")).is_err());

    // Cannot delete current default profile.
    assert!(catalog.delete_profile("tech-news", &db).is_err());

    // Clone a custom profile and wire both settings.toml and an RSS source row to it.
    catalog
        .clone_profile("tech-news", "custom-brief", "自定义简报")
        .expect("clone custom-brief");
    let mut settings = Settings::default();
    settings
        .search_platform_profiles
        .insert("hn".to_owned(), "custom-brief".to_owned());
    settings
        .search_platform_profiles
        .insert("arxiv".to_owned(), "tech-blog".to_owned());
    save_settings(&paths, &settings).expect("save settings");

    db.upsert_source(&SourceRow {
        id: "rss_1".to_owned(),
        kind: "rss".to_owned(),
        platform: "rss".to_owned(),
        config_json: json!({
            "title": "Custom Feed",
            "xml_url": "https://example.com/feed.xml",
            "profile_route": "custom-brief"
        })
        .to_string(),
        cursor: None,
        etag: None,
        last_modified: None,
        enabled: true,
        last_sync_at: Some("2026-12-24T00:00:00Z".to_owned()),
        last_error: None,
    })
    .expect("insert rss source 1");
    db.upsert_source(&SourceRow {
        id: "rss_2".to_owned(),
        kind: "rss".to_owned(),
        platform: "rss".to_owned(),
        config_json: json!({
            "title": "Keep Feed",
            "xml_url": "https://example.com/keep.xml",
            "profile_route": "tech-blog"
        })
        .to_string(),
        cursor: None,
        etag: None,
        last_modified: None,
        enabled: true,
        last_sync_at: None,
        last_error: None,
    })
    .expect("insert rss source 2");

    // Delete custom profile -> purges dangling route in settings.toml & DB, preserves unrelated routes and last_sync_at.
    let after_del = catalog
        .delete_profile("custom-brief", &db)
        .expect("delete custom-brief");
    assert!(after_del.profiles.iter().all(|p| p.definition.id != "custom-brief"));
    assert!(catalog.get("custom-brief").is_none());
    assert!(!paths.content_profiles_dir().join("custom-brief").exists());

    let reloaded_settings = load_settings(&paths).expect("reload settings");
    assert!(!reloaded_settings.search_platform_profiles.contains_key("hn"));
    assert_eq!(
        reloaded_settings.search_platform_profiles.get("arxiv").map(String::as_str),
        Some("tech-blog")
    );

    let sources = db.list_sources(Some("rss")).expect("list rss");
    let rss_1 = sources.iter().find(|s| s.id == "rss_1").unwrap();
    let rss_1_cfg: serde_json::Value = serde_json::from_str(&rss_1.config_json).unwrap();
    assert_eq!(parse_profile_route(rss_1_cfg.get("profile_route")), None);
    assert_eq!(rss_1.last_sync_at.as_deref(), Some("2026-12-24T00:00:00Z"));
    let rss_2 = sources.iter().find(|s| s.id == "rss_2").unwrap();
    let rss_2_cfg: serde_json::Value = serde_json::from_str(&rss_2.config_json).unwrap();
    assert_eq!(
        parse_profile_route(rss_2_cfg.get("profile_route")),
        Some("tech-blog".to_owned())
    );

    // Deleting a non-default Builtin also records deleted_builtins and cascades dangling routes.
    let mut s2 = load_settings(&paths).expect("load settings 2");
    s2.search_platform_profiles
        .insert("reddit".to_owned(), "ai-creator".to_owned());
    save_settings(&paths, &s2).expect("save settings 2");
    catalog.delete_profile("ai-creator", &db).expect("delete ai-creator");
    assert!(catalog.config().deleted_builtins.contains("ai-creator"));
    assert!(catalog.get("ai-creator").is_none());
    assert!(
        !load_settings(&paths)
            .expect("reload settings 2")
            .search_platform_profiles
            .contains_key("reddit")
    );
}

#[test]
fn settings_recommendation_defaults_validation_toml_roundtrip_and_legacy_ignore() {
    use ideadig_core::config::{
        FeedbackSignalWeights, GlobalRankWeights, RecommendationConfig, Settings, load_settings,
        save_settings,
    };

    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::new(tmp.path());
    paths.ensure_dirs().expect("ensure dirs");

    // Defaults match Spec §二.2, §二.4, §三.2.
    let defaults = Settings::default();
    assert_eq!(defaults.recommendation.prefilter_budget_k, None);
    assert_eq!(defaults.recommendation.effective_prefilter_budget_k(40), 200);
    assert_eq!(defaults.recommendation.effective_prefilter_budget_k(60), 300);
    assert_eq!(defaults.recommendation.rerank_budget_m, 60);
    assert_eq!(
        defaults.recommendation.rank_weights,
        GlobalRankWeights {
            quality: 0.25,
            local_interest: 0.30,
            llm_semantic: 0.25,
            info_gain: 0.10,
            exploration: 0.10,
        }
    );
    assert_eq!(
        defaults.recommendation.feedback_weights,
        FeedbackSignalWeights {
            like: 1.0,
            favorite: 1.0,
            external_bookmark: 1.0,
            effective_read: 0.6,
            click: 0.2,
            disagree: 0.2,
            dislike: 1.0,
            not_interested: 1.5,
            ignored_impression: 0.05,
        }
    );

    // Legacy settings.toml without [recommendation] and with deprecated JEV keys deserializes cleanly.
    let legacy_settings = r#"
schedule_cron = "0 0 7 * * *"
daily_time = "07:00"
jev_enabled = true
jev_api_base = "https://legacy.example.com"

[legacy_jev_options]
timeout_secs = 15
"#;
    fs::write(paths.settings_path(), legacy_settings).expect("write legacy settings");
    let loaded_legacy = load_settings(&paths).expect("load legacy settings");
    assert_eq!(loaded_legacy.recommendation, RecommendationConfig::default());

    // Roundtrip with populated table fields (search_platform_profiles, recommendation)
    // must succeed without TOML ValueAfterTable error.
    let mut custom = Settings {
        recommendation: RecommendationConfig {
            prefilter_budget_k: Some(150),
            rerank_budget_m: 45,
            rank_weights: GlobalRankWeights {
                quality: 0.20,
                local_interest: 0.35,
                llm_semantic: 0.25,
                info_gain: 0.10,
                exploration: 0.10,
            },
            feedback_weights: FeedbackSignalWeights {
                like: 1.2,
                favorite: 1.0,
                external_bookmark: 0.9,
                effective_read: 0.5,
                click: 0.15,
                disagree: 0.25,
                dislike: 1.1,
                not_interested: 2.0,
                ignored_impression: 0.02,
            },
        },
        ..Settings::default()
    };
    custom
        .search_platform_profiles
        .insert("hn".to_owned(), "tech-news".to_owned());
    save_settings(&paths, &custom).expect("save custom settings");
    let reloaded = load_settings(&paths).expect("reload custom settings");
    assert_eq!(reloaded.recommendation, custom.recommendation);
    assert_eq!(reloaded.recommendation.effective_prefilter_budget_k(40), 150);

    // Invalid budgets and weights are rejected before overwriting settings.toml.
    let disk_before = fs::read_to_string(paths.settings_path()).expect("read before");
    let mut bad_k = custom.clone();
    bad_k.recommendation.prefilter_budget_k = Some(0);
    assert!(save_settings(&paths, &bad_k).is_err());

    let mut bad_m = custom.clone();
    bad_m.recommendation.rerank_budget_m = 0;
    assert!(save_settings(&paths, &bad_m).is_err());

    let mut bad_rank_zero = custom.clone();
    bad_rank_zero.recommendation.rank_weights = GlobalRankWeights {
        quality: 0.0,
        local_interest: 0.0,
        llm_semantic: 0.0,
        info_gain: 0.0,
        exploration: 0.0,
    };
    assert!(save_settings(&paths, &bad_rank_zero).is_err());

    let mut bad_rank_nan = custom.clone();
    bad_rank_nan.recommendation.rank_weights.quality = f64::NAN;
    assert!(save_settings(&paths, &bad_rank_nan).is_err());

    let mut bad_fb_neg = custom.clone();
    bad_fb_neg.recommendation.feedback_weights.dislike = -0.5;
    assert!(save_settings(&paths, &bad_fb_neg).is_err());

    let mut bad_fb_inf = custom.clone();
    bad_fb_inf.recommendation.feedback_weights.not_interested = f64::INFINITY;
    assert!(save_settings(&paths, &bad_fb_inf).is_err());

    let disk_after = fs::read_to_string(paths.settings_path()).expect("read after");
    assert_eq!(disk_before, disk_after, "failed saves must not modify settings.toml");
}
