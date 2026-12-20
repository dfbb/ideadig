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
        "pick_directory",
        "sync_social_bookmarks",
        "get_storage_directories",
        "update_storage_directory",
        "restart_app",
    ] {
        assert!(
            content.contains(&format!("\"{cmd}\"")),
            "generated TypeScript bindings missing command '{cmd}'"
        );
    }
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

                let reply_content = if body_str.contains("Reduce 阶段") {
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
    assert!(!state.has_interests_ready());
    let gate_err = state
        .run_daily_sync_with_events(SyncTrigger::Manual)
        .await
        .expect_err("daily sync must fail before interests are generated");
    assert!(
        gate_err.contains("尚未生成关注点"),
        "unexpected gate error: {gate_err}"
    );

    // 2. Start Run 1; while Run 1 is in flight, enqueue a follow-up trigger.
    let st1 = Arc::clone(&state);
    let handle1 = tokio::spawn(async move {
        st1.enqueue_interest_generation_and_wait(InterestGenTrigger {
            reason: "首次导入本地写作".to_owned(),
            corpus_dirs: vec![personal_dir.clone()],
            include_bookmarks: false,
            bookmark_platforms: Vec::new(),
            max_bookmarks_per_platform: 500,
            resume_incomplete: false,
        })
        .await
    });

    // Wait until singleton worker is actively running.
    for _ in 0..50 {
        if state.interest_gen_runtime().running {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        state.interest_gen_runtime().running,
        "interest generation should be running"
    );

    // Trigger 2 arrives mid-flight -> MUST queue rather than spawn in parallel.
    let queued = state.enqueue_interest_generation_background(InterestGenTrigger {
        reason: "运行期间新增写作文档".to_owned(),
        corpus_dirs: Vec::new(),
        include_bookmarks: false,
        bookmark_platforms: Vec::new(),
        max_bookmarks_per_platform: 500,
        resume_incomplete: false,
    });
    assert!(queued, "second trigger during active run must be queued");
    assert!(state.interest_gen_runtime().queued_count >= 1);

    let res1 = handle1
        .await
        .expect("join handle1")
        .expect("run 1 should succeed");
    assert_eq!(res1.directions_count, 1);

    // Wait for queued follow-up pass to drain completely.
    for _ in 0..100 {
        if !state.interest_gen_runtime().running {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        !state.interest_gen_runtime().running,
        "follow-up pass should finish cleanly"
    );
    assert_eq!(state.interest_gen_runtime().queued_count, 0);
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
        state.has_interests_ready(),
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
    use ideadig_core::{JevMode, load_settings, save_settings};
    use ideadig_desktop_lib::commands::{
        JevProviderMode, TestApiConnectivityRequest, run_api_connectivity_test,
    };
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
        .set_jev_api_key("saved-jev-secret")
        .expect("set saved jev key");

    // Persist intentionally unreachable saved endpoints so testing must use draft overrides.
    let mut saved = load_settings(&paths).expect("load_settings");
    saved.llm_base_url = "http://127.0.0.1:1/v1".to_owned();
    saved.llm_model = "saved-llm-model".to_owned();
    saved.jev_mode = JevMode::OpenRouterDecisions {
        base_url: "http://127.0.0.1:1/v1".to_owned(),
        model: "saved-jev-model".to_owned(),
    };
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
            llm_base_url: Some(mock_base.clone()),
            llm_model: Some("draft-llm-model".to_owned()),
            llm_api_key_input: Some("draft-llm-key".to_owned()),
            jev_mode: Some(JevProviderMode::OpenrouterDecisions),
            jev_base_url: Some(mock_base.clone()),
            jev_model: Some("draft-jev-model".to_owned()),
            jev_api_key_input: Some("draft-jev-key".to_owned()),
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
    assert!(res1.jev_ok, "expected jev_ok, got: {}", res1.jev_message);

    // 2. Cross-origin draft URL override with blank API keys must NOT leak saved secrets.
    let res2 = run_api_connectivity_test(
        &state,
        Some(TestApiConnectivityRequest {
            llm_base_url: Some(mock_base.clone()),
            llm_model: Some("draft-llm-2".to_owned()),
            llm_api_key_input: Some("   ".to_owned()),
            jev_mode: Some(JevProviderMode::OpenrouterDecisions),
            jev_base_url: Some(mock_base),
            jev_model: Some("draft-jev-2".to_owned()),
            jev_api_key_input: None,
        }),
    )
    .await
    .expect("run_api_connectivity_test cross-origin blank key");
    assert!(res2.llm_ok, "expected llm_ok without leaked key: {}", res2.llm_message);
    assert!(res2.jev_ok, "expected jev_ok without leaked key: {}", res2.jev_message);

    let recorded = seen.lock().expect("lock seen").clone();
    assert_eq!(recorded.len(), 4, "expected 4 mock requests: {recorded:?}");
    assert_eq!(
        recorded[0],
        (
            "/v1/chat/completions".to_owned(),
            Some("Bearer draft-llm-key".to_owned()),
            Some("draft-llm-model".to_owned())
        )
    );
    assert_eq!(
        recorded[1],
        (
            "/v1/decisions".to_owned(),
            Some("Bearer draft-jev-key".to_owned()),
            Some("draft-jev-model".to_owned())
        )
    );
    assert_eq!(
        recorded[2],
        (
            "/v1/chat/completions".to_owned(),
            None,
            Some("draft-llm-2".to_owned())
        )
    );
    assert_eq!(
        recorded[3],
        (
            "/v1/decisions".to_owned(),
            None,
            Some("draft-jev-2".to_owned())
        )
    );

    // 3. Saved config and secrets must remain untouched.
    let after = load_settings(&paths).expect("reload settings");
    assert_eq!(after.llm_base_url, "http://127.0.0.1:1/v1");
    assert_eq!(after.llm_model, "saved-llm-model");
    assert_eq!(
        state.secrets().get_openrouter_token().as_deref(),
        Some("saved-llm-secret")
    );
    assert_eq!(
        state.secrets().get_jev_api_key().as_deref(),
        Some("saved-jev-secret")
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
    use ideadig_desktop_lib::commands::{
        JevProviderMode, TestApiConnectivityRequest, run_api_connectivity_test,
    };

    let tmp = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::new(tmp.path().join("ideadig"));
    let secrets = SecretStore::encrypted_file(paths.secrets_path());
    let state = AppState::bootstrap(paths.clone(), secrets, tokio::runtime::Handle::current())
        .expect("bootstrap");

    // Fresh config must default to BM25 / LocalCpu mode.
    let initial_settings = ideadig_core::config::load_settings(&paths).expect("load default settings");
    assert!(
        matches!(initial_settings.jev_mode, ideadig_core::jev::JevMode::LocalCpu { .. }),
        "expected default jev_mode to be LocalCpu, got: {:?}",
        initial_settings.jev_mode
    );

    let res = run_api_connectivity_test(
        &state,
        Some(TestApiConnectivityRequest {
            llm_base_url: Some("http://127.0.0.1:9".to_owned()),
            llm_model: Some("unused".to_owned()),
            llm_api_key_input: None,
            jev_mode: Some(JevProviderMode::LocalCpu),
            jev_base_url: None,
            jev_model: None,
            jev_api_key_input: None,
        }),
    )
    .await
    .expect("run local cpu connectivity test");

    assert!(res.jev_ok, "expected local CPU engine ok, got: {}", res.jev_message);
    assert!(!res.jev_degraded, "local CPU engine must not be degraded");
    assert!(
        res.jev_message.contains("blink-multilingual-64M-int8"),
        "expected bundled model name in message: {}",
        res.jev_message
    );
}

#[tokio::test]
async fn connectivity_test_scopes_saved_secrets_to_same_origin() {
    use std::sync::{Arc, Mutex};
    use ideadig_core::{JevMode, load_settings, save_settings};
    use ideadig_desktop_lib::commands::{
        JevProviderMode, TestApiConnectivityRequest, run_api_connectivity_test,
    };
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
        .set_jev_api_key("saved-jev-secret")
        .expect("set jev key");
    secrets
        .set_typesafe_api_key("saved-typesafe-secret")
        .expect("set typesafe key");

    let mut cfg = load_settings(&paths).expect("load_settings");
    cfg.llm_base_url = format!("http://127.0.0.1:{saved_port}/v1");
    cfg.jev_mode = JevMode::OpenRouterDecisions {
        base_url: format!("http://127.0.0.1:{saved_port}/v1"),
        model: "saved-jev-model".to_owned(),
    };
    save_settings(&paths, &cfg).expect("save_settings");

    let state = AppState::bootstrap(paths.clone(), secrets, tokio::runtime::Handle::current())
        .expect("bootstrap");

    // 1. Same-origin base_url override (different path, same scheme/host/port) with empty keys
    //    should still fall back to saved secrets.
    let same_origin_override = format!("http://127.0.0.1:{saved_port}/v2");
    let res_same = run_api_connectivity_test(
        &state,
        Some(TestApiConnectivityRequest {
            llm_base_url: Some(same_origin_override.clone()),
            llm_model: Some("draft-llm".to_owned()),
            llm_api_key_input: Some("  ".to_owned()),
            jev_mode: Some(JevProviderMode::OpenrouterDecisions),
            jev_base_url: Some(same_origin_override),
            jev_model: Some("draft-jev".to_owned()),
            jev_api_key_input: None,
        }),
    )
    .await
    .expect("same-origin connectivity test");
    assert!(res_same.llm_ok, "expected llm_ok: {}", res_same.llm_message);
    assert!(res_same.jev_ok, "expected jev_ok: {}", res_same.jev_message);

    // 2. Cross-origin base_url override with empty keys must NOT send saved secrets.
    let cross_origin_override = format!("http://127.0.0.1:{other_port}/v1");
    let res_cross = run_api_connectivity_test(
        &state,
        Some(TestApiConnectivityRequest {
            llm_base_url: Some(cross_origin_override.clone()),
            llm_model: Some("draft-llm".to_owned()),
            llm_api_key_input: Some(String::new()),
            jev_mode: Some(JevProviderMode::OpenrouterDecisions),
            jev_base_url: Some(cross_origin_override),
            jev_model: Some("draft-jev".to_owned()),
            jev_api_key_input: None,
        }),
    )
    .await
    .expect("cross-origin connectivity test");
    assert!(res_cross.llm_ok, "expected llm_ok: {}", res_cross.llm_message);
    assert!(res_cross.jev_ok, "expected jev_ok: {}", res_cross.jev_message);

    // 3. Switching JEV provider mode (OpenRouter -> TypeSafeDirect) with empty key must NOT send
    //    saved secrets even when hitting the same origin.
    let _ = run_api_connectivity_test(
        &state,
        Some(TestApiConnectivityRequest {
            llm_base_url: Some(format!("http://127.0.0.1:{saved_port}/v1")),
            llm_model: None,
            llm_api_key_input: None,
            jev_mode: Some(JevProviderMode::TypesafeDirect),
            jev_base_url: Some(format!("http://127.0.0.1:{saved_port}")),
            jev_model: None,
            jev_api_key_input: None,
        }),
    )
    .await
    .expect("provider switch connectivity test");

    let saved_reqs = saved_seen.lock().expect("lock saved_seen").clone();
    assert_eq!(
        saved_reqs,
        vec![
            (
                "/v2/chat/completions".to_owned(),
                Some("Bearer saved-llm-secret".to_owned()),
            ),
            (
                "/v2/decisions".to_owned(),
                Some("Bearer saved-jev-secret".to_owned()),
            ),
            (
                "/v1/chat/completions".to_owned(),
                Some("Bearer saved-llm-secret".to_owned()),
            ),
            ("/v1/systemone".to_owned(), None),
        ]
    );

    let other_reqs = other_seen.lock().expect("lock other_seen").clone();
    assert_eq!(
        other_reqs,
        vec![
            ("/v1/chat/completions".to_owned(), None),
            ("/v1/decisions".to_owned(), None),
        ]
    );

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
        StorageDirectoryKind, UpdateStorageDirectoryRequest, apply_storage_directory_update,
    };
    use ideadig_desktop_lib::state::StudioPptxMeta;

    let tmp = tempdir().expect("tempdir");
    let bootstrap_dir = tmp.path().join("bootstrap_data");
    let initial_paths = AppPaths::new(&bootstrap_dir);
    initial_paths.ensure_dirs().expect("ensure_dirs");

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
            extracted_text: "测试数据库目录切换后语料与信息流完整保留。".to_owned(),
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
            title: "Storage Move Test Item".to_owned(),
            author: Some("bob".to_owned()),
            platform: "zhihu".to_owned(),
            raw_text: "![img](media/e4d909c290d0fb1ca068ffaddf22cbd0.jpg)".to_owned(),
            full_text_fetched: true,
            rank_score: 0.88,
            ..Default::default()
        })
        .expect("upsert feed item");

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
        "---\ntitle: Storage Switch Wiki\ntype: concept\nstatus: active\nconfidence: 0.8\nupdated_at: \"2026-01-01T00:00:00Z\"\ndirections:\n  - engineering\nmethodologies_applied:\n  - 第一性原理\nsources: []\nlinks: []\n---\n\n## 客观事实（Fact）\n\nWiki page survives directory relocation.\n",
    )
    .expect("write wiki page");

    // 0a. Reject directory migration while manual bookmark sync guard is held.
    {
        let _bm_guard = state
            .try_acquire_bookmark_sync()
            .expect("acquire bookmark sync guard");
        let busy_err = apply_storage_directory_update(
            &state,
            Some(&bootstrap_dir),
            UpdateStorageDirectoryRequest {
                kind: StorageDirectoryKind::Media,
                new_path: Some(tmp.path().join("blocked_media").display().to_string()),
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

    // 0b. Reject migration into a target directory containing conflicting data without overwriting.
    let conflict_media = tmp.path().join("conflict_media");
    fs::create_dir_all(&conflict_media).expect("mkdir conflict_media");
    fs::write(conflict_media.join(media_name), b"precious-target-bytes")
        .expect("write conflicting target file");
    let conflict_err = apply_storage_directory_update(
        &state,
        Some(&bootstrap_dir),
        UpdateStorageDirectoryRequest {
            kind: StorageDirectoryKind::Media,
            new_path: Some(conflict_media.display().to_string()),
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
        fs::read(conflict_media.join(media_name)).expect("target file untouched"),
        b"precious-target-bytes"
    );
    assert_eq!(
        fs::read(state.paths().media_dir().join(media_name)).expect("source file untouched"),
        b"fake-jpeg-bytes"
    );

    let conflict_db = tmp.path().join("conflict_db");
    fs::create_dir_all(&conflict_db).expect("mkdir conflict_db");
    fs::write(conflict_db.join("ideadig.db-wal"), b"existing-wal")
        .expect("write existing target wal");
    let db_conflict_err = apply_storage_directory_update(
        &state,
        Some(&bootstrap_dir),
        UpdateStorageDirectoryRequest {
            kind: StorageDirectoryKind::Db,
            new_path: Some(conflict_db.display().to_string()),
            move_existing_contents: true,
            restart_if_needed: false,
        },
    )
    .await;
    assert!(
        db_conflict_err.is_err(),
        "DB migration must reject target dir containing existing DB/WAL files"
    );
    assert_eq!(
        fs::read(conflict_db.join("ideadig.db-wal")).expect("existing wal preserved"),
        b"existing-wal"
    );

    // 1. Move media_dir with move_existing_contents = true.
    let custom_media = tmp.path().join("custom_media");
    let media_res = apply_storage_directory_update(
        &state,
        Some(&bootstrap_dir),
        UpdateStorageDirectoryRequest {
            kind: StorageDirectoryKind::Media,
            new_path: Some(custom_media.display().to_string()),
            move_existing_contents: true,
            restart_if_needed: false,
        },
    )
    .await
    .expect("move media dir");
    assert!(media_res.moved_items_count >= 1);
    assert!(!media_res.requires_restart);
    assert!(!media_res.restarting);
    assert_eq!(state.paths().media_dir(), custom_media);
    assert_eq!(state.social().media_dir().as_deref(), Some(custom_media.as_path()));
    assert_eq!(
        fs::read(custom_media.join(media_name)).expect("read moved media"),
        b"fake-jpeg-bytes"
    );

    // Reject moving a directory into its own subdirectory.
    let nested_media = custom_media.join("nested_sub");
    let nested_err = apply_storage_directory_update(
        &state,
        Some(&bootstrap_dir),
        UpdateStorageDirectoryRequest {
            kind: StorageDirectoryKind::Media,
            new_path: Some(nested_media.display().to_string()),
            move_existing_contents: true,
            restart_if_needed: false,
        },
    )
    .await;
    assert!(
        nested_err.is_err(),
        "moving directory into its own subdirectory must fail"
    );

    // 1b. Move exports_dir with move_existing_contents = true and verify Studio path remapping.
    let custom_exports = tmp.path().join("custom_exports");
    let exports_res = apply_storage_directory_update(
        &state,
        Some(&bootstrap_dir),
        UpdateStorageDirectoryRequest {
            kind: StorageDirectoryKind::Exports,
            new_path: Some(custom_exports.display().to_string()),
            move_existing_contents: true,
            restart_if_needed: false,
        },
    )
    .await
    .expect("move exports dir");
    assert!(exports_res.moved_items_count >= 1);
    let expected_pptx = custom_exports
        .join("studio-ppt_move_1")
        .join("deck.pptx")
        .display()
        .to_string();
    assert!(
        custom_exports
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
        "studio_projects.last_export_path must be remapped to new exports dir"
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
        "in-memory studio_pptx_meta.pptx_path must be remapped to new exports dir"
    );

    // 2. Move db_dir with move_existing_contents = true and verify rows & AppStatus.
    let custom_db = tmp.path().join("custom_db");
    let db_move_res = apply_storage_directory_update(
        &state,
        Some(&bootstrap_dir),
        UpdateStorageDirectoryRequest {
            kind: StorageDirectoryKind::Db,
            new_path: Some(custom_db.display().to_string()),
            move_existing_contents: true,
            restart_if_needed: false,
        },
    )
    .await
    .expect("move db dir");
    assert!(db_move_res.moved_items_count >= 1);
    assert!(!db_move_res.requires_restart);
    assert_eq!(db_move_res.app_status.corpus_count, 1);
    assert_eq!(db_move_res.app_status.unread_feed_count, 1);
    let backend_hit = state
        .tool_backend
        .corpus_search(CorpusSearchParams {
            query: "存储目录迁移".to_owned(),
            limit: Some(5),
        })
        .await
        .expect("backend corpus_search after db move");
    assert_eq!(backend_hit["count"].as_u64(), Some(1));

    // 3. Switch db_dir with move_existing_contents = false -> fresh empty DB & refreshed AppStatus.
    let fresh_db = tmp.path().join("fresh_empty_db");
    let db_switch_res = apply_storage_directory_update(
        &state,
        Some(&bootstrap_dir),
        UpdateStorageDirectoryRequest {
            kind: StorageDirectoryKind::Db,
            new_path: Some(fresh_db.display().to_string()),
            move_existing_contents: false,
            restart_if_needed: false,
        },
    )
    .await
    .expect("switch db dir without moving");
    assert_eq!(db_switch_res.moved_items_count, 0);
    assert_eq!(db_switch_res.app_status.corpus_count, 0);
    assert_eq!(db_switch_res.app_status.unread_feed_count, 0);
    let backend_empty = state
        .tool_backend
        .corpus_search(CorpusSearchParams {
            query: "存储目录迁移".to_owned(),
            limit: Some(5),
        })
        .await
        .expect("backend corpus_search on fresh db");
    assert_eq!(backend_empty["count"].as_u64(), Some(0));

    // 4. Move wiki_dir with move_existing_contents = true (rebinds shared cache config.toml).
    let custom_wiki = tmp.path().join("custom_wiki");
    let wiki_res = apply_storage_directory_update(
        &state,
        Some(&bootstrap_dir),
        UpdateStorageDirectoryRequest {
            kind: StorageDirectoryKind::Wiki,
            new_path: Some(custom_wiki.display().to_string()),
            move_existing_contents: true,
            restart_if_needed: false,
        },
    )
    .await
    .expect("move wiki dir");
    assert!(wiki_res.moved_items_count >= 1);
    assert!(!wiki_res.requires_restart);
    let moved_page = state
        .wiki_store()
        .read("concepts/storage-switch")
        .expect("read moved wiki page after live reload");
    assert_eq!(moved_page.title, "Storage Switch Wiki");

    // 5. Move DataRoot with move_existing_contents = true; verify settings migrated,
    //    requires_restart = true, and storage.json stays in bootstrap_dir.
    let custom_root = tmp.path().join("custom_root");
    let root_res = apply_storage_directory_update(
        &state,
        Some(&bootstrap_dir),
        UpdateStorageDirectoryRequest {
            kind: StorageDirectoryKind::DataRoot,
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
    assert_eq!(root_res.app_status.data_dir, custom_root.display().to_string());
    assert_eq!(root_res.settings.llm_model, "custom/model-before-move");
    assert!(
        AppPaths::storage_config_path_in(&bootstrap_dir).is_file(),
        "storage.json must remain in bootstrap_dir"
    );
    assert!(
        !AppPaths::storage_config_path_in(&custom_root).exists(),
        "storage.json must never be moved into the new data_root"
    );

    let persisted = AppPaths::load_storage_config_from(&bootstrap_dir);
    assert_eq!(persisted.data_root, Some(custom_root));
    assert_eq!(persisted.media_dir, Some(custom_media));
    assert_eq!(persisted.exports_dir, Some(custom_exports));
    assert_eq!(persisted.db_dir, Some(fresh_db));
    assert_eq!(persisted.wiki_dir, Some(custom_wiki));

    state.shutdown_background_tasks();
}
