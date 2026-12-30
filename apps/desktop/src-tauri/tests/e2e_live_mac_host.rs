//! Live end-to-end integration tests for `mac-host` (`#[ignore]`-guarded).
//!
//! Run on `mac-host` with:
//! ```bash
//! zsh -lic 'cargo test -p ideadig-desktop --test e2e_live_mac_host -- --ignored --nocapture'
//! ```

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ideadig_agent::{
    AgentMode, ApprovalCallback, ChatTurnRequest, PiAgentHost, PiProviderConfig, PiStreamEvent,
    StudioPptxPhase, configure_pi_process_env, pi_env_test_lock, sync_pi_models_json,
};
use ideadig_connectors::{RssConnector, SocialConnector, parse_opml};
use ideadig_core::prompts::p06_daily_item_summarize_analyze;
use ideadig_core::{
    AppPaths, BlueprintRequest, ColdStartOptions, ColdStartService, ContentProfileCatalog,
    DEFAULT_LLM_MODEL, DailySyncService, Database, DocStudioService, FeedEnrichmentUpdate,
    FeedPoolAndFeedback, FeedbackAction, FeedbackService, InterestDomain, LlmClient,
    LlmRoutingPlan, LocalInterestModel, LocalModelHealthRegistry, NewCorpusDoc, NewFeedItem,
    PipelineCandidate, PipelineInput, RecommenderPipeline, SECTION_AI_INFERENCE,
    SECTION_EXT_VIEW, SECTION_FACT, SECTION_MY_STANCE, SecretStore, Settings, StudioExportFormat,
    WikiStore, WikiUpdater, dedupe_and_cluster, default_openrouter_base_url,
    ensure_default_configs, load_interests, load_methodology, load_profile, save_settings,
};
use ideadig_desktop_lib::backend_impl::CoreToolBackend;
use ideadig_desktop_lib::state::{RuntimeEnv, RuntimeEnvHandle};
use ideadig_ingest::{DocFormat, scan_directory};
use serde_json::{Value, json};
use tempfile::tempdir;
use zip::ZipArchive;

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .expect("workspace root")
        .to_path_buf()
}

fn require_openrouter_env() -> (String, String) {
    let token = std::env::var("OPENROUTER_TOKEN")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .expect("OPENROUTER_TOKEN must be set in environment for live E2E test");
    let base_url = default_openrouter_base_url();
    (base_url, token)
}

fn snapshot_directory_tree(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut map = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.is_file()
                && let Ok(rel) = path.strip_prefix(root)
                && let Ok(bytes) = fs::read(&path)
            {
                map.insert(rel.to_path_buf(), bytes);
            }
        }
    }
    map
}

fn auto_deny_approval() -> ApprovalCallback {
    Arc::new(|_prompt| Box::pin(async { false }))
}

fn find_pptx_in_dir(dir: &Path) -> Option<PathBuf> {
    let default_deck = dir.join("deck.pptx");
    if default_deck.is_file() {
        return Some(default_deck);
    }
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("pptx"))
        {
            return Some(p);
        }
    }
    None
}

fn doc_format_str(fmt: DocFormat) -> &'static str {
    match fmt {
        DocFormat::Markdown => "markdown",
        DocFormat::Text => "text",
        DocFormat::Docx => "docx",
        DocFormat::Pdf => "pdf",
    }
}

