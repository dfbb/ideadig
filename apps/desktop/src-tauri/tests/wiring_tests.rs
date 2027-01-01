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
        .db()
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
        .db()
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
            item_id: None,
            query: Some("Local-First".to_owned()),
            status: None,
            feedback: None,
            view: None,
            limit: Some(10),
        })
        .await
        .expect("feed_query");
    assert_eq!(feed_val["count"].as_u64(), Some(1));

    let prop_val = state
        .tool_backend
        .wiki_propose_evolution(
            ideadig_agent::TurnContext {
                session_id: "sess_wiring".to_owned(),
                turn_id: "turn_wiring".to_owned(),
            },
            WikiProposeEvolutionParams {
                target_slug: "claims/wiring-test".to_owned(),
                page_type: Some("claim".to_owned()),
                title: Some("Wiring Test Claim".to_owned()),
                layer: "AI_INFERENCE".to_owned(),
                summary: "Test pending proposal capture".to_owned(),
                content_markdown: "- Proposed inference note.".to_owned(),
                sources: vec!["doc_wiring_1".to_owned()],
                confidence: Some(0.8),
            },
        )
        .await
        .expect("wiki_propose_evolution");
    assert_eq!(prop_val["status"].as_str(), Some("pending_confirmation"));
    assert!(
        state
            .tool_backend
            .peek_proposal("sess_wiring", Some("turn_wiring"))
            .is_some()
    );
    assert!(
        state
            .tool_backend
            .peek_proposal("other_session", Some("turn_wiring"))
            .is_none()
    );
}

#[test]
fn tauri_specta_exports_valid_typescript_and_matches_repo_bindings() {
    let dir = tempdir().expect("tempdir");
    let out_path = dir.path().join("bindings.ts");

    export_typescript_bindings(&out_path).expect("tauri-specta TypeScript export should succeed");
    let content = fs::read_to_string(&out_path).expect("read generated bindings.ts");
    assert!(!content.trim().is_empty(), "bindings.ts must not be empty");

    let expected_commands = [
        "get_app_status",
        "run_cold_start",
        "trigger_daily_sync",
        "list_feed",
        "record_feed_exposure",
        "record_widget_click",
        "record_reading_progress",
        "submit_feedback",
        "list_block_rules",
        "add_block_rule",
        "remove_block_rule",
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
        "list_persona_versions",
        "diff_persona_versions",
        "rollback_persona_version",
        "list_profile_rule_versions",
        "diff_profile_rule_versions",
        "rollback_profile_rule_version",
        "trigger_persona_evolution",
        "get_recommender_effectiveness",
        "get_methodology",
        "save_methodology",
        "get_settings",
        "theme_preference",
        "get_ui_appearance",
        "update_ui_appearance",
        "resize_desktop_widget",
        "move_desktop_widget",
        "open_widget_item_in_main",
        "mark_feed_item_read_quiet",
        "save_settings",
        "import_opml",
        "test_api_connectivity",
        "test_free_services",
        "discover_free_llm_endpoints",
        "reset_free_service_cooldowns",
        "check_chrome_bridge",
        "check_diting_update",
        "trigger_platform_login",
        "list_job_runs",
        "open_external_path",
        "pick_directory",
        "sync_social_bookmarks",
        "get_storage_directories",
        "update_storage_directory",
        "restart_app",
        "list_bookmark_tree",
        "get_feed_item_detail",
        "get_item_filter_log",
        "clear_fetched_feed",
        "clear_fetched_active_search",
        "trigger_active_search",
        "list_rss_directory_tree",
        "translate_item",
        "cancel_collection_task",
        "clear_generated_profile_and_wiki",
        "dismiss_chrome_disconnect_dialog",
        "list_content_profiles",
        "save_content_profile",
        "clone_content_profile",
        "delete_content_profile",
        "import_content_profile",
        "save_content_profiles_config",
        "trigger_content_translation",
        "pause_content_translation",
        "get_rss_overview",
        "list_rss_sources",
        "set_rss_tag_rule",
        "set_rss_source_override",
        "set_rss_source_route",
        "delete_rss_source",
        "wiki_scan_consolidation",
        "wiki_apply_consolidation",
    ];
    assert_eq!(expected_commands.len(), 98);
    for cmd in expected_commands {
        assert!(
            content.contains(&format!("\"{cmd}\"")),
            "generated TypeScript bindings missing command '{cmd}'"
        );
    }

    // Legacy JEV, entity weights, and profile override weights/dedupe must stay purged from DTOs.
    for forbidden in [
        "JevProviderMode",
        "jev_mode",
        "jev_relevant",
        "jev_info_gain",
        "jev_matched_node",
        "jev_matched_direction",
        "jev_novel_signal",
        "jev_degraded",
        "passed_jev",
        "local_jev",
        "updated_node_weight",
        "weight_interest",
        "dedupe_topic_llm",
        "entity_weights",
        "export type RankWeights",
        "ProfileDedupeRules",
        "active_search_only",
        "strict_feed_date",
        "translate_base_url",
        "translate_model",
        "translate_api_key_configured",
        "translate_api_key_input",
        "local_translate_base_url",
        "local_translate_model",
        "local_translate_api_key_configured",
        "local_translate_api_key_input",
        "local_translate_available",
        "local_translate_last_error",
    ] {
        assert!(
            !content.contains(forbidden),
            "generated bindings.ts must not contain retired symbol '{forbidden}'"
        );
    }
    assert!(
        !content.contains("bigint"),
        "generated bindings.ts must not expose 64-bit integer / bigint fields"
    );
    let feed_filter_section = content
        .split("export type FeedFilterRequest =")
        .nth(1)
        .and_then(|s| s.split('}').next())
        .expect("FeedFilterRequest must be exported");
    for retired_flag in ["direction_id", "preview_only", "active_search_only", "strict_feed_date"] {
        assert!(
            !feed_filter_section.contains(retired_flag),
            "FeedFilterRequest must not expose legacy {retired_flag}: {feed_filter_section}"
        );
    }
    let feed_tab_section = content
        .split("export type FeedTabFilter =")
        .nth(1)
        .and_then(|s| s.split(';').next())
        .expect("FeedTabFilter must be exported");
    assert!(
        !feed_tab_section.contains("\"direction\""),
        "FeedTabFilter must not expose legacy direction tab: {feed_tab_section}"
    );

    let repo_bindings_path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../ui/src/lib/bindings.ts");
    if std::env::var("UPDATE_BINDINGS").as_deref() == Ok("1") {
        fs::write(&repo_bindings_path, &content)
            .expect("write updated apps/desktop/ui/src/lib/bindings.ts");
    }
    let committed = fs::read_to_string(&repo_bindings_path)
        .expect("apps/desktop/ui/src/lib/bindings.ts must exist and match build_specta_builder()");
    assert_eq!(
        content, committed,
        "apps/desktop/ui/src/lib/bindings.ts has drifted from build_specta_builder()"
    );
}

