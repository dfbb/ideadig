//! Offline integration tests verifying AppState bootstrap, CoreToolBackend wiring,
//! pi-agent/models.json sync, Tier-1 adapter materialization, and tauri-specta TS export.

use std::fs;

use ideadig_agent::{
    CorpusSearchParams, FeedQueryParams, IdeaDigToolBackend, ProfileReadParams, WikiListParams,
    WikiProposeEvolutionParams, configure_pi_process_env, pi_env_test_lock,
};
use ideadig_core::{AppPaths, DEFAULT_LLM_MODEL, NewCorpusDoc, NewFeedItem, SecretStore};
use ideadig_desktop_lib::commands::export_typescript_bindings;
use ideadig_desktop_lib::state::AppState;
use serde_json::Value;
use tempfile::tempdir;

#[tokio::test]
async fn app_state_bootstrap_and_core_tool_backend_wiring() {
    let dir = tempdir().expect("tempdir");
    let paths = AppPaths::new(dir.path());
    paths.ensure_dirs().expect("ensure_dirs");

    {
        let _env_guard = pi_env_test_lock();
        configure_pi_process_env(&paths.pi_agent_dir(), &paths.sessions_dir());
    }

    let secrets = SecretStore::in_memory();
    let state = AppState::bootstrap(paths.clone(), secrets, tokio::runtime::Handle::current())
        .expect("AppState::bootstrap should succeed");

    // 1. Verify pi-agent/models.json has baseUrl + modelOverrides and NEVER contains apiKey.
    let models_path = paths.pi_agent_dir().join("models.json");
    assert!(models_path.is_file(), "pi-agent/models.json must exist");
    let models_raw = fs::read_to_string(&models_path).expect("read models.json");
    assert!(
        !models_raw.contains("apiKey"),
        "models.json must never contain apiKey"
    );
    let models_json: Value = serde_json::from_str(&models_raw).expect("valid JSON");
    assert!(
        models_json["providers"]["openrouter"]["baseUrl"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );
    assert!(
        models_json["providers"]["openrouter"]["modelOverrides"]
            .get(DEFAULT_LLM_MODEL)
            .is_some(),
        "models.json must register default LLM model override"
    );

    // 2. Verify all 5 built-in Pi Skills are installed and discovered.
    let skills = state.pi_host.list_skills();
    assert!(
        skills.len() >= 5,
        "expected >= 5 built-in skills, got {}",
        skills.len()
    );
    assert!(skills.iter().any(|s| s.name == "pptx"));

    // 3. Verify 3 Tier-1 override adapters are materialized under <data_dir>/adapters/.
    for rel in [
        "zhihu/collection.js",
        "weibo/favorites.js",
        "reddit/saved.js",
    ] {
        assert!(
            paths.adapters_dir().join(rel).is_file(),
            "missing Tier-1 override adapter {rel}"
        );
    }

    // 4. Seed sample corpus doc & feed item, then exercise CoreToolBackend methods.
    state
        .db
        .upsert_corpus_doc(&NewCorpusDoc {
            id: Some("doc_wiring_1".to_owned()),
            path: "/tmp/wiring-note.md".to_owned(),
            sha256: "abc123".to_owned(),
            format: "markdown".to_owned(),
            origin: "watched_dir".to_owned(),
            title: "个人知识库四层认知隔离笔记".to_owned(),
            extracted_text: "四层认知隔离要求将客观事实、外部观点、个人立场与 AI 推论分区维护。"
                .to_owned(),
            word_count: 34,
            ingested_at: None,
            status: Some("active".to_owned()),
        })
        .expect("upsert corpus doc");

    state
        .db
        .upsert_feed_item(&NewFeedItem {
            external_id: "hn_999".to_owned(),
            canonical_url: "https://example.com/local-first-desktop".to_owned(),
            title: "Local-First Desktop Knowledge Workbench".to_owned(),
            author: Some("alice".to_owned()),
            platform: "hackernews".to_owned(),
            raw_text: "Building a local-first workbench with SQLite and Git.".to_owned(),
            full_text_fetched: true,
            rank_score: 0.9,
            ..Default::default()
        })
        .expect("upsert feed item");

    let wiki_list_val = state
        .tool_backend
        .wiki_list(WikiListParams {
            page_type: None,
            direction: None,
            limit: Some(20),
        })
        .await
        .expect("wiki_list");
    assert!(wiki_list_val.get("pages").is_some());

    let corpus_val = state
        .tool_backend
        .corpus_search(CorpusSearchParams {
            query: "四层认知隔离".to_owned(),
            limit: Some(5),
        })
        .await
        .expect("corpus_search");
    assert_eq!(corpus_val["count"].as_u64(), Some(1));

    let profile_val = state
        .tool_backend
        .profile_read(ProfileReadParams {
            target: Some("all".to_owned()),
        })
        .await
        .expect("profile_read");
    assert!(
        profile_val["methodology"]
            .as_str()
            .is_some_and(|m| m.contains("第一性原理"))
    );

    let feed_val = state
        .tool_backend
        .feed_query(FeedQueryParams {
            query: Some("Local-First".to_owned()),
            status: None,
            feedback: None,
            direction: None,
            limit: Some(10),
        })
        .await
        .expect("feed_query");
    assert_eq!(feed_val["count"].as_u64(), Some(1));

    let prop_val = state
        .tool_backend
        .wiki_propose_evolution(WikiProposeEvolutionParams {
            target_slug: "claims/wiring-test".to_owned(),
            page_type: Some("claim".to_owned()),
            title: Some("Wiring Test Claim".to_owned()),
            layer: "AI_INFERENCE".to_owned(),
            summary: "Test pending proposal capture".to_owned(),
            content_markdown: "- Proposed inference note.".to_owned(),
            sources: vec!["doc_wiring_1".to_owned()],
            confidence: Some(0.8),
        })
        .await
        .expect("wiki_propose_evolution");
    assert_eq!(prop_val["status"].as_str(), Some("pending_confirmation"));
    assert!(state.tool_backend.latest_proposal().is_some());
}

#[test]
fn tauri_specta_exports_valid_typescript_for_all_41_commands() {
    let dir = tempdir().expect("tempdir");
    let out_path = dir.path().join("bindings.ts");

    export_typescript_bindings(&out_path).expect("tauri-specta TypeScript export should succeed");
    let content = fs::read_to_string(&out_path).expect("read generated bindings.ts");
    assert!(!content.trim().is_empty(), "bindings.ts must not be empty");

    for cmd in [
        "get_app_status",
        "run_cold_start",
        "trigger_daily_sync",
        "list_feed",
        "submit_feedback",
        "hydrate_item",
        "load_comments",
        "wiki_list",
        "wiki_read",
        "wiki_search",
        "wiki_graph",
        "wiki_history",
        "corpus_search",
        "upload_personal_doc",
        "pi_send_message",
        "pi_abort_session",
        "pi_list_skills",
        "pi_list_sessions",
        "pi_confirm_evolution",
        "pi_respond_approval",
        "studio_list_projects",
        "studio_create_doc_blueprint",
        "studio_generate_doc_draft",
        "studio_export_doc",
        "studio_start_pptx",
        "get_profile",
        "save_profile",
        "resolve_profile_suggestion",
        "get_interests",
        "save_interests",
        "accept_interest_candidate",
        "get_methodology",
        "save_methodology",
        "get_settings",
        "save_settings",
        "import_opml",
        "test_api_connectivity",
        "check_chrome_bridge",
        "trigger_platform_login",
        "list_job_runs",
        "open_external_path",
    ] {
        assert!(
            content.contains(&format!("\"{cmd}\"")),
            "generated TypeScript bindings missing command '{cmd}'"
        );
    }
}