#[tokio::test]
#[ignore = "live mac-host E2E requiring OPENROUTER_TOKEN, network, and python-pptx"]
#[allow(clippy::await_holding_lock)]
async fn e2e_full_pipeline_cold_start_rss_jev_wiki_docx_pi_pptx() {
    let (base_url, token) = require_openrouter_env();
    let root = workspace_root();
    let personal_dir = root.join("tests/data/personal");
    let opml_path = root.join("tests/data/rss.opml");
    assert!(personal_dir.is_dir(), "missing tests/data/personal/");
    assert!(opml_path.is_file(), "missing tests/data/rss.opml");

    // ONE shared TempDir for the entire end-to-end lifecycle.
    let shared_tmp = tempdir().expect("create shared TempDir");
    let data_dir = shared_tmp.path().join("ideadig-data");
    let paths = AppPaths::new(&data_dir);
    ensure_default_configs(&paths).expect("ensure_default_configs");

    let _env_guard = pi_env_test_lock();
    configure_pi_process_env(&paths.pi_agent_dir(), &paths.sessions_dir());

    let settings = Settings {
        llm_base_url: base_url.clone(),
        llm_model: DEFAULT_LLM_MODEL.to_owned(),
        ..Settings::default()
    };
    save_settings(&paths, &settings).expect("save_settings");
    sync_pi_models_json(&paths.pi_agent_dir(), &base_url, DEFAULT_LLM_MODEL)
        .expect("sync_pi_models_json");

    let db = Arc::new(Database::open(&paths.db_path()).expect("open sqlite"));
    let wiki_store = Arc::new(WikiStore::open(&paths).expect("open WikiStore"));
    let llm = LlmClient::new(base_url.clone(), token.clone(), DEFAULT_LLM_MODEL)
        .expect("create LlmClient");
    let interest_model = Arc::new(
        LocalInterestModel::load_bundled(&db, None, Some(&paths.root))
            .expect("load bundled LocalInterestModel"),
    );
    let profile_catalog = Arc::new(
        ContentProfileCatalog::load(paths.clone(), None)
            .expect("load ContentProfileCatalog"),
    );
    let recommender = RecommenderPipeline::new(
        paths.clone(),
        Arc::clone(&db),
        llm.clone(),
        Arc::clone(&interest_model),
        Arc::clone(&profile_catalog),
        None,
        Some(Arc::clone(&wiki_store)),
    );
    let wiki_updater = WikiUpdater::spawn(
        Arc::clone(&wiki_store),
        Arc::clone(&db),
        paths.clone(),
        llm.clone(),
    );
    let feedback_svc =
        FeedbackService::new(paths.clone(), Arc::clone(&db), Some(wiki_updater.clone()));
    let cold_start_svc = ColdStartService::new(
        paths.clone(),
        Arc::clone(&db),
        llm.clone(),
        Some(wiki_updater.clone()),
        None,
    );
    let doc_studio = DocStudioService::new(
        paths.clone(),
        Arc::clone(&db),
        llm.clone(),
        Some(Arc::clone(&wiki_store)),
    );

    // -----------------------------------------------------------------------
    // Phase 1: Representative Cold-Start Subset + Full 67-doc Personal Corpus
    // -----------------------------------------------------------------------
    let subset_dir = shared_tmp.path().join("cold-start-subset");
    fs::create_dir_all(&subset_dir).expect("mkdir subset_dir");
    let subset_files = [
        "think/PPT写作风格指导方针与结构规范.md",
        "think/方汉AI世界观分析问题的底层视角.md",
    ];
    for rel in subset_files {
        let src = personal_dir.join(rel);
        assert!(src.is_file(), "missing representative fixture {rel}");
        let fname = src.file_name().expect("file_name");
        fs::copy(&src, subset_dir.join(fname)).expect("copy fixture");
    }

    eprintln!("[e2e] Phase 1: running ColdStartService on 2 representative docs...");
    let cs_res = cold_start_svc
        .run_cold_start(ColdStartOptions {
            corpus_dirs: vec![subset_dir.clone()],
            bookmark_platforms: Vec::new(),
            max_bookmarks_per_platform: 20,
            batch_size: 2,
            resume_job_id: None,
            initial_wiki_seed_limit: 1,
            skip_wiki_seed: false,
        })
        .await
        .expect("ColdStartService::run_cold_start must succeed");
    eprintln!(
        "[e2e] Phase 1 done: docs={}, dirs={}, nodes={}, wiki_commits={}",
        cs_res.docs_ingested,
        cs_res.directions_count,
        cs_res.interest_nodes_count,
        cs_res.wiki_commits
    );
    assert!(cs_res.docs_ingested >= 2);
    assert!(cs_res.directions_count >= 1);
    assert!(cs_res.interest_nodes_count >= 1);
    assert!(cs_res.wiki_commits >= 1);

    let interests = load_interests(&paths).expect("load_interests");
    let profile = load_profile(&paths).expect("load_profile");
    assert!(!interests.directions.is_empty());
    assert!(
        !profile.worldview.is_empty() || !profile.stances.is_empty(),
        "cold-start must populate profile.yaml"
    );

    // Ingest ALL 67 docs from tests/data/personal/ into the SAME SQLite + FTS5 database.
    let full_scan = scan_directory(&personal_dir, &HashMap::new()).expect("scan personal/");
    assert!(
        full_scan.parsed.len() >= 67,
        "expected >= 67 personal markdown docs, got {}",
        full_scan.parsed.len()
    );
    for parsed in full_scan.parsed {
        db.upsert_corpus_doc(&NewCorpusDoc {
            id: None,
            path: parsed.path.to_string_lossy().into_owned(),
            sha256: parsed.sha256,
            format: doc_format_str(parsed.format).to_owned(),
            origin: "watched_dir".to_owned(),
            title: parsed.title,
            extracted_text: parsed.extracted_text,
            word_count: parsed.word_count,
            ingested_at: None,
            status: Some("active".to_owned()),
        })
        .expect("upsert personal corpus doc");
    }
    let ppt_hits = db.search_corpus("PPT写作风格", 5).expect("fts5 search");
    assert!(
        !ppt_hits.is_empty(),
        "FTS5 corpus search must find PPT写作风格指导方针与结构规范.md"
    );

    // -----------------------------------------------------------------------
    // Phase 2: OPML (119 feeds) -> Live Sample RSS -> Dedupe -> Real JEV
    //          (cloudflare/clef-flash) -> P06 -> 3 Feedbacks -> Wiki git2 -> DOCX
    // -----------------------------------------------------------------------
    let opml_xml = fs::read_to_string(&opml_path).expect("read rss.opml");
    let opml_feeds = parse_opml(&opml_xml).expect("parse_opml");
    assert!(
        opml_feeds.len() >= 119,
        "expected >= 119 feeds in rss.opml, got {}",
        opml_feeds.len()
    );

    let rss = RssConnector::new().expect("RssConnector");
    let mut raw_rss_items = Vec::new();
    let mut reachable_feeds = 0usize;
    for feed in opml_feeds.iter().take(25) {
        if reachable_feeds >= 5 {
            break;
        }
        match rss.fetch_feed(&feed.xml_url, None, None).await {
            Ok(fetched) if !fetched.items.is_empty() => {
                reachable_feeds += 1;
                raw_rss_items.extend(fetched.items.into_iter().take(3));
            }
            _ => continue,
        }
    }
    assert!(
        reachable_feeds >= 1 && raw_rss_items.len() >= 3,
        "expected live sample RSS fetch to yield >= 3 items (reachable_feeds={reachable_feeds})"
    );

    let clusters = dedupe_and_cluster(&raw_rss_items);
    assert!(!clusters.is_empty());

    let user_criteria: Vec<String> = profile
        .criteria
        .iter()
        .map(|c| format!("{}: {}", c.name, c.description))
        .collect();
    let eval_clusters: Vec<_> = clusters.into_iter().take(5).collect();
    let feed_date = chrono::Local::now().format("%Y-%m-%d").to_string();
    let candidates: Vec<PipelineCandidate> = eval_clusters
        .iter()
        .map(|c| PipelineCandidate {
            source_id: None,
            source_title: None,
            raw: c.primary.clone(),
            static_route_profile_id: None,
            is_just_persisted_rss: true,
        })
        .collect();
    eprintln!(
        "[e2e] Phase 2: RSS fetched {reachable_feeds} feeds ({} items); running RecommenderPipeline...",
        raw_rss_items.len()
    );
    let _pipe_stats = recommender
        .run(
            PipelineInput {
                feed_date,
                now: chrono::Utc::now(),
                candidates,
                run_id: "e2e-live".to_owned(),
                debug_log: false,
            },
            None,
        )
        .await
        .expect("RecommenderPipeline::run must succeed");

    let methodology_md = load_methodology(&paths).expect("load_methodology");
    let mut stored_item_ids = Vec::new();
    for (idx, cluster) in eval_clusters.iter().take(3).enumerate() {
        let is_bm = idx == 2;
        let outcome = db
            .upsert_feed_item(&NewFeedItem {
                external_id: cluster.primary.external_id.clone(),
                canonical_url: cluster.primary_canonical_url.clone(),
                cluster_id: Some(cluster.cluster_id.clone()),
                title: cluster.primary.title.clone(),
                author: cluster.primary.author.clone(),
                platform: cluster.primary.platform.clone(),
                published_at: cluster.primary.published_at.clone(),
                raw_text: cluster.primary.content.clone(),
                full_text_fetched: true,
                score_info_gain: Some(0.75),
                matched_node: interests.all_nodes().first().map(|n| n.id.clone()),
                rank_score: 0.85 - (idx as f64) * 0.05,
                is_bookmark: is_bm,
                ..Default::default()
            })
            .expect("upsert feed item");
        let item_id = outcome.item_id().to_owned();

        // Summarize top 2 items via real qwen/qwen4-35b-a3b (P06).
        if idx < 2 {
            let item_payload = json!({
                "item_id": item_id,
                "platform": cluster.primary.platform,
                "title": cluster.primary.title,
                "author": cluster.primary.author,
                "url": cluster.primary_canonical_url,
                "content": cluster.primary.content.chars().take(2500).collect::<String>(),
                "is_bookmark": is_bm,
            });
            let p06 = p06_daily_item_summarize_analyze(
                "只写已验证事实。",
                "- `summary` required",
                "{}",
                &json!({ "novel_topic_signal": 0.2 }).to_string(),
                &serde_json::to_string(&user_criteria).expect("serialize criteria"),
                &methodology_md,
                "",
                &serde_json::to_string_pretty(&item_payload).expect("serialize item"),
            );
            let summary_val: Value = llm
                .chat_json(&p06.system, &p06.user)
                .await
                .expect("P06 LLM summarize must succeed");
            let summary_md = summary_val
                .get("blocks")
                .and_then(Value::as_array)
                .and_then(|arr| arr.first())
                .and_then(|b| b.get("content"))
                .and_then(Value::as_str)
                .or_else(|| summary_val.get("summary_one_liner").and_then(Value::as_str))
                .or_else(|| summary_val.get("summary_md").and_then(Value::as_str))
                .unwrap_or("摘要已生成")
                .to_owned();
            db.update_feed_item_enrichment(
                &item_id,
                &FeedEnrichmentUpdate {
                    summary_md: Some(summary_md),
                    recommend_reason: summary_val
                        .get("recommend_reason")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    ..Default::default()
                },
            )
            .expect("update feed enrichment");
        }
        stored_item_ids.push(item_id);
    }

    // Apply Agree, Disagree, and ExternalBookmark feedback signals.
    eprintln!("[e2e] Phase 2b: RecommenderPipeline + P06 passed; applying agree/disagree/bookmark feedback -> Wiki git2...");
    let fb_agree = feedback_svc
        .apply_feedback(
            &stored_item_ids[0],
            FeedbackAction::Agree {
                note: Some("认同这个一线工程判断".to_owned()),
            },
        )
        .await
        .expect("agree feedback");
    assert!(fb_agree.wiki_report.is_some());

    let fb_disagree = feedback_svc
        .apply_feedback(
            &stored_item_ids[1],
            FeedbackAction::Disagree {
                note: Some("保留反方视角，需继续观察长期成本".to_owned()),
            },
        )
        .await
        .expect("disagree feedback");
    assert!(fb_disagree.wiki_report.is_some());

    let fb_bookmark = feedback_svc
        .apply_feedback(&stored_item_ids[2], FeedbackAction::ExternalBookmark)
        .await
        .expect("external_bookmark feedback");
    assert!(fb_bookmark.wiki_report.is_some());

    // Verify 4-layer Wiki structure and embedded git2 history & diff.
    let wiki_pages = wiki_store.list(None, 1, 100).expect("wiki_store.list");
    assert!(!wiki_pages.is_empty(), "wiki/ must contain evolved pages");
    let first_slug = &wiki_pages[0].slug;
    let first_page = wiki_store.read(first_slug).expect("wiki_store.read");
    for heading in [
        SECTION_FACT,
        SECTION_EXT_VIEW,
        SECTION_MY_STANCE,
        SECTION_AI_INFERENCE,
    ] {
        assert!(
            first_page.body_md.contains(heading),
            "wiki page '{}' missing required cognitive layer heading '{}'",
            first_slug,
            heading
        );
    }
    let history = wiki_store
        .history(first_slug, 10)
        .expect("wiki_store.history");
    assert!(
        !history.is_empty() && !history[0].diff.trim().is_empty(),
        "embedded git2 history must contain commits with non-empty diff"
    );

    // Export a real .docx via DocStudioService.
    eprintln!("[e2e] Phase 2c: Wiki 4-layer & git2 diff verified ({} pages); running DocStudio DOCX export...", wiki_pages.len());
    let (studio_proj, blueprint) = doc_studio
        .generate_blueprint(BlueprintRequest {
            topic: "个人 AI 知识工作台的认知架构设计".to_owned(),
            output_kind: "article".to_owned(),
            target_audience: Some("技术负责人".to_owned()),
            target_length_words: Some(800),
            extra_instructions: Some("结合我的个人立场与方法论精简成文".to_owned()),
        })
        .await
        .expect("generate_blueprint");
    let mut draft_rx = doc_studio
        .generate_draft_stream(&studio_proj.id, &blueprint)
        .await
        .expect("generate_draft_stream");
    let mut streamed_draft = String::new();
    while let Some(chunk) = draft_rx.recv().await {
        streamed_draft.push_str(&chunk.expect("draft stream chunk"));
    }
    assert!(
        !streamed_draft.trim().is_empty(),
        "streamed markdown draft must be non-empty"
    );
    let docx_path = doc_studio
        .export_document(&studio_proj.id, StudioExportFormat::Docx, None)
        .expect("export_document docx");
    assert!(docx_path.is_file(), "exported .docx must exist");
    let docx_zip = ZipArchive::new(File::open(&docx_path).expect("open docx")).expect("valid zip");
    assert!(
        docx_zip.file_names().any(|n| n == "word/document.xml"),
        "exported .docx must contain word/document.xml"
    );

    // -----------------------------------------------------------------------
    // Phase 3: SAME TempDir -> PiAgentHost + CoreToolBackend
    //          Mode 1 (WikiChat) & Mode 2 (StudioPptx Outline -> Build)
    // -----------------------------------------------------------------------
    let social = Arc::new(
        SocialConnector::new(paths.cache_dir().join("webcli"), paths.adapters_dir())
            .expect("SocialConnector"),
    );
    let e2e_secrets = SecretStore::in_memory();
    let e2e_routing = LlmRoutingPlan::resolve(
        &settings,
        &e2e_secrets,
        LocalModelHealthRegistry::new().llm,
    );
    let e2e_free_translator = Arc::new(
        free_translate::FreeTranslator::builder()
            .build()
            .expect("FreeTranslator"),
    );
    let e2e_feedback =
        FeedbackService::new(paths.clone(), Arc::clone(&db), Some(wiki_updater.clone()));
    let e2e_domain = Arc::new(InterestDomain::new(
        paths.clone(),
        Arc::clone(&db),
        llm.clone(),
        Arc::clone(&interest_model),
        Arc::clone(&profile_catalog),
    ));
    let e2e_feed_pool = Arc::new(
        FeedPoolAndFeedback::new(
            Arc::clone(&db),
            Arc::clone(&interest_model),
            Some(wiki_updater.clone()),
        )
        .with_catalog(Arc::clone(&profile_catalog))
        .with_recommendation(settings.recommendation.clone()),
    );
    let e2e_pipeline = Arc::new(
        RecommenderPipeline::new(
            paths.clone(),
            Arc::clone(&db),
            llm.clone(),
            Arc::clone(&interest_model),
            Arc::clone(&profile_catalog),
            Some((*social).clone()),
            Some(Arc::clone(&wiki_store)),
        )
        .with_recommendation(settings.recommendation.clone()),
    );
    let e2e_daily_sync = DailySyncService::new(
        paths.clone(),
        Arc::clone(&db),
        llm.clone(),
        rss.clone(),
        Some((*social).clone()),
        Some(Arc::clone(&wiki_store)),
        Some(e2e_feedback.clone()),
    )
    .with_interest_model(Arc::clone(&interest_model))
    .with_content_profile_catalog(Arc::clone(&profile_catalog));
    let e2e_cold_start = ColdStartService::new(
        paths.clone(),
        Arc::clone(&db),
        llm.clone(),
        Some(wiki_updater.clone()),
        Some((*social).clone()),
    )
    .with_interest_model(Arc::clone(&interest_model))
    .with_content_profile_catalog(Arc::clone(&profile_catalog));
    let e2e_env = RuntimeEnvHandle::new(Arc::new(RuntimeEnv {
        generation: 1,
        paths: paths.clone(),
        secrets: e2e_secrets,
        settings: settings.clone(),
        routing: e2e_routing,
        db: Arc::clone(&db),
        wiki_store: Arc::clone(&wiki_store),
        social,
        llm: llm.clone(),
        primary_only_llm: llm,
        free_translator: e2e_free_translator,
        wiki_updater,
        feedback: e2e_feedback,
        doc_studio,
        interest_model: Arc::clone(&interest_model),
        profile_catalog: Arc::clone(&profile_catalog),
        interest_domain: e2e_domain,
        feed_pool: e2e_feed_pool,
        recommender_pipeline: e2e_pipeline,
        daily_sync: e2e_daily_sync,
        cold_start: e2e_cold_start,
    }));
    let backend = Arc::new(CoreToolBackend::new(e2e_env));
    let pi_host = PiAgentHost::spawn(
        paths.root.clone(),
        Vec::new(),
        backend,
        tokio::runtime::Handle::current(),
        auto_deny_approval(),
    )
    .expect("spawn PiAgentHost");

    let provider = PiProviderConfig {
        provider_id: "openrouter".to_owned(),
        base_url: base_url.clone(),
        model_id: DEFAULT_LLM_MODEL.to_owned(),
        api_key: token.clone(),
        auth_header: true,
    };

    // Mode 1: WikiChat invoking wiki_search / corpus_search.
    eprintln!("[e2e] Phase 3a: DOCX verified; running PiAgentHost Mode 1 (WikiChat)...");
    let mut chat_rx = pi_host
        .send_turn(ChatTurnRequest {
            session_id: None,
            turn_id: None,
            mode: AgentMode::WikiChat,
            provider: provider.clone(),
            fallback_provider: None,
            primary_is_local: false,
            user_message: "请务必先调用 wiki_search 和 corpus_search 查询我本地知识库与个人文档中的 PPT 写作规范与核心 AI 观点，再给出带引用标记的简明总结。".to_owned(),
            profile_summary: None,
            methodology_names: vec!["第一性原理".to_owned(), "证伪主义".to_owned()],
            attached_wiki_slugs: Vec::new(),
            attached_feed_item_id: None,
            attached_feed_context: None,
            studio_topic: None,
            studio_target_audience: None,
            studio_expected_slides: None,
            studio_phase_payload: None,
            max_tool_iterations: Some(8),
            python_bin: None,
        })
        .await
        .expect("WikiChat send_turn");

    let mut chat_tools_called = Vec::new();
    let mut chat_final_text = String::new();
    while let Some(ev) = chat_rx.recv().await {
        match ev {
            PiStreamEvent::ToolStart { tool_name, .. } => chat_tools_called.push(tool_name),
            PiStreamEvent::TurnComplete { full_text, .. } => {
                chat_final_text = full_text;
                break;
            }
            PiStreamEvent::Error { message, .. } => {
                panic!("WikiChat turn failed: {message}");
            }
            _ => {}
        }
    }
    assert!(
        chat_tools_called.iter().any(|t| matches!(
            t.as_str(),
            "wiki_search" | "corpus_search" | "wiki_list" | "wiki_read" | "profile_read"
        )),
        "WikiChat must invoke local knowledge read tools; called: {chat_tools_called:?}"
    );
    assert!(
        !chat_final_text.trim().is_empty(),
        "WikiChat response must be non-empty"
    );

    // Snapshot wiki/ before StudioPptx to prove StudioPptx NEVER touches wiki/.
    let wiki_before = snapshot_directory_tree(&paths.wiki_dir());

    // Mode 2: StudioPptx Outline (read-only) -> Build (/skill:pptx + sandbox-exec).
    eprintln!("[e2e] Phase 3b: WikiChat passed (tools={chat_tools_called:?}); running PiAgentHost Mode 2 (StudioPptx Outline -> Build)...");
    let studio_export_dir = paths.exports_dir().join("studio-e2e-pptx");
    fs::create_dir_all(&studio_export_dir).expect("mkdir studio-e2e-pptx");

    let mut outline_rx = pi_host
        .send_turn(ChatTurnRequest {
            session_id: None,
            turn_id: None,
            mode: AgentMode::StudioPptx {
                project_id: "e2e-pptx".to_owned(),
                export_dir: studio_export_dir.clone(),
                phase: StudioPptxPhase::Outline,
            },
            provider: provider.clone(),
            fallback_provider: None,
            primary_is_local: false,
            user_message: "/skill:pptx 请先检索个人 PPT 写作规范与知识库，为「本地优先 AI 个人知识工作台」设计 4 页逐页大纲。仅输出大纲，不要写盘。".to_owned(),
            profile_summary: None,
            methodology_names: Vec::new(),
            attached_wiki_slugs: Vec::new(),
            attached_feed_item_id: None,
            attached_feed_context: None,
            studio_topic: Some("本地优先 AI 个人知识工作台".to_owned()),
            studio_target_audience: Some("技术与产品决策者".to_owned()),
            studio_expected_slides: Some(4),
            studio_phase_payload: None,
            max_tool_iterations: Some(8),
            python_bin: None,
        })
        .await
        .expect("StudioPptx Outline send_turn");

    let mut outline_text = String::new();
    while let Some(ev) = outline_rx.recv().await {
        match ev {
            PiStreamEvent::TurnComplete { full_text, .. } => {
                outline_text = full_text;
                break;
            }
            PiStreamEvent::Error { message, .. } => {
                panic!("StudioPptx Outline failed: {message}");
            }
            _ => {}
        }
    }
    assert!(!outline_text.trim().is_empty(), "Outline must be non-empty");
    assert!(
        find_pptx_in_dir(&studio_export_dir).is_none(),
        "Outline phase is read-only and must not create .pptx"
    );

    let mut build_rx = pi_host
        .send_turn(ChatTurnRequest {
            session_id: None,
            turn_id: None,
            mode: AgentMode::StudioPptx {
                project_id: "e2e-pptx".to_owned(),
                export_dir: studio_export_dir.clone(),
                phase: StudioPptxPhase::Build,
            },
            provider,
            fallback_provider: None,
            primary_is_local: false,
            user_message: format!(
                "/skill:pptx 用户已确认以下 4 页大纲。请在当前目录编写 build_deck.py（使用 python-pptx 生成恰好 4 页或以上高质量幻灯片保存为 deck.pptx），并务必调用 studio_run_pptx_python 执行 build_deck.py 与校验 deck.pptx：\n\n{outline_text}"
            ),
            profile_summary: None,
            methodology_names: Vec::new(),
            attached_wiki_slugs: Vec::new(),
            attached_feed_item_id: None,
            attached_feed_context: None,
            studio_topic: Some("本地优先 AI 个人知识工作台".to_owned()),
            studio_target_audience: Some("技术与产品决策者".to_owned()),
            studio_expected_slides: Some(4),
            studio_phase_payload: None,
            max_tool_iterations: Some(16),
            python_bin: None,
        })
        .await
        .expect("StudioPptx Build send_turn");

    let mut build_tools_called = Vec::new();
    while let Some(ev) = build_rx.recv().await {
        match ev {
            PiStreamEvent::ToolStart { tool_name, .. } => build_tools_called.push(tool_name),
            PiStreamEvent::TurnComplete { .. } => break,
            PiStreamEvent::Error { message, .. } => {
                panic!("StudioPptx Build failed: {message}");
            }
            _ => {}
        }
    }
    assert!(
        build_tools_called
            .iter()
            .any(|t| t == "studio_run_pptx_python"),
        "StudioPptx Build must invoke studio_run_pptx_python; called: {build_tools_called:?}"
    );

    let pptx_path = find_pptx_in_dir(&studio_export_dir)
        .expect("StudioPptx Build must generate a .pptx inside exports/studio-e2e-pptx/");
    let pptx_zip =
        ZipArchive::new(File::open(&pptx_path).expect("open generated pptx")).expect("valid pptx");
    let slide_count = pptx_zip
        .file_names()
        .filter(|name| name.starts_with("ppt/slides/slide") && name.ends_with(".xml"))
        .count();
    assert!(
        slide_count >= 4,
        "expected >= 4 slides in generated OOXML .pptx, got {slide_count}"
    );

    // Assert zero modifications to wiki/ during StudioPptx.
    let wiki_after = snapshot_directory_tree(&paths.wiki_dir());
    assert_eq!(
        wiki_before, wiki_after,
        "StudioPptx must leave wiki/ completely untouched"
    );
}