#[tokio::test]
async fn singleton_interest_queue_serializes_followup_and_gates_daily_sync() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;
    use ideadig_core::{SyncTrigger, load_settings, save_settings};
    use ideadig_desktop_lib::state::InterestGenTrigger;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let dir = tempdir().expect("tempdir");
    let paths = AppPaths::new(dir.path());
    paths.ensure_dirs().expect("ensure_dirs");

    let personal_dir = dir.path().join("personal");
    fs::create_dir_all(&personal_dir).expect("mkdir personal");
    fs::write(
        personal_dir.join("essay-1.md"),
        "# Local-First Knowledge Engine\n\nLocal-first Rust agents compound durable personal memory over years.",
    )
    .expect("write essay-1");

    // Tiny mock OpenAI-compatible HTTP server measuring strict max_in_flight == 1.
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let in_flight = Arc::new(AtomicUsize::new(0));
    let max_in_flight = Arc::new(AtomicUsize::new(0));
    let reduce_calls = Arc::new(AtomicUsize::new(0));
    let inf_c = Arc::clone(&in_flight);
    let max_c = Arc::clone(&max_in_flight);
    let red_c = Arc::clone(&reduce_calls);

    let server = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let inf = Arc::clone(&inf_c);
            let max = Arc::clone(&max_c);
            let red = Arc::clone(&red_c);
            tokio::spawn(async move {
                let mut buf = Vec::with_capacity(8192);
                let mut tmp = [0u8; 4096];
                let mut header_end = None;
                let mut content_len = 0usize;
                loop {
                    let n = sock.read(&mut tmp).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if header_end.is_none()
                        && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        header_end = Some(pos + 4);
                        let hdr = String::from_utf8_lossy(&buf[..pos]);
                        for line in hdr.lines() {
                            if let Some((k, v)) = line.split_once(':')
                                && k.eq_ignore_ascii_case("content-length")
                            {
                                content_len = v.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                    if let Some(end) = header_end
                        && buf.len() >= end + content_len
                    {
                        break;
                    }
                }
                let body_str = header_end
                    .map(|end| String::from_utf8_lossy(&buf[end..]).into_owned())
                    .unwrap_or_default();

                let cur = inf.fetch_add(1, Ordering::SeqCst) + 1;
                max.fetch_max(cur, Ordering::SeqCst);

                let reply_content = if body_str.contains("<interest_directions>") {
                    serde_json::json!({
                        "interest_profile": {
                            "long_term_interests": "Local-first AI knowledge engines",
                            "short_term_interests": "Rust agent orchestration",
                            "positive_preferences": "Concise technical deep dives",
                            "negative_preferences": "Hype announcements",
                            "quality_depth_innovation": "High engineering rigor",
                            "emerging_interests": "Online preference learning"
                        },
                        "profile_rules": [{
                            "profile_id": "tech-news",
                            "custom_rules": "Prefer concrete Rust benchmarks."
                        }]
                    })
                    .to_string()
                } else if body_str.contains("Reduce 阶段") {
                    let call_n = red.fetch_add(1, Ordering::SeqCst) + 1;
                    if call_n == 1 {
                        tokio::time::sleep(Duration::from_millis(180)).await;
                    }
                    serde_json::json!({
                        "interests": {
                            "directions": [{
                                "id": "dir_local_ai",
                                "name": "Local AI",
                                "description": "Local-first agents",
                                "nodes": [{
                                    "id": "node_rust_agent",
                                    "name": "Rust Agent",
                                    "description": "Local Rust AI agents",
                                    "source": "seed"
                                }]
                            }]
                        },
                        "profile": {
                            "worldview": [],
                            "stances": [],
                            "criteria": [],
                            "writing_style": {
                                "summary": "concise",
                                "tone": "direct",
                                "structure_rules": [],
                                "ppt_rules": [],
                                "samples": []
                            }
                        }
                    })
                    .to_string()
                } else if body_str.contains("Map 阶段") {
                    serde_json::json!({
                        "topics": [{ "domain": "AI", "keywords": ["Rust Agent"], "doc_ids": ["d1"] }],
                        "stances": [],
                        "worldview_signals": [],
                        "decision_criteria": [],
                        "style_observations": { "tone": "direct", "structure_habits": [], "ppt_guidelines": [], "verbatim_excerpts": [] }
                    })
                    .to_string()
                } else {
                    let body_md = format!(
                        "{}\n- Local-first agents store durable knowledge on disk. [S1]\n\n\
                         {}\n- External systems debate cloud vs local sync. [S1]\n\n\
                         {}\n- Personal knowledge graphs should remain local-first.\n\n\
                         {}\n- [第一性原理] Eliminating round-trips increases daily recall.\n\n\
                         {}\n- 2026-12-20: seeded by singleton test.\n",
                        ideadig_core::SECTION_FACT,
                        ideadig_core::SECTION_EXT_VIEW,
                        ideadig_core::SECTION_MY_STANCE,
                        ideadig_core::SECTION_AI_INFERENCE,
                        ideadig_core::SECTION_EVOLUTION
                    );
                    serde_json::json!({
                        "commit_summary": "wiki(personal_doc): seed singleton test page",
                        "methodologies_used": ["第一性原理 First Principles"],
                        "operations": [{
                            "action": "upsert",
                            "slug": "claims/singleton-seed",
                            "frontmatter": {
                                "id": "claims/singleton-seed",
                                "type": "claim",
                                "title": "Local-First Knowledge Engine",
                                "directions": ["dir_local_ai"],
                                "confidence": 0.9,
                                "updated_at": "2026-12-20T00:00:00Z",
                                "methodologies_applied": ["第一性原理 First Principles"],
                                "sources": [{
                                    "ref_id": "S1",
                                    "kind": "personal_doc",
                                    "title": "Local-First Knowledge Engine",
                                    "locator": "corpus://seed",
                                    "captured_at": "2026-12-20T00:00:00Z"
                                }],
                                "links": []
                            },
                            "body_md": body_md
                        }],
                        "profile_suggestions": []
                    })
                    .to_string()
                };

                inf.fetch_sub(1, Ordering::SeqCst);

                let resp_body = serde_json::json!({
                    "choices": [{ "message": { "content": reply_content } }]
                })
                .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    resp_body.len(),
                    resp_body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });

    {
        let _env_guard = pi_env_test_lock();
        configure_pi_process_env(&paths.pi_agent_dir(), &paths.sessions_dir());
    }
    let mut cfg = load_settings(&paths).expect("load default settings");
    cfg.llm_base_url = format!("http://127.0.0.1:{port}");
    cfg.corpus_dirs = vec![personal_dir.clone()];
    save_settings(&paths, &cfg).expect("save mock settings");

    let secrets = SecretStore::in_memory();
    secrets.set_openrouter_token("test-key").expect("set key");
    let state = Arc::new(
        AppState::bootstrap(paths.clone(), secrets, tokio::runtime::Handle::current())
            .expect("bootstrap"),
    );

    // 1. Before interests exist, daily sync MUST be gated and rejected cleanly.
    assert!(!state.task_coordinator().has_interests_ready());
    let gate_err = state
        .task_coordinator()
        .start_rss_sync_background(SyncTrigger::Manual, false)
        .expect_err("daily sync must fail before interests are generated");
    assert!(
        gate_err.contains("尚未生成关注点"),
        "unexpected gate error: {gate_err}"
    );

    // 2. Start Run 1; while Run 1 is in flight, enqueue a follow-up trigger.
    let st1 = Arc::clone(&state);
    let handle1 = tokio::spawn(async move {
        st1.task_coordinator().enqueue_interest_generation_and_wait(InterestGenTrigger {
            reason: "首次导入本地写作".to_owned(),
            corpus_dirs: vec![personal_dir.clone()],
            include_bookmarks: false,
            bookmark_platforms: Vec::new(),
            max_bookmarks_per_platform: 500,
            resume_incomplete: false,
            auto_chain_collection: false,
            skip_wiki_seed: false,
        })
        .await
    });

    // Wait until singleton worker is actively running.
    for _ in 0..50 {
        if state.task_coordinator().interest_gen_runtime().running {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        state.task_coordinator().interest_gen_runtime().running,
        "interest generation should be running"
    );

    // Trigger 2 arrives mid-flight -> MUST queue rather than spawn in parallel.
    let queued = state.task_coordinator().enqueue_interest_generation_background(InterestGenTrigger {
        reason: "运行期间新增写作文档".to_owned(),
        corpus_dirs: Vec::new(),
        include_bookmarks: false,
        bookmark_platforms: Vec::new(),
        max_bookmarks_per_platform: 500,
        resume_incomplete: false,
        auto_chain_collection: false,
        skip_wiki_seed: false,
    });
    assert!(queued, "second trigger during active run must be queued");
    assert!(state.task_coordinator().interest_gen_runtime().queued_count >= 1);

    let res1 = handle1
        .await
        .expect("join handle1")
        .expect("run 1 should succeed");
    assert_eq!(res1.directions_count, 1);

    // Wait for queued follow-up pass to drain completely.
    for _ in 0..100 {
        if !state.task_coordinator().interest_gen_runtime().running {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        !state.task_coordinator().interest_gen_runtime().running,
        "follow-up pass should finish cleanly"
    );
    assert_eq!(state.task_coordinator().interest_gen_runtime().queued_count, 0);
    assert_eq!(
        max_in_flight.load(Ordering::SeqCst),
        1,
        "singleton worker must never execute parallel interest-generation runs"
    );
    assert_eq!(
        reduce_calls.load(Ordering::SeqCst),
        2,
        "both initial run and queued follow-up pass must execute sequentially"
    );
    assert!(
        state.task_coordinator().has_interests_ready(),
        "interests must be ready after generation completes"
    );
    assert!(
        state
            .db()
            .list_job_runs(Some("daily_sync"), 10)
            .expect("list daily_sync")
            .is_empty(),
        "completing interest generation must NOT auto-start daily sync"
    );

    server.abort();
}

#[tokio::test]
async fn test_api_connectivity_uses_unsaved_draft_overrides_without_persisting() {
    use std::sync::{Arc, Mutex};
    use ideadig_core::{load_settings, save_settings};
    use ideadig_desktop_lib::commands::{TestApiConnectivityRequest, run_api_connectivity_test};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let dir = tempdir().expect("tempdir");
    let paths = AppPaths::new(dir.path());
    paths.ensure_dirs().expect("ensure_dirs");

    let secrets = SecretStore::encrypted_file(paths.secrets_path());
    secrets
        .set_openrouter_token("saved-llm-secret")
        .expect("set saved llm key");
    secrets
        .set_asr_api_key("saved-asr-secret")
        .expect("set saved asr key");

    // Persist intentionally unreachable saved endpoints so testing must use draft overrides.
    let mut saved = load_settings(&paths).expect("load_settings");
    saved.llm_base_url = "http://127.0.0.1:1/v1".to_owned();
    saved.llm_model = "saved-llm-model".to_owned();
    saved.asr_base_url = "http://127.0.0.1:1/v1".to_owned();
    saved.asr_model = "saved-asr-model".to_owned();
    save_settings(&paths, &saved).expect("save_settings");

    let state = AppState::bootstrap(paths.clone(), secrets, tokio::runtime::Handle::current())
        .expect("bootstrap");

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    type RecordedReq = (String, Option<String>, Option<String>);
    let seen: Arc<Mutex<Vec<RecordedReq>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_c = Arc::clone(&seen);

    let server = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let seen_c = Arc::clone(&seen_c);
            tokio::spawn(async move {
                let mut raw = Vec::new();
                let mut buf = [0u8; 4096];
                let mut header_end = None;
                let mut content_len = 0usize;
                loop {
                    let Ok(n) = stream.read(&mut buf).await else {
                        return;
                    };
                    if n == 0 {
                        break;
                    }
                    raw.extend_from_slice(&buf[..n]);
                    if header_end.is_none()
                        && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        header_end = Some(pos + 4);
                        let head = String::from_utf8_lossy(&raw[..pos]);
                        for line in head.lines() {
                            if let Some((k, v)) = line.split_once(':')
                                && k.eq_ignore_ascii_case("content-length")
                            {
                                content_len = v.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                    if let Some(hend) = header_end
                        && raw.len() >= hend + content_len
                    {
                        break;
                    }
                }

                let hend = header_end.unwrap_or(raw.len());
                let head = String::from_utf8_lossy(&raw[..hend]);
                let path = head
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("")
                    .to_owned();
                let auth = head.lines().find_map(|line| {
                    let (k, v) = line.split_once(':')?;
                    k.eq_ignore_ascii_case("authorization")
                        .then(|| v.trim().to_owned())
                });
                let body_str = String::from_utf8_lossy(&raw[hend..]);
                let model = serde_json::from_str::<serde_json::Value>(&body_str)
                    .ok()
                    .and_then(|v| v.get("model")?.as_str().map(str::to_owned));

                seen_c
                    .lock()
                    .expect("lock seen")
                    .push((path.clone(), auth, model));

                let resp_body = if path.ends_with("/decisions") {
                    r#"{"answers":{"is_relevant":{"noul":0.85},"info_gain":{"score":3},"novel_topic_signal":{"noul":0.4},"matched_node":{"choice":"node_probe"}}}"#
                } else if path.ends_with("/models") {
                    r#"{"data":[{"id":"cohere/transcribe-2-nano"}]}"#
                } else {
                    r#"{"choices":[{"message":{"content":"OK"}}]}"#
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    resp_body.len(),
                    resp_body
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });

    let mock_base = format!("http://127.0.0.1:{port}/v1");

    // 1. Unsaved URL, model, and explicit new API keys should be used without mutating disk config.
    let res1 = run_api_connectivity_test(
        &state,
        Some(TestApiConnectivityRequest {
            target_tier: None,
            llm_base_url: Some(mock_base.clone()),
            llm_model: Some("draft-llm-model".to_owned()),
            llm_api_key_input: Some("draft-llm-key".to_owned()),
            asr_base_url: Some(mock_base.clone()),
            asr_model: Some("draft-asr-model".to_owned()),
            asr_api_key_input: Some("draft-asr-key".to_owned()),
        }),
    )
    .await
    .expect("run_api_connectivity_test draft");

    assert!(res1.llm_ok, "expected llm_ok, got: {}", res1.llm_message);
    assert!(
        res1.llm_message.contains("draft-llm-model"),
        "expected draft model in message, got: {}",
        res1.llm_message
    );
    assert!(res1.asr_ok, "expected asr_ok, got: {}", res1.asr_message);
    assert!(
        res1.embedder_ok,
        "expected embedder_ok, got: {}",
        res1.embedder_message
    );

    // 2. Cross-origin draft URL override with blank API keys must NOT leak saved secrets.
    let res2 = run_api_connectivity_test(
        &state,
        Some(TestApiConnectivityRequest {
            target_tier: None,
            llm_base_url: Some(mock_base.clone()),
            llm_model: Some("draft-llm-2".to_owned()),
            llm_api_key_input: Some("   ".to_owned()),
            asr_base_url: Some(mock_base.clone()),
            asr_model: Some("draft-asr-2".to_owned()),
            asr_api_key_input: Some("   ".to_owned()),
        }),
    )
    .await
    .expect("run_api_connectivity_test cross-origin blank key");
    assert!(res2.llm_ok, "expected llm_ok without leaked key: {}", res2.llm_message);
    assert!(
        !res2.asr_ok,
        "expected asr_ok == false when cross-origin ASR has no key: {}",
        res2.asr_message
    );
    assert!(
        res2.embedder_ok,
        "expected embedder_ok, got: {}",
        res2.embedder_message
    );

    let recorded = seen.lock().expect("lock seen").clone();
    assert_eq!(recorded.len(), 3, "expected 3 mock requests: {recorded:?}");
    for expected in [
        (
            "/v1/chat/completions".to_owned(),
            Some("Bearer draft-llm-key".to_owned()),
            Some("draft-llm-model".to_owned()),
        ),
        (
            "/v1/models".to_owned(),
            Some("Bearer draft-asr-key".to_owned()),
            None,
        ),
        (
            "/v1/chat/completions".to_owned(),
            None,
            Some("draft-llm-2".to_owned()),
        ),
    ] {
        assert!(
            recorded.contains(&expected),
            "missing expected request {expected:?} in {recorded:?}"
        );
    }

    // 3. Saved unreachable primary must fail directly without falling back to free LLM.
    let res_unreachable = run_api_connectivity_test(&state, None)
        .await
        .expect("run_api_connectivity_test saved unreachable");
    assert!(
        !res_unreachable.llm_ok,
        "primary connectivity test must never mask unreachable primary via free fallback: {}",
        res_unreachable.llm_message
    );

    // 4. Saved config and secrets must remain untouched.
    let after = load_settings(&paths).expect("reload settings");
    assert_eq!(after.llm_base_url, "http://127.0.0.1:1/v1");
    assert_eq!(after.llm_model, "saved-llm-model");
    assert_eq!(after.asr_base_url, "http://127.0.0.1:1/v1");
    assert_eq!(after.asr_model, "saved-asr-model");
    assert_eq!(
        state.secrets().get_openrouter_token().as_deref(),
        Some("saved-llm-secret")
    );
    assert_eq!(
        state.secrets().get_asr_api_key().as_deref(),
        Some("saved-asr-secret")
    );

    server.abort();
}

#[test]
fn profile_suggestions_format_and_apply_criteria_without_leaking_json() {
    use ideadig_core::{ProfileConfig, StanceItem};
    use ideadig_desktop_lib::commands::{
        ProfileSuggestionKind, apply_profile_suggestion_to_config,
        format_profile_suggestion_display, parse_suggestion_kind,
    };

    // Real-world `criterion_add` payload that previously leaked raw JSON into ProfileView.
    let criterion_payload = r#"{"description":"按付费能力与竞争烈度把全球分为 T0（北美）/T1（欧洲、日韩、澳新）/T2（东南亚、中东、拉美）/T3（非洲、南亚）四层；产品按付费习惯成熟度选择首发层级。","name":"出海市场分层匹配","reason":"本次 personal_doc 第三章首次给出可操作的分层规则，建议新增判据。"}"#;
    let kind = parse_suggestion_kind("criterion_add");
    assert_eq!(kind, ProfileSuggestionKind::CriterionAdd);

    let (summary, reason) = format_profile_suggestion_display(kind, criterion_payload);
    assert!(
        summary.starts_with("出海市场分层匹配：按付费能力与竞争烈度"),
        "expected formatted criterion summary, got: {summary}"
    );
    assert!(!summary.contains('{') && !summary.contains('}'));
    assert_eq!(
        reason.as_deref(),
        Some("本次 personal_doc 第三章首次给出可操作的分层规则，建议新增判据。")
    );

    let mut profile = ProfileConfig {
        stances: vec![StanceItem {
            id: "st_1".to_owned(),
            position: "旧立场".to_owned(),
            confidence: 0.8,
            source_doc_ids: Vec::new(),
        }],
        ..Default::default()
    };
    apply_profile_suggestion_to_config(
        &mut profile,
        "criterion_add",
        criterion_payload,
        "concepts/tiered-global-market",
    );
    assert_eq!(profile.criteria.len(), 1);
    assert_eq!(profile.criteria[0].name, "出海市场分层匹配");
    assert!(profile.criteria[0].description.starts_with("按付费能力"));

    // Reasoning `<think>` markup inside stance_update must be stripped cleanly.
    let think_payload = r#"{"stance_id":"st_1","proposed_position":"<think>reasoning draft</think>升级后的清晰立场","reason":"<think>check</think>补全机制"}"#;
    let (st_summary, st_reason) =
        format_profile_suggestion_display(ProfileSuggestionKind::StanceUpdate, think_payload);
    assert_eq!(st_summary, "升级后的清晰立场");
    assert_eq!(st_reason.as_deref(), Some("补全机制"));
    apply_profile_suggestion_to_config(
        &mut profile,
        "stance_update",
        think_payload,
        "claims/test",
    );
    assert_eq!(profile.stances[0].position, "升级后的清晰立场");

    // Arbitrary unknown JSON keys must never leak raw JSON braces into UI or profile.yaml.
    let unknown_payload = r#"{"unexpected_field":"自定义要点","stance_id":"st_999"}"#;
    let (unk_summary, unk_reason) =
        format_profile_suggestion_display(ProfileSuggestionKind::StanceAdd, unknown_payload);
    assert_eq!(unk_summary, "自定义要点");
    assert!(!unk_summary.contains('{') && !unk_summary.contains('}'));
    assert!(unk_reason.is_none());

    let empty_payload = r#"{"stance_id":"st_missing"}"#;
    let before_stances = profile.stances.len();
    apply_profile_suggestion_to_config(&mut profile, "stance_add", empty_payload, "claims/x");
    assert_eq!(
        profile.stances.len(),
        before_stances,
        "missing text fields must never persist raw JSON into profile stances"
    );
}

#[tokio::test]
async fn connectivity_test_local_cpu_loads_bundled_model() {
    use ideadig_desktop_lib::commands::{TestApiConnectivityRequest, run_api_connectivity_test};

    let tmp = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::new(tmp.path().join("ideadig"));
    let secrets = SecretStore::encrypted_file(paths.secrets_path());
    let state = AppState::bootstrap(paths.clone(), secrets, tokio::runtime::Handle::current())
        .expect("bootstrap");

    let res = run_api_connectivity_test(
        &state,
        Some(TestApiConnectivityRequest {
            target_tier: None,
            llm_base_url: Some("http://127.0.0.1:9".to_owned()),
            llm_model: Some("unused".to_owned()),
            llm_api_key_input: None,
            asr_base_url: Some("http://127.0.0.1:9".to_owned()),
            asr_model: None,
            asr_api_key_input: None,
        }),
    )
    .await
    .expect("run local cpu connectivity test");

    assert!(
        res.embedder_ok,
        "expected local CPU embedder ok, got: {}",
        res.embedder_message
    );
    assert!(
        res.embedder_message.contains("blink-multilingual-64M-int8"),
        "expected bundled model name in message: {}",
        res.embedder_message
    );
}

#[tokio::test]
async fn connectivity_test_scopes_saved_secrets_to_same_origin() {
    use std::sync::{Arc, Mutex};
    use ideadig_core::{load_settings, save_settings};
    use ideadig_desktop_lib::commands::{TestApiConnectivityRequest, run_api_connectivity_test};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    type SeenAuth = Arc<Mutex<Vec<(String, Option<String>)>>>;

    async fn spawn_auth_recorder() -> (u16, SeenAuth, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let seen: SeenAuth = Arc::new(Mutex::new(Vec::new()));
        let seen_c = Arc::clone(&seen);
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let seen_c = Arc::clone(&seen_c);
                tokio::spawn(async move {
                    let mut raw = Vec::new();
                    let mut buf = [0u8; 4096];
                    let mut header_end = None;
                    let mut content_len = 0usize;
                    loop {
                        let Ok(n) = stream.read(&mut buf).await else {
                            return;
                        };
                        if n == 0 {
                            break;
                        }
                        raw.extend_from_slice(&buf[..n]);
                        if header_end.is_none()
                            && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n")
                        {
                            header_end = Some(pos + 4);
                            let head = String::from_utf8_lossy(&raw[..pos]);
                            for line in head.lines() {
                                if let Some((k, v)) = line.split_once(':')
                                    && k.eq_ignore_ascii_case("content-length")
                                {
                                    content_len = v.trim().parse().unwrap_or(0);
                                }
                            }
                        }
                        if let Some(hend) = header_end
                            && raw.len() >= hend + content_len
                        {
                            break;
                        }
                    }

                    let hend = header_end.unwrap_or(raw.len());
                    let head = String::from_utf8_lossy(&raw[..hend]);
                    let path = head
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("")
                        .to_owned();
                    let auth = head.lines().find_map(|line| {
                        let (k, v) = line.split_once(':')?;
                        k.eq_ignore_ascii_case("authorization")
                            .then(|| v.trim().to_owned())
                    });
                    seen_c.lock().expect("lock seen").push((path.clone(), auth));

                    let resp_body = if path.ends_with("/decisions") || path.ends_with("/systemone")
                    {
                        r#"{"answers":{"is_relevant":{"noul":0.85},"info_gain":{"score":3},"novel_topic_signal":{"noul":0.4},"matched_node":{"choice":"node_probe"}}}"#
                    } else if path.ends_with("/models") {
                        r#"{"data":[{"id":"cohere/transcribe-2-nano"}]}"#
                    } else {
                        r#"{"choices":[{"message":{"content":"OK"}}]}"#
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        resp_body.len(),
                        resp_body
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                });
            }
        });
        (port, seen, handle)
    }

    let (saved_port, saved_seen, saved_server) = spawn_auth_recorder().await;
    let (other_port, other_seen, other_server) = spawn_auth_recorder().await;

    let dir = tempdir().expect("tempdir");
    let paths = AppPaths::new(dir.path());
    paths.ensure_dirs().expect("ensure_dirs");

    let secrets = SecretStore::encrypted_file(paths.secrets_path());
    secrets
        .set_openrouter_token("saved-llm-secret")
        .expect("set llm key");
    secrets
        .set_asr_api_key("saved-asr-secret")
        .expect("set asr key");

    let mut cfg = load_settings(&paths).expect("load_settings");
    cfg.llm_base_url = format!("http://127.0.0.1:{saved_port}/v1");
    cfg.asr_base_url = format!("http://127.0.0.1:{saved_port}/v1");
    save_settings(&paths, &cfg).expect("save_settings");

    let state = AppState::bootstrap(paths.clone(), secrets, tokio::runtime::Handle::current())
        .expect("bootstrap");

    // 1. Same-origin base_url override (different path, same scheme/host/port) with empty keys
    //    should still fall back to saved secrets.
    let same_origin_override = format!("http://127.0.0.1:{saved_port}/v2");
    let res_same = run_api_connectivity_test(
        &state,
        Some(TestApiConnectivityRequest {
            target_tier: None,
            llm_base_url: Some(same_origin_override.clone()),
            llm_model: Some("draft-llm".to_owned()),
            llm_api_key_input: Some("  ".to_owned()),
            asr_base_url: Some(same_origin_override),
            asr_model: Some("draft-asr".to_owned()),
            asr_api_key_input: None,
        }),
    )
    .await
    .expect("same-origin connectivity test");
    assert!(res_same.llm_ok, "expected llm_ok: {}", res_same.llm_message);
    assert!(res_same.asr_ok, "expected asr_ok: {}", res_same.asr_message);
    assert!(
        res_same.embedder_ok,
        "expected embedder_ok: {}",
        res_same.embedder_message
    );

    // 2. Cross-origin base_url override with empty keys must NOT send saved secrets.
    let cross_origin_override = format!("http://127.0.0.1:{other_port}/v1");
    let res_cross = run_api_connectivity_test(
        &state,
        Some(TestApiConnectivityRequest {
            target_tier: None,
            llm_base_url: Some(cross_origin_override.clone()),
            llm_model: Some("draft-llm".to_owned()),
            llm_api_key_input: Some(String::new()),
            asr_base_url: Some(cross_origin_override),
            asr_model: Some("draft-asr".to_owned()),
            asr_api_key_input: Some(String::new()),
        }),
    )
    .await
    .expect("cross-origin connectivity test");
    assert!(res_cross.llm_ok, "expected llm_ok: {}", res_cross.llm_message);
    assert!(
        !res_cross.asr_ok,
        "cross-origin ASR without key must not leak saved key"
    );

    let saved_reqs = saved_seen.lock().expect("lock saved_seen").clone();
    assert_eq!(saved_reqs.len(), 2, "expected 2 saved_reqs: {saved_reqs:?}");
    for expected in [
        (
            "/v2/chat/completions".to_owned(),
            Some("Bearer saved-llm-secret".to_owned()),
        ),
        (
            "/v2/models".to_owned(),
            Some("Bearer saved-asr-secret".to_owned()),
        ),
    ] {
        assert!(
            saved_reqs.contains(&expected),
            "missing expected saved request {expected:?} in {saved_reqs:?}"
        );
    }

    let other_reqs = other_seen.lock().expect("lock other_seen").clone();
    assert_eq!(other_reqs.len(), 1, "expected 1 other_req: {other_reqs:?}");
    assert_eq!(other_reqs[0], ("/v1/chat/completions".to_owned(), None));

    saved_server.abort();
    other_server.abort();
}

#[test]
fn media_protocol_filename_validation_and_mime_types() {
    use ideadig_desktop_lib::{
        media_content_type, read_media_protocol_file, resolve_media_protocol_filename,
    };

    let valid_md5 = "e4d909c290d0fb1ca068ffaddf22cbd0";
    assert_eq!(
        resolve_media_protocol_filename(&format!("/{valid_md5}.jpg")).as_deref(),
        Some("e4d909c290d0fb1ca068ffaddf22cbd0.jpg")
    );
    assert_eq!(
        resolve_media_protocol_filename(&format!("/media/{valid_md5}.webp")).as_deref(),
        Some("e4d909c290d0fb1ca068ffaddf22cbd0.webp")
    );
    assert_eq!(
        resolve_media_protocol_filename("/%654d909c290d0fb1ca068ffaddf22cbd0.png").as_deref(),
        Some("e4d909c290d0fb1ca068ffaddf22cbd0.png")
    );

    for bad in [
        "",
        "/",
        "/.",
        "/..",
        "/abc.png",
        "/E4D909C290D0FB1CA068FFADDF22CBD0.jpg",
        "/e4d909c290d0fb1ca068ffaddf22cbd.jpg",
        "/e4d909c290d0fb1ca068ffaddf22cbd0.txt",
        "/e4d909c290d0fb1ca068ffaddf22cbd0.JPG",
        "/../etc/passwd",
        "/media/../e4d909c290d0fb1ca068ffaddf22cbd0.jpg",
        "/sub/e4d909c290d0fb1ca068ffaddf22cbd0.jpg",
        "/sub\\e4d909c290d0fb1ca068ffaddf22cbd0.jpg",
        "/%2e%2e/e4d909c290d0fb1ca068ffaddf22cbd0.jpg",
    ] {
        assert!(
            resolve_media_protocol_filename(bad).is_none(),
            "expected invalid filename to be rejected: {bad}"
        );
    }

    let tmp = tempdir().expect("tempdir");
    let media_dir = tmp.path().join("media");
    fs::create_dir_all(&media_dir).expect("mkdir media");
    let real_img = media_dir.join(format!("{valid_md5}.jpg"));
    fs::write(&real_img, b"jpeg-bytes").expect("write real img");

    let (bytes, mime) = read_media_protocol_file(&media_dir, &format!("/{valid_md5}.jpg"))
        .expect("read valid md5 file");
    assert_eq!(bytes, b"jpeg-bytes");
    assert_eq!(mime, "image/jpeg");

    assert_eq!(
        read_media_protocol_file(&media_dir, "/arbitrary.jpg"),
        Err(400)
    );

    #[cfg(unix)]
    {
        let outside_secret = tmp.path().join("outside_secret.txt");
        fs::write(&outside_secret, b"top-secret").expect("write outside secret");
        let symlink_name = "0123456789abcdef0123456789abcdef.png";
        let symlink_path = media_dir.join(symlink_name);
        std::os::unix::fs::symlink(&outside_secret, &symlink_path).expect("create symlink");
        assert_eq!(
            read_media_protocol_file(&media_dir, &format!("/{symlink_name}")),
            Err(403),
            "symlinks inside media_dir must be rejected"
        );
    }

    assert_eq!(media_content_type("a.jpg"), "image/jpeg");
    assert_eq!(media_content_type("a.JPEG"), "image/jpeg");
    assert_eq!(media_content_type("a.png"), "image/png");
    assert_eq!(media_content_type("a.gif"), "image/gif");
    assert_eq!(media_content_type("a.webp"), "image/webp");
    assert_eq!(media_content_type("a.avif"), "image/avif");
    assert_eq!(media_content_type("a.svg"), "image/svg+xml");
    assert_eq!(media_content_type("a.bmp"), "image/bmp");
}

#[tokio::test]
async fn storage_directory_switch_migration_and_live_reload() {
    use std::sync::Arc;
    use ideadig_core::{StudioProjectRow, load_settings, save_settings};
    use ideadig_desktop_lib::commands::{
        UpdateStorageDirectoryRequest, apply_storage_directory_update,
    };
    use ideadig_desktop_lib::state::StudioPptxMeta;

    let tmp = tempdir().expect("tempdir");
    let bootstrap_dir = tmp.path().join("bootstrap_data");
    let initial_paths = AppPaths::new(&bootstrap_dir);
    initial_paths.ensure_dirs().expect("ensure_dirs");

    let mut init_cfg = load_settings(&initial_paths).expect("load initial settings");
    init_cfg.free_llm_fallback_enabled = false;
    init_cfg.free_llm_auto_discover = false;
    save_settings(&initial_paths, &init_cfg).expect("save initial settings");

    let secrets = SecretStore::encrypted_file(initial_paths.secrets_path());
    let state = Arc::new(
        AppState::bootstrap(
            initial_paths.clone(),
            secrets,
            tokio::runtime::Handle::current(),
        )
        .expect("bootstrap"),
    );

    // Seed settings, DB rows, Studio export artifact + meta, media file, and a Wiki page.
    let mut cfg = load_settings(&state.paths()).expect("load_settings");
    cfg.llm_model = "custom/model-before-move".to_owned();
    save_settings(&state.paths(), &cfg).expect("save_settings");

    state
        .db()
        .upsert_corpus_doc(&NewCorpusDoc {
            id: Some("doc_move_1".to_owned()),
            path: "/tmp/move-note.md".to_owned(),
            sha256: "move123".to_owned(),
            format: "markdown".to_owned(),
            origin: "watched_dir".to_owned(),
            title: "存储目录迁移测试笔记".to_owned(),
            extracted_text: "测试主目录切换后语料、信息流与全部子目录完整保留。".to_owned(),
            word_count: 20,
            ingested_at: None,
            status: Some("active".to_owned()),
        })
        .expect("upsert corpus doc");
    state
        .db()
        .upsert_feed_item(&NewFeedItem {
            external_id: "move_item_1".to_owned(),
            canonical_url: "https://example.com/storage-move-test".to_owned(),
            title: "存储目录迁移测试信息流".to_owned(),
            author: Some("bob".to_owned()),
            platform: "zhihu".to_owned(),
            raw_text: "![img](media/e4d909c290d0fb1ca068ffaddf22cbd0.jpg)".to_owned(),
            full_text_fetched: true,
            rank_score: 0.88,
            ..Default::default()
        })
        .expect("upsert feed item");

    let initial_uploaded_file = state.paths().uploads_dir().join("uploaded-note.md");
    fs::create_dir_all(state.paths().uploads_dir()).expect("mkdir initial uploads dir");
    fs::write(&initial_uploaded_file, b"# Uploaded Note\nbody").expect("write uploaded doc");
    state
        .db()
        .upsert_corpus_doc(&NewCorpusDoc {
            id: Some("doc_uploaded_move_1".to_owned()),
            path: initial_uploaded_file.display().to_string(),
            sha256: "upload123".to_owned(),
            format: "markdown".to_owned(),
            origin: "uploaded".to_owned(),
            title: "已上传个人笔记".to_owned(),
            extracted_text: "上传的文档路径在主目录迁移后必须同步重定向。".to_owned(),
            word_count: 16,
            ingested_at: None,
            status: Some("active".to_owned()),
        })
        .expect("upsert uploaded corpus doc");

    let initial_pptx_dir = state.paths().exports_dir().join("studio-ppt_move_1");
    fs::create_dir_all(&initial_pptx_dir).expect("mkdir initial pptx dir");
    let initial_pptx_file = initial_pptx_dir.join("deck.pptx");
    fs::write(&initial_pptx_file, b"fake-pptx-bytes").expect("write fake pptx");
    state
        .db()
        .upsert_studio_project(&StudioProjectRow {
            id: "ppt_move_1".to_owned(),
            topic: "Export Remap Deck".to_owned(),
            output_kind: "ppt".to_owned(),
            pi_session_id: None,
            blueprint_json: None,
            draft_md: None,
            last_export_path: Some(initial_pptx_file.display().to_string()),
            updated_at: "2026-01-01T00:00:00Z".to_owned(),
        })
        .expect("upsert studio project");
    state.save_studio_pptx_meta(
        "ppt_move_1",
        StudioPptxMeta {
            pptx_phase: Some("build".to_owned()),
            pptx_outline: Vec::new(),
            pptx_path: Some(initial_pptx_file.display().to_string()),
            pptx_slide_summaries: vec!["P1 Intro".to_owned()],
        },
    );

    let media_name = "e4d909c290d0fb1ca068ffaddf22cbd0.jpg";
    fs::write(state.paths().media_dir().join(media_name), b"fake-jpeg-bytes")
        .expect("write media file");

    let wiki_page_path = state
        .wiki_store()
        .wiki_root()
        .join("concepts")
        .join("storage-switch.md");
    fs::create_dir_all(wiki_page_path.parent().expect("parent")).expect("mkdir wiki concepts");
    fs::write(
        &wiki_page_path,
        "---\ntitle: Storage Switch Wiki\ntype: concept\nstatus: active\nconfidence: 0.8\nupdated_at: \"2026-01-01T00:00:00Z\"\ndirections:\n  - engineering\nmethodologies_applied:\n  - 第一性原理\nsources: []\nlinks: []\n---\n\n## 客观事实（Fact）\n\nWiki page survives root directory relocation.\n",
    )
    .expect("write wiki page");

    // 0a. Reject directory migration while manual bookmark sync guard is held.
    {
        let _bm_guard = state.task_coordinator()
            .try_acquire_bookmark_sync()
            .expect("acquire bookmark sync guard");
        let busy_err = apply_storage_directory_update(
            &state,
            Some(&bootstrap_dir),
            UpdateStorageDirectoryRequest {
                new_path: Some(tmp.path().join("blocked_root").display().to_string()),
                move_existing_contents: true,
                restart_if_needed: false,
            },
        )
        .await;
        assert!(
            busy_err.is_err(),
            "storage migration must be rejected while manual bookmark sync is running"
        );
    }

    // 0b. Reject migration into a target root containing conflicting media or DB/WAL files.
    let conflict_root = tmp.path().join("conflict_root");
    fs::create_dir_all(conflict_root.join("media")).expect("mkdir conflict media");
    fs::write(
        conflict_root.join("media").join(media_name),
        b"precious-target-bytes",
    )
    .expect("write conflicting target media file");
    let conflict_err = apply_storage_directory_update(
        &state,
        Some(&bootstrap_dir),
        UpdateStorageDirectoryRequest {
            new_path: Some(conflict_root.display().to_string()),
            move_existing_contents: true,
            restart_if_needed: false,
        },
    )
    .await;
    assert!(
        conflict_err.is_err(),
        "migration must reject conflicting target files"
    );
    assert_eq!(
        fs::read(conflict_root.join("media").join(media_name)).expect("target file untouched"),
        b"precious-target-bytes"
    );
    assert_eq!(
        fs::read(state.paths().media_dir().join(media_name)).expect("source file untouched"),
        b"fake-jpeg-bytes"
    );

    let conflict_db_root = tmp.path().join("conflict_db_root");
    fs::create_dir_all(conflict_db_root.join("db")).expect("mkdir conflict db");
    fs::write(
        conflict_db_root.join("db").join("ideadig.db-wal"),
        b"existing-wal",
    )
    .expect("write existing target wal");
    let db_conflict_err = apply_storage_directory_update(
        &state,
        Some(&bootstrap_dir),
        UpdateStorageDirectoryRequest {
            new_path: Some(conflict_db_root.display().to_string()),
            move_existing_contents: true,
            restart_if_needed: false,
        },
    )
    .await;
    assert!(
        db_conflict_err.is_err(),
        "migration must reject target root containing existing DB/WAL files"
    );
    assert_eq!(
        fs::read(conflict_db_root.join("db").join("ideadig.db-wal"))
            .expect("existing wal preserved"),
        b"existing-wal"
    );

    // 0c. Reject moving data_root into its own subdirectory.
    let nested_root = bootstrap_dir.join("nested_sub");
    let nested_err = apply_storage_directory_update(
        &state,
        Some(&bootstrap_dir),
        UpdateStorageDirectoryRequest {
            new_path: Some(nested_root.display().to_string()),
            move_existing_contents: true,
            restart_if_needed: false,
        },
    )
    .await;
    assert!(
        nested_err.is_err(),
        "moving data_root into its own subdirectory must fail"
    );

    // 1. Move data_root with move_existing_contents = true; verify all subdirectories follow root,
    //    settings/DB/Wiki/media/Studio exports migrate together, and storage.json stays in bootstrap_dir.
    let custom_root = tmp.path().join("custom_root");
    let root_res = apply_storage_directory_update(
        &state,
        Some(&bootstrap_dir),
        UpdateStorageDirectoryRequest {
            new_path: Some(custom_root.display().to_string()),
            move_existing_contents: true,
            restart_if_needed: false,
        },
    )
    .await
    .expect("move data_root");
    assert!(root_res.moved_items_count >= 1);
    assert!(root_res.requires_restart);
    assert!(!root_res.restarting);
    assert!(root_res.directories.is_custom);
    assert_eq!(
        root_res.directories.current_path,
        custom_root.display().to_string()
    );
    assert_eq!(
        root_res.app_status.data_dir,
        custom_root.display().to_string()
    );
    assert_eq!(root_res.settings.llm_model, "custom/model-before-move:floor");
    assert_eq!(root_res.app_status.corpus_count, 2);
    assert_eq!(root_res.app_status.unread_feed_count, 1);

    for sub in &root_res.directories.subdirectories {
        assert_eq!(
            sub.path,
            custom_root.join(&sub.name).display().to_string(),
            "subdirectory {} must derive strictly from data_root",
            sub.name
        );
    }

    assert_eq!(state.paths().root, custom_root);
    assert_eq!(state.paths().db_dir(), custom_root.join("db"));
    assert_eq!(state.paths().wiki_dir(), custom_root.join("wiki"));
    assert_eq!(state.paths().media_dir(), custom_root.join("media"));
    assert_eq!(state.paths().exports_dir(), custom_root.join("exports"));
    assert_eq!(
        state.social().media_dir().as_deref(),
        Some(custom_root.join("media").as_path())
    );
    assert_eq!(
        fs::read(custom_root.join("media").join(media_name)).expect("read moved media"),
        b"fake-jpeg-bytes"
    );

    let expected_uploaded = custom_root
        .join("uploads")
        .join("uploaded-note.md")
        .display()
        .to_string();
    assert!(custom_root.join("uploads").join("uploaded-note.md").is_file());
    let uploaded_docs: Vec<_> = state
        .db()
        .list_corpus_docs(None)
        .expect("list corpus docs")
        .into_iter()
        .filter(|d| d.origin == "uploaded")
        .collect();
    assert_eq!(uploaded_docs.len(), 1);
    assert_eq!(
        uploaded_docs[0].path, expected_uploaded,
        "uploaded corpus_docs.path must be remapped to new root uploads dir"
    );

    let expected_pptx = custom_root
        .join("exports")
        .join("studio-ppt_move_1")
        .join("deck.pptx")
        .display()
        .to_string();
    assert!(
        custom_root
            .join("exports")
            .join("studio-ppt_move_1")
            .join("deck.pptx")
            .is_file()
    );
    let remapped_row = state
        .db()
        .get_studio_project("ppt_move_1")
        .expect("get studio project")
        .expect("studio project exists");
    assert_eq!(
        remapped_row.last_export_path.as_deref(),
        Some(expected_pptx.as_str()),
        "studio_projects.last_export_path must be remapped to new root exports dir"
    );
    let remapped_meta = state
        .studio_pptx_meta
        .lock()
        .expect("lock studio_pptx_meta")
        .get("ppt_move_1")
        .cloned()
        .expect("studio_pptx_meta reloaded");
    assert_eq!(
        remapped_meta.pptx_path.as_deref(),
        Some(expected_pptx.as_str()),
        "in-memory studio_pptx_meta.pptx_path must be remapped to new root exports dir"
    );

    let backend_hit = state
        .tool_backend
        .corpus_search(CorpusSearchParams {
            query: "存储目录迁移".to_owned(),
            limit: Some(5),
        })
        .await
        .expect("backend corpus_search after root move");
    assert_eq!(backend_hit["count"].as_u64(), Some(1));

    let moved_page = state
        .wiki_store()
        .read("concepts/storage-switch")
        .expect("read moved wiki page after live reload");
    assert_eq!(moved_page.title, "Storage Switch Wiki");

    assert!(
        AppPaths::storage_config_path_in(&bootstrap_dir).is_file(),
        "storage.json must remain in bootstrap_dir"
    );
    assert!(
        !AppPaths::storage_config_path_in(&custom_root).exists(),
        "storage.json must never be moved into the new data_root"
    );
    let persisted = AppPaths::load_storage_config_from(&bootstrap_dir);
    assert_eq!(persisted.data_root, Some(custom_root.clone()));

    // 2. Switch data_root with move_existing_contents = false -> fresh empty root & DB.
    let fresh_root = tmp.path().join("fresh_empty_root");
    let switch_res = apply_storage_directory_update(
        &state,
        Some(&bootstrap_dir),
        UpdateStorageDirectoryRequest {
            new_path: Some(fresh_root.display().to_string()),
            move_existing_contents: false,
            restart_if_needed: false,
        },
    )
    .await
    .expect("switch data_root without moving");
    assert_eq!(switch_res.moved_items_count, 0);
    assert_eq!(switch_res.app_status.corpus_count, 0);
    assert_eq!(switch_res.app_status.unread_feed_count, 0);
    assert_eq!(state.paths().root, fresh_root);
    let backend_empty = state
        .tool_backend
        .corpus_search(CorpusSearchParams {
            query: "存储目录迁移".to_owned(),
            limit: Some(5),
        })
        .await
        .expect("backend corpus_search on fresh root");
    assert_eq!(backend_empty["count"].as_u64(), Some(0));

    // 3. Reset data_root to default (new_path = None) without moving contents.
    let reset_res = apply_storage_directory_update(
        &state,
        Some(&bootstrap_dir),
        UpdateStorageDirectoryRequest {
            new_path: None,
            move_existing_contents: false,
            restart_if_needed: false,
        },
    )
    .await
    .expect("reset data_root to default");
    assert!(!reset_res.directories.is_custom);
    assert_eq!(state.paths().root, bootstrap_dir);
    let persisted_reset = AppPaths::load_storage_config_from(&bootstrap_dir);
    assert_eq!(persisted_reset.data_root, None);

    state.shutdown_background_tasks();
}


#[tokio::test]
async fn feed_bookmark_isolation_and_clear_fetched_guards() {
    use std::sync::Arc;
    use ideadig_core::{Direction, InterestNode, InterestsConfig, NewArticle, SourceRow, save_interests};
    use ideadig_desktop_lib::commands::{
        BookmarkTreeRequest, FeedFilterRequest, FeedTabFilter, ReadState, build_app_status,
        clear_active_search_feed, clear_rss_feed, load_feed_item_detail, query_bookmark_tree,
        query_feed_items, GetFeedItemDetailRequest,
    };

    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::new(tmp.path());
    paths.ensure_dirs().expect("ensure_dirs");

    let secrets = SecretStore::in_memory();
    let state = Arc::new(
        AppState::bootstrap(paths.clone(), secrets, tokio::runtime::Handle::current())
            .expect("bootstrap"),
    );

    save_interests(
        &state.paths(),
        &InterestsConfig {
            directions: vec![Direction {
                id: "dir_ai".to_owned(),
                name: "AI Systems".to_owned(),
                description: String::new(),
                weight: 1.0,
                nodes: vec![InterestNode {
                    id: "node_agents".to_owned(),
                    name: "Local Agents".to_owned(),
                    description: String::new(),
                    weight: 1.0,
                    source: "manual".to_owned(),
                }],
            }],
            custom_keywords: Vec::new(),
            pending_candidates: Vec::new(),
        },
    )
    .expect("save_interests");

    // Seed 1 unread high-gain in-pool RSS item + 1 unread high-gain external bookmark.
    let rss_id = state
        .db()
        .upsert_article(&NewArticle {
            external_id: "rss-iso-1".to_owned(),
            canonical_url: "https://example.org/rss-iso-1".to_owned(),
            title: "Daily RSS High Gain".to_owned(),
            author: Some("Author A".to_owned()),
            platform: "rss".to_owned(),
            published_at: Some("2026-12-20T08:00:00Z".to_owned()),
            raw_text: "Daily RSS body".to_owned(),
            in_pool: true,
            is_bookmark: false,
            ..Default::default()
        })
        .expect("insert rss item")
        .item_id()
        .to_owned();
    state
        .db()
        .update_article_rerank(
            &rss_id,
            &ideadig_core::ArticleRerankUpdate {
                score_info_gain: 0.92,
                rank_score: 0.9,
                ..Default::default()
            },
        )
        .expect("update rss rerank");

    let bm_id = state
        .db()
        .upsert_article(&NewArticle {
            external_id: "zh-iso-1".to_owned(),
            canonical_url: "https://zhuanlan.zhihu.com/p/iso-1".to_owned(),
            title: "External Zhihu Bookmark".to_owned(),
            author: Some("Author B".to_owned()),
            platform: "zhihu".to_owned(),
            published_at: Some("2026-12-20T07:00:00Z".to_owned()),
            raw_text: "Full bookmark body text".to_owned(),
            is_bookmark: true,
            in_pool: false,
            ..Default::default()
        })
        .expect("insert bookmark item")
        .item_id()
        .to_owned();
    state
        .db()
        .update_article_rerank(
            &bm_id,
            &ideadig_core::ArticleRerankUpdate {
                score_info_gain: 0.95,
                rank_score: 0.95,
                ..Default::default()
            },
        )
        .expect("update bm rerank");

    state
        .db()
        .upsert_source(&SourceRow {
            id: "rss_iso_src".to_owned(),
            kind: "rss".to_owned(),
            platform: "rss".to_owned(),
            config_json: r#"{"title":"Iso Feed","xml_url":"https://example.org/iso.xml"}"#
                .to_owned(),
            cursor: None,
            etag: Some("\"etag-iso\"".to_owned()),
            last_modified: Some("Sat, 20 Dec 2026 08:00:00 GMT".to_owned()),
            last_sync_at: Some("2026-12-20T08:30:00Z".to_owned()),
            last_error: Some("503".to_owned()),
        })
        .expect("upsert rss source");
    state
        .db()
        .set_source_skip_until("rss_iso_src", Some("2026-12-21T08:30:00Z"))
        .expect("set skip_until");

    // 1. build_app_status unread_feed_count must count only non-bookmark unread items.
    let status = build_app_status(&state).await.expect("build_app_status");
    assert_eq!(status.unread_feed_count, 1);

    // 2. query_feed_items on Recommended / All / Unread / HighGain must exclude bookmarks.
    for tab in [
        FeedTabFilter::Recommended,
        FeedTabFilter::All,
        FeedTabFilter::Unread,
        FeedTabFilter::HighGain,
    ] {
        let items = query_feed_items(
            &state,
            FeedFilterRequest {
                tab,
                date: None,
                platform: None,
                feedback: None,
                unread_only: false,
                query: None,
                limit: Some(50),
                offset: Some(0),
            },
        )
        .await
        .expect("query_feed_items");
        assert_eq!(items.len(), 1, "tab {tab:?} must only contain non-bookmark item");
        assert_eq!(items[0].id, rss_id);
        assert_eq!(items[0].raw_text, "Daily RSS body");
        assert!(!items[0].is_bookmark);
        assert!(items[0].in_pool);
    }

    // 3. query_bookmark_tree + load_feed_item_detail.
    let tree = query_bookmark_tree(&state, BookmarkTreeRequest { query: None })
        .await
        .expect("query_bookmark_tree");
    assert_eq!(tree.len(), 1);
    assert_eq!(tree[0].id, bm_id);
    assert_eq!(tree[0].platform, "zhihu");
    assert_eq!(tree[0].read_state, ReadState::Unread);

    let detail = load_feed_item_detail(
        &state,
        GetFeedItemDetailRequest {
            item_id: bm_id.clone(),
        },
    )
    .await
    .expect("load_feed_item_detail");
    assert_eq!(detail.id, bm_id);
    assert_eq!(detail.raw_text, "Full bookmark body text");
    assert!(detail.is_bookmark);
    assert!(!detail.in_pool);

    let missing_err = load_feed_item_detail(
        &state,
        GetFeedItemDetailRequest {
            item_id: "nonexistent_item_id".to_owned(),
        },
    )
    .await;
    assert!(missing_err.is_err());

    // 4a. RSS clear and Active Search clear guard independently on their own background tracks.
    let active_search_id = state
        .db()
        .upsert_article(&NewArticle {
            external_id: "tw-search-dir-1".to_owned(),
            canonical_url: "https://x.com/agent_lab/status/9001".to_owned(),
            title: "Active Search Agent Thread".to_owned(),
            author: Some("agent_lab".to_owned()),
            platform: "twitter".to_owned(),
            published_at: Some("2026-12-20T09:00:00Z".to_owned()),
            raw_text: "Active search hit outside top-N RSS".to_owned(),
            is_bookmark: false,
            in_pool: false,
            ..Default::default()
        })
        .expect("insert active search item")
        .item_id()
        .to_owned();

    let as_items = query_feed_items(
        &state,
        FeedFilterRequest {
            tab: FeedTabFilter::ActiveSearch,
            date: None,
            platform: None,
            feedback: None,
            unread_only: false,
            query: None,
            limit: Some(50),
            offset: Some(0),
        },
    )
    .await
    .expect("query ActiveSearch");
    assert_eq!(as_items.len(), 1);
    assert_eq!(as_items[0].id, active_search_id);

    {
        let _rss_guard = state
            .task_coordinator()
            .try_acquire_track_for_test(ideadig_desktop_lib::host_event::SyncTrack::Rss)
            .expect("acquire rss guard");
        let syncing_err = clear_rss_feed(&state).await;
        assert!(
            syncing_err.is_err(),
            "clear_rss_feed must reject while syncing == true"
        );
    }

    {
        let _search_guard = state
            .task_coordinator()
            .try_acquire_track_for_test(ideadig_desktop_lib::host_event::SyncTrack::ActiveSearch)
            .expect("acquire active search guard");
        let search_err = clear_active_search_feed(&state).await;
        assert!(
            search_err.is_err(),
            "clear_active_search_feed must reject while active_search_running == true"
        );
        let search_mig_err = state.task_coordinator().try_acquire_storage_migration();
        assert!(
            search_mig_err.is_err(),
            "storage migration must reject while active_search_running == true"
        );
        let st_during_search = build_app_status(&state)
            .await
            .expect("build_app_status while active search running");
        assert!(st_during_search.active_search_running);
        assert!(!st_during_search.syncing);
        assert!(!st_during_search.bookmark_sync_running);
    }

    // Bookmark sync status is exposed independently and blocks storage migration.
    {
        let _bm_guard = state
            .task_coordinator()
            .try_acquire_track_for_test(ideadig_desktop_lib::host_event::SyncTrack::Bookmarks)
            .expect("acquire bookmark guard");
        let st_during_bm = build_app_status(&state)
            .await
            .expect("build_app_status while bookmark sync running");
        assert!(st_during_bm.bookmark_sync_running);
        assert!(!st_during_bm.syncing);
        assert!(!st_during_bm.active_search_running);
        assert!(
            state.task_coordinator().try_acquire_storage_migration().is_err(),
            "storage migration must reject while bookmark_sync_running == true"
        );
    }

    // 4b. clear_rss_feed & clear_active_search_feed reject while storage migration is active.
    {
        let _mig_guard = state.task_coordinator()
            .try_acquire_storage_migration()
            .expect("acquire storage migration guard");
        let mig_err = clear_rss_feed(&state).await;
        assert!(
            mig_err.is_err(),
            "clear_rss_feed must reject while storage migration is active"
        );
        let search_mig_clear_err = clear_active_search_feed(&state).await;
        assert!(
            search_mig_clear_err.is_err(),
            "clear_active_search_feed must reject while storage migration is active"
        );
    }

    // 4c. clear_rss_feed clears ONLY RSS, preserving active search & bookmarks.
    let cleared = clear_rss_feed(&state)
        .await
        .expect("clear_rss_feed when idle");
    assert_eq!(cleared.deleted_items, 1);
    assert_eq!(cleared.reset_rss_sources, 1);

    let after_rss_clear = query_feed_items(
        &state,
        FeedFilterRequest {
            tab: FeedTabFilter::All,
            date: None,
            platform: None,
            feedback: None,
            unread_only: false,
            query: None,
            limit: Some(50),
            offset: Some(0),
        },
    )
    .await
    .expect("all after rss clear");
    assert_eq!(after_rss_clear.len(), 1);
    assert_eq!(after_rss_clear[0].id, active_search_id);

    // 4d. clear_active_search_feed clears ONLY active search, preserving bookmarks.
    let cleared_search = clear_active_search_feed(&state)
        .await
        .expect("clear_active_search_feed when idle");
    assert_eq!(cleared_search.deleted_items, 1);

    let after_search_clear = query_feed_items(
        &state,
        FeedFilterRequest {
            tab: FeedTabFilter::All,
            date: None,
            platform: None,
            feedback: None,
            unread_only: false,
            query: None,
            limit: Some(50),
            offset: Some(0),
        },
    )
    .await
    .expect("all after active search clear");
    assert!(after_search_clear.is_empty());

    let status_after = build_app_status(&state)
        .await
        .expect("build_app_status after clear");
    assert_eq!(status_after.unread_feed_count, 0);

    let tree_after = query_bookmark_tree(&state, BookmarkTreeRequest { query: None })
        .await
        .expect("bookmark tree after clear");
    assert_eq!(tree_after.len(), 1);
    assert_eq!(tree_after[0].id, bm_id);

    let rss_sources = state
        .db()
        .list_sources(Some("rss"))
        .expect("list rss sources after clear");
    assert_eq!(rss_sources.len(), 1);
    assert_eq!(rss_sources[0].etag, None);
    assert_eq!(rss_sources[0].last_modified, None);
    assert_eq!(rss_sources[0].last_sync_at, None);
    assert_eq!(rss_sources[0].last_error, None);
    assert!(
        state
            .db()
            .list_source_skip_until("rss")
            .expect("skip_until after clear")
            .is_empty()
    );

    state.shutdown_background_tasks();
}


#[tokio::test]
async fn test_clear_generated_profile_and_wiki_hot_rebuilds() {
    use std::sync::Arc;
    use ideadig_core::{
        Direction, InterestNode, InterestsConfig, PendingInterestCandidate, ProfileConfig,
        StanceItem, load_interests, load_profile, save_interests, save_profile,
    };

    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::new(tmp.path());
    paths.ensure_dirs().expect("ensure_dirs");

    let stalled_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind stalled llm");
    let stalled_addr = stalled_listener.local_addr().expect("stalled addr");
    let _stalled_server = tokio::spawn(async move {
        let mut sockets = Vec::new();
        while let Ok((sock, _)) = stalled_listener.accept().await {
            sockets.push(sock);
        }
        tokio::time::sleep(std::time::Duration::from_secs(30)).await;
        drop(sockets);
    });
    let mut initial_settings = ideadig_core::load_settings(&paths).unwrap_or_default();
    initial_settings.llm_base_url = format!("http://{stalled_addr}/v1");
    ideadig_core::save_settings(&paths, &initial_settings).expect("save stalled settings");

    let state = Arc::new(
        AppState::bootstrap(
            paths.clone(),
            SecretStore::in_memory(),
            tokio::runtime::Handle::current(),
        )
        .expect("bootstrap"),
    );

    save_interests(
        &paths,
        &InterestsConfig {
            directions: vec![Direction {
                id: "dir_gen".to_owned(),
                name: "Generated Direction".to_owned(),
                description: "Auto generated".to_owned(),
                weight: 0.8,
                nodes: vec![InterestNode {
                    id: "node_gen".to_owned(),
                    name: "Auto Keyword".to_owned(),
                    description: String::new(),
                    weight: 0.8,
                    source: "seed".to_owned(),
                }],
            }],
            custom_keywords: vec![InterestNode {
                id: "ck_1".to_owned(),
                name: "Pinned Custom Keyword".to_owned(),
                description: "Mine".to_owned(),
                weight: 0.85,
                source: "user".to_owned(),
            }],
            pending_candidates: vec![PendingInterestCandidate {
                id: "cand_1".to_owned(),
                name: "Candidate".to_owned(),
                description: String::new(),
                suggested_direction_id: Some("dir_gen".to_owned()),
                reason: "test".to_owned(),
                source_item_id: None,
                created_at: "2026-12-21T00:00:00Z".to_owned(),
            }],
        },
    )
    .expect("save_interests");

    save_profile(
        &paths,
        &ProfileConfig {
            stances: vec![StanceItem {
                id: "st_1".to_owned(),
                position: "Generated stance".to_owned(),
                confidence: 0.8,
                source_doc_ids: Vec::new(),
            }],
            ..Default::default()
        },
    )
    .expect("save_profile");

    // Seed 1 watched_dir doc (must be cleared) and 1 uploaded doc (must be preserved).
    state
        .db()
        .upsert_corpus_doc(&NewCorpusDoc {
            id: None,
            path: tmp.path().join("watched.md").display().to_string(),
            sha256: "hash_watched".to_owned(),
            format: "markdown".to_owned(),
            origin: "watched_dir".to_owned(),
            title: "Watched Doc".to_owned(),
            extracted_text: "Watched directory note".to_owned(),
            word_count: 3,
            ingested_at: None,
            status: Some("active".to_owned()),
        })
        .expect("insert watched doc");
    state
        .db()
        .upsert_corpus_doc(&NewCorpusDoc {
            id: None,
            path: tmp.path().join("uploaded.md").display().to_string(),
            sha256: "hash_uploaded".to_owned(),
            format: "markdown".to_owned(),
            origin: "uploaded".to_owned(),
            title: "Uploaded Personal Essay".to_owned(),
            extracted_text: "Manually uploaded personal writing".to_owned(),
            word_count: 4,
            ingested_at: None,
            status: Some("active".to_owned()),
        })
        .expect("insert uploaded doc");

    // Seed 1 social bookmark (must be preserved).
    state
        .db()
        .upsert_feed_item(&NewFeedItem {
            external_id: "tw_bm_keep".to_owned(),
            canonical_url: "https://x.com/user/status/42".to_owned(),
            title: "Preserved Bookmark".to_owned(),
            platform: "twitter".to_owned(),
            raw_text: "Bookmark body".to_owned(),
            is_bookmark: true,
            ..Default::default()
        })
        .expect("insert bookmark");

    // Populate a Wiki page so we verify physical wipe + hot rebuild.
    let concepts_dir = state.wiki_store().wiki_root().join("concepts");
    fs::create_dir_all(&concepts_dir).expect("mkdir concepts");
    fs::write(
        concepts_dir.join("old-knowledge.md"),
        "---\ntitle: Old Knowledge\ntype: concept\nstatus: active\nconfidence: 0.9\nupdated_at: \"2026-12-21T00:00:00Z\"\ndirections: []\nsources: []\nlinks: []\n---\n\nOld body.",
    )
    .expect("write wiki page");
    state
        .wiki_store()
        .engine()
        .rebuild_index(state.wiki_store().wiki_name())
        .expect("rebuild_index");
    assert_eq!(state.wiki_store().page_count().expect("page_count before"), 1);

    // Must reject while syncing is running.
    {
        let _rss_guard = state
            .task_coordinator()
            .try_acquire_track_for_test(ideadig_desktop_lib::host_event::SyncTrack::Rss)
            .expect("acquire rss guard");
        assert!(
            state.clear_generated_profile_and_wiki().await.is_err(),
            "clear_generated_profile_and_wiki must reject when syncing"
        );
    }

    // Enqueue stalled background `daily_high_gain_read` Wiki evolutions and verify
    // `clear_generated_profile_and_wiki` aborts them immediately without hanging on
    // `storage_migration_running`.
    for idx in 0..3 {
        let u = state.wiki_updater();
        tokio::spawn(async move {
            let _ = u
                .enqueue(ideadig_core::WikiEvolveJob {
                    trigger_kind: ideadig_core::WikiTriggerKind::DailyHighGainRead,
                    source: ideadig_core::WikiSourcePayload {
                        source_id: format!("stalled_read_{idx}"),
                        kind: "feed_item".to_owned(),
                        title: format!("Stalled Read {idx}"),
                        locator: format!("https://example.com/read/{idx}"),
                        author: None,
                        content: "High gain article".to_owned(),
                        user_note: None,
                    },
                    hint_query: None,
                    doc_sha256: None,
                })
                .await;
        });
    }
    tokio::time::sleep(std::time::Duration::from_millis(40)).await;

    let clear_started = std::time::Instant::now();
    let (cleared_watched_docs, preserved_custom_keywords) = state
        .clear_generated_profile_and_wiki()
        .await
        .expect("clear_generated_profile_and_wiki");
    assert!(
        clear_started.elapsed() < std::time::Duration::from_secs(1),
        "clear_generated_profile_and_wiki must not hang waiting on stalled WikiUpdater queue"
    );
    assert!(
        !state.task_coordinator().is_storage_migration_running(),
        "storage_migration_running lock must be released immediately after clear"
    );
    assert_eq!(cleared_watched_docs, 1);
    assert_eq!(preserved_custom_keywords, 1);

    let interests_after = load_interests(&paths).expect("load_interests after");
    assert!(interests_after.directions.is_empty());
    assert!(interests_after.pending_candidates.is_empty());
    assert_eq!(interests_after.custom_keywords.len(), 1);
    assert_eq!(interests_after.custom_keywords[0].id, "ck_1");

    let profile_after = load_profile(&paths).expect("load_profile after");
    assert!(profile_after.stances.is_empty());

    assert_eq!(
        state.wiki_store().page_count().expect("page_count after"),
        0,
        "WikiStore must be freshly rebuilt and empty"
    );

    let uploaded_hits = state
        .db()
        .search_corpus("Manually uploaded", 10)
        .expect("search_corpus uploaded");
    assert_eq!(uploaded_hits.len(), 1);
    let watched_hits = state
        .db()
        .search_corpus("Watched directory", 10)
        .expect("search_corpus watched");
    assert!(watched_hits.is_empty());

    let bookmarks_after = state
        .db()
        .list_bookmark_tree(None)
        .expect("list_bookmark_tree after");
    assert_eq!(bookmarks_after.len(), 1);

    state.shutdown_background_tasks();
}


#[test]
fn test_dto_to_skeleton_interests_marks_edited_seed_as_user_and_has_no_weights() {
    use ideadig_core::{DirectionSkeleton, InterestNodeSkeleton, InterestsSkeleton};
    use ideadig_desktop_lib::commands::{
        InterestDirectionDto, InterestNodeDto, InterestNodeOrigin, InterestsConfigDto,
        dto_to_skeleton_interests,
    };

    let existing = InterestsSkeleton {
        directions: vec![DirectionSkeleton {
            id: "dir_1".to_owned(),
            name: "AI Infra".to_owned(),
            description: "Systems".to_owned(),
            nodes: vec![
                InterestNodeSkeleton {
                    id: "n_edit".to_owned(),
                    name: "Original Seed".to_owned(),
                    description: "original seed desc".to_owned(),
                    source: "seed".to_owned(),
                },
                InterestNodeSkeleton {
                    id: "n_same".to_owned(),
                    name: "Unchanged Seed".to_owned(),
                    description: "unchanged desc".to_owned(),
                    source: "seed".to_owned(),
                },
            ],
        }],
        custom_keywords: vec![InterestNodeSkeleton {
            id: "ck_existing".to_owned(),
            name: "Rust Async".to_owned(),
            description: "custom desc".to_owned(),
            source: "user".to_owned(),
        }],
        pending_candidates: Vec::new(),
    };

    let dto = InterestsConfigDto {
        directions: vec![InterestDirectionDto {
            id: "dir_1".to_owned(),
            name: "AI Infra".to_owned(),
            description: "Systems".to_owned(),
            nodes: vec![
                InterestNodeDto {
                    id: "n_edit".to_owned(),
                    name: "Edited Seed Name".to_owned(),
                    origin: InterestNodeOrigin::Seed,
                },
                InterestNodeDto {
                    id: "n_same".to_owned(),
                    name: "Unchanged Seed".to_owned(),
                    origin: InterestNodeOrigin::Seed,
                },
                InterestNodeDto {
                    id: "n_brand_new".to_owned(),
                    name: "Added In Direction".to_owned(),
                    origin: InterestNodeOrigin::Seed,
                },
            ],
        }],
        custom_keywords: vec![
            InterestNodeDto {
                id: "ck_existing".to_owned(),
                name: "Rust Async".to_owned(),
                origin: InterestNodeOrigin::Seed,
            },
            InterestNodeDto {
                id: "ck_new".to_owned(),
                name: "WebGPU Kernels".to_owned(),
                origin: InterestNodeOrigin::User,
            },
        ],
        pending_candidates: Vec::new(),
    };

    let converted = dto_to_skeleton_interests(&dto, &existing);
    let nodes = &converted.directions[0].nodes;
    assert_eq!(nodes[0].id, "n_edit");
    assert_eq!(nodes[0].source, "user");
    assert_eq!(nodes[0].description, "original seed desc");

    assert_eq!(nodes[1].id, "n_same");
    assert_eq!(nodes[1].source, "seed");

    assert_eq!(nodes[2].id, "n_brand_new");
    assert_eq!(nodes[2].source, "user");

    assert_eq!(converted.custom_keywords.len(), 2);
    assert_eq!(converted.custom_keywords[0].id, "ck_existing");
    assert_eq!(converted.custom_keywords[0].source, "user");
    assert_eq!(converted.custom_keywords[0].description, "custom desc");

    assert_eq!(converted.custom_keywords[1].id, "ck_new");
    assert_eq!(converted.custom_keywords[1].source, "user");
}

#[tokio::test]
async fn test_translate_item_and_idle_task_cancellation() {
    use std::sync::Arc;
    use ideadig_core::{
        InterestNode, InterestsConfig, load_settings, save_interests, save_settings,
    };
    use ideadig_desktop_lib::commands::{
        CollectionTaskKind, GetFeedItemDetailRequest, TranslateItemRequest,
        load_feed_item_detail, translate_feed_item,
    };
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut raw = Vec::new();
                let mut buf = [0u8; 4096];
                let mut header_end = None;
                let mut content_len = 0usize;
                loop {
                    let Ok(n) = stream.read(&mut buf).await else {
                        return;
                    };
                    if n == 0 {
                        break;
                    }
                    raw.extend_from_slice(&buf[..n]);
                    if header_end.is_none()
                        && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        header_end = Some(pos + 4);
                        let head = String::from_utf8_lossy(&raw[..pos]);
                        for line in head.lines() {
                            if let Some((k, v)) = line.split_once(':')
                                && k.eq_ignore_ascii_case("content-length")
                            {
                                content_len = v.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                    if let Some(hend) = header_end
                        && raw.len() >= hend + content_len
                    {
                        break;
                    }
                }
                let hend = header_end.unwrap_or(raw.len());
                let body_str = String::from_utf8_lossy(&raw[hend..]);
                let src_text = serde_json::from_str::<Value>(&body_str)
                    .ok()
                    .and_then(|v| v.get("text")?.as_str().map(str::to_owned))
                    .unwrap_or_default();
                let translated = if src_text.contains("Rust async runtime internals") {
                    "测试中文标题"
                } else {
                    "这是完整的中文译文内容。"
                };
                let resp_body = serde_json::json!({
                    "code": 200,
                    "data": translated
                })
                .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    resp_body.len(),
                    resp_body
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });

    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::new(tmp.path());
    paths.ensure_dirs().expect("ensure_dirs");
    let secrets = SecretStore::encrypted_file(paths.secrets_path());

    let mut cfg = load_settings(&paths).expect("load_settings");
    // Leave primary llm unreachable and route free-translate Tier 1 to local mock DeepLX.
    cfg.llm_base_url = "http://127.0.0.1:1/v1".to_owned();
    cfg.deeplx_urls = vec![format!("http://127.0.0.1:{port}/translate")];
    cfg.free_llm_fallback_enabled = false;
    cfg.free_llm_auto_discover = false;
    save_settings(&paths, &cfg).expect("save_settings");

    let state = Arc::new(
        AppState::bootstrap(paths.clone(), secrets, tokio::runtime::Handle::current())
            .expect("bootstrap"),
    );

    save_interests(
        &paths,
        &InterestsConfig {
            directions: Vec::new(),
            custom_keywords: vec![InterestNode {
                id: "ck_rust".to_owned(),
                name: "Rust Systems".to_owned(),
                description: String::new(),
                weight: 0.85,
                source: "user".to_owned(),
            }],
            pending_candidates: Vec::new(),
        },
    )
    .expect("save_interests");

    let item_id = state
        .db()
        .upsert_feed_item(&NewFeedItem {
            external_id: "rss_en_1".to_owned(),
            canonical_url: "https://blog.example.com/rust-async-runtime".to_owned(),
            title: "Rust async runtime internals and zero-copy networking".to_owned(),
            platform: "rss".to_owned(),
            raw_text: "Deep dive into async Rust executors, epoll polling, and zero-copy buffer management in production services.".to_owned(),
            full_text_fetched: true,
            matched_node: Some("ck_rust".to_owned()),
            is_recommended: Some(true),
            rank_score: 0.9,
            ..Default::default()
        })
        .expect("insert item")
        .item_id()
        .to_owned();

    let translated = translate_feed_item(
        &state,
        TranslateItemRequest {
            item_id: item_id.clone(),
        },
    )
    .await
    .expect("translate_feed_item");
    assert_eq!(translated.translated_title.as_deref(), Some("测试中文标题"));
    assert!(translated.translated_text.contains("这是完整的中文译文内容"));

    let detail = load_feed_item_detail(&state, GetFeedItemDetailRequest { item_id })
        .await
        .expect("load_feed_item_detail");
    assert_eq!(detail.translated_title.as_deref(), Some("测试中文标题"));
    assert!(
        detail
            .translated_text
            .as_deref()
            .is_some_and(|t| t.contains("这是完整的中文译文内容"))
    );
    assert_eq!(
        detail.title,
        "Rust async runtime internals and zero-copy networking"
    );

    for task in [
        CollectionTaskKind::ColdStart,
        CollectionTaskKind::RssSync,
        CollectionTaskKind::ActiveSearch,
    ] {
        let (cancelled, _) = state.cancel_collection_task(task);
        assert!(!cancelled);
    }

    server.abort();
    state.shutdown_background_tasks();
}


#[tokio::test]
async fn test_ui_appearance_persistence_non_clobber_and_quiet_widget_read() {
    use std::sync::Arc;
    use ideadig_core::{AppPaths, NewFeedItem, SecretStore};
    use ideadig_desktop_lib::commands::{
        RssDirectoryRequest, ThemeMode, UiAppearanceUpdateRequest, WidgetFeedMode,
        apply_ui_appearance, mark_item_read_quiet, query_rss_directory_tree, read_ui_appearance,
    };
    use ideadig_desktop_lib::i18n::LocaleMode;
    use ideadig_desktop_lib::state::AppState;
    use ideadig_desktop_lib::widget::widget_min_size;

    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::new(tmp.path().to_path_buf());
    paths.ensure_dirs().expect("ensure_dirs");

    // 1. Legacy ui_prefs.json lacking new fields loads cleanly with defaults.
    fs::write(
        paths.config_dir().join("ui_prefs.json"),
        r#"{"tray_enabled":true,"catch_up_on_start":true,"theme":"dark","schedule_time_label":"每日 08:30"}"#,
    )
    .expect("write legacy ui_prefs.json");

    let secrets = SecretStore::encrypted_file(paths.secrets_path());
    let state = Arc::new(
        AppState::bootstrap(paths.clone(), secrets, tokio::runtime::Handle::current())
            .expect("bootstrap"),
    );

    let initial = read_ui_appearance(&state);
    assert_eq!(initial.theme, ThemeMode::Dark);
    assert_eq!(initial.locale, LocaleMode::Auto);
    assert!(!initial.desktop_widget_enabled);
    assert_eq!(initial.ui_font_size, 13.0);
    assert_eq!(initial.widget_font_size, 14.0);
    assert_eq!(initial.widget_feed_mode, WidgetFeedMode::All);
    assert_eq!(initial.widget_page_interval_secs, 8);
    assert_eq!(initial.widget_width, 360.0);
    assert_eq!(initial.widget_height, 438.0);

    // 2. Out-of-bounds font sizes, page intervals, and undersized widget dimensions clamp to legal bounds.
    let clamped = apply_ui_appearance(
        &state,
        UiAppearanceUpdateRequest {
            theme: Some(ThemeMode::Light),
            locale: Some(LocaleMode::Ja),
            tray_enabled: Some(false),
            desktop_widget_enabled: Some(true),
            ui_font_family: Some("PingFang SC".to_owned()),
            ui_font_size: Some(5.0),
            widget_font_family: Some("Songti SC".to_owned()),
            widget_font_size: Some(99.0),
            widget_feed_mode: Some(WidgetFeedMode::Recommended),
            widget_page_interval_secs: Some(1),
            reset_widget_bounds: false,
        },
    )
    .expect("update clamped");
    assert_eq!(clamped.locale, LocaleMode::Ja);
    assert_eq!(clamped.ui_font_size, 11.0);
    assert_eq!(clamped.widget_font_size, 24.0);
    assert_eq!(clamped.widget_feed_mode, WidgetFeedMode::Recommended);
    assert_eq!(clamped.widget_page_interval_secs, 2);
    let (min_w24, min_h24) = widget_min_size(24.0);
    assert!(clamped.widget_width >= min_w24);
    assert!(clamped.widget_height >= min_h24);

    // 2b. All 10 Ropad built-in themes round-trip cleanly via update_ui_appearance and accept Ropad display names.
    for (mode, ropad_name, canonical) in [
        (ThemeMode::CatppuccinMocha, "Catppuccin Mocha", "catppuccin_mocha"),
        (ThemeMode::CatppuccinLatte, "Catppuccin Latte", "catppuccin_latte"),
        (ThemeMode::TokyoNight, "TokyoNight", "tokyo_night"),
        (ThemeMode::TokyoNightDay, "TokyoNight Day", "tokyo_night_day"),
        (ThemeMode::Dracula, "Dracula", "dracula"),
        (ThemeMode::GruvboxDark, "Gruvbox Dark", "gruvbox_dark"),
        (ThemeMode::Nord, "Nord", "nord"),
        (ThemeMode::RosePine, "Rose Pine", "rose_pine"),
        (ThemeMode::SolarizedDark, "Solarized Dark", "solarized_dark"),
        (ThemeMode::SolarizedLight, "Solarized Light", "solarized_light"),
    ] {
        assert_eq!(ThemeMode::from_preference(ropad_name), mode);
        assert_eq!(ThemeMode::from_preference(canonical), mode);
        let saved_theme = apply_ui_appearance(
            &state,
            UiAppearanceUpdateRequest {
                theme: Some(mode),
                ..Default::default()
            },
        )
        .expect("update ropad theme");
        assert_eq!(saved_theme.theme, mode);
        let raw_json = fs::read_to_string(paths.config_dir().join("ui_prefs.json"))
            .expect("read ui_prefs.json");
        assert!(
            raw_json.contains(&format!(r#""theme": "{canonical}""#))
                || raw_json.contains(&format!(r#""theme":"{canonical}""#)),
            "expected canonical theme {canonical} in {raw_json}"
        );
    }
    apply_ui_appearance(
        &state,
        UiAppearanceUpdateRequest {
            theme: Some(ThemeMode::Light),
            ..Default::default()
        },
    )
    .expect("restore light theme for subsequent assertions");

    state
        .update_ui_prefs(|p| {
            p.widget_x = Some(120.0);
            p.widget_y = Some(80.0);
            p.widget_width = 100.0;
            p.widget_height = 100.0;
        })
        .expect("clamp undersized dims");

    // 3. save_settings-style partial update preserves appearance, tray, fonts, and widget bounds.
    let after_schedule_update = state
        .update_ui_prefs(|p| {
            p.catch_up_on_start = false;
            p.schedule_time_label = "每日 09:15".to_owned();
        })
        .expect("partial schedule update");
    assert_eq!(after_schedule_update.theme, "light");
    assert!(!after_schedule_update.tray_enabled);
    assert!(after_schedule_update.desktop_widget_enabled);
    assert_eq!(after_schedule_update.ui_font_family, "PingFang SC");
    assert_eq!(after_schedule_update.ui_font_size, 11.0);
    assert_eq!(after_schedule_update.widget_font_family, "Songti SC");
    assert_eq!(after_schedule_update.widget_font_size, 24.0);
    assert_eq!(after_schedule_update.widget_feed_mode, "recommended");
    assert_eq!(after_schedule_update.widget_page_interval_secs, 2);
    assert_eq!(after_schedule_update.widget_x, Some(120.0));
    assert_eq!(after_schedule_update.widget_y, Some(80.0));
    assert_eq!(after_schedule_update.widget_width, min_w24);
    assert_eq!(after_schedule_update.widget_height, min_h24);
    assert!(!after_schedule_update.catch_up_on_start);
    assert_eq!(after_schedule_update.schedule_time_label, "每日 09:15");

    // 4. list_rss_directory_tree exposes url and mark_feed_item_read_quiet preserves explicit feedback.
    let item_id = state
        .db()
        .upsert_feed_item(&NewFeedItem {
            external_id: "rss-widget-1".to_owned(),
            canonical_url: "https://example.com/widget-article".to_owned(),
            title: "Widget Article".to_owned(),
            platform: "rss".to_owned(),
            raw_text: "body".to_owned(),
            feed_date: Some("2026-12-21".to_owned()),
            ..Default::default()
        })
        .expect("insert rss item")
        .item_id()
        .to_owned();
    state
        .db()
        .update_feed_item_rank(&item_id, 0.87)
        .expect("set rss item rank_score");

    let entries = query_rss_directory_tree(
        &state,
        RssDirectoryRequest {
            date: "2026-12-21".to_owned(),
            query: None,
        },
    )
    .await
    .expect("query_rss_directory_tree");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].url, "https://example.com/widget-article");
    assert!((entries[0].rank_score - 0.87).abs() < 1e-9);

    assert!(mark_item_read_quiet(&state, item_id.clone()).expect("first quiet read"));
    assert!(!mark_item_read_quiet(&state, item_id.clone()).expect("second quiet read"));
    state
        .db()
        .update_feed_item_read_state(&item_id, "like")
        .expect("mark like");
    assert!(
        !mark_item_read_quiet(&state, item_id.clone())
            .expect("quiet read must not overwrite like")
    );
    assert_eq!(
        state.db().get_article(&item_id).unwrap().unwrap().read_state,
        "like"
    );

    state.shutdown_background_tasks();
}


#[tokio::test]
async fn local_model_fallback_and_probe_recovery() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use ideadig_core::{load_settings, save_settings};
    use ideadig_desktop_lib::commands::{TestApiConnectivityRequest, run_api_connectivity_test};
    use ideadig_desktop_lib::state::InterestGenTrigger;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    async fn spawn_mock_llm(
        healthy: Arc<AtomicBool>,
        hits: Arc<AtomicUsize>,
    ) -> (u16, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock llm");
        let port = listener.local_addr().expect("local addr").port();
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let healthy = Arc::clone(&healthy);
                let hits = Arc::clone(&hits);
                tokio::spawn(async move {
                    let mut buf = Vec::with_capacity(8192);
                    let mut tmp = [0u8; 4096];
                    let mut header_end = None;
                    let mut content_len = 0usize;
                    loop {
                        let Ok(n) = sock.read(&mut tmp).await else {
                            return;
                        };
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                        if header_end.is_none()
                            && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                        {
                            header_end = Some(pos + 4);
                            let hdr = String::from_utf8_lossy(&buf[..pos]);
                            for line in hdr.lines() {
                                if let Some((k, v)) = line.split_once(':')
                                    && k.eq_ignore_ascii_case("content-length")
                                {
                                    content_len = v.trim().parse().unwrap_or(0);
                                }
                            }
                        }
                        if let Some(end) = header_end
                            && buf.len() >= end + content_len
                        {
                            break;
                        }
                    }
                    hits.fetch_add(1, Ordering::SeqCst);
                    if !healthy.load(Ordering::SeqCst) {
                        let body = r#"{"error":"local server down"}"#;
                        let resp = format!(
                            "HTTP/1.1 500 Internal Server Error\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = sock.write_all(resp.as_bytes()).await;
                        return;
                    }
                    let body_str = header_end
                        .map(|end| String::from_utf8_lossy(&buf[end..]).into_owned())
                        .unwrap_or_default();
                    let reply_content = if body_str.contains("<interest_directions>") {
                    serde_json::json!({
                        "interest_profile": {
                            "long_term_interests": "Local-first AI knowledge engines",
                            "short_term_interests": "Rust agent orchestration",
                            "positive_preferences": "Concise technical deep dives",
                            "negative_preferences": "Hype announcements",
                            "quality_depth_innovation": "High engineering rigor",
                            "emerging_interests": "Online preference learning"
                        },
                        "profile_rules": [{
                            "profile_id": "tech-news",
                            "custom_rules": "Prefer concrete Rust benchmarks."
                        }]
                    })
                    .to_string()
                } else if body_str.contains("Reduce 阶段") {
                        serde_json::json!({
                            "interests": {
                                "directions": [{
                                    "id": "dir_probe",
                                    "name": "Local Fallback",
                                    "description": "Local-first fallback test",
                                    "nodes": [{
                                        "id": "node_probe",
                                        "name": "Fallback",
                                        "description": "Fallback routing",
                                        "source": "seed"
                                    }]
                                }]
                            },
                            "profile": {
                                "worldview": [],
                                "stances": [],
                                "criteria": [],
                                "writing_style": {
                                    "summary": "concise",
                                    "tone": "direct",
                                    "structure_rules": [],
                                    "ppt_rules": [],
                                    "samples": []
                                }
                            }
                        })
                        .to_string()
                    } else if body_str.contains("Map 阶段") {
                        serde_json::json!({
                            "topics": [{ "domain": "AI", "keywords": ["Fallback"], "doc_ids": ["d1"] }],
                            "stances": [],
                            "worldview_signals": [],
                            "decision_criteria": [],
                            "style_observations": { "tone": "direct", "structure_habits": [], "ppt_guidelines": [], "verbatim_excerpts": [] }
                        })
                        .to_string()
                    } else if body_str.contains("commit_summary") || body_str.contains("operations") {
                        let body_md = format!(
                            "{}\n- Fact.\n\n{}\n- Ext.\n\n{}\n- Stance.\n\n{}\n- Inf.\n\n{}\n- 2026-12-22: test.\n",
                            ideadig_core::SECTION_FACT,
                            ideadig_core::SECTION_EXT_VIEW,
                            ideadig_core::SECTION_MY_STANCE,
                            ideadig_core::SECTION_AI_INFERENCE,
                            ideadig_core::SECTION_EVOLUTION
                        );
                        serde_json::json!({
                            "commit_summary": "wiki(test): fallback seed",
                            "methodologies_used": [],
                            "operations": [{
                                "action": "upsert",
                                "slug": "claims/fallback-seed",
                                "frontmatter": {
                                    "id": "claims/fallback-seed",
                                    "type": "claim",
                                    "title": "Fallback Seed",
                                    "directions": ["dir_probe"],
                                    "confidence": 0.8,
                                    "updated_at": "2026-12-22T00:00:00Z",
                                    "methodologies_applied": [],
                                    "sources": [],
                                    "links": []
                                },
                                "body_md": body_md
                            }],
                            "profile_suggestions": []
                        })
                        .to_string()
                    } else {
                        "OK".to_owned()
                    };
                    let resp_body = serde_json::json!({
                        "choices": [{ "message": { "content": reply_content } }]
                    })
                    .to_string();
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        resp_body.len(),
                        resp_body
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });
        (port, handle)
    }

    let local_healthy = Arc::new(AtomicBool::new(false));
    let local_hits = Arc::new(AtomicUsize::new(0));
    let ext_healthy = Arc::new(AtomicBool::new(true));
    let ext_hits = Arc::new(AtomicUsize::new(0));

    let (local_port, local_server) =
        spawn_mock_llm(Arc::clone(&local_healthy), Arc::clone(&local_hits)).await;
    let (ext_port, ext_server) =
        spawn_mock_llm(Arc::clone(&ext_healthy), Arc::clone(&ext_hits)).await;

    let dir = tempdir().expect("tempdir");
    let paths = AppPaths::new(dir.path());
    paths.ensure_dirs().expect("ensure_dirs");
    let personal_dir = dir.path().join("personal");
    fs::create_dir_all(&personal_dir).expect("mkdir personal");
    fs::write(
        personal_dir.join("note.md"),
        "# Fallback Test\n\nLocal LLM automatically falls back to external LLM on failure.",
    )
    .expect("write note.md");

    let local_base = format!("http://127.0.0.1:{local_port}/v1");
    let ext_base = format!("http://127.0.0.1:{ext_port}/v1");

    let mut cfg = load_settings(&paths).expect("load default settings");
    cfg.llm_base_url = ext_base.clone();
    cfg.llm_model = "ext-llm-model".to_owned();
    cfg.local_llm_base_url = local_base.clone();
    cfg.local_llm_model = "local-llm-model".to_owned();
    cfg.free_llm_fallback_enabled = false;
    cfg.free_llm_auto_discover = false;
    cfg.corpus_dirs = vec![personal_dir.clone()];
    save_settings(&paths, &cfg).expect("save dual-tier settings");

    let secrets = SecretStore::in_memory();
    secrets.set_openrouter_token("ext-key").expect("set ext key");
    secrets.set_local_llm_api_key("local-key").expect("set local key");

    let state = Arc::new(
        AppState::bootstrap(paths.clone(), secrets, tokio::runtime::Handle::current())
            .expect("bootstrap"),
    );

    // Verify models.json static manifest binds openrouter, ideadig-local, and 4 free providers without secrets.
    let manifest_raw =
        fs::read_to_string(paths.pi_agent_dir().join("models.json")).expect("read models.json");
    assert!(!manifest_raw.contains("ext-key"));
    assert!(!manifest_raw.contains("local-key"));
    let manifest: Value = serde_json::from_str(&manifest_raw).expect("parse models.json");
    let providers = manifest["providers"].as_object().expect("providers object");
    assert_eq!(providers["openrouter"]["baseUrl"].as_str(), Some(ext_base.as_str()));
    assert_eq!(
        providers["ideadig-local"]["baseUrl"].as_str(),
        Some(local_base.as_str())
    );
    assert_eq!(providers["ideadig-local"]["authHeader"].as_bool(), Some(true));
    for free_id in [
        "ideadig-free-free_ai",
        "ideadig-free-grexlabs",
        "ideadig-free-kilo_gateway",
        "ideadig-free-blockrun",
    ] {
        assert!(providers.contains_key(free_id), "missing static provider {free_id}");
        assert_eq!(providers[free_id]["authHeader"].as_bool(), Some(false));
    }

    // Initially local slot is healthy -> Pi routes primary to ideadig-local with openrouter fallback.
    assert!(state.local_model_health.llm.is_available());
    let (primary, fallback) = state
        .build_pi_provider_configs()
        .await
        .expect("build_pi_provider_configs initial");
    assert_eq!(primary.provider_id, "ideadig-local");
    assert_eq!(primary.base_url, local_base);
    assert_eq!(primary.model_id, "local-llm-model");
    assert!(primary.auth_header);
    assert_eq!(
        fallback.as_ref().map(|p| p.provider_id.as_str()),
        Some("openrouter")
    );
    assert_eq!(
        fallback.as_ref().map(|p| p.base_url.as_str()),
        Some(ext_base.as_str())
    );

    // 1. Real LLM business call while local returns 500 -> falls back to external and marks local unavailable.
    let res = state.task_coordinator()
        .enqueue_interest_generation_and_wait(InterestGenTrigger {
            reason: "fallback test".to_owned(),
            corpus_dirs: vec![personal_dir],
            include_bookmarks: false,
            bookmark_platforms: Vec::new(),
            max_bookmarks_per_platform: 100,
            resume_incomplete: false,
            auto_chain_collection: false,
            skip_wiki_seed: false,
        })
        .await
        .expect("interest generation should succeed via external fallback");
    assert_eq!(res.directions_count, 1);
    assert!(!state.local_model_health.llm.is_available());
    assert!(local_hits.load(Ordering::SeqCst) >= 1);
    assert!(ext_hits.load(Ordering::SeqCst) >= 1);

    // Now Pi must route directly to openrouter with no fallback_provider (free fallback disabled).
    let (primary_down, fallback_down) = state
        .build_pi_provider_configs()
        .await
        .expect("build_pi_provider_configs while local down");
    assert_eq!(primary_down.provider_id, "openrouter");
    assert_eq!(primary_down.base_url, ext_base);
    assert!(fallback_down.is_none());

    // Connectivity test targeting local tier must report failure without falling back to external.
    let local_fail_probe = run_api_connectivity_test(
        &state,
        Some(TestApiConnectivityRequest {
            target_tier: Some("local".to_owned()),
            ..Default::default()
        }),
    )
    .await
    .expect("local connectivity test while down");
    assert!(!local_fail_probe.llm_ok);
    assert!(!local_fail_probe.asr_ok);

    // 2. Local server recovers 200 -> background single-pass probe restores availability.
    local_healthy.store(true, Ordering::SeqCst);
    let recovered = state.probe_unhealthy_local_models_once().await;
    assert_eq!(recovered, 1, "local llm should recover");
    assert!(state.local_model_health.llm.is_available());

    // Pi routes primary back to ideadig-local with openrouter fallback again.
    let (primary_rec, fallback_rec) = state
        .build_pi_provider_configs()
        .await
        .expect("build_pi_provider_configs after recovery");
    assert_eq!(primary_rec.provider_id, "ideadig-local");
    assert_eq!(primary_rec.base_url, local_base);
    assert_eq!(
        fallback_rec.as_ref().map(|p| p.base_url.as_str()),
        Some(ext_base.as_str())
    );

    state.shutdown_background_tasks();
    local_server.abort();
    ext_server.abort();
}

#[tokio::test]
async fn test_free_services_deeplx_draft_origin_isolation() {
    use std::sync::{Arc, Mutex};
    use ideadig_core::{load_settings, save_settings};
    use ideadig_desktop_lib::commands::{TestFreeServicesRequest, run_free_services_test};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    async fn spawn_deeplx_recorder() -> (u16, Arc<Mutex<Vec<String>>>, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_c = Arc::clone(&seen);
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let seen_c = Arc::clone(&seen_c);
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    let head = String::from_utf8_lossy(&buf[..n]);
                    let path = head
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("")
                        .to_owned();
                    seen_c.lock().expect("lock seen").push(path);
                    let body = r#"{"code":200,"data":"你好"}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                });
            }
        });
        (port, seen, handle)
    }

    let (saved_port, saved_seen, saved_server) = spawn_deeplx_recorder().await;
    let (other_port, other_seen, other_server) = spawn_deeplx_recorder().await;

    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::new(tmp.path());
    paths.ensure_dirs().expect("ensure_dirs");
    let secrets = SecretStore::encrypted_file(paths.secrets_path());
    secrets
        .set_deeplx_token("saved-dlx-secret")
        .expect("set saved deeplx token");
    let mut cfg = load_settings(&paths).expect("load_settings");
    cfg.deeplx_urls = vec![format!(
        "http://127.0.0.1:{saved_port}/translate?token={{{{token}}}}"
    )];
    cfg.free_llm_fallback_enabled = false;
    cfg.free_llm_auto_discover = false;
    save_settings(&paths, &cfg).expect("save_settings");

    let state = AppState::bootstrap(paths.clone(), secrets, tokio::runtime::Handle::current())
        .expect("bootstrap");

    // Same-origin draft URL with blank token reuses saved deeplx_token.
    let same_res = run_free_services_test(
        &state,
        Some(TestFreeServicesRequest {
            deeplx_urls: Some(vec![format!(
                "http://127.0.0.1:{saved_port}/v2/translate?token={{{{token}}}}"
            )]),
            deeplx_token_input: Some("  ".to_owned()),
        }),
    )
    .await
    .expect("same-origin free services test");
    assert!(same_res.translate_ok, "{}", same_res.translate_message);
    assert_eq!(same_res.translate_tier.as_deref(), Some("tier1"));
    assert_eq!(same_res.translate_provider.as_deref(), Some("deeplx_self_hosted"));
    assert!(!same_res.llm_ok, "free llm disabled must report false");

    // Cross-origin draft URL with blank token must NOT leak saved deeplx_token.
    let cross_res = run_free_services_test(
        &state,
        Some(TestFreeServicesRequest {
            deeplx_urls: Some(vec![format!(
                "http://127.0.0.1:{other_port}/translate?token={{{{token}}}}"
            )]),
            deeplx_token_input: Some(String::new()),
        }),
    )
    .await
    .expect("cross-origin free services test");
    assert!(cross_res.translate_ok, "{}", cross_res.translate_message);
    assert_eq!(cross_res.translate_tier.as_deref(), Some("tier1"));

    let saved_paths = saved_seen.lock().expect("lock saved_seen").clone();
    assert_eq!(saved_paths, vec!["/v2/translate?token=saved-dlx-secret".to_owned()]);
    let other_paths = other_seen.lock().expect("lock other_seen").clone();
    assert_eq!(other_paths, vec!["/translate?token=".to_owned()]);

    // Saved config and token remain unchanged.
    assert_eq!(
        state.secrets().get_deeplx_token().as_deref(),
        Some("saved-dlx-secret")
    );
    saved_server.abort();
    other_server.abort();
    state.shutdown_background_tasks();
}

#[tokio::test]
async fn test_zero_key_bootstrap_reconfigure_rebind_and_purge_legacy_keys() {
    use std::sync::Arc;
    use ideadig_core::{load_settings, save_settings};
    use ideadig_desktop_lib::commands::{apply_settings, build_settings_dto};

    let tmp_old = tempdir().expect("tmp old");
    let tmp_new = tempdir().expect("tmp new");
    let old_paths = AppPaths::new(tmp_old.path());
    let new_paths = AppPaths::new(tmp_new.path());
    old_paths.ensure_dirs().expect("ensure old dirs");
    new_paths.ensure_dirs().expect("ensure new dirs");

    let mut cfg = load_settings(&old_paths).expect("load default settings");
    cfg.free_llm_auto_discover = false;
    save_settings(&old_paths, &cfg).expect("save settings");

    let secrets = SecretStore::encrypted_file(old_paths.secrets_path());
    let state = Arc::new(
        AppState::bootstrap(old_paths.clone(), secrets, tokio::runtime::Handle::current())
            .expect("zero-key bootstrap"),
    );

    // Zero-key startup is immediately usable via free LLM fallback and routes Pi to ideadig-free-*.
    assert!(state.task_coordinator().main_llm_usable());
    let (primary, fallback) = state
        .build_pi_provider_configs()
        .await
        .expect("zero-key pi routes");
    assert!(
        primary.provider_id.starts_with("ideadig-free-"),
        "expected free primary provider, got {}",
        primary.provider_id
    );
    assert!(!primary.auth_header);
    assert!(primary.api_key.is_empty());
    assert!(
        fallback
            .as_ref()
            .is_some_and(|f| f.provider_id.starts_with("ideadig-free-") && !f.auth_header)
    );

    // Saving settings reconfigures singletons in place and purges legacy keys.
    let mut dto = build_settings_dto(&state).expect("build_settings_dto");
    dto.free_llm_fallback_enabled = false;
    dto.deeplx_urls = vec!["http://127.0.0.1:1188/translate".to_owned()];
    dto.deeplx_token_input = Some("dlx-secret".to_owned());
    let saved_dto = apply_settings(&state, dto).await.expect("apply_settings");
    assert!(!saved_dto.free_llm_fallback_enabled);
    assert!(saved_dto.deeplx_token_configured);
    assert!(saved_dto.free_service_health.deeplx_active);
    assert!(!state.free_llm().is_enabled());
    assert!(!state.task_coordinator().main_llm_usable());

    // Rebinding storage paths updates free_llm and free_translator cache targets in place.
    let _ = fs::remove_file(old_paths.free_translate_health_path());
    let mut new_cfg = load_settings(&new_paths).expect("load new default settings");
    new_cfg.free_llm_auto_discover = false;
    save_settings(&new_paths, &new_cfg).expect("save new settings");
    state
        .reload_storage_paths(new_paths.clone())
        .await
        .expect("reload_storage_paths");
    assert_eq!(
        state.free_translator().config().persist_path,
        Some(new_paths.free_translate_health_path())
    );
    state.free_translator().reset_cooldowns().await;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while !new_paths.free_translate_health_path().exists() && std::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(
        new_paths.free_translate_health_path().exists(),
        "rebound free translator must persist under new data_root/cache"
    );
    assert!(
        !old_paths.free_translate_health_path().exists(),
        "rebound free translator must not write back to old data_root/cache"
    );

    state.shutdown_background_tasks();
}

#[tokio::test]
async fn list_feed_date_merging_and_widget_strict_filters() {
    use std::sync::Arc;
    use ideadig_core::{Direction, InterestNode, InterestsConfig, save_interests};
    use ideadig_desktop_lib::commands::{FeedFilterRequest, FeedTabFilter, query_feed_items};

    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::new(tmp.path());
    paths.ensure_dirs().expect("ensure_dirs");

    let secrets = SecretStore::in_memory();
    let state = Arc::new(
        AppState::bootstrap(paths.clone(), secrets, tokio::runtime::Handle::current())
            .expect("bootstrap"),
    );

    save_interests(
        &state.paths(),
        &InterestsConfig {
            directions: vec![Direction {
                id: "dir_ai".to_owned(),
                name: "AI Systems".to_owned(),
                description: String::new(),
                weight: 1.0,
                nodes: vec![InterestNode {
                    id: "node_agents".to_owned(),
                    name: "Local Agents".to_owned(),
                    description: String::new(),
                    weight: 1.0,
                    source: "manual".to_owned(),
                }],
            }],
            custom_keywords: Vec::new(),
            pending_candidates: Vec::new(),
        },
    )
    .expect("save_interests");

    let today = "2026-12-22";
    let yesterday = "2026-12-21";

    let rss_today = state
        .db()
        .upsert_feed_item(&NewFeedItem {
            external_id: "rss-today-1".to_owned(),
            canonical_url: "https://example.org/rss-today-1".to_owned(),
            title: "Today RSS".to_owned(),
            platform: "rss".to_owned(),
            published_at: Some("2026-12-22T08:00:00Z".to_owned()),
            feed_date: Some(today.to_owned()),
            raw_text: "Today RSS body".to_owned(),
            matched_node: Some("node_agents".to_owned()),
            rank_score: 0.9,
            is_recommended: Some(true),
            read_state: Some("unread".to_owned()),
            ..Default::default()
        })
        .expect("insert rss_today")
        .item_id()
        .to_owned();

    let rss_yesterday = state
        .db()
        .upsert_feed_item(&NewFeedItem {
            external_id: "rss-prev-1".to_owned(),
            canonical_url: "https://example.org/rss-prev-1".to_owned(),
            title: "Yesterday RSS".to_owned(),
            platform: "rss".to_owned(),
            published_at: Some("2026-12-21T08:00:00Z".to_owned()),
            feed_date: Some(yesterday.to_owned()),
            raw_text: "Yesterday RSS body".to_owned(),
            matched_node: Some("node_agents".to_owned()),
            rank_score: 0.9,
            is_recommended: Some(true),
            read_state: Some("unread".to_owned()),
            ..Default::default()
        })
        .expect("insert rss_yesterday")
        .item_id()
        .to_owned();

    let as_today_rec = state
        .db()
        .upsert_feed_item(&NewFeedItem {
            external_id: "tw-today-rec".to_owned(),
            canonical_url: "https://x.com/lab/status/1".to_owned(),
            title: "Today Active Search Recommended".to_owned(),
            author: Some("lab".to_owned()),
            platform: "twitter".to_owned(),
            published_at: Some("2026-12-20T06:00:00Z".to_owned()),
            feed_date: Some(today.to_owned()),
            raw_text: "Today active search rec".to_owned(),
            matched_node: Some("node_agents".to_owned()),
            rank_score: 0.85,
            is_recommended: Some(true),
            read_state: Some("unread".to_owned()),
            ..Default::default()
        })
        .expect("insert as_today_rec")
        .item_id()
        .to_owned();

    let as_today_nonrec = state
        .db()
        .upsert_feed_item(&NewFeedItem {
            external_id: "rd-today-nonrec".to_owned(),
            canonical_url: "https://reddit.com/r/ml/comments/1".to_owned(),
            title: "Today Active Search Non-Rec".to_owned(),
            author: Some("ml_user".to_owned()),
            platform: "reddit".to_owned(),
            published_at: Some("2026-12-20T05:00:00Z".to_owned()),
            feed_date: Some(today.to_owned()),
            raw_text: "Today active search non-rec".to_owned(),
            matched_node: Some("node_agents".to_owned()),
            rank_score: 0.6,
            is_recommended: Some(false),
            read_state: Some("unread".to_owned()),
            ..Default::default()
        })
        .expect("insert as_today_nonrec")
        .item_id()
        .to_owned();

    let as_prev_rec = state
        .db()
        .upsert_feed_item(&NewFeedItem {
            external_id: "hn-prev-rec".to_owned(),
            canonical_url: "https://news.ycombinator.com/item?id=1".to_owned(),
            title: "Yesterday Active Search Retained Rec".to_owned(),
            author: Some("pg".to_owned()),
            platform: "hackernews".to_owned(),
            published_at: Some("2026-12-20T04:00:00Z".to_owned()),
            feed_date: Some(yesterday.to_owned()),
            raw_text: "Earlier retained active search rec".to_owned(),
            matched_node: Some("node_agents".to_owned()),
            rank_score: 0.88,
            is_recommended: Some(true),
            read_state: Some("unread".to_owned()),
            ..Default::default()
        })
        .expect("insert as_prev_rec")
        .item_id()
        .to_owned();

    let as_prev_nonrec = state
        .db()
        .upsert_feed_item(&NewFeedItem {
            external_id: "arxiv-prev-nonrec".to_owned(),
            canonical_url: "https://arxiv.org/abs/2612.99999".to_owned(),
            title: "Yesterday Active Search Retained Non-Rec".to_owned(),
            author: Some("researcher".to_owned()),
            platform: "arxiv".to_owned(),
            published_at: Some("2026-12-19T04:00:00Z".to_owned()),
            feed_date: Some(yesterday.to_owned()),
            raw_text: "Earlier retained active search non-rec".to_owned(),
            matched_node: Some("node_agents".to_owned()),
            rank_score: 0.55,
            is_recommended: Some(false),
            read_state: Some("unread".to_owned()),
            ..Default::default()
        })
        .expect("insert as_prev_nonrec")
        .item_id()
        .to_owned();

    // 1. Recommended scoped to today returns only today's in-pool articles (excludes yesterday).
    let rec_today = query_feed_items(
        &state,
        FeedFilterRequest {
            tab: FeedTabFilter::Recommended,
            date: Some(today.to_owned()),
            platform: None,
            feedback: None,
            unread_only: false,
            query: None,
            limit: Some(50),
            offset: Some(0),
        },
    )
    .await
    .expect("recommended today");
    let rec_today_ids: Vec<&str> = rec_today.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(rec_today_ids.len(), 2);
    assert!(rec_today_ids.contains(&rss_today.as_str()));
    assert!(rec_today_ids.contains(&as_today_rec.as_str()));
    assert!(!rec_today_ids.contains(&as_prev_rec.as_str()));
    assert!(!rec_today_ids.contains(&rss_yesterday.as_str()));

    // 2. All scoped to today returns ONLY today's RSS.
    let all_rss = query_feed_items(
        &state,
        FeedFilterRequest {
            tab: FeedTabFilter::All,
            date: Some(today.to_owned()),
            platform: None,
            feedback: None,
            unread_only: false,
            query: None,
            limit: Some(50),
            offset: Some(0),
        },
    )
    .await
    .expect("all rss only");
    assert_eq!(all_rss.len(), 1);
    assert_eq!(all_rss[0].id, rss_today);

    // 3. ActiveSearch scoped to today returns ONLY today's active search items.
    let today_active = query_feed_items(
        &state,
        FeedFilterRequest {
            tab: FeedTabFilter::ActiveSearch,
            date: Some(today.to_owned()),
            platform: None,
            feedback: None,
            unread_only: false,
            query: None,
            limit: Some(50),
            offset: Some(0),
        },
    )
    .await
    .expect("today active search");
    let today_active_ids: Vec<&str> = today_active.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(today_active_ids.len(), 2);
    assert!(today_active_ids.contains(&as_today_rec.as_str()));
    assert!(today_active_ids.contains(&as_today_nonrec.as_str()));
    assert!(!today_active_ids.contains(&rss_today.as_str()));
    assert!(!today_active_ids.contains(&as_prev_rec.as_str()));
    assert!(!today_active_ids.contains(&as_prev_nonrec.as_str()));

    state.shutdown_background_tasks();
}


#[tokio::test]
async fn widget_clicked_is_isolated_from_gui_read_state() {
    use std::sync::Arc;
    use ideadig_core::{PoolFeedbackEvent, SourceRow};
    use ideadig_desktop_lib::commands::{
        FeedFilterRequest, FeedTabFilter, ReadState, RssDirectoryRequest, apply_pool_feedback,
        query_feed_items, query_rss_directory_tree,
    };

    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::new(tmp.path());
    paths.ensure_dirs().expect("ensure_dirs");

    let secrets = SecretStore::in_memory();
    let state = Arc::new(
        AppState::bootstrap(paths.clone(), secrets, tokio::runtime::Handle::current())
            .expect("bootstrap"),
    );

    let today = "2026-12-22";

    state
        .db()
        .upsert_source(&SourceRow {
            id: "rss_wc_src".to_owned(),
            kind: "rss".to_owned(),
            platform: "rss".to_owned(),
            config_json: r#"{"title":"Widget Isolation Feed","xml_url":"https://example.org/wc.xml"}"#
                .to_owned(),
            cursor: None,
            etag: None,
            last_modified: None,
            last_sync_at: None,
            last_error: None,
        })
        .expect("upsert rss source");

    let rss_id = state
        .db()
        .upsert_feed_item(&NewFeedItem {
            source_id: Some("rss_wc_src".to_owned()),
            external_id: "rss-wc-1".to_owned(),
            canonical_url: "https://example.org/rss-wc-1".to_owned(),
            title: "Widget Clicked RSS Item".to_owned(),
            platform: "rss".to_owned(),
            published_at: Some("2026-12-22T08:00:00Z".to_owned()),
            feed_date: Some(today.to_owned()),
            raw_text: "RSS body".to_owned(),
            rank_score: 0.9,
            is_recommended: Some(true),
            read_state: Some("unread".to_owned()),
            ..Default::default()
        })
        .expect("insert rss item")
        .item_id()
        .to_owned();

    let active_id = state
        .db()
        .upsert_feed_item(&NewFeedItem {
            external_id: "tw-wc-1".to_owned(),
            canonical_url: "https://x.com/user/status/wc1".to_owned(),
            title: "Widget Clicked Active Search Item".to_owned(),
            author: Some("user".to_owned()),
            platform: "twitter".to_owned(),
            published_at: Some("2026-12-21T08:00:00Z".to_owned()),
            feed_date: Some(today.to_owned()),
            raw_text: "Active search body".to_owned(),
            rank_score: 0.85,
            is_recommended: Some(true),
            read_state: Some("unread".to_owned()),
            ..Default::default()
        })
        .expect("insert active search item")
        .item_id()
        .to_owned();

    // Initially neither item is widget_clicked and both are unread.
    let before_feed = query_feed_items(
        &state,
        FeedFilterRequest {
            tab: FeedTabFilter::Recommended,
            date: Some(today.to_owned()),
            platform: None,
            feedback: None,
            unread_only: false,
            query: None,
            limit: Some(50),
            offset: Some(0),
        },
    )
    .await
    .expect("query_feed_items before click");
    assert_eq!(before_feed.len(), 2);
    assert!(before_feed.iter().all(|i| !i.widget_clicked && i.read_state == ReadState::Unread));

    let before_rss = query_rss_directory_tree(
        &state,
        RssDirectoryRequest {
            date: today.to_owned(),
            query: None,
        },
    )
    .await
    .expect("query_rss_directory before click");
    assert_eq!(before_rss.len(), 1);
    assert!(!before_rss[0].widget_clicked);
    assert_eq!(before_rss[0].read_state, ReadState::Unread);

    // Marking widget clicked via FeedPoolAndFeedback preserves ReadState::Unread.
    let first = apply_pool_feedback(&state, rss_id.clone(), PoolFeedbackEvent::WidgetClick)
        .await
        .expect("first rss widget click");
    assert!(first.recorded);
    assert_eq!(first.read_state, ReadState::Unread);
    let second = apply_pool_feedback(&state, active_id.clone(), PoolFeedbackEvent::WidgetClick)
        .await
        .expect("active search widget click");
    assert!(second.recorded);
    assert!(
        apply_pool_feedback(&state, "nonexistent-id".to_owned(), PoolFeedbackEvent::WidgetClick)
            .await
            .is_err()
    );

    let after_feed = query_feed_items(
        &state,
        FeedFilterRequest {
            tab: FeedTabFilter::Recommended,
            date: Some(today.to_owned()),
            platform: None,
            feedback: None,
            unread_only: false,
            query: None,
            limit: Some(50),
            offset: Some(0),
        },
    )
    .await
    .expect("query_feed_items after click");
    assert_eq!(after_feed.len(), 2);
    for item in &after_feed {
        assert!(item.widget_clicked, "item {} must have widget_clicked=true", item.id);
        assert_eq!(
            item.read_state,
            ReadState::Unread,
            "item {} GUI read_state must stay Unread",
            item.id
        );
    }

    let after_rss = query_rss_directory_tree(
        &state,
        RssDirectoryRequest {
            date: today.to_owned(),
            query: None,
        },
    )
    .await
    .expect("query_rss_directory after click");
    assert_eq!(after_rss.len(), 1);
    assert_eq!(after_rss[0].id, rss_id);
    assert!(after_rss[0].widget_clicked);
    assert_eq!(after_rss[0].read_state, ReadState::Unread);

    state.shutdown_background_tasks();
}


#[tokio::test]
async fn save_settings_persists_interval_tiers_and_formats_next_scheduled_sync_utc() {
    use std::sync::Arc;
    use ideadig_core::load_settings;
    use ideadig_desktop_lib::commands::{apply_settings, build_app_status, build_settings_dto};

    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::new(tmp.path());
    paths.ensure_dirs().expect("ensure_dirs");
    let state = Arc::new(
        AppState::bootstrap(
            paths,
            SecretStore::in_memory(),
            tokio::runtime::Handle::current(),
        )
        .expect("bootstrap"),
    );

    let mut dto = build_settings_dto(&state).expect("initial settings dto");
    assert_eq!(dto.rss_interval_mins, 60);
    assert_eq!(dto.bookmark_interval_mins, 240);
    assert_eq!(dto.active_search_schedule_mins, 720);

    dto.rss_interval_mins = 30;
    dto.bookmark_interval_mins = 120;
    dto.active_search_schedule_mins = 0;

    let saved_dto = apply_settings(&state, dto)
        .await
        .expect("apply_settings");
    assert_eq!(saved_dto.rss_interval_mins, 30);
    assert_eq!(saved_dto.bookmark_interval_mins, 120);
    assert_eq!(saved_dto.active_search_schedule_mins, 0);

    let core = load_settings(&state.paths()).expect("load persisted settings");
    assert_eq!(core.rss_interval_mins, 30);
    assert_eq!(core.bookmark_interval_mins, 120);
    assert_eq!(core.active_search_schedule_mins, 0);

    let unseeded_status = build_app_status(&state).await.expect("build_app_status");
    assert!(
        unseeded_status.next_scheduled_sync.is_none(),
        "before interests_ready or icebreak inputs exist, no auto-run should be scheduled"
    );

    ideadig_core::save_interests(
        &state.paths(),
        &ideadig_core::InterestsConfig {
            custom_keywords: Vec::new(),
            directions: vec![ideadig_core::Direction {
                id: "dir_ai".to_owned(),
                name: "AI".to_owned(),
                description: "AI systems".to_owned(),
                weight: 1.0,
                nodes: vec![ideadig_core::InterestNode {
                    id: "node_llm".to_owned(),
                    name: "LLM".to_owned(),
                    description: "Large language models".to_owned(),
                    weight: 1.0,
                    source: "cold_start".to_owned(),
                }],
            }],
            pending_candidates: Vec::new(),
        },
    )
    .expect("save_interests");

    let status = build_app_status(&state).await.expect("build_app_status");
    let next = status
        .next_scheduled_sync
        .expect("rss 30m track must produce next_scheduled_sync once interests_ready");
    assert!(
        next.ends_with(" UTC") && next.len() == 20,
        "next_scheduled_sync must be 'YYYY-MM-DD HH:MM UTC', got '{next}'"
    );

    state.shutdown_background_tasks();
}


#[tokio::test]
async fn personal_doc_increment_when_interests_ready_marks_dirty_without_cold_start() {
    use std::sync::Arc;
    use ideadig_core::{CorpusDocRow, Direction, InterestNode, InterestsConfig, save_interests};

    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::new(tmp.path());
    paths.ensure_dirs().expect("ensure_dirs");
    let state = Arc::new(
        AppState::bootstrap(
            paths,
            SecretStore::in_memory(),
            tokio::runtime::Handle::current(),
        )
        .expect("bootstrap"),
    );

    let interests = InterestsConfig {
        custom_keywords: Vec::new(),
        directions: vec![Direction {
            id: "dir_ai".to_owned(),
            name: "AI".to_owned(),
            description: "AI systems".to_owned(),
            weight: 1.0,
            nodes: vec![InterestNode {
                id: "node_llm".to_owned(),
                name: "LLM".to_owned(),
                description: "Large language models".to_owned(),
                weight: 1.0,
                source: "cold_start".to_owned(),
            }],
        }],
        pending_candidates: Vec::new(),
    };
    save_interests(&state.paths(), &interests).expect("save_interests");
    assert!(state.task_coordinator().has_interests_ready());

    state
        .db()
        .set_interest_inputs_dirty(false)
        .expect("clear dirty flag");

    let doc = CorpusDocRow {
        id: "doc_inc_1".to_owned(),
        path: "/tmp/note.md".to_owned(),
        sha256: "deadbeef".to_owned(),
        format: "markdown".to_owned(),
        origin: "watched_dir".to_owned(),
        title: "Incremental note".to_owned(),
        extracted_text: "Some thoughtful note about LLM schedulers.".to_owned(),
        word_count: 6,
        ingested_at: "2026-12-22T00:00:00Z".to_owned(),
        status: "active".to_owned(),
    };

    state.handle_newly_ingested_personal_docs(vec![doc], "test incremental doc");

    assert!(
        state
            .db()
            .is_interest_inputs_dirty()
            .expect("is_interest_inputs_dirty")
    );
    assert!(
        !state.task_coordinator().interest_gen_runtime().running,
        "incremental personal doc must NOT trigger full cold start when interests_ready"
    );

    state.shutdown_background_tasks();
}


#[tokio::test]
async fn dismiss_chrome_disconnect_dialog_suppresses_same_day_rearm() {
    use std::sync::Arc;
    use chrono::Local;

    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::new(tmp.path());
    paths.ensure_dirs().expect("ensure_dirs");
    let state = Arc::new(
        AppState::bootstrap(
            paths,
            SecretStore::in_memory(),
            tokio::runtime::Handle::current(),
        )
        .expect("bootstrap"),
    );

    state.task_coordinator().record_chrome_bridge_offline_skip("测试轨道");
    assert!(state.task_coordinator().chrome_alert_snapshot().pending_disconnect_dialog);

    state.dismiss_chrome_disconnect_dialog().expect("dismiss dialog");
    assert!(!state.task_coordinator().chrome_alert_snapshot().pending_disconnect_dialog);

    let today = Local::now().format("%Y-%m-%d").to_string();
    let stored = state
        .ui_prefs
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .last_chrome_disconnect_prompt_date
        .clone();
    assert_eq!(stored.as_deref(), Some(today.as_str()));

    state.task_coordinator().record_chrome_bridge_offline_skip("同日第二次跳过");
    assert!(
        !state.task_coordinator().chrome_alert_snapshot().pending_disconnect_dialog,
        "same-day offline skip must not re-arm disconnect dialog after dismissal"
    );

    state.shutdown_background_tasks();
}


#[tokio::test]
async fn active_search_tab_and_widget_open_in_main_routing_work() {
    use std::sync::Arc;
    use ideadig_core::SourceRow;
    use ideadig_desktop_lib::commands::{
        FeedFilterRequest, FeedTabFilter, ReadState, query_feed_items, resolve_widget_open_item,
    };

    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::new(tmp.path());
    paths.ensure_dirs().expect("ensure_dirs");
    let state = Arc::new(
        AppState::bootstrap(
            paths,
            SecretStore::in_memory(),
            tokio::runtime::Handle::current(),
        )
        .expect("bootstrap"),
    );

    let today = "2026-12-22";
    let yesterday = "2026-12-21";

    state
        .db()
        .upsert_source(&SourceRow {
            id: "rss_src_1".to_owned(),
            kind: "rss".to_owned(),
            platform: "rss".to_owned(),
            config_json: r#"{"title":"Tech Feed","xml_url":"https://example.com/feed.xml"}"#
                .to_owned(),
            cursor: None,
            etag: None,
            last_modified: None,
            last_sync_at: None,
            last_error: None,
        })
        .expect("upsert source");

    let rss_rec_id = state
        .db()
        .upsert_feed_item(&NewFeedItem {
            source_id: Some("rss_src_1".to_owned()),
            external_id: "rss-rec-1".to_owned(),
            canonical_url: "https://example.com/rss-rec-1".to_owned(),
            title: "Recommended RSS".to_owned(),
            platform: "rss".to_owned(),
            published_at: Some("2026-12-22T02:00:00Z".to_owned()),
            feed_date: Some(today.to_owned()),
            raw_text: "RSS recommended body".to_owned(),
            rank_score: 0.90,
            is_recommended: Some(true),
            read_state: Some("unread".to_owned()),
            ..Default::default()
        })
        .expect("insert rss_rec")
        .item_id()
        .to_owned();

    let rss_nonrec_id = state
        .db()
        .upsert_feed_item(&NewFeedItem {
            source_id: Some("rss_src_1".to_owned()),
            external_id: "rss-nonrec-1".to_owned(),
            canonical_url: "https://example.com/rss-nonrec-1".to_owned(),
            title: "Non-Recommended RSS".to_owned(),
            platform: "rss".to_owned(),
            published_at: Some("2026-12-22T02:30:00Z".to_owned()),
            feed_date: Some(today.to_owned()),
            raw_text: "RSS nonrec body".to_owned(),
            rank_score: 0.35,
            is_recommended: Some(false),
            read_state: Some("unread".to_owned()),
            ..Default::default()
        })
        .expect("insert rss_nonrec")
        .item_id()
        .to_owned();

    let as_today_nonrec_id = state
        .db()
        .upsert_feed_item(&NewFeedItem {
            external_id: "tw-today-nonrec".to_owned(),
            canonical_url: "https://x.com/test/status/101".to_owned(),
            title: "Today Active Search Non-Recommended".to_owned(),
            platform: "twitter".to_owned(),
            published_at: Some("2026-12-22T03:00:00Z".to_owned()),
            feed_date: Some(today.to_owned()),
            raw_text: "Twitter search hit".to_owned(),
            rank_score: 0.52,
            is_recommended: Some(false),
            read_state: Some("unread".to_owned()),
            ..Default::default()
        })
        .expect("insert as_today_nonrec")
        .item_id()
        .to_owned();

    let _as_prev_rec_id = state
        .db()
        .upsert_feed_item(&NewFeedItem {
            external_id: "hn-prev-rec-2".to_owned(),
            canonical_url: "https://news.ycombinator.com/item?id=102".to_owned(),
            title: "Retained Active Search Recommended".to_owned(),
            platform: "hackernews".to_owned(),
            published_at: Some("2026-12-21T03:00:00Z".to_owned()),
            feed_date: Some(yesterday.to_owned()),
            raw_text: "HN search hit".to_owned(),
            rank_score: 0.86,
            is_recommended: Some(true),
            read_state: Some("unread".to_owned()),
            ..Default::default()
        })
        .expect("insert as_prev_rec")
        .item_id()
        .to_owned();

    let bm_id = state
        .db()
        .upsert_feed_item(&NewFeedItem {
            external_id: "bm-tw-1".to_owned(),
            canonical_url: "https://x.com/test/status/103".to_owned(),
            title: "Bookmarked Tweet".to_owned(),
            platform: "twitter".to_owned(),
            feed_date: Some(today.to_owned()),
            raw_text: "Bookmark body".to_owned(),
            is_bookmark: true,
            is_recommended: Some(false),
            read_state: Some("unread".to_owned()),
            ..Default::default()
        })
        .expect("insert bookmark")
        .item_id()
        .to_owned();

    // 1. FeedTabFilter::ActiveSearch scoped to today returns today's active search items only.
    let active_tab_items = query_feed_items(
        &state,
        FeedFilterRequest {
            tab: FeedTabFilter::ActiveSearch,
            date: Some(today.to_owned()),
            platform: None,
            feedback: None,
            unread_only: false,
            query: None,
            limit: Some(50),
            offset: Some(0),
        },
    )
    .await
    .expect("list ActiveSearch tab");
    let active_ids: Vec<&str> = active_tab_items.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(active_ids.len(), 1);
    assert!(active_ids.contains(&as_today_nonrec_id.as_str()));

    // 2. Right-click routing from widget resolves the exact target tab & date and marks widget_clicked
    //    while keeping read_state untouched until FeedReader opens the item.
    let ev_rec = resolve_widget_open_item(&state, rss_rec_id.clone())
        .expect("resolve recommended rss");
    assert_eq!(ev_rec.target_tab, FeedTabFilter::Recommended);
    assert_eq!(ev_rec.feed_date, today);
    assert_eq!(ev_rec.platform, "rss");

    let ev_rss = resolve_widget_open_item(&state, rss_nonrec_id.clone())
        .expect("resolve nonrec rss");
    assert_eq!(ev_rss.target_tab, FeedTabFilter::All);
    assert_eq!(ev_rss.feed_date, today);

    let ev_as = resolve_widget_open_item(&state, as_today_nonrec_id.clone())
        .expect("resolve nonrec active search");
    assert_eq!(ev_as.target_tab, FeedTabFilter::ActiveSearch);
    assert_eq!(ev_as.feed_date, today);
    assert_eq!(ev_as.platform, "twitter");

    let ev_bm = resolve_widget_open_item(&state, bm_id.clone())
        .expect("resolve bookmark");
    assert_eq!(ev_bm.target_tab, FeedTabFilter::Bookmarks);

    let refreshed_as = query_feed_items(
        &state,
        FeedFilterRequest {
            tab: FeedTabFilter::ActiveSearch,
            date: Some(today.to_owned()),
            platform: None,
            feedback: None,
            unread_only: false,
            query: None,
            limit: Some(50),
            offset: Some(0),
        },
    )
    .await
    .expect("strict today active search");
    assert_eq!(refreshed_as.len(), 1);
    assert_eq!(refreshed_as[0].id, as_today_nonrec_id);
    assert!(refreshed_as[0].widget_clicked);
    assert_eq!(refreshed_as[0].read_state, ReadState::Unread);

    state.shutdown_background_tasks();
}


#[tokio::test]
async fn settings_roundtrips_diting_auto_update() {
    use std::sync::Arc;
    use ideadig_core::load_settings;
    use ideadig_desktop_lib::commands::{apply_settings, build_settings_dto};

    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::new(tmp.path());
    paths.ensure_dirs().expect("ensure_dirs");
    let state = Arc::new(
        AppState::bootstrap(
            paths,
            SecretStore::in_memory(),
            tokio::runtime::Handle::current(),
        )
        .expect("bootstrap"),
    );

    let mut dto = build_settings_dto(&state).expect("initial settings dto");
    assert!(dto.diting_auto_update, "desktop default must be true");
    assert!(state.social().webcli().diting_auto_update());

    dto.diting_auto_update = false;
    let saved = apply_settings(&state, dto)
        .await
        .expect("apply_settings");
    assert!(!saved.diting_auto_update);
    assert!(!load_settings(&state.paths()).expect("load").diting_auto_update);
    assert!(
        !state.social().webcli().diting_auto_update(),
        "save_settings must propagate diting_auto_update live to WebCli"
    );

    let reloaded = build_settings_dto(&state).expect("reloaded settings dto");
    assert!(!reloaded.diting_auto_update);

    state.shutdown_background_tasks();
}


#[tokio::test]
async fn switch_storage_directory_shuts_down_old_sidecar_only_after_swap_succeeds() {
    use std::sync::Arc;
    use ideadig_core::{load_settings, save_settings};

    let old_dir = tempdir().expect("old tempdir");
    let old_paths = AppPaths::new(old_dir.path());
    old_paths.ensure_dirs().expect("old ensure_dirs");
    let state = Arc::new(
        AppState::bootstrap(
            old_paths.clone(),
            SecretStore::in_memory(),
            tokio::runtime::Handle::current(),
        )
        .expect("bootstrap"),
    );

    let old_social = state.social();
    let old_pid_path = old_paths.cache_dir().join("webcli/diting/sidecar.pid");
    // Wait briefly for constructor prewarm() cleanup_orphan_pid to settle before placing marker.
    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    if !old_pid_path.exists() {
        fs::create_dir_all(old_pid_path.parent().expect("pid parent")).expect("mkdir diting");
        fs::write(&old_pid_path, "999999999").expect("write marker sidecar.pid");
    }
    assert!(old_pid_path.exists(), "marker sidecar.pid must exist before reload");

    // 1. Failing storage reload must keep the existing SocialConnector and sidecar intact.
    let bad_root = old_dir.path().join("not-a-directory");
    fs::write(&bad_root, "blocker").expect("write blocker file");
    let err = state.reload_storage_paths(AppPaths::new(&bad_root)).await;
    assert!(err.is_err(), "reload onto regular file must fail");
    assert!(Arc::ptr_eq(&old_social, &state.social()));
    assert!(
        old_pid_path.exists(),
        "failed storage switch must not shut down existing sidecar"
    );

    // 2. Successful reload swaps SocialConnector, applies new diting_auto_update, and shuts down old sidecar.
    let new_dir = tempdir().expect("new tempdir");
    let new_paths = AppPaths::new(new_dir.path());
    new_paths.ensure_dirs().expect("new ensure_dirs");
    ideadig_core::ensure_default_configs(&new_paths).expect("new default configs");
    let mut new_cfg = load_settings(&new_paths).expect("new settings");
    new_cfg.diting_auto_update = false;
    save_settings(&new_paths, &new_cfg).expect("save new settings");

    state
        .reload_storage_paths(new_paths)
        .await
        .expect("reload onto valid dir");
    assert!(!Arc::ptr_eq(&old_social, &state.social()));
    assert!(!state.social().webcli().diting_auto_update());
    assert!(
        !old_pid_path.exists(),
        "successful storage switch must call shutdown_nonblocking() on old sidecar"
    );

    state.shutdown_background_tasks();
}


#[test]
fn tauri_conf_bundles_all_builtin_content_profile_files() {
    let manifest_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let conf_path = manifest_dir.join("tauri.conf.json");
    let conf_raw = fs::read_to_string(&conf_path).expect("read tauri.conf.json");
    let conf: serde_json::Value = serde_json::from_str(&conf_raw).expect("parse tauri.conf.json");
    let resources = conf
        .pointer("/bundle/resources")
        .and_then(serde_json::Value::as_object)
        .expect("bundle.resources must be an object map");

    let repo_root = manifest_dir
        .ancestors()
        .nth(3)
        .expect("repo root 3 levels above src-tauri");
    let profile_root = repo_root.join("docs/profile");
    let mut found_files = Vec::new();
    for entry in fs::read_dir(&profile_root).expect("read docs/profile") {
        let profile_dir = entry.expect("profile dir entry").path();
        if !profile_dir.is_dir() {
            continue;
        }
        let profile_id = profile_dir
            .file_name()
            .and_then(|s| s.to_str())
            .expect("utf8 profile dir name")
            .to_owned();
        if profile_id.starts_with('.') {
            continue;
        }
        for file_entry in fs::read_dir(&profile_dir).expect("read profile subdir") {
            let file_path = file_entry.expect("file entry").path();
            if !file_path.is_file() {
                continue;
            }
            let file_name = file_path
                .file_name()
                .and_then(|s| s.to_str())
                .expect("utf8 file name")
                .to_owned();
            found_files.push((profile_id.clone(), file_name));
        }
    }
    found_files.sort();
    assert_eq!(
        found_files.len(),
        48,
        "expected 48 built-in files under docs/profile/*/*, found {found_files:?}"
    );
    for (profile_id, file_name) in found_files {
        let key = format!("../../../docs/profile/{profile_id}/{file_name}");
        let expected_dest = format!("profiles/{profile_id}/{file_name}");
        let actual = resources.get(&key).and_then(serde_json::Value::as_str);
        assert_eq!(
            actual,
            Some(expected_dest.as_str()),
            "bundle.resources missing or mismatched mapping for {key}"
        );
    }
}

#[tokio::test]
async fn content_profile_commands_crud_and_route_purge() {
    use std::sync::Arc;
    use ideadig_core::{
        ContentProfileCatalogConfig, ContentProfilePolicy, SourceRow, load_settings,
        parse_profile_route,
    };
    use ideadig_desktop_lib::commands::{
        ListRssSourcesRequest, RssSourceFilterDto, apply_rss_source_route, apply_settings,
        build_settings_dto, content_profiles_state_dto, query_rss_sources,
    };

    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::new(tmp.path());
    paths.ensure_dirs().expect("ensure_dirs");
    let state = Arc::new(
        AppState::bootstrap(
            paths,
            SecretStore::in_memory(),
            tokio::runtime::Handle::current(),
        )
        .expect("bootstrap"),
    );

    let catalog = state.task_coordinator().profile_catalog();
    let initial = content_profiles_state_dto(&state);
    assert_eq!(initial.profiles.len(), 12);
    assert!(initial.load_errors.is_empty());
    assert_eq!(
        initial
            .profiles
            .iter()
            .find(|p| p.id == "ai-creator")
            .map(|p| p.display_name.as_str()),
        Some("AI创作者")
    );

    // Cannot delete default builtin profile, but can delete non-default builtin profile.
    assert!(catalog.delete_profile("tech-news", &state.db()).is_err());
    catalog
        .delete_profile("flightsim-news", &state.db())
        .expect("delete non-default builtin profile");
    let after_del_builtin = content_profiles_state_dto(&state);
    assert!(!after_del_builtin.profiles.iter().any(|p| p.id == "flightsim-news"));

    let existing_cfg = catalog.config();
    let mut profiles_map = std::collections::BTreeMap::new();
    for p in after_del_builtin.profiles {
        profiles_map.insert(p.id, ContentProfilePolicy::try_from(p.rules).expect("rules"));
    }
    catalog
        .save_config(ContentProfileCatalogConfig {
            default_profile: after_del_builtin.default_profile,
            daily_max_items: after_del_builtin.daily_max_items as usize,
            max_topic_ratio: after_del_builtin.max_topic_ratio,
            deleted_builtins: existing_cfg.deleted_builtins,
            profiles: profiles_map,
        })
        .expect("save config preserves deleted builtins");
    let after_save_cfg = content_profiles_state_dto(&state);
    assert!(!after_save_cfg.profiles.iter().any(|p| p.id == "flightsim-news"));

    // Clone into a custom profile.
    catalog
        .clone_profile("tech-news", "custom-brief", "自定义简报")
        .expect("clone profile");
    let cloned = content_profiles_state_dto(&state);
    assert!(
        cloned
            .profiles
            .iter()
            .any(|p| p.id == "custom-brief" && p.origin == "custom")
    );

    // Route both RSS (via set_rss_source_route) and active search platform to custom profile.
    state
        .db()
        .upsert_source(&SourceRow {
            id: "rss_custom_1".to_owned(),
            kind: "rss".to_owned(),
            platform: "rss".to_owned(),
            config_json: r#"{"title":"测试源","xml_url":"https://example.com/feed.xml"}"#
                .to_owned(),
            cursor: None,
            etag: None,
            last_modified: None,
            last_sync_at: None,
            last_error: None,
        })
        .expect("upsert rss source");
    apply_rss_source_route(
        &state,
        "rss_custom_1".to_owned(),
        Some("custom-brief".to_owned()),
    )
    .await
    .expect("set valid rss route");

    let mut dto = build_settings_dto(&state).expect("settings dto");
    if let Some(p) = dto
        .active_search_platforms
        .iter_mut()
        .find(|p| p.platform == "hn")
    {
        p.profile_route = Some("custom-brief".to_owned());
    }
    let saved = apply_settings(&state, dto)
        .await
        .expect("apply settings with valid active search route");
    assert_eq!(
        saved
            .active_search_platforms
            .iter()
            .find(|p| p.platform == "hn")
            .and_then(|p| p.profile_route.as_deref()),
        Some("custom-brief")
    );

    let list_req = ListRssSourcesRequest {
        filter: RssSourceFilterDto {
            query: Some("feed.xml".to_owned()),
            tags: Vec::new(),
            status: None,
        },
        offset: 0,
        limit: 20,
    };
    let page = query_rss_sources(&state, list_req.clone())
        .await
        .expect("list rss sources");
    assert_eq!(
        page.items[0].profile_route.as_deref(),
        Some("custom-brief")
    );

    // Reject unknown profile_route.
    assert!(
        apply_rss_source_route(
            &state,
            "rss_custom_1".to_owned(),
            Some("does-not-exist".to_owned()),
        )
        .await
        .is_err()
    );

    // Disabling custom-brief keeps its route visible in list_rss_sources (`catalog.get(id).is_some()`).
    let mut cfg_with_disabled = catalog.config();
    cfg_with_disabled
        .profiles
        .get_mut("custom-brief")
        .expect("custom-brief policy")
        .enabled = false;
    catalog
        .save_config(cfg_with_disabled)
        .expect("disable custom-brief");
    let page_disabled = query_rss_sources(&state, list_req.clone())
        .await
        .expect("list rss sources with disabled route");
    assert_eq!(
        page_disabled.items[0].profile_route.as_deref(),
        Some("custom-brief")
    );

    // Delete custom profile and verify dangling routes are purged.
    catalog
        .delete_profile("custom-brief", &state.db())
        .expect("delete custom profile");
    let after_del = content_profiles_state_dto(&state);
    assert!(!after_del.profiles.iter().any(|p| p.id == "custom-brief"));
    assert!(
        !state
            .paths()
            .content_profiles_dir()
            .join("custom-brief")
            .exists()
    );

    let core_settings = load_settings(&state.paths()).expect("load settings");
    assert!(
        !core_settings
            .search_platform_profiles
            .values()
            .any(|v| v == "custom-brief")
    );
    let rss_sources = state.db().list_sources(Some("rss")).expect("list rss");
    let cfg_val: serde_json::Value =
        serde_json::from_str(&rss_sources[0].config_json).expect("parse rss config_json");
    assert_eq!(parse_profile_route(cfg_val.get("profile_route")), None);
    let page_after_del = query_rss_sources(&state, list_req)
        .await
        .expect("list rss sources after profile delete");
    assert_eq!(page_after_del.items[0].profile_route, None);

    state.shutdown_background_tasks();
}

#[tokio::test]
async fn item_filter_log_resolves_batches_merges_bookmark_tracks_and_clears_by_track() {
    use std::sync::Arc;
    use ideadig_core::{
        FilterBatchArtifact, FilterLogSession, FilterScoreEntry, FilterStepRecord, FilterTrack,
        filter_item_key,
    };
    use ideadig_desktop_lib::commands::{
        GetItemFilterLogRequest, clear_active_search_feed, clear_rss_feed,
        resolve_item_filter_log,
    };

    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::new(tmp.path());
    paths.ensure_dirs().expect("ensure_dirs");
    let state = Arc::new(
        AppState::bootstrap(
            paths.clone(),
            SecretStore::in_memory(),
            tokio::runtime::Handle::current(),
        )
        .expect("bootstrap"),
    );

    let feed_date = "2026-12-24";
    let rss_url = "https://example.org/rss-flog-1";
    let merged_url = "https://example.org/hn-flog-merged";

    // Seed RSS track log.
    let mut rss_session = FilterLogSession::new(&paths, true, "run_rss_1", feed_date);
    rss_session.ensure_item(rss_url, FilterTrack::Rss, "RSS Article", "rss", Some("Feed"));
    rss_session.record_step(
        rss_url,
        FilterStepRecord {
            stage: "cluster_dedupe".to_owned(),
            stage_label: "批内去重聚类".to_owned(),
            outcome: "passed".to_owned(),
            algorithm: "URL".to_owned(),
            model: None,
            scores: vec![FilterScoreEntry::new("cluster_size", "聚类篇数", "1")],
            reason: "kept".to_owned(),
            prompt_system: None,
            prompt_user: None,
            raw_output: None,
            batch_ref: None,
            duration_ms: Some(3),
            recorded_at: "2026-12-24T08:00:00Z".to_owned(),
        },
    );
    rss_session.set_final(rss_url, "recommended", "ok", Some("tech-news"), Some(0.8));
    rss_session.flush();

    // Seed active-search run with shared batch artifact for an item that was later bookmarked.
    let mut search_session = FilterLogSession::new(&paths, true, "run_search_1", feed_date);
    search_session.ensure_item(merged_url, FilterTrack::ActiveSearch, "HN Merged", "hn", None);
    search_session.write_batch_artifact(
        &[FilterTrack::ActiveSearch],
        &FilterBatchArtifact {
            batch_id: "p21_b0".to_owned(),
            stage: "profile_classify".to_owned(),
            model: Some("qwen/test".to_owned()),
            algorithm: "LLM P21".to_owned(),
            prompt_system: Some("sys p21".to_owned()),
            prompt_user: Some("usr p21".to_owned()),
            raw_output: Some("{\"ok\":true}".to_owned()),
            retried: true,
            error: Some("retry-note".to_owned()),
            created_at: "2026-12-24T08:05:00Z".to_owned(),
        },
    );
    search_session.record_step(
        merged_url,
        FilterStepRecord {
            stage: "profile_classify".to_owned(),
            stage_label: "内容 Profile 分类".to_owned(),
            outcome: "passed".to_owned(),
            algorithm: "LLM P21".to_owned(),
            model: None,
            scores: vec![FilterScoreEntry::new("profile", "分类", "tech-news")],
            reason: "classified".to_owned(),
            prompt_system: None,
            prompt_user: None,
            raw_output: None,
            batch_ref: Some("p21_b0".to_owned()),
            duration_ms: Some(150),
            recorded_at: "2026-12-24T08:05:01Z".to_owned(),
        },
    );
    search_session.set_final(merged_url, "recommended", "ok", Some("tech-news"), Some(0.91));
    search_session.flush();

    // Later bookmark merge: DB row has platform="hn" and is_bookmark=true, plus bookmarks/ log.
    let merged_item_id = state
        .db()
        .upsert_feed_item(&NewFeedItem {
            external_id: "hn-flog-merged".to_owned(),
            canonical_url: merged_url.to_owned(),
            title: "HN Merged".to_owned(),
            platform: "hn".to_owned(),
            raw_text: "body".to_owned(),
            is_bookmark: true,
            feed_date: Some(feed_date.to_owned()),
            rank_score: 0.91,
            ..Default::default()
        })
        .expect("upsert merged bookmark")
        .item_id()
        .to_owned();

    let mut bm_session = FilterLogSession::new(&paths, true, "run_bm_1", feed_date);
    bm_session.ensure_item(merged_url, FilterTrack::Bookmarks, "HN Merged", "hn", None);
    bm_session.set_item_id(merged_url, &merged_item_id);
    bm_session.record_step(
        merged_url,
        FilterStepRecord {
            stage: "bookmark_ingest".to_owned(),
            stage_label: "外部收藏入库".to_owned(),
            outcome: "passed".to_owned(),
            algorithm: "bookmark".to_owned(),
            model: None,
            scores: Vec::new(),
            reason: "bookmarked".to_owned(),
            prompt_system: None,
            prompt_user: None,
            raw_output: None,
            batch_ref: None,
            duration_ms: Some(1),
            recorded_at: "2026-12-24T09:00:00Z".to_owned(),
        },
    );
    bm_session.set_final(merged_url, "bookmarked", "saved", None, None);
    bm_session.flush();

    // Lookup by item_id resolves batch_ref inline and merges active-search + bookmarks runs.
    let resp = resolve_item_filter_log(
        &state,
        GetItemFilterLogRequest {
            item_id: Some(merged_item_id),
            canonical_url: None,
            platform: None,
            is_bookmark: None,
            feed_date: None,
        },
    )
    .expect("resolve_item_filter_log");
    assert!(resp.found);
    assert_eq!(resp.canonical_url.as_deref(), Some(merged_url));
    assert_eq!(resp.runs.len(), 2);
    let search_run = resp
        .runs
        .iter()
        .find(|r| r.track == "active-search")
        .expect("active-search run merged");
    assert_eq!(search_run.steps[0].model.as_deref(), Some("qwen/test"));
    assert_eq!(search_run.steps[0].prompt_system.as_deref(), Some("sys p21"));
    assert_eq!(search_run.steps[0].prompt_user.as_deref(), Some("usr p21"));
    assert_eq!(
        search_run.steps[0].raw_output.as_deref(),
        Some("{\"ok\":true}")
    );
    assert!(search_run.steps[0].retried);
    assert_eq!(search_run.steps[0].batch_error.as_deref(), Some("retry-note"));
    assert!(resp.runs.iter().any(|r| r.track == "bookmarks"));

    let rss_log_path = paths
        .filter_logs_dir()
        .join("rss")
        .join(feed_date)
        .join(format!("{}.json", filter_item_key(rss_url)));
    let search_log_path = paths
        .filter_logs_dir()
        .join("active-search")
        .join(feed_date)
        .join(format!("{}.json", filter_item_key(merged_url)));
    let bm_log_path = paths
        .filter_logs_dir()
        .join("bookmarks")
        .join(feed_date)
        .join(format!("{}.json", filter_item_key(merged_url)));
    assert!(rss_log_path.is_file());
    assert!(search_log_path.is_file());
    assert!(bm_log_path.is_file());

    // Clearing RSS wipes ONLY filter-logs/rss/.
    clear_rss_feed(&state).await.expect("clear rss");
    assert!(!rss_log_path.exists());
    assert!(paths.filter_logs_dir().join("rss").is_dir());
    assert!(search_log_path.is_file());
    assert!(bm_log_path.is_file());

    // Clearing active search wipes ONLY filter-logs/active-search/.
    clear_active_search_feed(&state)
        .await
        .expect("clear active search");
    assert!(!search_log_path.exists());
    assert!(paths.filter_logs_dir().join("active-search").is_dir());
    assert!(bm_log_path.is_file());

    state.shutdown_background_tasks();
}

#[tokio::test]
async fn ticket10_feedback_blocks_detail_settings_and_effectiveness_wiring() {
    use std::sync::Arc;
    use ideadig_core::{NewArticle, PoolFeedbackEvent};
    use ideadig_desktop_lib::commands::{
        FeedFilterRequest, FeedTabFilter, GetFeedItemDetailRequest, ReadState, VoteStateDto,
        apply_pool_feedback, apply_settings, build_app_status, build_settings_dto,
        load_feed_item_detail, query_feed_items,
    };

    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::new(tmp.path());
    paths.ensure_dirs().expect("ensure_dirs");
    let state = Arc::new(
        AppState::bootstrap(
            paths,
            SecretStore::in_memory(),
            tokio::runtime::Handle::current(),
        )
        .expect("bootstrap"),
    );

    let today = chrono::Local::now().format("%Y-%m-%d").to_string();

    // 1. Settings recommendation config (K/M, global weights, feedback weights) roundtrips & validates.
    let mut cfg_dto = build_settings_dto(&state).expect("initial settings");
    assert_eq!(cfg_dto.recommendation.rerank_budget_m, 60);
    assert!((cfg_dto.recommendation.rank_weights.local_interest - 0.30).abs() < 1e-6);
    cfg_dto.recommendation.prefilter_budget_k = Some(120);
    cfg_dto.recommendation.rerank_budget_m = 45;
    cfg_dto.recommendation.rank_weights.quality = 0.30;
    cfg_dto.recommendation.feedback_weights.not_interested = 1.8;
    let saved = apply_settings(&state, cfg_dto)
        .await
        .expect("save recommendation config");
    assert_eq!(saved.recommendation.prefilter_budget_k, Some(120));
    assert_eq!(saved.recommendation.rerank_budget_m, 45);
    assert!((saved.recommendation.rank_weights.quality - 0.30).abs() < 1e-6);
    assert!((saved.recommendation.feedback_weights.not_interested - 1.8).abs() < 1e-6);

    let mut invalid = saved;
    invalid.recommendation.rank_weights.quality = -0.1;
    assert!(apply_settings(&state, invalid).await.is_err());

    // 2. Unified article DTO exposes simhash_hex, features, 0-10 scores, and cluster_related.
    let primary_id = state
        .db()
        .upsert_article(&NewArticle {
            external_id: "pool-1".to_owned(),
            source_id: Some("src_keep".to_owned()),
            canonical_url: "https://example.org/pool-1".to_owned(),
            title: "Rust Vector Search Deep Dive".to_owned(),
            platform: "rss".to_owned(),
            raw_text: "Detailed architecture of local HNSW and SimHash deduplication.".to_owned(),
            feed_date: Some(today.clone()),
            simhash: Some(0x0123_4567_89ab_cdef),
            in_pool: true,
            ..Default::default()
        })
        .expect("insert primary")
        .item_id()
        .to_owned();
    state
        .db()
        .update_article_understanding(
            &primary_id,
            &ideadig_core::ArticleUnderstandingUpdate {
                profile_id: Some("tech-news".to_owned()),
                translated_title: None,
                features_json: Some(
                    r#"{"topics":["rust","vector-search"],"keywords":["hnsw"],"claims":["Fast CPU search"],"innovation":"quantized index"}"#
                        .to_owned(),
                ),
                tags_json: Some(r#"["rust","vector-search"]"#.to_owned()),
                quality_score_10: Some(8.5),
                importance_score_10: Some(8.0),
                originality_score_10: Some(9.0),
                info_gain_score_10: Some(7.5),
                quality_10: Some(8.5),
            },
        )
        .expect("update primary understanding");
    state
        .db()
        .update_article_rerank(
            &primary_id,
            &ideadig_core::ArticleRerankUpdate {
                score_quality: 0.85,
                score_local_interest: 0.70,
                score_llm_semantic: 0.90,
                score_info_gain: 0.80,
                score_explore: 0.50,
                score_freshness: 0.95,
                score_penalty: 0.0,
                rank_score: 0.88,
                recommend_reason: Some("高信噪比本地向量检索解析".to_owned()),
            },
        )
        .expect("update primary rerank");

    let _related_id = state
        .db()
        .upsert_article(&NewArticle {
            external_id: "pool-1-dup".to_owned(),
            source_id: Some("src_dup".to_owned()),
            canonical_url: "https://other.example.org/pool-1-dup".to_owned(),
            title: "Related Coverage of Vector Search".to_owned(),
            platform: "hn".to_owned(),
            raw_text: "Follow-up report.".to_owned(),
            cluster_primary_id: Some(primary_id.clone()),
            feed_date: Some(today.clone()),
            in_pool: false,
            ..Default::default()
        })
        .expect("insert related")
        .item_id()
        .to_owned();

    let blocked_item_id = state
        .db()
        .upsert_article(&NewArticle {
            external_id: "pool-2".to_owned(),
            source_id: Some("src_noisy".to_owned()),
            canonical_url: "https://example.org/pool-2".to_owned(),
            title: "Noisy Promo Post".to_owned(),
            platform: "rss".to_owned(),
            raw_text: "Promo text.".to_owned(),
            feed_date: Some(today.clone()),
            in_pool: true,
            ..Default::default()
        })
        .expect("insert noisy")
        .item_id()
        .to_owned();
    state
        .db()
        .update_article_understanding(
            &blocked_item_id,
            &ideadig_core::ArticleUnderstandingUpdate {
                tags_json: Some(r#"["promo"]"#.to_owned()),
                ..Default::default()
            },
        )
        .expect("update noisy understanding");
    state
        .db()
        .update_article_rerank(
            &blocked_item_id,
            &ideadig_core::ArticleRerankUpdate {
                rank_score: 0.65,
                ..Default::default()
            },
        )
        .expect("update noisy rerank");

    let detail = load_feed_item_detail(
        &state,
        GetFeedItemDetailRequest {
            item_id: primary_id.clone(),
        },
    )
    .await
    .expect("detail");
    assert_eq!(detail.simhash_hex.as_deref(), Some("0123456789abcdef"));
    assert_eq!(detail.topics, vec!["rust", "vector-search"]);
    assert_eq!(detail.keywords, vec!["hnsw"]);
    assert_eq!(detail.claims, vec!["Fast CPU search"]);
    assert_eq!(detail.innovation.as_deref(), Some("quantized index"));
    assert_eq!(detail.quality_10, Some(8.5));
    assert_eq!(detail.cluster_related.len(), 1);
    assert_eq!(detail.cluster_related[0].title, "Related Coverage of Vector Search");
    assert_eq!(detail.cluster_sources, vec!["rss", "hn"]);

    // 3. Block rule hard-filters feed queries.
    let rule = ideadig_core::FeedPoolAndFeedback::add_block_rule(
        &state.db(),
        ideadig_core::BlockRuleKind::Source,
        "src_noisy",
        Some("噪音源"),
    )
    .expect("add block rule");
    let visible = query_feed_items(
        &state,
        FeedFilterRequest {
            tab: FeedTabFilter::Recommended,
            date: Some(today.clone()),
            platform: None,
            feedback: None,
            unread_only: false,
            query: None,
            limit: Some(20),
            offset: Some(0),
        },
    )
    .await
    .expect("query after block");
    let primary_visible = visible
        .iter()
        .find(|i| i.id == primary_id)
        .expect("primary visible");
    assert_eq!(primary_visible.cluster_related.len(), 1);
    assert_eq!(
        primary_visible.cluster_related[0].title,
        "Related Coverage of Vector Search"
    );
    assert_eq!(primary_visible.cluster_sources, vec!["rss", "hn"]);
    assert!(!visible.iter().any(|i| i.id == blocked_item_id));
    assert!(
        ideadig_core::FeedPoolAndFeedback::remove_block_rule(&state.db(), &rule.id)
            .expect("remove block rule")
    );

    // 4. Exposure (<1s ignored, >=1s recorded once), focused reading progress, and explicit vote + pool_order.
    let ignored_exp = apply_pool_feedback(
        &state,
        primary_id.clone(),
        PoolFeedbackEvent::Exposure {
            date: Some(today.clone()),
            visible_secs: 0.4,
        },
    )
    .await
    .expect("short exposure");
    assert!(!ignored_exp.recorded);

    let ok_exp = apply_pool_feedback(
        &state,
        primary_id.clone(),
        PoolFeedbackEvent::Exposure {
            date: Some(today.clone()),
            visible_secs: 1.5,
        },
    )
    .await
    .expect("valid exposure");
    assert!(ok_exp.recorded);

    let prog = apply_pool_feedback(
        &state,
        primary_id.clone(),
        PoolFeedbackEvent::ReadingProgress {
            dwell_secs: 20.0,
            scroll_progress: 0.65,
            estimated_read_secs: Some(40.0),
            window_focused: true,
            page_visible: true,
        },
    )
    .await
    .expect("focused effective read");
    assert!(prog.effective_read);
    assert!((prog.scroll_progress - 0.65).abs() < 1e-6);

    let liked = apply_pool_feedback(
        &state,
        primary_id.clone(),
        PoolFeedbackEvent::Like { note: None },
    )
    .await
    .expect("like");
    assert_eq!(liked.read_state, ReadState::Like);
    assert_eq!(liked.vote_state, Some(VoteStateDto::Like));
    assert!(liked.wiki_enqueued);
    let pool_order = liked.pool_order.as_ref().expect("pool_order present");
    let pool_primary = pool_order
        .iter()
        .find(|i| i.id == primary_id)
        .expect("primary in pool_order");
    assert_eq!(pool_primary.cluster_related.len(), 1);
    assert_eq!(
        pool_primary.cluster_related[0].title,
        "Related Coverage of Vector Search"
    );
    assert_eq!(pool_primary.cluster_sources, vec!["rss", "hn"]);

    let status = build_app_status(&state).await.expect("app status");
    assert!(status.effective_interactions_since_persona >= 1);

    // 5. Effectiveness metrics aggregate the recorded exposure/read/like.
    state.task_coordinator()
        .feed_pool()
        .refresh_daily_metrics(&today)
        .expect("refresh daily metrics");
    let eff7 = state.task_coordinator()
        .feed_pool()
        .effectiveness(7, &today)
        .expect("7d effectiveness");
    assert_eq!(eff7.likes, 1);
    assert_eq!(eff7.effective_reads, 1);
    assert_eq!(eff7.exposures, 1);

    // 6. Persona & profile rule versions: save, diff, rollback (via InterestDomain).
    state
        .db()
        .save_interest_persona_version("line a\nline b", None, 10, "auto_threshold")
        .expect("persona v1");
    state
        .db()
        .save_interest_persona_version("line a\nline c", None, 20, "manual_refresh")
        .expect("persona v2");
    let versions = state.task_coordinator()
        .interest_domain()
        .list_persona_versions(30)
        .expect("list persona versions");
    assert_eq!(versions.len(), 2);
    let diff = state.task_coordinator()
        .interest_domain()
        .diff_persona_versions(1, 2)
        .expect("diff persona");
    assert!(!diff.lines.is_empty());
    let rolled = state.task_coordinator()
        .interest_domain()
        .rollback_persona(1)
        .expect("rollback persona");
    assert_eq!(rolled.version, 1);
    assert!(rolled.is_active);

    state.shutdown_background_tasks();
}

#[tokio::test]
async fn test_free_service_ready_auto_translates_untranslated_rss_library() {
    use std::sync::Arc;
    use std::time::{Duration, Instant};
    use ideadig_core::{load_settings, save_settings};
    use ideadig_desktop_lib::commands::run_free_services_test;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut raw = Vec::new();
                let mut buf = [0u8; 4096];
                let mut header_end = None;
                let mut content_len = 0usize;
                loop {
                    let Ok(n) = stream.read(&mut buf).await else {
                        return;
                    };
                    if n == 0 {
                        break;
                    }
                    raw.extend_from_slice(&buf[..n]);
                    if header_end.is_none()
                        && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        header_end = Some(pos + 4);
                        let head = String::from_utf8_lossy(&raw[..pos]);
                        for line in head.lines() {
                            if let Some((k, v)) = line.split_once(':')
                                && k.eq_ignore_ascii_case("content-length")
                            {
                                content_len = v.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                    if let Some(hend) = header_end
                        && raw.len() >= hend + content_len
                    {
                        break;
                    }
                }
                let hend = header_end.unwrap_or(raw.len());
                let body_str = String::from_utf8_lossy(&raw[hend..]);
                let src_text = serde_json::from_str::<Value>(&body_str)
                    .ok()
                    .and_then(|v| v.get("text")?.as_str().map(str::to_owned))
                    .unwrap_or_default();
                let translated = if src_text == "Hello" {
                    "你好"
                } else if src_text.contains("Memory-safe kernel drivers") {
                    "面向现代操作系统的内存安全内核驱动"
                } else {
                    "这是一篇关于使用安全抽象编写内核驱动的中文译文正文。"
                };
                let resp_body = serde_json::json!({
                    "code": 200,
                    "data": translated
                })
                .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    resp_body.len(),
                    resp_body
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });

    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::new(tmp.path());
    paths.ensure_dirs().expect("ensure_dirs");
    let secrets = SecretStore::encrypted_file(paths.secrets_path());

    let mut cfg = load_settings(&paths).expect("load_settings");
    cfg.llm_base_url = "http://127.0.0.1:1/v1".to_owned();
    cfg.deeplx_urls = vec![format!("http://127.0.0.1:{port}/translate")];
    cfg.free_llm_fallback_enabled = false;
    cfg.free_llm_auto_discover = false;
    save_settings(&paths, &cfg).expect("save_settings");

    let state = Arc::new(
        AppState::bootstrap(paths.clone(), secrets, tokio::runtime::Handle::current())
            .expect("bootstrap"),
    );

    let rss_id = state
        .db()
        .upsert_feed_item(&NewFeedItem {
            external_id: "rss_auto_backfill_1".to_owned(),
            canonical_url: "https://systems.example.com/memory-safe-drivers".to_owned(),
            title: "Memory-safe kernel drivers for modern operating systems".to_owned(),
            platform: "rss".to_owned(),
            raw_text: "Modern operating systems increasingly adopt safe abstractions to prevent memory corruption bugs in device drivers.".to_owned(),
            full_text_fetched: true,
            is_bookmark: false,
            is_recommended: Some(false),
            feed_date: Some("2026-12-25".to_owned()),
            ..Default::default()
        })
        .expect("insert rss item")
        .item_id()
        .to_owned();

    let test_res = run_free_services_test(&state, None)
        .await
        .expect("run_free_services_test");
    assert!(test_res.translate_ok, "free translation probe should pass");

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let row = state.db().get_feed_item(&rss_id).expect("get").expect("row");
        if row.translated_title.is_some() && row.translated_text.is_some() {
            assert_eq!(
                row.translated_title.as_deref(),
                Some("面向现代操作系统的内存安全内核驱动")
            );
            assert!(
                row.translated_text
                    .as_deref()
                    .is_some_and(|t| t.contains("内核驱动的中文译文正文"))
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for background RSS auto-translation after free service test passed"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    server.abort();
    state.shutdown_background_tasks();
}

struct MockDeepLxGate {
    token: std::sync::Mutex<Option<String>>,
    was_hit: std::sync::atomic::AtomicBool,
    hit: tokio::sync::Notify,
    released: std::sync::atomic::AtomicBool,
    release: tokio::sync::Notify,
}

impl MockDeepLxGate {
    fn new() -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self {
            token: std::sync::Mutex::new(None),
            was_hit: std::sync::atomic::AtomicBool::new(false),
            hit: tokio::sync::Notify::new(),
            released: std::sync::atomic::AtomicBool::new(true),
            release: tokio::sync::Notify::new(),
        })
    }

    fn set_gate(&self, token: &str) {
        *self.token.lock().unwrap() = Some(token.to_owned());
        self.was_hit
            .store(false, std::sync::atomic::Ordering::SeqCst);
        self.released
            .store(false, std::sync::atomic::Ordering::SeqCst);
    }

    fn release_gate(&self) {
        self.released
            .store(true, std::sync::atomic::Ordering::SeqCst);
        self.release.notify_waiters();
    }

    async fn wait_for_hit(&self) {
        let notified = self.hit.notified();
        if !self.was_hit.load(std::sync::atomic::Ordering::SeqCst) {
            tokio::time::timeout(std::time::Duration::from_secs(5), notified)
                .await
                .expect("DeepLX gate should be hit");
        }
    }
}

async fn spawn_mock_deeplx_for_wiring() -> (
    u16,
    std::sync::Arc<MockDeepLxGate>,
    tokio::task::JoinHandle<()>,
) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let gate = MockDeepLxGate::new();
    let gate_srv = std::sync::Arc::clone(&gate);
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("local_addr").port();
    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let gate = std::sync::Arc::clone(&gate_srv);
            tokio::spawn(async move {
                let mut raw = Vec::new();
                let mut buf = [0u8; 4096];
                let mut header_end: Option<usize> = None;
                let mut content_len: usize = 0;
                loop {
                    let Ok(n) = stream.read(&mut buf).await else {
                        return;
                    };
                    if n == 0 {
                        break;
                    }
                    raw.extend_from_slice(&buf[..n]);
                    if header_end.is_none()
                        && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        header_end = Some(pos + 4);
                        let head = String::from_utf8_lossy(&raw[..pos]);
                        for line in head.lines() {
                            if let Some((k, v)) = line.split_once(':')
                                && k.eq_ignore_ascii_case("content-length")
                            {
                                content_len = v.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                    if let Some(hend) = header_end
                        && raw.len() >= hend + content_len
                    {
                        break;
                    }
                }
                let hend = header_end.unwrap_or(raw.len());
                let body_str = String::from_utf8_lossy(&raw[hend..]);
                let src_text = serde_json::from_str::<serde_json::Value>(&body_str)
                    .ok()
                    .and_then(|v| v.get("text")?.as_str().map(str::to_owned))
                    .unwrap_or_default();
                let active_tok = gate.token.lock().unwrap().clone();
                if let Some(tok) = active_tok
                    && src_text.contains(&tok)
                {
                    gate.was_hit
                        .store(true, std::sync::atomic::Ordering::SeqCst);
                    gate.hit.notify_waiters();
                    let release_notified = gate.release.notified();
                    tokio::pin!(release_notified);
                    release_notified.as_mut().enable();
                    if !gate.released.load(std::sync::atomic::Ordering::SeqCst) {
                        release_notified.await;
                    }
                }
                let translated = if src_text == "Hello" {
                    "你好".to_owned()
                } else {
                    format!("译文：{src_text}")
                };
                let resp_body = serde_json::json!({
                    "code": 200,
                    "data": translated
                })
                .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    resp_body.len(),
                    resp_body
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });
    (port, gate, handle)
}

#[allow(clippy::too_many_arguments)]
fn seed_wiring_item(
    db: &ideadig_core::Database,
    id: &str,
    platform: &str,
    is_bookmark: bool,
    in_pool: bool,
    fetched_at: &str,
    title: &str,
    raw_text: &str,
) {
    use ideadig_core::NewFeedItem;
    let out = db
        .upsert_feed_item(&NewFeedItem {
            id: Some(id.to_owned()),
            external_id: format!("ext_{id}"),
            canonical_url: format!("https://example.com/{id}"),
            title: title.to_owned(),
            platform: platform.to_owned(),
            raw_text: raw_text.to_owned(),
            full_text_fetched: true,
            fetched_at: Some(fetched_at.to_owned()),
            published_at: Some(fetched_at.to_owned()),
            is_bookmark,
            is_recommended: Some(in_pool),
            feed_date: Some("2026-12-26".to_owned()),
            ..Default::default()
        })
        .expect("seed wiring item");
    assert_eq!(out.item_id(), id);
}

#[tokio::test]
async fn trigger_and_pause_content_translation_and_app_status_snapshot() {
    use std::sync::Arc;
    use ideadig_core::{load_settings, save_settings};
    use ideadig_desktop_lib::commands::{
        ContentTranslationPhase, build_app_status, run_pause_content_translation,
        run_trigger_content_translation,
    };

    let (port, _gate, server) = spawn_mock_deeplx_for_wiring().await;
    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::new(tmp.path());
    paths.ensure_dirs().expect("ensure_dirs");
    let mut cfg = load_settings(&paths).expect("load settings");
    cfg.deeplx_urls = vec![format!("http://127.0.0.1:{port}/translate")];
    cfg.free_llm_fallback_enabled = false;
    cfg.free_llm_auto_discover = false;
    save_settings(&paths, &cfg).expect("save settings");
    let state = Arc::new(
        AppState::bootstrap(
            paths,
            SecretStore::in_memory(),
            tokio::runtime::Handle::current(),
        )
        .expect("bootstrap"),
    );

    let st0 = build_app_status(&state).await.expect("status");
    assert_eq!(st0.content_translation.phase, ContentTranslationPhase::Idle);

    let trig_empty = run_trigger_content_translation(&state)
        .await
        .expect("trigger empty");
    assert!(trig_empty.accepted);
    assert_eq!(trig_empty.pending, 0);
    assert_eq!(trig_empty.message, "已全部翻译");

    let paused = run_pause_content_translation(&state);
    assert!(paused.accepted);
    assert_eq!(paused.pending, 0);
    assert_eq!(paused.message, "已中断内容翻译");
    let st_paused = build_app_status(&state).await.expect("status paused");
    assert_eq!(
        st_paused.content_translation.phase,
        ContentTranslationPhase::Paused
    );

    seed_wiring_item(
        &state.db(),
        "ipc_item_1",
        "rss",
        false,
        true,
        "2026-12-26T10:00:00Z",
        "Rust IPC Translation Check",
        "Detailed benchmark text for IPC translation check.",
    );
    let trig_one = run_trigger_content_translation(&state)
        .await
        .expect("trigger one");
    assert!(trig_one.accepted);
    assert_eq!(trig_one.pending, 1);
    assert_eq!(trig_one.message, "已开始翻译 1 篇待译内容");
    server.abort();
    state.shutdown_background_tasks();
}

#[tokio::test]
async fn storage_directory_switch_enqueues_new_db_untranslated_items_after_guard_drop() {
    use std::sync::Arc;
    use std::time::{Duration, Instant};
    use ideadig_core::{Database, load_settings, save_settings};
    use ideadig_desktop_lib::commands::{
        UpdateStorageDirectoryRequest, apply_storage_directory_update,
    };

    let (port, _gate, server) = spawn_mock_deeplx_for_wiring().await;
    let tmp = tempdir().expect("tempdir");
    let bootstrap_dir = tmp.path().join("bootstrap_root");
    let new_root = tmp.path().join("switched_root");

    let old_paths = AppPaths::new(&bootstrap_dir);
    old_paths.ensure_dirs().expect("ensure old dirs");
    let mut old_cfg = load_settings(&old_paths).expect("load old settings");
    old_cfg.free_llm_fallback_enabled = false;
    old_cfg.free_llm_auto_discover = false;
    save_settings(&old_paths, &old_cfg).expect("save old settings");
    let new_paths = AppPaths::new(&new_root);
    new_paths.ensure_dirs().expect("ensure new dirs");

    let mut cfg = load_settings(&new_paths).expect("load new settings");
    cfg.llm_base_url = "http://127.0.0.1:1/v1".to_owned();
    cfg.deeplx_urls = vec![format!("http://127.0.0.1:{port}/translate")];
    cfg.free_llm_fallback_enabled = false;
    cfg.free_llm_auto_discover = false;
    save_settings(&new_paths, &cfg).expect("save new settings");

    let new_db = Database::open(&new_paths.db_path()).expect("open new db");
    seed_wiring_item(
        &new_db,
        "switched_item_1",
        "rss",
        false,
        true,
        "2026-12-26T10:00:00Z",
        "Switched Root Article",
        "Detailed benchmark text inside the switched storage directory.",
    );
    drop(new_db);

    let state = Arc::new(
        AppState::bootstrap(
            old_paths,
            SecretStore::in_memory(),
            tokio::runtime::Handle::current(),
        )
        .expect("bootstrap"),
    );

    let _res = apply_storage_directory_update(
        &state,
        Some(&bootstrap_dir),
        UpdateStorageDirectoryRequest {
            new_path: Some(new_root.display().to_string()),
            move_existing_contents: false,
            restart_if_needed: false,
        },
    )
    .await
    .expect("switch storage dir");

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(row) = state
            .db()
            .get_feed_item("switched_item_1")
            .expect("get switched item")
            && row.translated_text.is_some()
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for Startup translation after storage directory switch"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    server.abort();
    state.shutdown_background_tasks();
}

#[tokio::test]
async fn clear_rss_and_active_search_succeed_while_translation_running_and_evict_only_target_source()
{
    use std::sync::Arc;
    use std::time::{Duration, Instant};
    use ideadig_core::{TranslationSource, load_settings, save_settings};
    use ideadig_desktop_lib::commands::{
        ContentTranslationPhase, clear_active_search_feed, clear_rss_feed,
        run_trigger_content_translation,
    };
    use ideadig_desktop_lib::task_coordinator::TranslationTrigger;

    let (port, gate, server) = spawn_mock_deeplx_for_wiring().await;
    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::new(tmp.path());
    paths.ensure_dirs().expect("ensure_dirs");
    let mut cfg = load_settings(&paths).expect("load settings");
    cfg.llm_base_url = "http://127.0.0.1:1/v1".to_owned();
    cfg.deeplx_urls = vec![format!("http://127.0.0.1:{port}/translate")];
    cfg.free_llm_fallback_enabled = false;
    cfg.free_llm_auto_discover = false;
    save_settings(&paths, &cfg).expect("save settings");

    let state = Arc::new(
        AppState::bootstrap(
            paths,
            SecretStore::in_memory(),
            tokio::runtime::Handle::current(),
        )
        .expect("bootstrap"),
    );

    // 1. Clear RSS while RSS item is actively translating; ActiveSearch + Bookmarks continue.
    seed_wiring_item(
        &state.db(),
        "w_rss_inf",
        "rss",
        false,
        false,
        "2026-12-26T12:00:00Z",
        "RSS Inflight GATE_CLR_RSS",
        "Detailed benchmark text GATE_CLR_RSS.",
    );
    seed_wiring_item(
        &state.db(),
        "w_rss_q",
        "rss",
        false,
        false,
        "2026-12-26T11:00:00Z",
        "RSS Queued",
        "Detailed benchmark text for queued RSS.",
    );
    gate.set_gate("GATE_CLR_RSS");
    run_trigger_content_translation(&state)
        .await
        .expect("start translation");
    gate.wait_for_hit().await;

    seed_wiring_item(
        &state.db(),
        "w_as_keep",
        "twitter",
        false,
        true,
        "2026-12-26T10:00:00Z",
        "Active Search Keep",
        "Detailed benchmark text for active search keep.",
    );
    seed_wiring_item(
        &state.db(),
        "w_bm_keep",
        "twitter",
        true,
        false,
        "2026-12-26T10:00:00Z",
        "Bookmark Keep",
        "Detailed benchmark text for bookmark keep.",
    );
    state.task_coordinator()
        .submit_translation(TranslationTrigger::Collected(
            TranslationSource::ActiveSearch,
        ))
        .await
        .expect("submit as");
    state.task_coordinator()
        .submit_translation(TranslationTrigger::Collected(TranslationSource::Bookmarks))
        .await
        .expect("submit bm");

    let cleared_rss = clear_rss_feed(&state)
        .await
        .expect("clear_rss_feed must succeed while translating");
    assert_eq!(cleared_rss.deleted_items, 2);
    gate.release_gate();

    let deadline = Instant::now() + Duration::from_secs(10);
    while state.task_coordinator().translation_snapshot().phase != ContentTranslationPhase::Done {
        assert!(Instant::now() < deadline, "timed out after clear_rss_feed");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert!(state.db().get_feed_item("w_rss_inf").unwrap().is_none());
    assert!(state.db().get_feed_item("w_rss_q").unwrap().is_none());
    assert!(
        state
            .db()
            .get_feed_item("w_as_keep")
            .unwrap()
            .unwrap()
            .translated_text
            .is_some()
    );
    assert!(
        state
            .db()
            .get_feed_item("w_bm_keep")
            .unwrap()
            .unwrap()
            .translated_text
            .is_some()
    );

    // 2. Clear ActiveSearch while ActiveSearch item is actively translating; RSS continues.
    seed_wiring_item(
        &state.db(),
        "w_as_inf",
        "twitter",
        false,
        true,
        "2026-12-26T12:00:00Z",
        "Active Search Inflight GATE_CLR_AS",
        "Detailed benchmark text GATE_CLR_AS.",
    );
    seed_wiring_item(
        &state.db(),
        "w_as_q",
        "twitter",
        false,
        true,
        "2026-12-26T11:00:00Z",
        "Active Search Queued",
        "Detailed benchmark text for active search queued.",
    );
    gate.set_gate("GATE_CLR_AS");
    run_trigger_content_translation(&state)
        .await
        .expect("start second translation");
    gate.wait_for_hit().await;

    seed_wiring_item(
        &state.db(),
        "w_rss_keep",
        "rss",
        false,
        false,
        "2026-12-26T10:00:00Z",
        "RSS Keep",
        "Detailed benchmark text for RSS keep.",
    );
    state.task_coordinator()
        .submit_translation(TranslationTrigger::Collected(TranslationSource::Rss))
        .await
        .expect("submit rss");

    let cleared_as = clear_active_search_feed(&state)
        .await
        .expect("clear_active_search_feed must succeed while translating");
    assert_eq!(cleared_as.deleted_items, 3); // w_as_keep (from phase 1) + w_as_inf + w_as_q
    gate.release_gate();

    let deadline = Instant::now() + Duration::from_secs(10);
    while state.task_coordinator().translation_snapshot().phase != ContentTranslationPhase::Done {
        assert!(
            Instant::now() < deadline,
            "timed out after clear_active_search_feed"
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    assert!(state.db().get_feed_item("w_as_keep").unwrap().is_none());
    assert!(state.db().get_feed_item("w_as_inf").unwrap().is_none());
    assert!(state.db().get_feed_item("w_as_q").unwrap().is_none());
    assert!(
        state
            .db()
            .get_feed_item("w_rss_keep")
            .unwrap()
            .unwrap()
            .translated_text
            .is_some()
    );

    server.abort();
    state.shutdown_background_tasks();
}

#[tokio::test]
async fn apply_settings_triggers_free_service_recovery_only_on_free_translation_config_change() {
    use std::sync::Arc;
    use std::time::{Duration, Instant};
    use ideadig_core::{load_settings, save_settings};
    use ideadig_desktop_lib::commands::{
        ContentTranslationPhase, apply_settings, build_settings_dto, run_pause_content_translation,
    };

    let (port, _gate, server) = spawn_mock_deeplx_for_wiring().await;
    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::new(tmp.path());
    paths.ensure_dirs().expect("ensure_dirs");
    let mut cfg = load_settings(&paths).expect("load settings");
    cfg.llm_base_url = "http://127.0.0.1:1/v1".to_owned();
    cfg.deeplx_urls = vec![format!("http://127.0.0.1:{port}/translate")];
    cfg.free_llm_fallback_enabled = false;
    cfg.free_llm_auto_discover = false;
    save_settings(&paths, &cfg).expect("save settings");

    let state = Arc::new(
        AppState::bootstrap(
            paths,
            SecretStore::in_memory(),
            tokio::runtime::Handle::current(),
        )
        .expect("bootstrap"),
    );

    // Unrelated setting change MUST NOT unpause or start translation.
    seed_wiring_item(
        &state.db(),
        "cfg_item_1",
        "rss",
        false,
        true,
        "2026-12-26T10:00:00Z",
        "Settings Unrelated Item",
        "Detailed benchmark text for unrelated setting change.",
    );
    run_pause_content_translation(&state);
    let mut dto = build_settings_dto(&state).expect("build_settings_dto");
    dto.max_bookmarks_per_platform = 60;
    let mut dto = apply_settings(&state, dto).await.expect("save unrelated");
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(
        state.task_coordinator().translation_snapshot().phase,
        ContentTranslationPhase::Paused
    );
    assert!(
        state
            .db()
            .get_feed_item("cfg_item_1")
            .unwrap()
            .unwrap()
            .translated_text
            .is_none()
    );

    // Helper: pause, apply mutated settings DTO, and verify translation recovers to Done.
    let wait_done = async |id: &str| {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if state.task_coordinator().translation_snapshot().phase == ContentTranslationPhase::Done
                && state
                    .db()
                    .get_feed_item(id)
                    .unwrap()
                    .unwrap()
                    .translated_text
                    .is_some()
            {
                break;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {id}");
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    };

    // 1. free_llm_fallback_enabled changed.
    dto.free_llm_fallback_enabled = true;
    dto = apply_settings(&state, dto)
        .await
        .expect("toggle free_llm_fallback_enabled");
    wait_done("cfg_item_1").await;

    // 2. free_llm_auto_discover changed.
    seed_wiring_item(
        &state.db(),
        "cfg_item_2",
        "rss",
        false,
        true,
        "2026-12-26T10:00:00Z",
        "Settings Auto Discover Item",
        "Detailed benchmark text for auto discover change.",
    );
    run_pause_content_translation(&state);
    dto.free_llm_fallback_enabled = false;
    dto.free_llm_auto_discover = true;
    dto = apply_settings(&state, dto)
        .await
        .expect("toggle free_llm_auto_discover");
    wait_done("cfg_item_2").await;

    // 3. deeplx_urls changed.
    seed_wiring_item(
        &state.db(),
        "cfg_item_3",
        "rss",
        false,
        true,
        "2026-12-26T10:00:00Z",
        "Settings DeepLX URL Item",
        "Detailed benchmark text for deeplx_urls change.",
    );
    run_pause_content_translation(&state);
    dto.deeplx_urls = vec![format!("http://127.0.0.1:{port}/translate?v=2")];
    dto = apply_settings(&state, dto).await.expect("change deeplx_urls");
    wait_done("cfg_item_3").await;

    // 4. deeplx_token_input provided.
    seed_wiring_item(
        &state.db(),
        "cfg_item_4",
        "rss",
        false,
        true,
        "2026-12-26T10:00:00Z",
        "Settings DeepLX Token Item",
        "Detailed benchmark text for deeplx_token_input.",
    );
    run_pause_content_translation(&state);
    dto.deeplx_token_input = Some("tok-123".to_owned());
    let _ = apply_settings(&state, dto)
        .await
        .expect("provide deeplx_token_input");
    wait_done("cfg_item_4").await;

    // 5. Spec #2: free services test with frontend-shaped unchanged draft (deeplx_urls matching
    // saved config, no draft token) must still trigger FreeServiceRecovered.
    seed_wiring_item(
        &state.db(),
        "cfg_item_5",
        "rss",
        false,
        true,
        "2026-12-26T10:00:00Z",
        "Unchanged Draft Test Recovery Item",
        "Detailed benchmark text for unchanged draft test recovery.",
    );
    run_pause_content_translation(&state);
    let saved_dto = build_settings_dto(&state).expect("build_settings_dto");
    let test_res = ideadig_desktop_lib::commands::run_free_services_test(
        &state,
        Some(ideadig_desktop_lib::commands::TestFreeServicesRequest {
            deeplx_urls: Some(saved_dto.deeplx_urls.clone()),
            deeplx_token_input: None,
        }),
    )
    .await
    .expect("run_free_services_test");
    assert!(test_res.translate_ok);
    wait_done("cfg_item_5").await;

    server.abort();
    state.shutdown_background_tasks();
}

#[tokio::test]
async fn clear_profile_and_same_dir_storage_preserve_paused_translation() {
    use std::sync::Arc;
    use ideadig_core::{load_settings, save_settings};
    use ideadig_desktop_lib::commands::{
        ContentTranslationPhase, UpdateStorageDirectoryRequest, apply_storage_directory_update,
        run_pause_content_translation,
    };

    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::new(tmp.path());
    paths.ensure_dirs().expect("ensure_dirs");
    let mut cfg = load_settings(&paths).expect("load settings");
    cfg.llm_base_url = "http://127.0.0.1:1/v1".to_owned();
    cfg.free_llm_fallback_enabled = false;
    cfg.free_llm_auto_discover = false;
    save_settings(&paths, &cfg).expect("save settings");

    let state = Arc::new(
        AppState::bootstrap(
            paths,
            SecretStore::in_memory(),
            tokio::runtime::Handle::current(),
        )
        .expect("bootstrap"),
    );

    run_pause_content_translation(&state);
    assert_eq!(
        state.task_coordinator().translation_snapshot().phase,
        ContentTranslationPhase::Paused
    );

    state
        .clear_generated_profile_and_wiki()
        .await
        .expect("clear_generated_profile_and_wiki");
    assert_eq!(
        state.task_coordinator().translation_snapshot().phase,
        ContentTranslationPhase::Paused
    );

    let bootstrap_dir = tempdir().expect("bootstrap dir");
    let same_dir = apply_storage_directory_update(
        &state,
        Some(bootstrap_dir.path()),
        UpdateStorageDirectoryRequest {
            new_path: Some(state.paths().root.to_string_lossy().to_string()),
            move_existing_contents: false,
            restart_if_needed: false,
        },
    )
    .await
    .expect("same-dir storage update");
    assert_eq!(
        same_dir.app_status.content_translation.phase,
        ContentTranslationPhase::Paused
    );

    // Failed storage migration (e.g. target conflict) must also preserve Paused on old DB.
    let conflict_dir = tempdir().expect("conflict dir");
    std::fs::create_dir_all(conflict_dir.path().join("db")).expect("mkdir db");
    std::fs::write(conflict_dir.path().join("db").join("ideadig.db"), b"conflict")
        .expect("seed conflicting ideadig.db");
    let failed_mig = apply_storage_directory_update(
        &state,
        Some(bootstrap_dir.path()),
        UpdateStorageDirectoryRequest {
            new_path: Some(conflict_dir.path().to_string_lossy().to_string()),
            move_existing_contents: true,
            restart_if_needed: false,
        },
    )
    .await;
    assert!(failed_mig.is_err(), "target conflict should fail migration");
    assert_eq!(
        state.task_coordinator().translation_snapshot().phase,
        ContentTranslationPhase::Paused,
        "failed storage migration must preserve user Paused state"
    );

    state.shutdown_background_tasks();
}

#[tokio::test]
async fn feed_article_followup_context_and_session_title_rules() {
    use ideadig_desktop_lib::commands::{
        PiReferenceContext, PiReferenceKind, build_attached_feed_context, derive_pi_session_title,
    };

    let dir = tempdir().expect("tempdir");
    let paths = AppPaths::new(dir.path().to_path_buf());
    paths.ensure_dirs().expect("ensure_dirs");
    let state = AppState::bootstrap(
        paths,
        SecretStore::in_memory(),
        tokio::runtime::Handle::current(),
    )
    .expect("bootstrap AppState");

    let raw_body = "Original English body explaining local-first indexing guarantees.";
    let outcome = state
        .db()
        .upsert_feed_item(&NewFeedItem {
            external_id: "ext-article-ctx".to_owned(),
            canonical_url: "https://example.com/local-first-rag".to_owned(),
            title: "Why Local-First RAG Matters".to_owned(),
            author: Some("Alice".to_owned()),
            platform: "rss".to_owned(),
            published_at: Some("2026-12-28T00:00:00Z".to_owned()),
            raw_text: raw_body.to_owned(),
            full_text_fetched: true,
            summary_md: Some("核心摘要：本地优先索引可保证隐私与可复现性。".to_owned()),
            recommend_reason: Some("高信息增量架构实测".to_owned()),
            score_info_gain: Some(0.88),
            rank_score: 0.91,
            is_bookmark: false,
            is_recommended: Some(true),
            feed_date: Some("2026-12-28".to_owned()),
            ..Default::default()
        })
        .expect("upsert_feed_item");
    let item_id = outcome.item_id().to_owned();
    state
        .db()
        .update_feed_item_translation(
            &item_id,
            raw_body,
            Some("为什么本地优先 RAG 至关重要"),
            "中文译文正文：本地优先索引保障数据主权与低延迟。",
        )
        .expect("update translation");

    let row = state
        .db()
        .get_feed_item(&item_id)
        .expect("get_feed_item")
        .expect("row exists");
    let ctx = build_attached_feed_context(&row);
    assert!(ctx.contains("为什么本地优先 RAG 至关重要"));
    assert!(ctx.contains("Why Local-First RAG Matters"));
    assert!(ctx.contains("中文译文正文：本地优先索引保障数据主权与低延迟。"));
    assert!(ctx.contains("Original English body explaining local-first indexing guarantees."));
    assert!(ctx.contains("https://example.com/local-first-rag"));

    // feed_query by exact item_id returns full body & translation
    let by_id = state
        .tool_backend
        .feed_query(FeedQueryParams {
            item_id: Some(item_id.clone()),
            view: None,
            query: None,
            status: None,
            feedback: None,
            limit: None,
        })
        .await
        .expect("feed_query by item_id");
    assert_eq!(by_id["count"].as_u64(), Some(1));
    assert_eq!(
        by_id["items"][0]["translated_text"].as_str(),
        Some("中文译文正文：本地优先索引保障数据主权与低延迟。")
    );
    assert_eq!(
        by_id["items"][0]["raw_text"].as_str(),
        Some("Original English body explaining local-first indexing guarantees.")
    );

    // Session title derivation: new feed session uses article title; follow-up turn preserves it
    let feed_refs = vec![PiReferenceContext {
        kind: PiReferenceKind::Feed,
        id: item_id,
        title: "为什么本地优先 RAG 至关重要".to_owned(),
    }];
    let first_title = derive_pi_session_title(None, "核心论点是什么？", &feed_refs);
    assert_eq!(first_title, "追问：为什么本地优先 RAG 至关重要");
    let second_title = derive_pi_session_title(Some(&first_title), "能再举个例子吗", &[]);
    assert_eq!(second_title, first_title);

    state.shutdown_background_tasks();
}

#[tokio::test]
async fn pi_confirm_evolution_proposal_isolation_and_followup_context() {
    use ideadig_agent::{IdeaDigToolBackend, PiStreamEvent, TurnContext, WikiProposeEvolutionParams};
    use ideadig_core::{load_settings, save_settings};
    use ideadig_desktop_lib::commands::{
        PiChatEventKind, PiConfirmEvolutionRequest, build_pi_confirm_evolution_job,
        confirm_pi_evolution_with_timeout, emit_pi_stream_event,
    };
    use ideadig_desktop_lib::host_event::{HostEvent, HostEventMessage, MemoryHostEventAdapter};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let should_fail = Arc::new(AtomicBool::new(true));
    let should_fail_srv = Arc::clone(&should_fail);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let srv = tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let should_fail_srv = Arc::clone(&should_fail_srv);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let _ = socket.read(&mut buf).await;
                if should_fail_srv.load(Ordering::SeqCst) {
                    let body = r#"{"error":{"message":"transient failure"}}"#;
                    let resp = format!(
                        "HTTP/1.1 500 Internal Server Error\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = socket.write_all(resp.as_bytes()).await;
                    return;
                }
                let plan = serde_json::json!({
                    "commit_summary": "wiki: confirmed session-a proposal",
                    "methodologies_used": [],
                    "operations": [{
                        "action": "upsert",
                        "slug": "claims/session-a-topic",
                        "frontmatter": {
                            "id": "claims/session-a-topic",
                            "type": "claim",
                            "title": "Session A Claim",
                            "directions": [],
                            "confidence": 0.8,
                            "updated_at": "2026-12-30T00:00:00Z",
                            "methodologies_applied": [],
                            "sources": [],
                            "links": []
                        },
                        "body_md": "## 客观事实 [FACT]\n- fact\n\n## 外部观点 [EXT_VIEW]\n- view\n\n## 个人立场 [MY_STANCE]\n- Session A bullet\n\n## AI 方法论推论 [AI_INFERENCE]\n- inf\n\n## 观点演化记录\n- 2026-12-30: confirmed\n"
                    }],
                    "profile_suggestions": []
                });
                let body = serde_json::json!({
                    "choices": [{ "message": { "role": "assistant", "content": plan.to_string() } }]
                })
                .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = socket.write_all(resp.as_bytes()).await;
            });
        }
    });

    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::new(tmp.path().to_path_buf());
    paths.ensure_dirs().expect("ensure_dirs");
    ideadig_core::ensure_default_configs(&paths).expect("defaults");
    let mut cfg = load_settings(&paths).expect("load_settings");
    cfg.llm_base_url = format!("http://{addr}/v1");
    cfg.llm_model = "test-model".to_owned();
    cfg.local_llm_base_url.clear();
    cfg.local_llm_model.clear();
    cfg.free_llm_fallback_enabled = false;
    save_settings(&paths, &cfg).expect("save_settings");

    let mem_events = Arc::new(MemoryHostEventAdapter::new());
    let state = Arc::new(
        AppState::bootstrap_with_host_event(
            paths,
            SecretStore::in_memory(),
            tokio::runtime::Handle::current(),
            Arc::clone(&mem_events) as Arc<dyn HostEvent>,
        )
        .expect("bootstrap"),
    );

    // Concurrent sessions A and C produce proposals keyed strictly by host TurnContext.
    state
        .tool_backend
        .wiki_propose_evolution(
            TurnContext {
                session_id: "sess_a".to_owned(),
                turn_id: "turn_a".to_owned(),
            },
            WikiProposeEvolutionParams {
                target_slug: "claims/session-a-topic".to_owned(),
                page_type: Some("claim".to_owned()),
                title: Some("Session A Claim".to_owned()),
                layer: "MY_STANCE".to_owned(),
                summary: "Session A proposal summary".to_owned(),
                content_markdown: "- Session A bullet".to_owned(),
                sources: vec!["S1".to_owned()],
                confidence: Some(0.8),
            },
        )
        .await
        .expect("propose evolution A");

    state
        .tool_backend
        .wiki_propose_evolution(
            TurnContext {
                session_id: "sess_c".to_owned(),
                turn_id: "turn_c".to_owned(),
            },
            WikiProposeEvolutionParams {
                target_slug: "claims/session-c-topic".to_owned(),
                page_type: Some("claim".to_owned()),
                title: Some("Session C Claim".to_owned()),
                layer: "AI_INFERENCE".to_owned(),
                summary: "Session C proposal summary".to_owned(),
                content_markdown: "- Session C bullet".to_owned(),
                sources: vec!["S2".to_owned()],
                confidence: Some(0.6),
            },
        )
        .await
        .expect("propose evolution C");

    // Emit ToolEnd + TurnComplete through pi_context -> MemoryHostEventAdapter.
    let he: Arc<dyn HostEvent> = Arc::clone(&mem_events) as Arc<dyn HostEvent>;
    emit_pi_stream_event(
        &he,
        &state.tool_backend,
        "sess_a",
        "turn_a",
        PiStreamEvent::ToolEnd {
            session_id: "sess_a".to_owned(),
            tool_call_id: "call_1".to_owned(),
            tool_name: "wiki_propose_evolution".to_owned(),
            is_error: false,
            output_preview: "ok".to_owned(),
        },
    );
    emit_pi_stream_event(
        &he,
        &state.tool_backend,
        "sess_a",
        "turn_a",
        PiStreamEvent::TurnComplete {
            session_id: "sess_a".to_owned(),
            full_text: "See [W:claims/session-a-topic] and [S:https://example.com/1]".to_owned(),
            stop_reason: "stop".to_owned(),
        },
    );
    let streamed = mem_events.drain();
    assert!(streamed.iter().any(|ev| matches!(
        ev,
        HostEventMessage::PiChat(e)
            if e.session_id == "sess_a"
                && e.turn_id == "turn_a"
                && e.kind == PiChatEventKind::EvolutionProposal
                && e.proposal_summary.as_deref() == Some("Session A proposal summary")
    )));
    assert!(streamed.iter().any(|ev| matches!(
        ev,
        HostEventMessage::PiChat(e) if e.kind == PiChatEventKind::Citation
    )));
    assert!(streamed.iter().any(|ev| matches!(
        ev,
        HostEventMessage::PiChat(e) if e.kind == PiChatEventKind::Done
    )));

    // Session B must NOT see Session A's or C's proposal.
    assert!(
        state
            .tool_backend
            .peek_proposal("sess_b", Some("turn_b"))
            .is_none(),
        "session B must not see another session's proposal"
    );
    assert!(
        state.tool_backend.peek_proposal("sess_b", None).is_none(),
        "session B turn_id=None peek must stay strictly scoped to sess_b"
    );

    // Session B builds a meaningful follow-up WikiEvolveJob with topic title & hint_query.
    let req_b = PiConfirmEvolutionRequest {
        session_id: "sess_b".to_owned(),
        turn_id: Some("turn_b".to_owned()),
        summary_note: "这是 Addy Osmani 的 12 条实战方法核心总结：先赋予 AI 自我验证闭环，再按任务颗粒度放权。".to_owned(),
        source_refs: vec!["item_123".to_owned()],
    };
    let job_b = build_pi_confirm_evolution_job(
        &req_b,
        None,
        Some("追问：Addy Osmani Claude Code 指南"),
        Some("Addy Osmani Claude Code 12 条指南"),
    );
    assert_eq!(job_b.trigger_kind, ideadig_core::WikiTriggerKind::PiChatConfirmed);
    assert_eq!(job_b.source.title, "追问沉淀：Addy Osmani Claude Code 12 条指南");
    assert!(
        job_b
            .hint_query
            .as_deref()
            .is_some_and(|q| q.contains("Addy Osmani Claude Code 12 条指南") && !q.contains("sess_b")),
        "hint_query must search the article/topic, not opaque session id: {:?}",
        job_b.hint_query
    );
    assert!(job_b.source.content.contains("12 条实战方法核心总结"));

    // Failed confirm_pi_evolution must retain Session A's structured proposal for retry.
    let req_a = PiConfirmEvolutionRequest {
        session_id: "sess_a".to_owned(),
        turn_id: Some("turn_a".to_owned()),
        summary_note: "确认沉淀".to_owned(),
        source_refs: vec![],
    };
    let err = confirm_pi_evolution_with_timeout(&state, req_a.clone(), Duration::from_secs(5))
        .await
        .expect_err("transient 500 should fail confirm");
    assert!(!err.is_empty());
    assert!(
        state
            .tool_backend
            .peek_proposal("sess_a", Some("turn_a"))
            .is_some(),
        "failed confirmation must keep structured proposal for retry"
    );

    // Retry succeeds -> removes Session A's proposal only, leaves Session C intact, emits WikiEvolved.
    should_fail.store(false, Ordering::SeqCst);
    let ok = confirm_pi_evolution_with_timeout(&state, req_a, Duration::from_secs(10))
        .await
        .expect("retry confirm succeeds");
    assert_eq!(ok.touched_pages, vec!["claims/session-a-topic"]);
    assert!(
        state
            .tool_backend
            .peek_proposal("sess_a", Some("turn_a"))
            .is_none(),
        "successful confirmation must remove exact (session_id, turn_id) proposal"
    );
    assert!(
        state
            .tool_backend
            .peek_proposal("sess_c", Some("turn_c"))
            .is_some(),
        "unrelated session C proposal must remain untouched"
    );
    assert!(mem_events.drain().iter().any(|ev| matches!(
        ev,
        HostEventMessage::WikiEvolved { trigger_kind, touched_pages, .. }
            if trigger_kind == "pi_chat_confirmed"
                && touched_pages == &vec!["claims/session-a-topic".to_owned()]
    )));

    state.shutdown_background_tasks();
    srv.abort();
}

#[tokio::test]
async fn runtime_env_refresh_clients_reuses_wiki_updater_and_keeps_hot_paths_zero_disk() {
    use std::sync::Arc;
    use std::time::Duration;
    use ideadig_core::{WikiEvolveJob, WikiSourcePayload, WikiTriggerKind, load_settings, save_settings};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    async fn spawn_patch_server(
        slug: &'static str,
        gate: Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>,
    ) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("addr");
        let handle = tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let gate = gate.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 8192];
                    let _ = socket.read(&mut buf).await;
                    if let Some((entered, release)) = gate {
                        entered.notify_one();
                        release.notified().await;
                    }
                    let plan = serde_json::json!({
                        "commit_summary": format!("wiki: {slug}"),
                        "methodologies_used": [],
                        "operations": [{
                            "action": "upsert",
                            "slug": slug,
                            "frontmatter": {
                                "id": slug,
                                "type": "claim",
                                "title": slug,
                                "directions": [],
                                "confidence": 0.7,
                                "updated_at": "2026-12-30T00:00:00Z",
                                "methodologies_applied": [],
                                "sources": [],
                                "links": []
                            },
                            "body_md": "## 客观事实 [FACT]\n- fact\n\n## 外部观点 [EXT_VIEW]\n- view\n\n## 个人立场 [MY_STANCE]\n- stance\n\n## AI 方法论推论 [AI_INFERENCE]\n- inf\n\n## 观点演化记录\n- 2026-12-30: init\n"
                        }],
                        "profile_suggestions": []
                    });
                    let body = serde_json::json!({
                        "choices": [{ "message": { "role": "assistant", "content": plan.to_string() } }]
                    })
                    .to_string();
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = socket.write_all(resp.as_bytes()).await;
                });
            }
        });
        (addr, handle)
    }

    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let (addr1, srv1) = spawn_patch_server(
        "claims/env-server-one",
        Some((Arc::clone(&entered), Arc::clone(&release))),
    )
    .await;
    let (addr2, srv2) = spawn_patch_server("claims/env-server-two", None).await;

    let dir = tempdir().expect("tempdir");
    let paths = AppPaths::new(dir.path());
    paths.ensure_dirs().expect("ensure_dirs");
    ideadig_core::ensure_default_configs(&paths).expect("defaults");
    let mut cfg = load_settings(&paths).expect("load_settings");
    cfg.llm_base_url = format!("http://{addr1}/v1");
    cfg.llm_model = "m1".to_owned();
    cfg.local_llm_base_url.clear();
    cfg.local_llm_model.clear();
    cfg.free_llm_fallback_enabled = false;
    save_settings(&paths, &cfg).expect("save_settings");

    let state = Arc::new(
        AppState::bootstrap(paths.clone(), SecretStore::in_memory(), tokio::runtime::Handle::current())
            .expect("bootstrap"),
    );
    let env1 = state.env_snapshot();
    assert!(state.task_coordinator().main_llm_usable());

    let make_job = |id: &str| WikiEvolveJob {
        trigger_kind: WikiTriggerKind::PiChatConfirmed,
        source: WikiSourcePayload {
            source_id: id.to_owned(),
            kind: "pi_chat".to_owned(),
            title: id.to_owned(),
            locator: format!("session://{id}"),
            author: None,
            content: "content".to_owned(),
            user_note: None,
        },
        hint_query: None,
        doc_sha256: None,
    };

    let updater1 = env1.wiki_updater.clone();
    let inflight = tokio::spawn(async move { updater1.enqueue(make_job("env-j1")).await });
    entered.notified().await;

    cfg.llm_base_url = format!("http://{addr2}/v1");
    cfg.llm_model = "m2".to_owned();
    save_settings(&paths, &cfg).expect("save_settings 2");
    state.refresh_clients().await.expect("refresh_clients");
    let env2 = state.env_snapshot();
    assert_eq!(env2.generation, env1.generation + 1);
    assert!(Arc::ptr_eq(&env1.db, &env2.db));
    assert!(Arc::ptr_eq(&env1.wiki_store, &env2.wiki_store));
    assert!(Arc::ptr_eq(&env1.social, &env2.social));
    assert!(Arc::ptr_eq(&env1.interest_model, &env2.interest_model));
    assert!(Arc::ptr_eq(&env1.profile_catalog, &env2.profile_catalog));

    release.notify_one();
    let r1 = tokio::time::timeout(Duration::from_secs(5), inflight)
        .await
        .expect("inflight timeout")
        .expect("join")
        .expect("refresh_clients must not abort in-flight wiki job");
    assert_eq!(r1.touched_slugs, vec!["claims/env-server-one"]);

    let r2 = tokio::time::timeout(Duration::from_secs(5), env2.wiki_updater.enqueue(make_job("env-j2")))
        .await
        .expect("j2 timeout")
        .expect("j2 must use hot-swapped llm");
    assert_eq!(r2.touched_slugs, vec!["claims/env-server-two"]);

    // Hot paths must perform zero disk reads even after settings.toml is deleted.
    fs::remove_file(paths.settings_path()).expect("remove settings.toml");
    assert!(state.content_translator().is_ok());
    assert!(state.task_coordinator().main_llm_usable());

    state.shutdown_background_tasks();
    srv1.abort();
    srv2.abort();
}