#[tokio::test]
#[ignore = "live mac-host Chrome Extension bridge smoke check (127.0.0.1:19825)"]
async fn e2e_live_chrome_bridge_smoke() {
    let dir = tempdir().expect("tempdir");
    let social = SocialConnector::new(dir.path().join("webcli"), dir.path().join("adapters"))
        .expect("SocialConnector");

    let mut bridge = social.bridge_status().await;
    if !bridge.connected && bridge.mode.eq_ignore_ascii_case("embedded") {
        for _ in 0..6 {
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            bridge = social.bridge_status().await;
            if bridge.connected {
                break;
            }
        }
    }
    println!(
        "[chrome-bridge] connected={} mode={} port={} version={:?} profiles={}",
        bridge.connected,
        bridge.mode,
        bridge.port,
        bridge.daemon_version,
        bridge.profiles.len()
    );

    let platforms = ["twitter", "zhihu", "weibo", "reddit"];
    match social.auth_status(&platforms).await {
        Ok(rows) => {
            for row in rows {
                println!(
                    "[auth-status] site={} logged_in={:?} status={} identity={} error={:?}",
                    row.site, row.logged_in, row.status, row.identity, row.error
                );
                if row.logged_in == Some(true) {
                    let seen = HashSet::new();
                    match social.sync_bookmarks(&row.site, 5, &seen).await {
                        Ok(report) => {
                            println!(
                                "[smoke] {} bookmarks fetched={} skipped_unsupported={}",
                                report.platform,
                                report.items.len(),
                                report.skipped_unsupported
                            );
                        }
                        Err(err) => {
                            println!("[smoke] {} bookmark query reported: {err}", row.site);
                            match social.search_platform(&row.site, "AI", 5).await {
                                Ok(items) => println!(
                                    "[smoke] {} fallback search fetched={}",
                                    row.site,
                                    items.len()
                                ),
                                Err(search_err) => println!(
                                    "[smoke] {} fallback search reported: {search_err}",
                                    row.site
                                ),
                            }
                        }
                    }
                }
            }
        }
        Err(err) => {
            println!("[auth-status] bridge unreachable or auth check returned: {err}");
        }
    }
}