#[tokio::test]
async fn runtime_env_reinit_wiki_and_reload_storage_rejects_active_translation_queue() {
    use std::sync::Arc;
    use std::time::Duration;
    use ideadig_core::{load_settings, save_settings};

    let gate_entered = Arc::new(tokio::sync::Notify::new());
    let gate_release = Arc::new(tokio::sync::Notify::new());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let entered_srv = Arc::clone(&gate_entered);
    let release_srv = Arc::clone(&gate_release);
    let srv = tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let entered_srv = Arc::clone(&entered_srv);
            let release_srv = Arc::clone(&release_srv);
            tokio::spawn(async move {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let mut buf = vec![0u8; 4096];
                let _ = socket.read(&mut buf).await;
                entered_srv.notify_one();
                release_srv.notified().await;
                let body = r#"{"code":200,"data":"你好"}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = socket.write_all(resp.as_bytes()).await;
            });
        }
    });

    let dir = tempdir().expect("tempdir");
    let paths = AppPaths::new(dir.path());
    paths.ensure_dirs().expect("ensure_dirs");
    ideadig_core::ensure_default_configs(&paths).expect("defaults");
    let mut cfg = load_settings(&paths).expect("load_settings");
    cfg.deeplx_urls = vec![format!("http://{addr}/translate")];
    cfg.free_llm_fallback_enabled = false;
    save_settings(&paths, &cfg).expect("save_settings");

    let state = Arc::new(
        AppState::bootstrap(paths.clone(), SecretStore::in_memory(), tokio::runtime::Handle::current())
            .expect("bootstrap"),
    );

    // 1. ReinitWiki bumps generation, swaps WikiStore, and reuses DB/social/models.
    let env1 = state.env_snapshot();
    state
        .clear_generated_profile_and_wiki()
        .await
        .expect("clear_generated_profile_and_wiki");
    let env2 = state.env_snapshot();
    assert!(env2.generation > env1.generation);
    assert!(!Arc::ptr_eq(&env1.wiki_store, &env2.wiki_store));
    assert!(Arc::ptr_eq(&env1.db, &env2.db));
    assert!(Arc::ptr_eq(&env1.social, &env2.social));
    assert!(Arc::ptr_eq(&env1.interest_model, &env2.interest_model));
    assert!(Arc::ptr_eq(&env1.profile_catalog, &env2.profile_catalog));

    // 2. Direct reload_storage_paths rejects while the translation queue is running.
    state
        .db()
        .upsert_feed_item(&NewFeedItem {
            external_id: "tq-block-1".to_owned(),
            canonical_url: "https://example.com/tq-block-1".to_owned(),
            title: "English article requiring translation".to_owned(),
            platform: "rss".to_owned(),
            raw_text: "This is an English article body long enough to require translation into Chinese for the reader.".to_owned(),
            full_text_fetched: true,
            is_recommended: Some(true),
            rank_score: 0.9,
            ..Default::default()
        })
        .expect("insert item");

    let submit = state
        .task_coordinator()
        .submit_translation(ideadig_desktop_lib::task_coordinator::TranslationTrigger::Manual)
        .await
        .expect("submit_translation");
    assert!(submit.started);
    tokio::time::timeout(Duration::from_secs(5), gate_entered.notified())
        .await
        .expect("translation worker hits deeplx");
    assert!(state.task_coordinator().is_translation_running());

    let new_dir = tempdir().expect("new_dir");
    let err = state
        .reload_storage_paths(AppPaths::new(new_dir.path()))
        .await
        .expect_err("reload_storage_paths must reject while translation queue is running");
    assert!(err.to_string().contains("翻译队列"), "unexpected error: {err}");

    state.task_coordinator().pause_translation();
    gate_release.notify_waiters();
    state.shutdown_background_tasks();
    srv.abort();
}

#[tokio::test]
async fn apply_settings_propagates_key_rotation_asr_and_recommendation_to_runtime_env() {
    use std::sync::Arc;
    use ideadig_desktop_lib::commands::{apply_settings, build_settings_dto};

    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::new(tmp.path());
    paths.ensure_dirs().expect("ensure_dirs");
    let secrets = SecretStore::encrypted_file(paths.secrets_path());
    let state = Arc::new(
        AppState::bootstrap(paths, secrets, tokio::runtime::Handle::current())
            .expect("bootstrap"),
    );

    let env_before = state.env_snapshot();
    let mut dto = build_settings_dto(&state).expect("initial dto");
    dto.llm_api_key_input = Some("rotated-or-key".to_owned());
    dto.asr_api_key_input = Some("rotated-asr-key".to_owned());
    dto.asr_model = "custom/asr-model:floor".to_owned();
    dto.recommendation.rerank_budget_m = 42;
    let saved = apply_settings(&state, dto).await.expect("apply_settings");
    assert!(saved.llm_api_key_configured);
    assert!(saved.asr_api_key_configured);
    assert_eq!(saved.recommendation.rerank_budget_m, 42);

    let env_after = state.env_snapshot();
    assert!(env_after.generation > env_before.generation);
    assert_eq!(
        env_after.secrets.get_openrouter_token().as_deref(),
        Some("rotated-or-key")
    );
    assert_eq!(
        env_after.secrets.get_asr_api_key().as_deref(),
        Some("rotated-asr-key")
    );
    assert_eq!(env_after.settings.asr_model, "custom/asr-model:floor");
    assert_eq!(env_after.settings.recommendation.rerank_budget_m, 42);
    assert_eq!(env_after.routing.cloud_endpoint().api_key, "rotated-or-key");
    state.shutdown_background_tasks();
}

#[tokio::test]
async fn domain_events_route_through_host_event_and_headless_approval_fails_closed() {
    use std::sync::Arc;
    use ideadig_desktop_lib::commands::{
        UiAppearanceUpdateRequest, apply_ui_appearance, clear_rss_feed, mark_item_read_quiet,
    };
    use ideadig_desktop_lib::host_event::{HostEvent, HostEventMessage, MemoryHostEventAdapter};
    use ideadig_desktop_lib::state::build_approval_callback;

    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::new(tmp.path());
    paths.ensure_dirs().expect("ensure_dirs");
    let events = Arc::new(MemoryHostEventAdapter::new());
    let state = Arc::new(
        AppState::bootstrap_with_host_event(
            paths,
            SecretStore::in_memory(),
            tokio::runtime::Handle::current(),
            Arc::clone(&events) as Arc<dyn HostEvent>,
        )
        .expect("bootstrap_with_host_event"),
    );

    // Headless approval must return false immediately (<100ms), never waiting 300s.
    let cb = build_approval_callback(
        Arc::clone(&state.pending_approvals),
        state.host_event(),
    );
    assert!(!state.host_event().can_prompt_approval());
    let start = std::time::Instant::now();
    let approved = cb(ideadig_agent::ApprovalPrompt {
        tool_name: "shell_exec".to_owned(),
        args_preview: "echo hi".to_owned(),
    })
    .await;
    assert!(!approved);
    assert!(start.elapsed() < std::time::Duration::from_millis(100));

    // UiPrefsUpdated routes through HostEvent even with no attached Tauri window.
    events.clear();
    let prefs = apply_ui_appearance(
        &state,
        UiAppearanceUpdateRequest {
            tray_enabled: Some(false),
            ..Default::default()
        },
    )
    .expect("apply_ui_appearance");
    assert!(
        events
            .events()
            .contains(&HostEventMessage::UiPrefsUpdated(prefs))
    );

    // WidgetItemRead routes through HostEvent.
    state
        .db()
        .upsert_feed_item(&NewFeedItem {
            id: Some("w_item_1".to_owned()),
            external_id: "w_item_1".to_owned(),
            canonical_url: "https://example.com/w-item-1".to_owned(),
            title: "Widget item".to_owned(),
            platform: "rss".to_owned(),
            raw_text: "body".to_owned(),
            full_text_fetched: true,
            is_recommended: Some(true),
            rank_score: 0.5,
            ..Default::default()
        })
        .expect("seed item");
    events.clear();
    assert!(mark_item_read_quiet(&state, "w_item_1".to_owned()).expect("mark read"));
    assert!(events.events().contains(&HostEventMessage::WidgetItemRead {
        item_id: "w_item_1".to_owned(),
    }));

    // RssFeedCleared routes through HostEvent via TaskCoordinator::clear_rss_track.
    events.clear();
    clear_rss_feed(&state).await.expect("clear_rss_feed");
    assert!(events.events().contains(&HostEventMessage::RssFeedCleared));
    state.shutdown_background_tasks();
}

#[test]
fn rss_source_target_dto_serializes_snake_case() {
    use ideadig_desktop_lib::commands::{RssSourceFilterDto, RssSourceTargetDto};

    let ids_json = serde_json::to_value(RssSourceTargetDto::Ids(vec!["rss_1".to_owned()]))
        .expect("serialize ids");
    assert_eq!(ids_json, serde_json::json!({ "ids": ["rss_1"] }));

    let filter_json = serde_json::to_value(RssSourceTargetDto::Filter {
        filter: RssSourceFilterDto {
            query: Some("ai".to_owned()),
            tags: vec!["主题/人工智能".to_owned()],
            status: None,
        },
        expected_count: 3,
    })
    .expect("serialize filter");
    assert_eq!(
        filter_json,
        serde_json::json!({
            "filter": {
                "filter": {
                    "query": "ai",
                    "tags": ["主题/人工智能"],
                    "status": null
                },
                "expected_count": 3
            }
        })
    );
}

#[tokio::test]
async fn rss_commands_and_block_rules_emit_invalidations_and_keep_settings_decoupled() {
    use std::sync::Arc;
    use ideadig_core::{STARTER_BUNDLE_TAG, USER_UPLOADED_TAG};
    use ideadig_desktop_lib::commands::{
        AddBlockRuleRequest, BlockRuleKindDto, ImportOpmlRequest, ListRssSourcesRequest,
        RssDeleteOutcomeDto, RssOverrideDto, RssSourceFilterDto, RssSourceStatusDto,
        RssSourceTargetDto, RssTagEffectDto, SetRssSourceOverrideRequest, SetRssTagRuleRequest,
        apply_add_block_rule, apply_remove_block_rule, apply_rss_source_override,
        apply_rss_source_route, apply_rss_tag_rule, apply_settings, build_app_status,
        build_settings_dto, import_opml_from_request, load_rss_overview, query_rss_sources,
        remove_rss_source,
    };
    use ideadig_desktop_lib::host_event::{HostEventMessage, MemoryHostEventAdapter};

    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::new(tmp.path());
    paths.ensure_dirs().expect("ensure_dirs");
    let events = Arc::new(MemoryHostEventAdapter::new());
    let state = Arc::new(
        AppState::bootstrap_with_host_event(
            paths,
            SecretStore::in_memory(),
            tokio::runtime::Handle::current(),
            Arc::clone(&events) as Arc<dyn ideadig_desktop_lib::host_event::HostEvent>,
        )
        .expect("bootstrap"),
    );

    // Seed 2 built-in sources (1 starter enabled, 1 silent).
    let builtin_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<opml version="2.0"><body>
  <outline text="Starter Builtin" type="rss" xmlUrl="https://example.com/starter.xml" category="{STARTER_BUNDLE_TAG}"/>
  <outline text="Silent Builtin" type="rss" xmlUrl="https://example.com/silent.xml" category="主题/人工智能"/>
</body></opml>"#
    );
    state
        .db()
        .sync_builtin_opml(&builtin_xml)
        .expect("sync builtin opml");

    // 1. import_opml adds 1 pure upload and merges 1 with the silent built-in source.
    events.clear();
    let user_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<opml version="2.0"><body>
  <outline text="My Pure Feed" type="rss" xmlUrl="https://example.com/pure.xml" category="Tech"/>
  <outline text="My Fused Title" type="rss" xmlUrl="https://example.com/silent.xml/" category="Work"/>
</body></opml>"#;
    let imported = import_opml_from_request(
        &state,
        ImportOpmlRequest {
            opml_xml: Some(user_xml.to_owned()),
            file_path: None,
        },
    )
    .await
    .expect("import_opml");
    assert_eq!(imported.added, 1);
    assert_eq!(imported.merged, 1);
    assert_eq!(imported.already_uploaded, 0);
    assert_eq!(imported.total_sources, 3);
    assert_eq!(events.events(), vec![HostEventMessage::RssSourcesChanged]);

    let overview = load_rss_overview(&state).await.expect("overview");
    assert_eq!(overview.total, 3);
    assert_eq!(overview.enabled, 3);
    assert_eq!(overview.user_uploaded, 2);
    assert!(overview.tags.iter().any(|t| t.tag == USER_UPLOADED_TAG));

    let status = build_app_status(&state).await.expect("status");
    assert_eq!(status.rss_enabled_count, 3);

    // 2. save_settings / apply_settings leaves `sources` rows untouched row-for-row.
    let before_sources = state.db().list_sources(Some("rss")).expect("sources before");
    let mut settings_dto = build_settings_dto(&state).expect("settings dto");
    settings_dto.rss_interval_mins = settings_dto.rss_interval_mins.saturating_add(15);
    apply_settings(&state, settings_dto)
        .await
        .expect("apply_settings");
    let after_sources = state.db().list_sources(Some("rss")).expect("sources after");
    assert_eq!(before_sources, after_sources);

    let all_page = query_rss_sources(
        &state,
        ListRssSourcesRequest {
            filter: RssSourceFilterDto {
                query: None,
                tags: Vec::new(),
                status: None,
            },
            offset: 0,
            limit: 50,
        },
    )
    .await
    .expect("list all sources");
    let pure_id = all_page
        .items
        .iter()
        .find(|s| s.xml_url == "https://example.com/pure.xml")
        .expect("pure source")
        .id
        .clone();
    let fused_id = all_page
        .items
        .iter()
        .find(|s| s.is_builtin && s.is_user_uploaded)
        .expect("fused source")
        .id
        .clone();
    let starter_id = all_page
        .items
        .iter()
        .find(|s| s.is_builtin && !s.is_user_uploaded)
        .expect("starter source")
        .id
        .clone();

    // 3. set_rss_tag_rule emits RssSourcesChanged.
    events.clear();
    apply_rss_tag_rule(
        &state,
        SetRssTagRuleRequest {
            tag: "自定义/Tech".to_owned(),
            effect: RssTagEffectDto::Blocked,
        },
    )
    .await
    .expect("block tag");
    assert_eq!(events.events(), vec![HostEventMessage::RssSourcesChanged]);
    assert_eq!(build_app_status(&state).await.expect("status").rss_enabled_count, 2);

    // 4. set_rss_source_override: Filter expected_count mismatch aborts with no event/write.
    events.clear();
    let err = apply_rss_source_override(
        &state,
        SetRssSourceOverrideRequest {
            target: RssSourceTargetDto::Filter {
                filter: RssSourceFilterDto {
                    query: None,
                    tags: Vec::new(),
                    status: Some(RssSourceStatusDto::Enabled),
                },
                expected_count: 99,
            },
            action: RssOverrideDto::Block,
        },
    )
    .await;
    assert!(err.is_err());
    assert!(events.events().is_empty());

    // Exact Filter count succeeds and emits RssSourcesChanged.
    events.clear();
    let bulk_res = apply_rss_source_override(
        &state,
        SetRssSourceOverrideRequest {
            target: RssSourceTargetDto::Filter {
                filter: RssSourceFilterDto {
                    query: None,
                    tags: Vec::new(),
                    status: Some(RssSourceStatusDto::Enabled),
                },
                expected_count: 2,
            },
            action: RssOverrideDto::Block,
        },
    )
    .await
    .expect("bulk block");
    assert_eq!(bulk_res.affected, 2);
    assert_eq!(events.events(), vec![HostEventMessage::RssSourcesChanged]);
    assert_eq!(build_app_status(&state).await.expect("status").rss_enabled_count, 0);

    // Ids override restores starter source.
    events.clear();
    let ids_res = apply_rss_source_override(
        &state,
        SetRssSourceOverrideRequest {
            target: RssSourceTargetDto::Ids(vec![starter_id.clone()]),
            action: RssOverrideDto::Allow,
        },
    )
    .await
    .expect("allow starter");
    assert_eq!(ids_res.affected, 1);
    assert_eq!(events.events(), vec![HostEventMessage::RssSourcesChanged]);

    // 5. set_rss_source_route emits RssSourcesChanged.
    events.clear();
    apply_rss_source_route(&state, starter_id.clone(), Some("tech-news".to_owned()))
        .await
        .expect("set route");
    assert_eq!(events.events(), vec![HostEventMessage::RssSourcesChanged]);

    // 6. add_block_rule emits; remove_block_rule emits only when returning true.
    events.clear();
    let rule = apply_add_block_rule(
        &state,
        AddBlockRuleRequest {
            kind: BlockRuleKindDto::Source,
            value: starter_id.clone(),
            label: Some("Starter Builtin".to_owned()),
        },
    )
    .await
    .expect("add_block_rule");
    assert_eq!(events.events(), vec![HostEventMessage::RssSourcesChanged]);

    events.clear();
    assert!(
        !apply_remove_block_rule(&state, "nonexistent-rule-id".to_owned())
            .await
            .expect("remove missing rule")
    );
    assert!(events.events().is_empty());

    events.clear();
    assert!(
        apply_remove_block_rule(&state, rule.id)
            .await
            .expect("remove existing rule")
    );
    assert_eq!(events.events(), vec![HostEventMessage::RssSourcesChanged]);

    // 7. delete_rss_source: pure builtin errors (no event), fused reverts, pure upload deletes.
    events.clear();
    assert!(remove_rss_source(&state, starter_id).await.is_err());
    assert!(events.events().is_empty());

    events.clear();
    let reverted = remove_rss_source(&state, fused_id)
        .await
        .expect("revert fused");
    assert_eq!(reverted.outcome, RssDeleteOutcomeDto::Reverted);
    assert_eq!(events.events(), vec![HostEventMessage::RssSourcesChanged]);

    events.clear();
    let deleted = remove_rss_source(&state, pure_id)
        .await
        .expect("delete pure upload");
    assert_eq!(deleted.outcome, RssDeleteOutcomeDto::Deleted);
    assert_eq!(events.events(), vec![HostEventMessage::RssSourcesChanged]);

    state.shutdown_background_tasks();
}

#[tokio::test]
async fn runtime_startup_syncs_builtin_opml_and_warns_gracefully_on_missing_or_corrupt() {
    use std::sync::Arc;
    use ideadig_core::STARTER_BUNDLE_TAG;
    use ideadig_desktop_lib::commands::{build_app_status, load_rss_overview};

    let valid_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<opml version="2.0"><body>
  <outline text="Starter" type="rss" xmlUrl="https://example.com/s1.xml" category="{STARTER_BUNDLE_TAG}"/>
  <outline text="Other" type="rss" xmlUrl="https://example.com/s2.xml" category="主题/编程技术"/>
</body></opml>"#
    );

    // A. Valid bundled OPML syncs on boot.
    let tmp_ok = tempdir().expect("tempdir ok");
    let paths_ok = AppPaths::new(tmp_ok.path());
    paths_ok.ensure_dirs().expect("ensure_dirs");
    let res_ok = tempdir().expect("resource dir ok");
    let opml_dir = res_ok.path().join("opml");
    fs::create_dir_all(&opml_dir).expect("mkdir opml");
    fs::write(opml_dir.join("bestblogs.opml"), &valid_xml).expect("write opml");
    let state_ok = Arc::new(
        AppState::bootstrap_with_resources(
            paths_ok,
            SecretStore::in_memory(),
            tokio::runtime::Handle::current(),
            Some(res_ok.path().to_path_buf()),
        )
        .expect("bootstrap with valid opml"),
    );
    let ov_ok = load_rss_overview(&state_ok).await.expect("overview ok");
    assert_eq!(ov_ok.total, 2);
    assert_eq!(ov_ok.enabled, 1);
    assert_eq!(ov_ok.silent, 1);
    assert_eq!(
        build_app_status(&state_ok)
            .await
            .expect("status ok")
            .rss_enabled_count,
        1
    );
    state_ok.shutdown_background_tasks();

    // B. Missing file warns and continues startup with 0 sources.
    let tmp_missing = tempdir().expect("tempdir missing");
    let paths_missing = AppPaths::new(tmp_missing.path());
    paths_missing.ensure_dirs().expect("ensure_dirs");
    let res_missing = tempdir().expect("resource dir missing");
    let state_missing = Arc::new(
        AppState::bootstrap_with_resources(
            paths_missing,
            SecretStore::in_memory(),
            tokio::runtime::Handle::current(),
            Some(res_missing.path().to_path_buf()),
        )
        .expect("bootstrap with missing opml"),
    );
    assert_eq!(
        load_rss_overview(&state_missing)
            .await
            .expect("overview missing")
            .total,
        0
    );
    state_missing.shutdown_background_tasks();

    // C. Corrupt/truncated file warns without persisting hash; next valid boot retries and syncs.
    let tmp_corrupt = tempdir().expect("tempdir corrupt");
    let paths_corrupt = AppPaths::new(tmp_corrupt.path());
    paths_corrupt.ensure_dirs().expect("ensure_dirs");
    let res_corrupt = tempdir().expect("resource dir corrupt");
    let opml_corrupt_dir = res_corrupt.path().join("opml");
    fs::create_dir_all(&opml_corrupt_dir).expect("mkdir opml");
    fs::write(
        opml_corrupt_dir.join("bestblogs.opml"),
        r#"<opml version="2.0"><body><outline text="Cut" xmlUrl="https://example.com/c.xml"/>"#,
    )
    .expect("write corrupt opml");
    let state_corrupt = Arc::new(
        AppState::bootstrap_with_resources(
            paths_corrupt.clone(),
            SecretStore::in_memory(),
            tokio::runtime::Handle::current(),
            Some(res_corrupt.path().to_path_buf()),
        )
        .expect("bootstrap with corrupt opml"),
    );
    assert_eq!(
        load_rss_overview(&state_corrupt)
            .await
            .expect("overview corrupt")
            .total,
        0
    );
    state_corrupt.shutdown_background_tasks();

    fs::write(opml_corrupt_dir.join("bestblogs.opml"), &valid_xml).expect("repair opml");
    let state_retry = Arc::new(
        AppState::bootstrap_with_resources(
            paths_corrupt,
            SecretStore::in_memory(),
            tokio::runtime::Handle::current(),
            Some(res_corrupt.path().to_path_buf()),
        )
        .expect("bootstrap retry with valid opml"),
    );
    assert_eq!(
        load_rss_overview(&state_retry)
            .await
            .expect("overview retry")
            .total,
        2
    );
    state_retry.shutdown_background_tasks();
}

async fn spawn_counting_wiki_patch_server(
    slug: &'static str,
    page_type: &'static str,
    title: &'static str,
    commit_summary: &'static str,
) -> (
    std::net::SocketAddr,
    std::sync::Arc<std::sync::atomic::AtomicUsize>,
    tokio::task::JoinHandle<()>,
) {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let hits = Arc::new(AtomicUsize::new(0));
    let hits_srv = Arc::clone(&hits);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock llm");
    let addr = listener.local_addr().expect("local addr");
    let handle = tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let hits_srv = Arc::clone(&hits_srv);
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                let mut header_end = None;
                let mut content_len = 0usize;
                loop {
                    let n = match socket.read(&mut chunk).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    buf.extend_from_slice(&chunk[..n]);
                    if header_end.is_none() {
                        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            let end = pos + 4;
                            header_end = Some(end);
                            let headers = String::from_utf8_lossy(&buf[..pos]);
                            for line in headers.lines() {
                                if let Some((k, v)) = line.split_once(':') {
                                    if k.trim().eq_ignore_ascii_case("content-length") {
                                        content_len = v.trim().parse::<usize>().unwrap_or(0);
                                    }
                                }
                            }
                        }
                    }
                    if let Some(end) = header_end {
                        if buf.len() >= end + content_len {
                            break;
                        }
                    }
                }
                hits_srv.fetch_add(1, Ordering::SeqCst);
                let plan = serde_json::json!({
                    "commit_summary": commit_summary,
                    "methodologies_used": [],
                    "operations": [{
                        "action": "upsert",
                        "slug": slug,
                        "frontmatter": {
                            "id": slug,
                            "type": page_type,
                            "title": title,
                            "directions": [],
                            "confidence": 0.8,
                            "updated_at": "2026-12-30T00:00:00Z",
                            "methodologies_applied": [],
                            "sources": [],
                            "links": []
                        },
                        "body_md": "## 客观事实 [FACT]\n- fact\n\n## 外部观点 [EXT_VIEW]\n- view\n\n## 个人立场 [MY_STANCE]\n- stance\n\n## AI 方法论推论 [AI_INFERENCE]\n- inf\n\n## 观点演化记录\n- 2026-12-30: seeded\n"
                    }],
                    "profile_suggestions": []
                });
                let body = serde_json::json!({
                    "choices": [{ "message": { "role": "assistant", "content": plan.to_string() } }]
                })
                .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = socket.write_all(resp.as_bytes()).await;
            });
        }
    });
    (addr, hits, handle)
}

fn bootstrap_test_state_with_llm(
    llm_addr: std::net::SocketAddr,
) -> (
    tempfile::TempDir,
    std::sync::Arc<AppState>,
    std::sync::Arc<ideadig_desktop_lib::host_event::MemoryHostEventAdapter>,
) {
    use std::sync::Arc;
    use ideadig_core::{
        Direction, InterestNode, InterestsConfig, load_settings, save_interests, save_settings,
    };
    use ideadig_desktop_lib::host_event::{HostEvent, MemoryHostEventAdapter};

    let tmp = tempdir().expect("tempdir");
    let paths = AppPaths::new(tmp.path().to_path_buf());
    paths.ensure_dirs().expect("ensure_dirs");
    ideadig_core::ensure_default_configs(&paths).expect("defaults");
    let mut cfg = load_settings(&paths).expect("load_settings");
    cfg.llm_base_url = format!("http://{llm_addr}/v1");
    cfg.llm_model = "test-model".to_owned();
    cfg.local_llm_base_url.clear();
    cfg.local_llm_model.clear();
    cfg.free_llm_fallback_enabled = false;
    save_settings(&paths, &cfg).expect("save_settings");

    let mem_events = Arc::new(MemoryHostEventAdapter::new());
    let state = Arc::new(
        AppState::bootstrap_with_host_event(
            paths,
            SecretStore::in_memory(),
            tokio::runtime::Handle::current(),
            Arc::clone(&mem_events) as Arc<dyn HostEvent>,
        )
        .expect("bootstrap"),
    );
    save_interests(
        &state.paths(),
        &InterestsConfig {
            directions: vec![Direction {
                id: "dir_ai".to_owned(),
                name: "AI Systems".to_owned(),
                description: String::new(),
                weight: 1.0,
                nodes: vec![InterestNode {
                    id: "node_agents".to_owned(),
                    name: "Local Agents".to_owned(),
                    description: String::new(),
                    weight: 1.0,
                    source: "manual".to_owned(),
                }],
            }],
            custom_keywords: Vec::new(),
            pending_candidates: Vec::new(),
        },
    )
    .expect("save_interests");
    (tmp, state, mem_events)
}

#[tokio::test]
async fn duplicate_upload_skips_wiki_evolved_event_and_first_upload_uses_real_commit_oid() {
    use std::sync::atomic::Ordering;
    use ideadig_desktop_lib::commands::{UploadPersonalDocRequest, ingest_uploaded_personal_doc};
    use ideadig_desktop_lib::host_event::HostEventMessage;

    let (addr, llm_hits, srv) = spawn_counting_wiki_patch_server(
        "concepts/upload-dedup",
        "concept",
        "Upload Dedup",
        "wiki: upload dedup concept",
    )
    .await;
    let (_tmp, state, mem_events) = bootstrap_test_state_with_llm(addr);

    let body = "# Upload Dedup\n\nIdentical content for upload deduplication verification.";
    let res1 = ingest_uploaded_personal_doc(
        &state,
        UploadPersonalDocRequest {
            file_name: "note-a.md".to_owned(),
            content_text: Some(body.to_owned()),
            source_path: None,
        },
    )
    .await
    .expect("first upload succeeds");
    assert_eq!(llm_hits.load(Ordering::SeqCst), 1);

    let latest = state
        .wiki_store()
        .history("concepts/upload-dedup", 1)
        .expect("wiki history")
        .into_iter()
        .next()
        .expect("at least one commit");
    let first_events: Vec<_> = mem_events
        .drain()
        .into_iter()
        .filter(|ev| matches!(ev, HostEventMessage::WikiEvolved { .. }))
        .collect();
    assert_eq!(first_events.len(), 1, "first upload must emit exactly one WikiEvolved");
    match &first_events[0] {
        HostEventMessage::WikiEvolved {
            commit_oid,
            summary,
            touched_pages,
            trigger_kind,
        } => {
            assert_eq!(trigger_kind, "user_upload");
            assert_ne!(commit_oid, &res1.doc_id, "must emit real commit OID, not doc_id");
            assert_eq!(commit_oid, &latest.hash);
            assert_eq!(summary, &latest.message);
            assert_eq!(touched_pages, &vec!["concepts/upload-dedup".to_owned()]);
        }
        _ => unreachable!(),
    }

    let _res2 = ingest_uploaded_personal_doc(
        &state,
        UploadPersonalDocRequest {
            file_name: "note-b.md".to_owned(),
            content_text: Some(body.to_owned()),
            source_path: None,
        },
    )
    .await
    .expect("duplicate upload succeeds");
    assert_eq!(llm_hits.load(Ordering::SeqCst), 1, "duplicate upload must skip LLM");
    let second_events: Vec<_> = mem_events
        .drain()
        .into_iter()
        .filter(|ev| matches!(ev, HostEventMessage::WikiEvolved { .. }))
        .collect();
    assert!(second_events.is_empty(), "skipped upload must emit no WikiEvolved event");

    state.shutdown_background_tasks();
    srv.abort();
}

#[tokio::test]
async fn pi_confirm_evolution_skip_removes_proposal_without_emitting_wiki_evolved() {
    use std::sync::atomic::Ordering;
    use std::time::Duration;
    use ideadig_agent::TurnContext;
    use ideadig_desktop_lib::commands::{
        PiConfirmEvolutionRequest, confirm_pi_evolution_with_timeout,
    };
    use ideadig_desktop_lib::host_event::HostEventMessage;

    let (addr, llm_hits, srv) = spawn_counting_wiki_patch_server(
        "claims/pi-skip-topic",
        "claim",
        "Pi Skip Claim",
        "wiki: confirmed pi-skip-topic",
    )
    .await;
    let (_tmp, state, mem_events) = bootstrap_test_state_with_llm(addr);

    let proposal = WikiProposeEvolutionParams {
        target_slug: "claims/pi-skip-topic".to_owned(),
        page_type: Some("claim".to_owned()),
        title: Some("Pi Skip Claim".to_owned()),
        layer: "MY_STANCE".to_owned(),
        summary: "Skip summary".to_owned(),
        content_markdown: "- Skip bullet".to_owned(),
        sources: vec![],
        confidence: Some(0.8),
    };
    state
        .tool_backend
        .wiki_propose_evolution(
            TurnContext {
                session_id: "sess_skip".to_owned(),
                turn_id: "turn_1".to_owned(),
            },
            proposal.clone(),
        )
        .await
        .expect("propose 1");
    let first = confirm_pi_evolution_with_timeout(
        &state,
        PiConfirmEvolutionRequest {
            session_id: "sess_skip".to_owned(),
            turn_id: Some("turn_1".to_owned()),
            summary_note: "确认沉淀".to_owned(),
            source_refs: vec![],
        },
        Duration::from_secs(10),
    )
    .await
    .expect("first confirm succeeds");
    assert!(!first.skipped);
    assert_eq!(llm_hits.load(Ordering::SeqCst), 1);
    let first_events: Vec<_> = mem_events
        .drain()
        .into_iter()
        .filter(|ev| matches!(ev, HostEventMessage::WikiEvolved { .. }))
        .collect();
    assert_eq!(first_events.len(), 1);

    state
        .tool_backend
        .wiki_propose_evolution(
            TurnContext {
                session_id: "sess_skip".to_owned(),
                turn_id: "turn_2".to_owned(),
            },
            proposal,
        )
        .await
        .expect("propose 2");
    let second = confirm_pi_evolution_with_timeout(
        &state,
        PiConfirmEvolutionRequest {
            session_id: "sess_skip".to_owned(),
            turn_id: Some("turn_2".to_owned()),
            summary_note: "确认沉淀".to_owned(),
            source_refs: vec![],
        },
        Duration::from_secs(10),
    )
    .await
    .expect("skipped confirm succeeds");
    assert!(second.skipped, "duplicate confirm must report skipped = true");
    assert_eq!(second.commit_oid, first.commit_oid);
    assert_eq!(llm_hits.load(Ordering::SeqCst), 1, "skipped confirm must skip LLM");
    assert!(
        state
            .tool_backend
            .peek_proposal("sess_skip", Some("turn_2"))
            .is_none(),
        "skipped confirm must still remove proposal"
    );
    let second_events: Vec<_> = mem_events
        .drain()
        .into_iter()
        .filter(|ev| matches!(ev, HostEventMessage::WikiEvolved { .. }))
        .collect();
    assert!(second_events.is_empty(), "skipped confirm must emit no WikiEvolved event");

    state.shutdown_background_tasks();
    srv.abort();
}

#[tokio::test]
async fn wiki_consolidation_apply_emits_single_consolidate_event_with_real_oid() {
    use ideadig_core::{WikiEvolveJob, WikiSourcePayload, WikiTriggerKind};
    use ideadig_desktop_lib::commands::{
        WikiRepairKindDto, apply_wiki_consolidation, scan_wiki_consolidation,
    };
    use ideadig_desktop_lib::host_event::HostEventMessage;

    let (addr, _llm_hits, srv) = spawn_counting_wiki_patch_server(
        "concepts/double-related",
        "concept",
        "Double Related",
        "wiki: seed double-related",
    )
    .await;
    let (_tmp, state, mem_events) = bootstrap_test_state_with_llm(addr);

    state
        .wiki_updater()
        .enqueue(WikiEvolveJob {
            trigger_kind: WikiTriggerKind::UserUpload,
            source: WikiSourcePayload {
                source_id: "seed_doc".to_owned(),
                kind: "personal_doc".to_owned(),
                title: "Double Related".to_owned(),
                locator: "corpus://seed_doc".to_owned(),
                author: None,
                content: "Initial content for consolidation test.".to_owned(),
                user_note: None,
            },
            hint_query: Some("Double Related".to_owned()),
            doc_sha256: None,
        })
        .await
        .expect("seed wiki page");

    let page_path = state
        .wiki_store()
        .wiki_root()
        .join("concepts/double-related.md");
    let mut raw = fs::read_to_string(&page_path).expect("read seeded page");
    raw.push_str("\n### 关联页面\n- [[concepts/a]]\n\n### 关联页面\n- [[concepts/b]]\n");
    fs::write(&page_path, raw).expect("inject duplicate related blocks");

    let plan = scan_wiki_consolidation(&state)
        .await
        .expect("scan consolidation");
    assert!(
        plan.structural_repairs.iter().any(|r| {
            r.kind == WikiRepairKindDto::RelatedBlock && r.slug == "concepts/double-related"
        }),
        "expected related_block repair in {:?}",
        plan.structural_repairs
    );
    mem_events.drain();

    apply_wiki_consolidation(&state, plan)
        .await
        .expect("apply consolidation");

    let latest = state
        .wiki_store()
        .history("concepts/double-related", 1)
        .expect("history after consolidate")
        .into_iter()
        .next()
        .expect("consolidate commit");
    let events: Vec<_> = mem_events
        .drain()
        .into_iter()
        .filter(|ev| matches!(ev, HostEventMessage::WikiEvolved { .. }))
        .collect();
    assert_eq!(events.len(), 1, "consolidation must emit exactly one WikiEvolved");
    match &events[0] {
        HostEventMessage::WikiEvolved {
            commit_oid,
            summary,
            touched_pages,
            trigger_kind,
        } => {
            assert_eq!(trigger_kind, "consolidate");
            assert_eq!(commit_oid, &latest.hash);
            assert!(
                summary.starts_with("wiki(consolidate):"),
                "unexpected summary: {summary}"
            );
            assert_eq!(summary, &latest.message);
            assert!(touched_pages.contains(&"concepts/double-related".to_owned()));
        }
        _ => unreachable!(),
    }

    let rescan = scan_wiki_consolidation(&state)
        .await
        .expect("rescan after apply");
    assert!(
        rescan.structural_repairs.is_empty(),
        "expected no remaining structural repairs after apply, got {:?}",
        rescan.structural_repairs
    );

    state.shutdown_background_tasks();
    srv.abort();
}
