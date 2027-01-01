//! Headless integration tests for the `HostEvent` port seam and `TaskCoordinator` (C7a).
//!
//! Runs completely without a Tauri window using `MemoryHostEventAdapter`, a lightweight
//! deterministic 256-dim `TextEncoder`, temporary SQLite/app directories, and a local
//! `tokio::net::TcpListener` HTTP stub driving real `LlmClient` and `RssConnector` traffic.

use std::sync::{Arc, Barrier, Mutex};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use free_translate::{Tier1Config, Tier1Mode, Tier2Config, Tier3Config, WaterfallConfig};
use ideadig_connectors::{RssConnector, SocialConnector};
use ideadig_core::{
    AppPaths, ColdStartService, ContentProfileCatalog, DailySyncService, Database, Direction,
    DocStudioService, FeedPoolAndFeedback, FeedbackService, INTEREST_EMBED_DIM, InterestDomain,
    InterestNode, InterestsConfig, LlmClient, LlmRoutingPlan, LocalInterestModel,
    LocalModelHealthRegistry, RecommenderPipeline, SecretStore, Settings, SyncProgress,
    SyncTrigger, TextEncoder, TranslationSource, WikiStore, save_interests, save_settings,
};
use ideadig_desktop_lib::commands::ContentTranslationPhase;
use ideadig_desktop_lib::host_event::{
    HostEvent, HostEventMessage, HostJobKind, InterestGenEventKind, InterestGenerationPayload,
    MemoryHostEventAdapter, SyncTrack,
};
use ideadig_desktop_lib::state::{RuntimeEnv, RuntimeEnvHandle};
use ideadig_desktop_lib::task_coordinator::{
    CoordinatorTaskKind, InterestGenTrigger, TaskCoordinator, TranslationSubmitResult,
    TranslationTrigger,
};
use serde_json::{Value, json};
use tempfile::{TempDir, tempdir};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;
use tokio::task::JoinHandle;

struct DeterministicEncoder;

impl TextEncoder for DeterministicEncoder {
    fn model_id(&self) -> &str {
        "stub-det-256"
    }

    fn dim(&self) -> usize {
        INTEREST_EMBED_DIM
    }

    fn encode_batch(&self, texts: &[String]) -> Vec<Vec<f32>> {
        texts
            .iter()
            .map(|text| {
                let mut vec = vec![0.0f32; INTEREST_EMBED_DIM];
                for token in text.split_whitespace() {
                    let mut hash: u64 = 1469598103934665603;
                    for b in token.bytes() {
                        hash ^= b as u64;
                        hash = hash.wrapping_mul(1099511628211);
                    }
                    let idx = (hash as usize) % INTEREST_EMBED_DIM;
                    vec[idx] += 1.0;
                }
                let norm: f32 = vec.iter().map(|v| v * v).sum::<f32>().sqrt();
                if norm > 0.0 {
                    for v in &mut vec {
                        *v /= norm;
                    }
                } else {
                    vec[0] = 1.0;
                }
                vec
            })
            .collect()
    }
}

struct StubServerState {
    rss_hit: Notify,
    rss_release: Notify,
    rss_released: AtomicBool,
    p27_hit: Notify,
    p27_release: Notify,
    p27_released: AtomicBool,
    persona_seq: AtomicUsize,
    llm_requests: AtomicUsize,
    deeplx_requests: AtomicUsize,
    fail_probe: AtomicBool,
    fail_item_enabled: AtomicBool,
    gate_token: Mutex<Option<String>>,
    gate_was_hit: AtomicBool,
    gate_hit: Notify,
    gate_release: Notify,
    gate_released: AtomicBool,
    requested_texts: Mutex<Vec<String>>,
}

impl StubServerState {
    fn new(block_rss: bool) -> Arc<Self> {
        Arc::new(Self {
            rss_hit: Notify::new(),
            rss_release: Notify::new(),
            rss_released: AtomicBool::new(!block_rss),
            p27_hit: Notify::new(),
            p27_release: Notify::new(),
            p27_released: AtomicBool::new(true),
            persona_seq: AtomicUsize::new(0),
            llm_requests: AtomicUsize::new(0),
            deeplx_requests: AtomicUsize::new(0),
            fail_probe: AtomicBool::new(false),
            fail_item_enabled: AtomicBool::new(false),
            gate_token: Mutex::new(None),
            gate_was_hit: AtomicBool::new(false),
            gate_hit: Notify::new(),
            gate_release: Notify::new(),
            gate_released: AtomicBool::new(true),
            requested_texts: Mutex::new(Vec::new()),
        })
    }

    fn release_rss(&self) {
        self.rss_released.store(true, Ordering::SeqCst);
        self.rss_release.notify_waiters();
    }

    fn block_p27(&self) {
        self.p27_released.store(false, Ordering::SeqCst);
    }

    fn release_p27(&self) {
        self.p27_released.store(true, Ordering::SeqCst);
        self.p27_release.notify_waiters();
    }

    fn set_gate(&self, token: &str) {
        *self.gate_token.lock().unwrap() = Some(token.to_owned());
        self.gate_was_hit.store(false, Ordering::SeqCst);
        self.gate_released.store(false, Ordering::SeqCst);
    }

    fn release_gate(&self) {
        self.gate_released.store(true, Ordering::SeqCst);
        self.gate_release.notify_waiters();
    }

    async fn wait_for_gate(&self, timeout: Duration) {
        let notified = self.gate_hit.notified();
        if !self.gate_was_hit.load(Ordering::SeqCst) {
            tokio::time::timeout(timeout, notified)
                .await
                .expect("DeepLX stub gate should be hit");
        }
    }

    fn set_fail_probe(&self, fail: bool) {
        self.fail_probe.store(fail, Ordering::SeqCst);
    }

    fn set_fail_item_enabled(&self, fail: bool) {
        self.fail_item_enabled.store(fail, Ordering::SeqCst);
    }

    fn llm_requests(&self) -> usize {
        self.llm_requests.load(Ordering::SeqCst)
    }

    fn deeplx_requests(&self) -> usize {
        self.deeplx_requests.load(Ordering::SeqCst)
    }

    fn requested_texts(&self) -> Vec<String> {
        self.requested_texts.lock().unwrap().clone()
    }
}

async fn read_http_request(stream: &mut TcpStream) -> Option<(String, String)> {
    let mut buf = Vec::with_capacity(4096);
    let mut tmp = [0u8; 4096];
    let header_end;
    loop {
        let n = stream.read(&mut tmp).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            header_end = pos + 4;
            break;
        }
    }
    let headers = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let path = headers
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .unwrap_or("/")
        .to_owned();
    let content_len = headers
        .lines()
        .find_map(|line| {
            let (k, v) = line.split_once(':')?;
            k.eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse::<usize>().ok())
                .flatten()
        })
        .unwrap_or(0);
    while buf.len() < header_end + content_len {
        let n = stream.read(&mut tmp).await.ok()?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    let body = String::from_utf8_lossy(&buf[header_end..header_end + content_len.min(buf.len() - header_end)]).to_string();
    Some((path, body))
}

async fn write_http_response(stream: &mut TcpStream, content_type: &str, body: &str) {
    write_http_status_response(stream, "200 OK", content_type, body).await;
}

async fn write_http_status_response(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    body: &str,
) {
    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(resp.as_bytes()).await;
    let _ = stream.flush().await;
}

async fn spawn_stub_server(state: Arc<StubServerState>) -> (String, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let st = Arc::clone(&state);
            tokio::spawn(async move {
                let Some((path, body)) = read_http_request(&mut stream).await else {
                    return;
                };
                if path.starts_with("/rss.xml") {
                    st.rss_hit.notify_waiters();
                    if !st.rss_released.load(Ordering::SeqCst) {
                        st.rss_release.notified().await;
                    }
                    let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0"><channel><title>Stub Feed</title>
<item>
  <title>Rust Zero-Copy Search Benchmark</title>
  <link>https://example.com/rust-zero-copy</link>
  <guid>rust-zero-copy-1</guid>
  <description>Detailed benchmarks for local-first Rust zero-copy search indexing.</description>
</item>
</channel></rss>"#;
                    write_http_response(&mut stream, "application/rss+xml; charset=utf-8", xml).await;
                    return;
                }
                if path.starts_with("/deeplx/translate") {
                    let payload: Value = serde_json::from_str(&body).unwrap_or_else(|_| json!({}));
                    let text = payload["text"].as_str().unwrap_or_default().to_owned();
                    st.deeplx_requests.fetch_add(1, Ordering::SeqCst);
                    st.requested_texts.lock().unwrap().push(text.clone());
                    if st.fail_probe.load(Ordering::SeqCst) {
                        let err_body = json!({ "code": 503, "message": "unavailable" }).to_string();
                        write_http_status_response(
                            &mut stream,
                            "503 Service Unavailable",
                            "application/json",
                            &err_body,
                        )
                        .await;
                        return;
                    }
                    let gate = st.gate_token.lock().unwrap().clone();
                    if let Some(tok) = gate
                        && text.contains(&tok)
                    {
                        st.gate_was_hit.store(true, Ordering::SeqCst);
                        st.gate_hit.notify_waiters();
                        let release_notified = st.gate_release.notified();
                        tokio::pin!(release_notified);
                        release_notified.as_mut().enable();
                        if !st.gate_released.load(Ordering::SeqCst) {
                            release_notified.await;
                        }
                    }
                    let resp = if st.fail_item_enabled.load(Ordering::SeqCst)
                        && text.contains("FAIL_ME")
                    {
                        json!({ "code": 200, "data": "" })
                    } else if text == "Hello" {
                        json!({ "code": 200, "data": "你好" })
                    } else {
                        json!({ "code": 200, "data": format!("译文：{text}") })
                    };
                    write_http_response(&mut stream, "application/json", &resp.to_string()).await;
                    return;
                }

                st.llm_requests.fetch_add(1, Ordering::SeqCst);
                let payload: Value = serde_json::from_str(&body).unwrap_or_else(|_| json!({}));
                let sys = payload["messages"][0]["content"].as_str().unwrap_or("");
                let content_json = if sys.contains("兴趣画像与个性化评分规则") {
                    st.p27_hit.notify_waiters();
                    if !st.p27_released.load(Ordering::SeqCst) {
                        st.p27_release.notified().await;
                    }
                    let seq = st.persona_seq.fetch_add(1, Ordering::SeqCst) + 1;
                    json!({
                        "interest_profile": {
                            "long_term_interests": format!("Rust 本地优先检索 v{seq}"),
                            "short_term_interests": "零拷贝索引基准",
                            "positive_preferences": "一手实测数据",
                            "negative_preferences": "营销水文",
                            "quality_depth_innovation": "强调工程深度",
                            "emerging_interests": "SIMD 向量加速"
                        },
                        "profile_rules": [{
                            "profile_id": "tech-news",
                            "custom_rules": format!("优先包含实测基准的稿件 v{seq}")
                        }]
                    })
                } else if sys.contains("画像归并器") {
                    json!({
                        "interests": {
                            "directions": [{
                                "id": "dir_ai",
                                "name": "Local AI",
                                "description": "On-device systems",
                                "nodes": [{
                                    "id": "node_rust",
                                    "name": "rust search",
                                    "description": "local-first rust indexing",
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
                } else if sys.contains("理解与评分") {
                    json!({
                        "results": [{
                            "index": 0,
                            "item_id": "",
                            "profile_id": "tech-news",
                            "zh_title": "Rust 零拷贝搜索基准",
                            "topics": ["Rust", "Search"],
                            "keywords": ["zero-copy", "index"],
                            "claims": ["零拷贝降低延迟"],
                            "innovation": "内存映射索引",
                            "scores": { "quality": 8.5, "importance": 8.0, "originality": 8.5, "info_gain": 9.0 }
                        }]
                    })
                } else if sys.contains("精排") {
                    json!({
                        "results": [{
                            "index": 0,
                            "item_id": "",
                            "semantic": 0.9,
                            "recommend_reason": "命中 Rust 本地优先检索方向"
                        }]
                    })
                } else if sys.contains("# Tool planning") {
                    json!({ "tool_requests": [] })
                } else if sys.contains("精读分析器") {
                    json!({
                        "summary_one_liner": "Rust 零拷贝索引显著降低本地检索延迟。",
                        "recommend_reason": "命中 Rust 本地优先检索方向",
                        "entities": ["Rust"],
                        "blocks": [{
                            "id": "summary",
                            "title": "摘要",
                            "content": "一手基准验证零拷贝检索性能提升。",
                            "source_refs": []
                        }],
                        "methodology_notes": [],
                        "novel_interest_candidate": null
                    })
                } else {
                    json!({
                        "topics": [{ "domain": "Local AI", "keywords": ["Rust", "search"], "doc_ids": [] }],
                        "stances": [],
                        "worldview_signals": [],
                        "decision_criteria": [],
                        "style_observations": {
                            "tone": "direct",
                            "structure_habits": [],
                            "ppt_guidelines": [],
                            "verbatim_excerpts": []
                        }
                    })
                };
                let resp = json!({
                    "choices": [{ "message": { "content": content_json.to_string() } }]
                })
                .to_string();
                write_http_response(&mut stream, "application/json", &resp).await;
            });
        }
    });
    (format!("http://{addr}"), handle)
}

struct TestHarness {
    _dir: TempDir,
    paths: AppPaths,
    db: Arc<Database>,
    events: MemoryHostEventAdapter,
    free_translator: Arc<free_translate::FreeTranslator>,
    coordinator: Arc<TaskCoordinator>,
    stub_state: Arc<StubServerState>,
    server: JoinHandle<()>,
}

impl Drop for TestHarness {
    fn drop(&mut self) {
        self.server.abort();
    }
}

async fn setup_harness(block_rss: bool, with_interests: bool) -> TestHarness {
    let dir = tempdir().expect("tempdir");
    let paths = AppPaths::new(dir.path());
    paths.ensure_dirs().expect("ensure_dirs");
    let db = Arc::new(Database::open(&paths.db_path()).expect("open db"));
    let wiki_store = Arc::new(WikiStore::open(&paths).expect("open wiki"));
    let stub_state = StubServerState::new(block_rss);
    let (base_url, server) = spawn_stub_server(Arc::clone(&stub_state)).await;

    let settings = Settings {
        llm_base_url: format!("{base_url}/v1"),
        llm_model: "test-model".to_owned(),
        enabled_bookmark_platforms: vec!["twitter".to_owned()],
        enabled_search_platforms: vec!["twitter".to_owned()],
        ..Settings::default()
    };
    save_settings(&paths, &settings).expect("save_settings");

    if with_interests {
        save_interests(
            &paths,
            &InterestsConfig {
                directions: vec![Direction {
                    id: "dir_ai".to_owned(),
                    name: "Local AI".to_owned(),
                    description: "On-device systems".to_owned(),
                    weight: 1.0,
                    nodes: vec![InterestNode {
                        id: "node_rust".to_owned(),
                        name: "rust search".to_owned(),
                        description: "local-first rust indexing".to_owned(),
                        weight: 1.0,
                        source: "seed".to_owned(),
                    }],
                }],
                custom_keywords: Vec::new(),
                pending_candidates: Vec::new(),
            },
        )
        .expect("save_interests");
    }

    let llm = LlmClient::new(format!("{base_url}/v1"), "test-key", "test-model").expect("llm");
    let model = Arc::new(
        LocalInterestModel::with_encoder(Arc::new(DeterministicEncoder), &db).expect("model"),
    );
    let catalog = Arc::new(ContentProfileCatalog::load(paths.clone(), None).expect("catalog"));
    let domain = Arc::new(InterestDomain::new(
        paths.clone(),
        Arc::clone(&db),
        llm.clone(),
        Arc::clone(&model),
        Arc::clone(&catalog),
    ));
    let feed_pool = Arc::new(
        FeedPoolAndFeedback::new(Arc::clone(&db), Arc::clone(&model), None)
            .with_catalog(Arc::clone(&catalog))
            .with_recommendation(settings.recommendation.clone()),
    );
    let social = Arc::new(
        SocialConnector::new(paths.cache_dir().join("webcli"), paths.adapters_dir())
            .expect("social"),
    );
    social.set_diting_auto_update(false);
    let rss = RssConnector::new().expect("rss");
    let pipeline = Arc::new(
        RecommenderPipeline::new(
            paths.clone(),
            Arc::clone(&db),
            llm.clone(),
            Arc::clone(&model),
            Arc::clone(&catalog),
            None,
            Some(Arc::clone(&wiki_store)),
        )
        .with_recommendation(settings.recommendation.clone()),
    );
    let daily_sync = DailySyncService::new(
        paths.clone(),
        Arc::clone(&db),
        llm.clone(),
        rss.clone(),
        None,
        Some(Arc::clone(&wiki_store)),
        None,
    )
    .with_interest_model(Arc::clone(&model))
    .with_content_profile_catalog(Arc::clone(&catalog));
    let cold_start = ColdStartService::new(
        paths.clone(),
        Arc::clone(&db),
        llm.clone(),
        None,
        None,
    )
    .with_interest_model(Arc::clone(&model))
    .with_content_profile_catalog(Arc::clone(&catalog));
    let wiki_updater = ideadig_core::WikiUpdater::spawn(
        Arc::clone(&wiki_store),
        Arc::clone(&db),
        paths.clone(),
        llm.clone(),
    );

    let free_translator = Arc::new(
        free_translate::FreeTranslator::builder()
            .config(WaterfallConfig {
                total_timeout: Duration::from_secs(10),
                tier1: Tier1Config {
                    mode: Tier1Mode::SelfHostedOnly,
                    skip_warm: true,
                    self_hosted_deeplx_urls: vec![format!("{base_url}/deeplx/translate")],
                    attempt_timeout: Duration::from_secs(3),
                    ..Tier1Config::default()
                },
                tier2: Tier2Config {
                    enabled: false,
                    ..Tier2Config::default()
                },
                tier3: Tier3Config { enabled: false },
                ..WaterfallConfig::default()
            })
            .build()
            .expect("build test FreeTranslator"),
    );

    let events = MemoryHostEventAdapter::new();
    let secrets = SecretStore::in_memory();
    let routing = LlmRoutingPlan::resolve(
        &settings,
        &secrets,
        LocalModelHealthRegistry::new().llm,
    );
    let feedback = FeedbackService::new(paths.clone(), Arc::clone(&db), Some(wiki_updater.clone()));
    let doc_studio = DocStudioService::new(
        paths.clone(),
        Arc::clone(&db),
        llm.clone(),
        Some(Arc::clone(&wiki_store)),
    );
    let env = RuntimeEnvHandle::new(Arc::new(RuntimeEnv {
        generation: 1,
        paths: paths.clone(),
        secrets,
        settings,
        routing,
        db: Arc::clone(&db),
        wiki_store,
        social,
        llm: llm.clone(),
        primary_only_llm: llm,
        free_translator: Arc::clone(&free_translator),
        wiki_updater,
        feedback,
        doc_studio,
        interest_model: model,
        profile_catalog: catalog,
        interest_domain: domain,
        feed_pool,
        recommender_pipeline: pipeline,
        daily_sync,
        cold_start,
    }));
    let coordinator = Arc::new(TaskCoordinator::new(
        env,
        None,
        rss,
        Arc::new(events.clone()),
    ));

    TestHarness {
        _dir: dir,
        paths,
        db,
        events,
        free_translator,
        coordinator,
        stub_state,
        server,
    }
}

async fn wait_until<F>(label: &str, timeout: Duration, events: &MemoryHostEventAdapter, mut pred: F)
where
    F: FnMut() -> bool,
{
    let deadline = tokio::time::Instant::now() + timeout;
    while !pred() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "{label}: condition did not become true within {timeout:?}; events = {:#?}",
            events.events()
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

#[test]
fn memory_host_event_adapter_records_events_in_strict_order() {
    let adapter = MemoryHostEventAdapter::new();

    adapter.emit(HostEventMessage::SyncProgress {
        track: SyncTrack::Rss,
        job_id: "rss_1".to_owned(),
        stage: "rss".to_owned(),
        detail: "started".to_owned(),
        completed: 0,
        total: 1,
    });
    adapter.emit(HostEventMessage::InterestGeneration(
        InterestGenerationPayload {
            kind: InterestGenEventKind::Started,
            stage: "corpus_scan".to_owned(),
            detail: "bootstrapping".to_owned(),
            completed: 0,
            total: 1,
            queued_count: 0,
            directions_count: 0,
            nodes_count: 0,
            interests_ready: false,
            error: None,
        },
    ));
    adapter.emit(HostEventMessage::PersonaEvolved {
        version: 1,
        trigger_reason: "cold_start".to_owned(),
        effective_n_baseline: 0,
    });
    adapter.emit(HostEventMessage::JobError {
        job_id: "rss_1".to_owned(),
        job_kind: HostJobKind::DailySync,
        message: "boom".to_owned(),
        recoverable: true,
    });
    adapter.emit(HostEventMessage::AnomalyNotification {
        dedup_key: "track_failed:daily_sync".to_owned(),
        title: "RSS 采集失败".to_owned(),
        body: "boom".to_owned(),
    });

    let recorded = adapter.events();
    assert_eq!(recorded.len(), 5);
    assert!(matches!(
        &recorded[0],
        HostEventMessage::SyncProgress {
            track: SyncTrack::Rss,
            job_id,
            stage,
            ..
        } if job_id == "rss_1" && stage == "rss"
    ));
    assert!(matches!(
        &recorded[1],
        HostEventMessage::InterestGeneration(InterestGenerationPayload {
            kind: InterestGenEventKind::Started,
            ..
        })
    ));
    assert!(matches!(
        &recorded[2],
        HostEventMessage::PersonaEvolved {
            version: 1,
            trigger_reason,
            ..
        } if trigger_reason == "cold_start"
    ));
    assert!(matches!(
        &recorded[3],
        HostEventMessage::JobError {
            job_kind: HostJobKind::DailySync,
            recoverable: true,
            ..
        }
    ));
    assert!(matches!(
        &recorded[4],
        HostEventMessage::AnomalyNotification { dedup_key, .. }
            if dedup_key == "track_failed:daily_sync"
    ));

    let drained = adapter.drain();
    assert_eq!(drained.len(), 5);
    assert!(adapter.events().is_empty());
}

#[tokio::test]
async fn bookmark_sync_and_active_search_do_not_block_or_wait_for_slow_rss_sync() {
    let h = setup_harness(true, true).await;
    let settings = ideadig_core::load_settings(&h.paths).expect("load settings");
    let rss_base = settings
        .llm_base_url
        .trim_end_matches("/v1")
        .to_owned();
    h.db.upsert_source(&ideadig_core::SourceRow {
        id: "src_rss_slow".to_owned(),
        kind: "rss".to_owned(),
        platform: "rss".to_owned(),
        config_json: json!({ "xml_url": format!("{rss_base}/rss.xml"), "title": "Slow Feed" })
            .to_string(),
        cursor: None,
        etag: None,
        last_modified: None,
        last_sync_at: None,
        last_error: None,
    })
    .expect("upsert rss source");
    h.db.set_rss_source_override(
        &ideadig_core::RssSourceTarget::Ids(vec!["src_rss_slow".to_owned()]),
        ideadig_core::RssOverrideAction::Allow,
    )
    .expect("enable src_rss_slow");

    // Resident shared module pointers remain identical across accesses.
    assert!(Arc::ptr_eq(
        &h.coordinator.interest_model(),
        &h.coordinator.interest_model()
    ));
    assert!(Arc::ptr_eq(
        &h.coordinator.profile_catalog(),
        &h.coordinator.profile_catalog()
    ));
    assert!(Arc::ptr_eq(
        &h.coordinator.interest_domain(),
        &h.coordinator.interest_domain()
    ));
    assert!(Arc::ptr_eq(
        &h.coordinator.feed_pool(),
        &h.coordinator.feed_pool()
    ));
    assert!(Arc::ptr_eq(
        &h.coordinator.recommender_pipeline(),
        &h.coordinator.recommender_pipeline()
    ));

    let rss_job = h
        .coordinator
        .start_rss_sync_background(SyncTrigger::Manual, true)
        .expect("start rss");
    assert!(h.coordinator.is_rss_sync_running());
    assert!(
        h.coordinator
            .start_rss_sync_background(SyncTrigger::Manual, true)
            .is_err(),
        "concurrent RSS sync must be rejected"
    );

    tokio::time::timeout(Duration::from_secs(5), h.stub_state.rss_hit.notified())
        .await
        .expect("slow RSS endpoint should be hit");

    // While RSS is still blocked on network I/O, bookmark sync and active search MUST start and finish independently.
    let (bm_job, _) = h
        .coordinator
        .start_bookmark_sync_background(SyncTrigger::Manual, false)
        .expect("bookmark sync must not be blocked by RSS");
    let as_job = h
        .coordinator
        .start_active_search_background(SyncTrigger::Manual, Some(vec!["twitter".to_owned()]))
        .expect("active search must not be blocked by RSS");

    wait_until("bookmark+active_search finish", Duration::from_secs(15), &h.events, || {
        !h.coordinator.is_bookmark_sync_running() && !h.coordinator.is_active_search_running()
    })
    .await;

    assert!(
        h.coordinator.is_rss_sync_running(),
        "RSS must still be in-flight after bookmarks and active search complete"
    );

    let mid_events = h.events.events();
    assert!(mid_events.iter().any(|e| matches!(
        e,
        HostEventMessage::SyncProgress { track: SyncTrack::Bookmarks, job_id, .. } if job_id == &bm_job
    )));
    assert!(mid_events.iter().any(|e| matches!(
        e,
        HostEventMessage::SyncProgress { track: SyncTrack::ActiveSearch, job_id, .. } if job_id == &as_job
    )));

    // Release slow RSS and verify clean completion with v1 persona bootstrap event.
    h.stub_state.release_rss();
    wait_until("rss finish", Duration::from_secs(15), &h.events, || !h.coordinator.is_rss_sync_running()).await;

    let all_events = h.events.events();
    assert!(all_events.iter().any(|e| matches!(
        e,
        HostEventMessage::PersonaEvolved { version: 1, .. }
    )));
    assert!(all_events.iter().any(|e| matches!(
        e,
        HostEventMessage::SyncProgress { track: SyncTrack::Rss, stage, .. } if stage == "同步完成"
    )));
    assert!(all_events.iter().any(|e| matches!(
        e,
        HostEventMessage::SyncProgress { track: SyncTrack::Rss, job_id, stage, .. }
            if job_id == &rss_job && stage == "rss"
    )));
}

#[tokio::test]
async fn cancelling_slow_rss_sync_releases_lock_records_cancelled_event_and_allows_rerun() {
    let h = setup_harness(true, true).await;
    let settings = ideadig_core::load_settings(&h.paths).expect("load settings");
    let rss_base = settings.llm_base_url.trim_end_matches("/v1").to_owned();
    h.db.upsert_source(&ideadig_core::SourceRow {
        id: "src_rss_cancel".to_owned(),
        kind: "rss".to_owned(),
        platform: "rss".to_owned(),
        config_json: json!({ "xml_url": format!("{rss_base}/rss.xml"), "title": "Cancel Feed" })
            .to_string(),
        cursor: None,
        etag: None,
        last_modified: None,
        last_sync_at: None,
        last_error: None,
    })
    .expect("upsert rss source");
    h.db.set_rss_source_override(
        &ideadig_core::RssSourceTarget::Ids(vec!["src_rss_cancel".to_owned()]),
        ideadig_core::RssOverrideAction::Allow,
    )
    .expect("enable src_rss_cancel");

    let (idle_cancelled, _) = h.coordinator.cancel_task(CoordinatorTaskKind::RssSync);
    assert!(!idle_cancelled);

    let first_job = h
        .coordinator
        .start_rss_sync_background(SyncTrigger::Manual, true)
        .expect("start first rss");
    tokio::time::timeout(Duration::from_secs(5), h.stub_state.rss_hit.notified())
        .await
        .expect("slow RSS should be hit");

    let (cancelled, _) = h.coordinator.cancel_task(CoordinatorTaskKind::RssSync);
    assert!(cancelled);

    wait_until("rss cancel", Duration::from_secs(5), &h.events, || {
        !h.coordinator.is_rss_sync_running()
    })
    .await;

    let cancel_events = h.events.drain();
    assert!(cancel_events.iter().any(|e| matches!(
        e,
        HostEventMessage::SyncProgress {
            track: SyncTrack::Rss,
            job_id,
            stage,
            ..
        } if job_id == &first_job && stage == "cancelled"
    )));
    let latest_run = h
        .db
        .get_latest_job_run("daily_sync")
        .expect("query latest job run")
        .expect("daily_sync row exists");
    assert_eq!(latest_run.status, "cancelled");

    // Lock must be released so an immediate rerun succeeds cleanly.
    h.stub_state.release_rss();
    h.coordinator
        .start_rss_sync_background(SyncTrigger::Manual, true)
        .expect("rerun after cancel must succeed");
    wait_until("rss rerun finish", Duration::from_secs(10), &h.events, || {
        !h.coordinator.is_rss_sync_running()
    })
    .await;
    assert!(h.events.events().iter().any(|e| matches!(
        e,
        HostEventMessage::SyncProgress {
            track: SyncTrack::Rss,
            stage,
            ..
        } if stage == "同步完成"
    )));
}

fn seed_test_article(db: &Database, id: &str, is_bookmark: bool) {
    db.upsert_feed_item(&ideadig_core::NewFeedItem {
        id: Some(id.to_owned()),
        external_id: format!("ext_{id}"),
        canonical_url: format!("https://example.com/{id}"),
        title: format!("Rust Local Search Note {id}"),
        author: Some("alice".to_owned()),
        platform: if is_bookmark {
            "twitter".to_owned()
        } else {
            "rss".to_owned()
        },
        raw_text: format!("Technical benchmark on zero-copy indexing {id}."),
        full_text_fetched: true,
        fetched_at: Some(chrono::Utc::now().to_rfc3339()),
        published_at: Some(chrono::Utc::now().to_rfc3339()),
        is_bookmark,
        ..Default::default()
    })
    .expect("upsert test article");
}

#[tokio::test]
async fn cold_start_and_ten_effective_interactions_emit_ordered_persona_evolution_events() {
    let h = setup_harness(false, false).await;
    let corpus_dir = h.paths.root.join("corpus");
    std::fs::create_dir_all(&corpus_dir).expect("create corpus dir");
    std::fs::write(
        corpus_dir.join("notes.md"),
        "# Local AI Search\nBenchmarks for Rust zero-copy search indexing and local agents.\n",
    )
    .expect("write corpus doc");

    let res = h
        .coordinator
        .enqueue_interest_generation_and_wait(InterestGenTrigger {
            reason: "冷启动初始化".to_owned(),
            corpus_dirs: vec![corpus_dir],
            skip_wiki_seed: true,
            ..Default::default()
        })
        .await
        .expect("cold start should succeed");
    assert_eq!(res.directions_count, 1);

    let cold_events = h.events.drain();
    let started_pos = cold_events
        .iter()
        .position(|e| {
            matches!(
                e,
                HostEventMessage::InterestGeneration(InterestGenerationPayload {
                    kind: InterestGenEventKind::Started,
                    ..
                })
            )
        })
        .expect("Started event missing");
    let persona_v1_pos = cold_events
        .iter()
        .position(|e| {
            matches!(
                e,
                HostEventMessage::PersonaEvolved {
                    version: 1,
                    trigger_reason,
                    effective_n_baseline: 0,
                } if trigger_reason == "cold_start"
            )
        })
        .expect("PersonaEvolved v1 event missing");
    let completed_pos = cold_events
        .iter()
        .position(|e| {
            matches!(
                e,
                HostEventMessage::InterestGeneration(InterestGenerationPayload {
                    kind: InterestGenEventKind::Completed,
                    interests_ready: true,
                    directions_count: 1,
                    nodes_count: 1,
                    ..
                })
            )
        })
        .expect("Completed event missing");
    assert!(
        started_pos < persona_v1_pos && persona_v1_pos < completed_pos,
        "expected Started -> PersonaEvolved(v1) -> Completed order, got: {cold_events:#?}"
    );

    // Seed 2 external bookmarks, 1 click-only, 1 exposure-only, and 10 regular articles.
    let pool = h.coordinator.feed_pool();
    let now = chrono::Utc::now();
    for i in 0..2 {
        let id = format!("bm_{i}");
        seed_test_article(&h.db, &id, true);
        pool.record_external_bookmark(&id, now)
            .expect("record external bookmark");
    }
    seed_test_article(&h.db, "click_only", false);
    pool.record_feedback(
        "click_only",
        ideadig_core::PoolFeedbackEvent::Click,
        now,
        Some("2026-12-25"),
    )
    .expect("click feedback");
    seed_test_article(&h.db, "exposure_only", false);
    pool.record_feedback(
        "exposure_only",
        ideadig_core::PoolFeedbackEvent::Exposure {
            date: Some("2026-12-25".to_owned()),
            visible_secs: 2.0,
        },
        now,
        Some("2026-12-25"),
    )
    .expect("exposure feedback");

    for i in 0..9 {
        let id = format!("eff_{i}");
        seed_test_article(&h.db, &id, false);
        pool.record_feedback(
            &id,
            ideadig_core::PoolFeedbackEvent::Like { note: None },
            now,
            Some("2026-12-25"),
        )
        .expect("like feedback");
    }

    // 9 effective interactions (< 10) must NOT evolve persona (bookmarks/click/exposure excluded).
    assert!(
        h.coordinator
            .maybe_evolve_persona_now()
            .await
            .expect("maybe_evolve < 10")
            .is_none()
    );
    assert!(h.events.events().is_empty());

    // 10th effective interaction triggers automatic v2 evolution.
    seed_test_article(&h.db, "eff_9", false);
    pool.record_feedback(
        "eff_9",
        ideadig_core::PoolFeedbackEvent::Like { note: None },
        now,
        Some("2026-12-25"),
    )
    .expect("10th like feedback");

    let evolved = h
        .coordinator
        .maybe_evolve_persona_now()
        .await
        .expect("maybe_evolve == 10")
        .expect("v2 evolution expected");
    assert_eq!(evolved.persona.version, 2);
    assert_eq!(evolved.persona.trigger_reason, "auto_threshold");
    assert_eq!(evolved.persona.effective_n_baseline, 10);

    let auto_events = h.events.drain();
    assert_eq!(
        auto_events,
        vec![HostEventMessage::PersonaEvolved {
            version: 2,
            trigger_reason: "auto_threshold".to_owned(),
            effective_n_baseline: 10,
        }]
    );

    // Manual evolution runs in background and emits v3 event.
    h.coordinator
        .start_persona_evolution_background("manual_refresh".to_owned())
        .expect("start manual persona evolution");
    wait_until("manual persona evolve", Duration::from_secs(10), &h.events, || {
        !h.coordinator.is_persona_evolve_running()
    })
    .await;
    assert_eq!(
        h.events.events(),
        vec![HostEventMessage::PersonaEvolved {
            version: 3,
            trigger_reason: "manual_refresh".to_owned(),
            effective_n_baseline: 10,
        }]
    );
}

#[tokio::test]
async fn dual_track_sync_and_manual_trigger_share_single_flight_persona_evolution_after_collection() {
    let h = setup_harness(true, true).await;
    let settings = ideadig_core::load_settings(&h.paths).expect("load settings");
    let rss_base = settings.llm_base_url.trim_end_matches("/v1").to_owned();
    h.db.upsert_source(&ideadig_core::SourceRow {
        id: "src_rss_mf5".to_owned(),
        kind: "rss".to_owned(),
        platform: "rss".to_owned(),
        config_json: json!({ "xml_url": format!("{rss_base}/rss.xml"), "title": "MF5 Feed" })
            .to_string(),
        cursor: None,
        etag: None,
        last_modified: None,
        last_sync_at: None,
        last_error: None,
    })
    .expect("upsert rss source");
    h.db.set_rss_source_override(
        &ideadig_core::RssSourceTarget::Ids(vec!["src_rss_mf5".to_owned()]),
        ideadig_core::RssOverrideAction::Allow,
    )
    .expect("enable src_rss_mf5");
    h.stub_state.block_p27();

    h.db.save_interest_persona_version("persona v1", None, 0, "bootstrap_v1")
        .expect("save v1");
    let pool = h.coordinator.feed_pool();
    let now = chrono::Utc::now();
    for i in 0..10 {
        let id = format!("mf5_eff_{i}");
        seed_test_article(&h.db, &id, false);
        pool.record_feedback(
            &id,
            ideadig_core::PoolFeedbackEvent::Like { note: None },
            now,
            Some("2026-12-25"),
        )
        .expect("like");
    }

    let svc_b = h.coordinator.daily_sync_service();
    let p27_notified = h.stub_state.p27_hit.notified();
    let rss_notified = h.stub_state.rss_hit.notified();
    h.coordinator
        .start_rss_sync_background(SyncTrigger::Manual, true)
        .expect("start track A");
    let track_b = tokio::spawn(async move {
        svc_b
            .run_daily_sync_with_options(
                SyncTrigger::Manual,
                ideadig_core::SyncOptions {
                    force: true,
                    platforms: Some(vec!["rss".to_owned()]),
                },
                None,
            )
            .await
    });

    // Wait until collection actually starts and confirm P27 has NOT fired before collection.
    tokio::time::timeout(Duration::from_secs(5), rss_notified)
        .await
        .expect("RSS collection should start before P27");
    assert_eq!(
        h.stub_state.persona_seq.load(Ordering::SeqCst),
        0,
        "maybe_evolve_persona must run AFTER collection completes, not before"
    );

    // Release collection so both tracks complete pipeline and race to auto-evolve.
    h.stub_state.release_rss();
    tokio::time::timeout(Duration::from_secs(10), p27_notified)
        .await
        .expect("P27 should start after collection");
    tokio::time::sleep(Duration::from_millis(50)).await;

    assert!(
        h.coordinator.is_persona_evolve_running(),
        "auto persona evolution must hold TaskCoordinator::persona_evolve_running"
    );
    assert!(
        h.coordinator
            .start_persona_evolution_background("manual_refresh".to_owned())
            .is_err(),
        "manual background trigger must be blocked while auto persona evolution holds lock"
    );
    assert!(
        h.coordinator
            .evolve_persona_now("manual_refresh")
            .await
            .is_err(),
        "manual sync trigger (trigger_persona_evolution) must be blocked while lock is held"
    );
    assert!(
        h.coordinator.try_acquire_storage_migration().is_err(),
        "storage migration must be blocked while persona evolution holds lock"
    );

    h.stub_state.release_p27();
    let _ = track_b.await.expect("join track B");
    wait_until("rss track complete", Duration::from_secs(10), &h.events, || {
        !h.coordinator.is_rss_sync_running()
    })
    .await;

    assert_eq!(
        h.stub_state.persona_seq.load(Ordering::SeqCst),
        1,
        "dual concurrent sync + manual trigger must invoke P27 exactly once"
    );
    let active = h
        .db
        .get_active_interest_persona()
        .expect("get active")
        .expect("active persona");
    assert_eq!(active.version, 2);
    assert_eq!(active.effective_n_baseline, 10);
}

#[allow(clippy::too_many_arguments)]
fn seed_untranslated_item(
    db: &Database,
    id: &str,
    platform: &str,
    is_bookmark: bool,
    in_pool: bool,
    rank_score: f64,
    title: &str,
    raw_text: &str,
) {
    seed_untranslated_item_at(
        db,
        id,
        platform,
        is_bookmark,
        in_pool,
        rank_score,
        "2026-12-26T10:00:00Z",
        title,
        raw_text,
    );
}

#[allow(clippy::too_many_arguments)]
fn seed_untranslated_item_at(
    db: &Database,
    id: &str,
    platform: &str,
    is_bookmark: bool,
    in_pool: bool,
    rank_score: f64,
    fetched_at: &str,
    title: &str,
    raw_text: &str,
) {
    let outcome = db
        .upsert_feed_item(&ideadig_core::NewFeedItem {
            id: Some(id.to_owned()),
            external_id: format!("ext_{id}"),
            canonical_url: format!("https://example.com/{id}"),
            title: title.to_owned(),
            author: Some("alice".to_owned()),
            platform: platform.to_owned(),
            raw_text: raw_text.to_owned(),
            full_text_fetched: true,
            fetched_at: Some(fetched_at.to_owned()),
            published_at: Some(fetched_at.to_owned()),
            rank_score,
            is_bookmark,
            is_recommended: Some(in_pool),
            feed_date: Some("2026-12-26".to_owned()),
            ..Default::default()
        })
        .expect("upsert untranslated item");
    assert_eq!(outcome.item_id(), id);
}

fn translation_events(events: &MemoryHostEventAdapter) -> Vec<ideadig_desktop_lib::commands::ContentTranslationEvent> {
    events
        .events()
        .into_iter()
        .filter_map(|e| match e {
            HostEventMessage::ContentTranslation(ev) => Some(ev),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn translation_queue_preempts_rss_rest_with_active_search_between_units() {
    let h = setup_harness(false, true).await;
    seed_untranslated_item_at(
        &h.db,
        "p3_a",
        "rss",
        false,
        false,
        0.1,
        "2026-12-26T12:00:00Z",
        "Rest Item GATE_P3_PREEMPT",
        "Detailed benchmark report for rest item GATE_P3_PREEMPT.",
    );
    seed_untranslated_item_at(
        &h.db,
        "p3_b",
        "rss",
        false,
        false,
        0.1,
        "2026-12-26T11:00:00Z",
        "Rest Item Second",
        "Detailed benchmark report for second rest item REST_SECOND_BODY.",
    );
    h.stub_state.set_gate("GATE_P3_PREEMPT");

    let res = h
        .coordinator
        .submit_translation(TranslationTrigger::Manual)
        .await
        .expect("submit manual");
    assert!(res.started);
    assert_eq!(res.pending, 2);

    h.stub_state.wait_for_gate(Duration::from_secs(5)).await;

    seed_untranslated_item(
        &h.db,
        "p0_a",
        "twitter",
        false,
        true,
        0.9,
        "Active Search Priority",
        "Detailed benchmark report for ACTIVE_SEARCH_PRIORITY_BODY.",
    );
    let as_res = h
        .coordinator
        .submit_translation(TranslationTrigger::Collected(
            TranslationSource::ActiveSearch,
        ))
        .await
        .expect("submit active search");
    assert_eq!(as_res.pending, 2);

    h.stub_state.release_gate();
    wait_until("queue done after preempt", Duration::from_secs(10), &h.events, || {
        h.coordinator.translation_snapshot().phase == ContentTranslationPhase::Done
    })
    .await;

    let tq_evs = translation_events(&h.events);
    assert!(
        tq_evs
            .iter()
            .any(|ev| ev.stage == "tq_preempt" && ev.detail.contains("主动搜索") && ev.detail.contains("RSS 其余")),
        "expected tq_preempt event, got {tq_evs:#?}"
    );
    let reqs = h.stub_state.requested_texts();
    let p0_pos = reqs
        .iter()
        .position(|t| t.contains("Active Search Priority") || t.contains("ACTIVE_SEARCH_PRIORITY_BODY"))
        .expect("p0 translated");
    let p3b_pos = reqs
        .iter()
        .position(|t| t.contains("Rest Item Second") || t.contains("REST_SECOND_BODY"))
        .expect("p3_b translated");
    assert!(p0_pos < p3b_pos, "P0 must preempt P3 before p3_b: {reqs:#?}");

    for id in ["p3_a", "p3_b", "p0_a"] {
        let row = h.db.get_feed_item(id).expect("get").expect("exists");
        assert!(row.translated_text.is_some(), "{id} should be translated");
    }
    assert_eq!(h.stub_state.llm_requests(), 0);
}

#[tokio::test]
async fn translation_queue_dedupes_grows_denominator_and_freezes_done_summary() {
    let h = setup_harness(false, true).await;
    seed_untranslated_item(
        &h.db,
        "d1",
        "rss",
        false,
        true,
        0.9,
        "Dedupe Item GATE_DEDUPE",
        "Detailed benchmark report for item GATE_DEDUPE.",
    );
    seed_untranslated_item(
        &h.db,
        "d2",
        "rss",
        false,
        true,
        0.8,
        "Dedupe Item Two",
        "Detailed benchmark report for second dedupe item.",
    );
    h.stub_state.set_gate("GATE_DEDUPE");

    let r1 = h
        .coordinator
        .submit_translation(TranslationTrigger::Manual)
        .await
        .expect("submit manual");
    assert!(r1.started);
    assert_eq!(r1.pending, 2);

    h.stub_state.wait_for_gate(Duration::from_secs(5)).await;
    assert_eq!(h.coordinator.translation_snapshot().total, 2);

    let r_dup = h
        .coordinator
        .submit_translation(TranslationTrigger::Collected(TranslationSource::Rss))
        .await
        .expect("resubmit duplicate");
    assert_eq!(r_dup.pending, 1);
    assert_eq!(h.coordinator.translation_snapshot().total, 2);

    h.stub_state.set_fail_item_enabled(true);
    seed_untranslated_item(
        &h.db,
        "d3",
        "rss",
        false,
        true,
        0.7,
        "Dedupe Item FAIL_ME",
        "Detailed benchmark report for FAIL_ME item.",
    );
    let r_grow = h
        .coordinator
        .submit_translation(TranslationTrigger::Collected(TranslationSource::Rss))
        .await
        .expect("submit new rss item");
    assert_eq!(r_grow.pending, 2);
    assert_eq!(h.coordinator.translation_snapshot().total, 3);

    h.stub_state.release_gate();
    wait_until("first run done", Duration::from_secs(10), &h.events, || {
        h.coordinator.translation_snapshot().phase == ContentTranslationPhase::Done
    })
    .await;

    let done1 = h.coordinator.translation_snapshot();
    assert_eq!(done1.completed, 3);
    assert_eq!(done1.total, 3);
    assert_eq!(done1.succeeded, 2);
    assert_eq!(done1.failed, 1);

    h.events.clear();
    h.stub_state.set_fail_item_enabled(false);
    seed_untranslated_item(
        &h.db,
        "d4",
        "rss",
        false,
        true,
        0.6,
        "Next Run Item",
        "Detailed benchmark report for next run item.",
    );
    let r_next = h
        .coordinator
        .submit_translation(TranslationTrigger::Collected(TranslationSource::Rss))
        .await
        .expect("submit next run");
    assert!(r_next.started);
    assert_eq!(r_next.pending, 1);

    wait_until("second run done", Duration::from_secs(10), &h.events, || {
        h.coordinator.translation_snapshot().phase == ContentTranslationPhase::Done
    })
    .await;

    let evs2 = translation_events(&h.events);
    let enq2 = evs2.iter().find(|e| e.stage == "tq_enqueue").expect("tq_enqueue");
    assert_eq!(enq2.status.completed, 0);
    assert_eq!(enq2.status.total, 1);

    let done2 = h.coordinator.translation_snapshot();
    assert_eq!(done2.completed, 1);
    assert_eq!(done2.total, 1);
    assert_eq!(done2.succeeded, 1);
    assert_eq!(done2.failed, 0);
}

#[tokio::test]
async fn evict_translation_source_cancels_inflight_clears_rss_and_never_writes_deleted_rows() {
    let h = setup_harness(false, true).await;
    seed_untranslated_item_at(
        &h.db,
        "rss_inf",
        "rss",
        false,
        false,
        0.1,
        "2026-12-26T12:00:00Z",
        "RSS Inflight GATE_EVICT_RSS",
        "Detailed benchmark report for GATE_EVICT_RSS.",
    );
    seed_untranslated_item_at(
        &h.db,
        "rss_q",
        "rss",
        false,
        false,
        0.1,
        "2026-12-26T11:00:00Z",
        "RSS Queued Drop",
        "Detailed benchmark report for queued RSS drop.",
    );
    h.stub_state.set_gate("GATE_EVICT_RSS");

    h.coordinator
        .submit_translation(TranslationTrigger::Manual)
        .await
        .expect("submit manual");
    h.stub_state.wait_for_gate(Duration::from_secs(5)).await;

    seed_untranslated_item(
        &h.db,
        "as_keep",
        "twitter",
        false,
        true,
        0.9,
        "Active Search Keep",
        "Detailed benchmark report for active search keep.",
    );
    seed_untranslated_item(
        &h.db,
        "bm_keep",
        "twitter",
        true,
        false,
        0.5,
        "Bookmark Keep",
        "Detailed benchmark report for bookmark keep.",
    );
    h.coordinator
        .submit_translation(TranslationTrigger::Collected(
            TranslationSource::ActiveSearch,
        ))
        .await
        .expect("submit as");
    h.coordinator
        .submit_translation(TranslationTrigger::Collected(TranslationSource::Bookmarks))
        .await
        .expect("submit bm");

    let evicted = h.coordinator.evict_translation_source(TranslationSource::Rss);
    assert_eq!(evicted, 1);
    h.db.clear_fetched_rss_items().expect("delete rss items");
    h.stub_state.release_gate();

    wait_until("non-rss finishes", Duration::from_secs(10), &h.events, || {
        h.coordinator.translation_snapshot().phase == ContentTranslationPhase::Done
    })
    .await;

    assert!(
        translation_events(&h.events)
            .iter()
            .any(|ev| ev.stage == "tq_evicted")
    );
    assert!(h.db.get_feed_item("rss_inf").expect("get").is_none());
    assert!(h.db.get_feed_item("rss_q").expect("get").is_none());
    assert!(
        h.db.get_feed_item("as_keep")
            .expect("get")
            .expect("exists")
            .translated_text
            .is_some()
    );
    assert!(
        h.db.get_feed_item("bm_keep")
            .expect("get")
            .expect("exists")
            .translated_text
            .is_some()
    );
    let snap = h.coordinator.translation_snapshot();
    assert_eq!((snap.completed, snap.total, snap.succeeded, snap.failed), (2, 2, 2, 0));
}

#[tokio::test]
async fn single_item_failure_skips_and_probe_failure_enters_5min_backoff() {
    let h = setup_harness(false, true).await;
    seed_untranslated_item(
        &h.db,
        "bad_1",
        "rss",
        false,
        true,
        0.9,
        "Broken Item FAIL_ME",
        "Detailed benchmark report for FAIL_ME.",
    );
    seed_untranslated_item(
        &h.db,
        "good_1",
        "rss",
        false,
        true,
        0.8,
        "Healthy Item",
        "Detailed benchmark report for healthy item.",
    );
    h.stub_state.set_fail_item_enabled(true);

    h.coordinator
        .submit_translation(TranslationTrigger::Manual)
        .await
        .expect("submit manual");
    wait_until("first pass done", Duration::from_secs(10), &h.events, || {
        h.coordinator.translation_snapshot().phase == ContentTranslationPhase::Done
    })
    .await;

    let snap = h.coordinator.translation_snapshot();
    assert_eq!((snap.succeeded, snap.failed), (1, 1));
    assert!(
        h.db.get_feed_item("good_1")
            .expect("get")
            .expect("exists")
            .translated_text
            .is_some()
    );
    assert!(
        h.db.get_feed_item("bad_1")
            .expect("get")
            .expect("exists")
            .translated_text
            .is_none()
    );
    assert!(
        translation_events(&h.events)
            .iter()
            .any(|ev| ev.stage == "tq_failed" && ev.level == "warn")
    );

    let tick_skip = h
        .coordinator
        .submit_translation(TranslationTrigger::SchedulerTick)
        .await
        .expect("scheduler tick");
    assert_eq!(tick_skip, TranslationSubmitResult { pending: 0, started: false });

    h.stub_state.set_fail_probe(true);
    let r_probe_fail = h
        .coordinator
        .submit_translation(TranslationTrigger::Manual)
        .await
        .expect("manual triggers probe fail");
    assert!(r_probe_fail.started);
    assert_eq!(r_probe_fail.pending, 1);

    wait_until("enters backoff", Duration::from_secs(10), &h.events, || {
        h.coordinator.translation_snapshot().phase == ContentTranslationPhase::Backoff
    })
    .await;
    let backoff_snap = h.coordinator.translation_snapshot();
    let until_str = backoff_snap.backoff_until.as_deref().expect("backoff_until");
    let until = chrono::DateTime::parse_from_rfc3339(until_str)
        .expect("rfc3339")
        .with_timezone(&chrono::Utc);
    let secs = (until - chrono::Utc::now()).num_seconds();
    assert!((270..=310).contains(&secs), "expected ~300s backoff, got {secs}s");
    assert_eq!(backoff_snap.remaining.rss_pool, 1);
    assert!(
        translation_events(&h.events)
            .iter()
            .any(|ev| ev.stage == "tq_backoff" && ev.level == "warn")
    );

    let tick_blocked = h
        .coordinator
        .submit_translation(TranslationTrigger::SchedulerTick)
        .await
        .expect("tick during backoff");
    assert!(!tick_blocked.started);
    assert_eq!(h.coordinator.translation_snapshot().phase, ContentTranslationPhase::Backoff);

    h.stub_state.set_fail_probe(false);
    h.stub_state.set_fail_item_enabled(false);
    h.free_translator.reset_cooldowns().await;
    let r_recover = h
        .coordinator
        .submit_translation(TranslationTrigger::Manual)
        .await
        .expect("manual recovers");
    assert!(r_recover.started);
    wait_until("recovered done", Duration::from_secs(10), &h.events, || {
        h.coordinator.translation_snapshot().phase == ContentTranslationPhase::Done
    })
    .await;
    assert!(
        h.db.get_feed_item("bad_1")
            .expect("get")
            .expect("exists")
            .translated_text
            .is_some()
    );
    let recovered = h.coordinator.translation_snapshot();
    assert_eq!((recovered.succeeded, recovered.failed), (1, 0));
}

#[tokio::test]
async fn pause_translation_clears_queue_blocks_scheduler_and_generation_fence_isolates_old_worker() {
    let h = setup_harness(false, true).await;
    seed_untranslated_item(
        &h.db,
        "old_inf",
        "rss",
        false,
        true,
        0.9,
        "Old Item GATE_PAUSE_OLD",
        "Detailed benchmark report for GATE_PAUSE_OLD.",
    );
    seed_untranslated_item(
        &h.db,
        "old_q",
        "rss",
        false,
        true,
        0.8,
        "Old Queued Item",
        "Detailed benchmark report for old queued item.",
    );
    h.stub_state.set_gate("GATE_PAUSE_OLD");

    h.coordinator
        .submit_translation(TranslationTrigger::Manual)
        .await
        .expect("submit manual");
    h.stub_state.wait_for_gate(Duration::from_secs(5)).await;

    let cleared = h.coordinator.pause_translation();
    assert_eq!(cleared, 2);
    let paused = h.coordinator.translation_snapshot();
    assert_eq!(paused.phase, ContentTranslationPhase::Paused);
    assert_eq!(paused.remaining.rss_pool, 0);
    assert!(
        translation_events(&h.events)
            .iter()
            .any(|ev| ev.stage == "tq_paused")
    );

    let tick_res = h
        .coordinator
        .submit_translation(TranslationTrigger::SchedulerTick)
        .await
        .expect("tick while paused");
    assert_eq!(tick_res, TranslationSubmitResult { pending: 0, started: false });
    assert_eq!(h.coordinator.translation_snapshot().phase, ContentTranslationPhase::Paused);

    seed_untranslated_item(
        &h.db,
        "new_ok",
        "twitter",
        false,
        true,
        0.9,
        "New Generation Item",
        "Detailed benchmark report for new generation item.",
    );
    let r_new = h
        .coordinator
        .submit_translation(TranslationTrigger::Collected(
            TranslationSource::ActiveSearch,
        ))
        .await
        .expect("collected clears pause");
    assert!(r_new.started);
    assert_eq!(r_new.pending, 1);

    wait_until("new gen done", Duration::from_secs(10), &h.events, || {
        h.coordinator.translation_snapshot().phase == ContentTranslationPhase::Done
    })
    .await;
    let new_done = h.coordinator.translation_snapshot();
    assert_eq!((new_done.completed, new_done.total, new_done.succeeded, new_done.failed), (1, 1, 1, 0));

    h.stub_state.release_gate();
    tokio::time::sleep(Duration::from_millis(80)).await;

    let after = h.coordinator.translation_snapshot();
    assert_eq!(after.phase, ContentTranslationPhase::Done);
    assert_eq!(after.run_id, new_done.run_id);
    assert_eq!((after.completed, after.total, after.succeeded, after.failed), (1, 1, 1, 0));
    assert!(
        h.db.get_feed_item("old_inf")
            .expect("get")
            .expect("exists")
            .translated_text
            .is_none()
    );
    assert!(
        h.db.get_feed_item("new_ok")
            .expect("get")
            .expect("exists")
            .translated_text
            .is_some()
    );
}

#[tokio::test]
async fn scan_fence_discards_results_when_paused_mid_scan() {
    let h = setup_harness(false, true).await;
    seed_untranslated_item(
        &h.db,
        "sf_1",
        "rss",
        false,
        true,
        0.9,
        "Scan Fence Item",
        "Detailed benchmark report for scan fence item.",
    );
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Barrier::new(2));
    h.coordinator
        .set_translation_scan_gate(Arc::clone(&entered), Arc::clone(&release));

    let coord = Arc::clone(&h.coordinator);
    let scan_task = tokio::spawn(async move {
        coord
            .submit_translation(TranslationTrigger::SchedulerTick)
            .await
    });

    tokio::time::timeout(Duration::from_secs(5), entered.notified())
        .await
        .expect("scan gate entered");
    h.coordinator.pause_translation();
    release.wait();

    let scan_res = scan_task.await.expect("join").expect("ok");
    assert_eq!(scan_res, TranslationSubmitResult { pending: 0, started: false });

    let snap = h.coordinator.translation_snapshot();
    assert_eq!(snap.phase, ContentTranslationPhase::Paused);
    assert_eq!(snap.total, 0);
    assert_eq!(snap.remaining.rss_pool, 0);
    assert!(
        !translation_events(&h.events)
            .iter()
            .any(|ev| ev.stage == "tq_enqueue")
    );
    assert_eq!(h.stub_state.deeplx_requests(), 0);
}

#[tokio::test]
async fn bookmark_reset_evicts_inflight_and_queued_bookmarks_synchronizing_totals() {
    let h = setup_harness(false, true).await;
    seed_untranslated_item_at(
        &h.db,
        "bm_inf",
        "twitter",
        true,
        false,
        0.5,
        "2026-12-26T12:00:00Z",
        "Bookmark Inflight GATE_BM_RESET",
        "Detailed benchmark report for GATE_BM_RESET.",
    );
    seed_untranslated_item_at(
        &h.db,
        "bm_q1",
        "twitter",
        true,
        false,
        0.5,
        "2026-12-26T11:00:00Z",
        "Bookmark Queued 1",
        "Detailed benchmark report for bookmark queued 1.",
    );
    seed_untranslated_item_at(
        &h.db,
        "bm_q2",
        "twitter",
        true,
        false,
        0.5,
        "2026-12-26T10:00:00Z",
        "Bookmark Queued 2",
        "Detailed benchmark report for bookmark queued 2.",
    );
    h.stub_state.set_gate("GATE_BM_RESET");

    let r1 = h
        .coordinator
        .submit_translation(TranslationTrigger::Manual)
        .await
        .expect("submit manual");
    assert_eq!(r1.pending, 3);
    h.stub_state.wait_for_gate(Duration::from_secs(5)).await;

    seed_untranslated_item(
        &h.db,
        "rss_after",
        "rss",
        false,
        false,
        0.1,
        "RSS After Reset",
        "Detailed benchmark report for RSS after reset.",
    );
    h.coordinator
        .submit_translation(TranslationTrigger::Collected(TranslationSource::Rss))
        .await
        .expect("submit rss");

    h.coordinator
        .start_bookmark_sync_background(SyncTrigger::Manual, true)
        .expect("bookmark reset should succeed while translation running");
    h.stub_state.release_gate();

    wait_until("translation and bookmark reset finish", Duration::from_secs(15), &h.events, || {
        h.coordinator.translation_snapshot().phase == ContentTranslationPhase::Done
            && !h.coordinator.is_bookmark_sync_running()
    })
    .await;

    for id in ["bm_inf", "bm_q1", "bm_q2"] {
        assert!(h.db.get_feed_item(id).expect("get").is_none(), "{id} should stay deleted");
    }
    assert!(
        h.db.get_feed_item("rss_after")
            .expect("get")
            .expect("exists")
            .translated_text
            .is_some()
    );
    let snap = h.coordinator.translation_snapshot();
    assert_eq!(snap.completed, snap.total);
    assert_eq!((snap.completed, snap.total, snap.succeeded, snap.failed), (1, 1, 1, 0));
}

#[tokio::test]
async fn stop_scheduler_and_storage_migration_cancel_all_and_reject_submits() {
    let h = setup_harness(false, true).await;
    seed_untranslated_item(
        &h.db,
        "st_1",
        "rss",
        false,
        true,
        0.9,
        "Stop Item GATE_STOP",
        "Detailed benchmark report for GATE_STOP.",
    );
    seed_untranslated_item(
        &h.db,
        "st_2",
        "rss",
        false,
        true,
        0.8,
        "Stop Queued",
        "Detailed benchmark report for stop queued.",
    );
    h.stub_state.set_gate("GATE_STOP");

    h.coordinator
        .submit_translation(TranslationTrigger::Manual)
        .await
        .expect("submit manual");
    h.stub_state.wait_for_gate(Duration::from_secs(5)).await;

    h.coordinator.stop_scheduler();
    h.stub_state.release_gate();
    tokio::time::sleep(Duration::from_millis(50)).await;

    let snap = h.coordinator.translation_snapshot();
    assert_eq!(snap.phase, ContentTranslationPhase::Idle);
    assert_eq!(snap.remaining.rss_pool, 0);
    assert!(
        translation_events(&h.events)
            .iter()
            .any(|ev| ev.stage == "tq_cancelled")
    );
    assert!(
        h.db.get_feed_item("st_1")
            .expect("get")
            .expect("exists")
            .translated_text
            .is_none()
    );

    let _mig = h
        .coordinator
        .try_acquire_storage_migration()
        .expect("acquire migration");
    assert!(
        h.coordinator
            .submit_translation(TranslationTrigger::Manual)
            .await
            .is_err()
    );
    assert!(
        h.coordinator
            .submit_translation(TranslationTrigger::Startup)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn background_translation_makes_zero_primary_llm_requests() {
    let h = setup_harness(false, true).await;
    seed_untranslated_item(
        &h.db,
        "z_p0",
        "twitter",
        false,
        true,
        0.9,
        "Zero LLM P0",
        "Detailed benchmark report for zero LLM P0.",
    );
    seed_untranslated_item(
        &h.db,
        "z_p1",
        "rss",
        false,
        true,
        0.8,
        "Zero LLM P1",
        "Detailed benchmark report for zero LLM P1.",
    );
    seed_untranslated_item(
        &h.db,
        "z_p2",
        "twitter",
        true,
        false,
        0.5,
        "Zero LLM P2",
        "Detailed benchmark report for zero LLM P2.",
    );
    seed_untranslated_item(
        &h.db,
        "z_p3",
        "rss",
        false,
        false,
        0.1,
        "Zero LLM P3",
        "Detailed benchmark report for zero LLM P3.",
    );

    h.coordinator
        .submit_translation(TranslationTrigger::Manual)
        .await
        .expect("submit manual");
    wait_until("all 4 tiers done", Duration::from_secs(10), &h.events, || {
        h.coordinator.translation_snapshot().phase == ContentTranslationPhase::Done
    })
    .await;

    for id in ["z_p0", "z_p1", "z_p2", "z_p3"] {
        assert!(
            h.db.get_feed_item(id)
                .expect("get")
                .expect("exists")
                .translated_text
                .is_some(),
            "{id} should be translated"
        );
    }
    let snap = h.coordinator.translation_snapshot();
    assert_eq!((snap.succeeded, snap.failed), (4, 0));
    assert_eq!(h.stub_state.llm_requests(), 0);
}

#[tokio::test]
async fn cold_start_bookmark_sync_skips_inline_translation_and_defers_to_queue() {
    let h = setup_harness(false, true).await;
    seed_untranslated_item(
        &h.db,
        "bm_cold",
        "twitter",
        true,
        false,
        0.5,
        "Cold Start Bookmark",
        "Detailed benchmark report for cold start bookmark.",
    );

    let (tx, mut rx) = tokio::sync::mpsc::channel::<SyncProgress>(32);
    let _ = h
        .coordinator
        .cold_start_service()
        .sync_bookmarks_for_interests_with_progress(&["twitter".to_owned()], 5, Some(tx))
        .await
        .expect("cold start bookmark sync");

    let mut messages = Vec::new();
    while let Ok(p) = rx.try_recv() {
        messages.push(p.message);
    }
    assert!(
        messages.iter().all(|m| !m.contains("正在翻译英文收藏")),
        "inline bookmark translation progress must be gone: {messages:#?}"
    );
    let before = h.db.get_feed_item("bm_cold").expect("get").expect("exists");
    assert!(before.translated_title.is_none());
    assert!(before.translated_text.is_none());
    assert_eq!(h.stub_state.deeplx_requests(), 0);

    h.coordinator
        .submit_translation(TranslationTrigger::Collected(TranslationSource::Bookmarks))
        .await
        .expect("defer to queue");
    wait_until("bookmark translated by queue", Duration::from_secs(10), &h.events, || {
        h.coordinator.translation_snapshot().phase == ContentTranslationPhase::Done
    })
    .await;

    let after = h.db.get_feed_item("bm_cold").expect("get").expect("exists");
    assert!(after.translated_text.is_some());
    assert_eq!(h.stub_state.llm_requests(), 0);
}

#[tokio::test]
async fn non_preempted_unit_and_silent_phase_reset_emit_status_snapshots() {
    let h = setup_harness(false, true).await;
    seed_untranslated_item(
        &h.db,
        "live_1",
        "rss",
        false,
        true,
        0.9,
        "Live Title Snapshot",
        "Detailed benchmark report for live title snapshot.",
    );

    h.coordinator
        .submit_translation(TranslationTrigger::Manual)
        .await
        .expect("submit manual");
    wait_until("live snapshot done", Duration::from_secs(10), &h.events, || {
        h.coordinator.translation_snapshot().phase == ContentTranslationPhase::Done
    })
    .await;

    let evs = translation_events(&h.events);
    assert!(
        evs.iter().all(|ev| !ev.stage.is_empty() && !ev.detail.is_empty()),
        "every progress event must carry a valid stage and detail per §11: {evs:#?}"
    );
    assert!(
        evs.iter().any(|ev| {
            ev.stage == "tq_start"
                && ev.status.active_tier.is_some()
                && ev.status.current_title
                    .as_deref()
                    .is_some_and(|title| title.contains("Live Title Snapshot"))
        }),
        "expected unit-start tq_start snapshot with active_tier and current_title: {evs:#?}"
    );
    for pair in evs.windows(2) {
        assert!(
            pair[1].status.seq >= pair[0].status.seq,
            "status seq must be monotonic: {} -> {}",
            pair[0].status.seq,
            pair[1].status.seq
        );
    }

    h.coordinator.pause_translation();
    let after_pause_len = translation_events(&h.events).len();
    assert_eq!(
        h.coordinator.translation_snapshot().phase,
        ContentTranslationPhase::Paused
    );

    h.coordinator
        .submit_translation(TranslationTrigger::FreeServiceRecovered)
        .await
        .expect("recover with no pending items");

    let post = &translation_events(&h.events)[after_pause_len..];
    assert!(
        post.iter().any(|ev| {
            ev.stage == "tq_idle"
                && !ev.detail.is_empty()
                && ev.status.phase == ContentTranslationPhase::Idle
        }),
        "expected tq_idle snapshot after Paused -> Idle reset: {post:#?}"
    );
    assert_eq!(
        h.coordinator.translation_snapshot().phase,
        ContentTranslationPhase::Idle
    );
}

#[tokio::test]
async fn evict_during_scan_drops_only_evicted_source_and_startup_clears_stats() {
    let h = setup_harness(false, true).await;
    seed_untranslated_item(
        &h.db,
        "ev_rss_1",
        "rss",
        false,
        true,
        0.9,
        "RSS Evict During Scan",
        "Detailed benchmark report for RSS evict during scan.",
    );
    seed_untranslated_item(
        &h.db,
        "ev_as_1",
        "twitter",
        false,
        true,
        0.9,
        "AS Keep During RSS Evict",
        "Detailed benchmark report for AS keep during RSS evict.",
    );

    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(std::sync::Barrier::new(2));
    h.coordinator
        .set_translation_scan_gate(Arc::clone(&entered), Arc::clone(&release));
    let coord_clone = Arc::clone(&h.coordinator);
    let submit_task = tokio::spawn(async move {
        coord_clone
            .submit_translation(TranslationTrigger::Manual)
            .await
    });

    entered.notified().await;
    // Evict ONLY RSS while scan holds both RSS and ActiveSearch entries.
    h.coordinator
        .evict_translation_source(TranslationSource::Rss);
    h.db.clear_fetched_rss_items().expect("clear rss");
    release.wait();

    submit_task.await.expect("join").expect("submit");
    wait_until("AS translated after RSS evict", Duration::from_secs(10), &h.events, || {
        h.coordinator.translation_snapshot().phase == ContentTranslationPhase::Done
    })
    .await;

    let done_snap = h.coordinator.translation_snapshot();
    assert_eq!((done_snap.completed, done_snap.total, done_snap.succeeded), (1, 1, 1));
    assert!(
        h.db.get_feed_item("ev_as_1")
            .unwrap()
            .unwrap()
            .translated_text
            .is_some()
    );

    // Startup on an empty DB must reset previous RunStats to 0/0.
    h.coordinator
        .submit_translation(TranslationTrigger::Startup)
        .await
        .expect("startup reset");
    let reset_snap = h.coordinator.translation_snapshot();
    assert_eq!(reset_snap.phase, ContentTranslationPhase::Idle);
    assert_eq!(
        (
            reset_snap.completed,
            reset_snap.total,
            reset_snap.succeeded,
            reset_snap.failed
        ),
        (0, 0, 0, 0)
    );
    assert!(reset_snap.seq > done_snap.seq);
}

#[tokio::test]
async fn pause_flushes_pending_feed_refresh_and_probe_failure_emits_tq_probe() {
    let h = setup_harness(false, true).await;
    seed_untranslated_item(
        &h.db,
        "pf_1",
        "rss",
        false,
        true,
        0.9,
        "Pause Flush First",
        "Detailed benchmark report for pause flush first.",
    );
    seed_untranslated_item(
        &h.db,
        "pf_2",
        "rss",
        false,
        true,
        0.5,
        "Pause Flush Second GATE_PF2",
        "Detailed benchmark report for GATE_PF2.",
    );
    h.stub_state.set_gate("GATE_PF2");

    h.coordinator
        .submit_translation(TranslationTrigger::Manual)
        .await
        .expect("submit manual");
    h.stub_state.wait_for_gate(Duration::from_secs(5)).await;

    // 1 item already persisted (<5 items, <3s); pausing must flush FeedTitlesTranslated.
    h.coordinator.pause_translation();
    h.stub_state.release_gate();

    let events = h.events.events();
    assert!(
        events
            .iter()
            .any(|ev| matches!(ev, HostEventMessage::FeedTitlesTranslated)),
        "pause must flush FeedTitlesTranslated for already-written items"
    );

    // Probe failure must emit tq_probe (warn) before tq_backoff.
    let h_fail = setup_harness(false, true).await;
    seed_untranslated_item(
        &h_fail.db,
        "pr_fail_1",
        "rss",
        false,
        true,
        0.9,
        "Probe Failure Item",
        "Detailed benchmark report for probe failure.",
    );
    h_fail.stub_state.set_fail_probe(true);
    h_fail
        .coordinator
        .submit_translation(TranslationTrigger::Manual)
        .await
        .expect("submit");
    wait_until("backoff after probe fail", Duration::from_secs(10), &h_fail.events, || {
        h_fail.coordinator.translation_snapshot().phase == ContentTranslationPhase::Backoff
    })
    .await;
    let fail_evs = translation_events(&h_fail.events);
    let probe_pos = fail_evs
        .iter()
        .position(|ev| ev.stage == "tq_probe" && ev.level == "warn");
    let backoff_pos = fail_evs.iter().position(|ev| ev.stage == "tq_backoff");
    assert!(
        matches!((probe_pos, backoff_pos), (Some(p), Some(b)) if p < b),
        "expected warn tq_probe before tq_backoff: {fail_evs:#?}"
    );
}

#[tokio::test]
async fn non_consecutive_failures_with_skipped_unit_do_not_trigger_reprobe() {
    let h = setup_harness(false, true).await;
    // Order by rank_score descending: fail_1, fail_2, skip_3 (deleted before worker reads it), fail_4.
    seed_untranslated_item(
        &h.db,
        "nc_fail_1",
        "rss",
        false,
        true,
        0.9,
        "FAIL_ME_1",
        "Detailed benchmark report FAIL_ME_1.",
    );
    seed_untranslated_item(
        &h.db,
        "nc_fail_2",
        "rss",
        false,
        true,
        0.8,
        "FAIL_ME_2",
        "Detailed benchmark report FAIL_ME_2.",
    );
    seed_untranslated_item(
        &h.db,
        "nc_skip_3",
        "rss",
        false,
        true,
        0.7,
        "SKIP_ME_3",
        "Detailed benchmark report SKIP_ME_3.",
    );
    seed_untranslated_item(
        &h.db,
        "nc_fail_4",
        "rss",
        false,
        true,
        0.6,
        "FAIL_ME_4",
        "Detailed benchmark report FAIL_ME_4.",
    );
    h.stub_state.set_fail_item_enabled(true);
    h.stub_state.set_gate("FAIL_ME_2");

    h.coordinator
        .submit_translation(TranslationTrigger::Manual)
        .await
        .expect("submit");
    h.stub_state.wait_for_gate(Duration::from_secs(5)).await;
    // Mark nc_skip_3 already translated while nc_fail_2 is in flight so unit #3 is all-Skipped.
    h.db.update_feed_item_translation(
        "nc_skip_3",
        "Detailed benchmark report SKIP_ME_3.",
        Some("跳过标题"),
        "跳过正文",
    )
    .unwrap();
    h.stub_state.release_gate();

    wait_until("done without reprobe", Duration::from_secs(10), &h.events, || {
        h.coordinator.translation_snapshot().phase == ContentTranslationPhase::Done
    })
    .await;

    let probe_count = translation_events(&h.events)
        .into_iter()
        .filter(|ev| ev.stage == "tq_probe")
        .count();
    assert_eq!(
        probe_count, 1,
        "all-Skipped unit between failures must reset consecutive failure streak (only initial probe expected)"
    );
}

#[tokio::test]
async fn pause_then_immediate_manual_restart_while_old_unit_gated_completes_cleanly() {
    let h = setup_harness(false, true).await;
    seed_untranslated_item(
        &h.db,
        "pm_1",
        "rss",
        false,
        true,
        0.9,
        "Pause Manual Item GATE_PM1",
        "Detailed benchmark report for GATE_PM1.",
    );
    h.stub_state.set_gate("GATE_PM1");

    h.coordinator
        .submit_translation(TranslationTrigger::Manual)
        .await
        .expect("initial manual submit");
    h.stub_state.wait_for_gate(Duration::from_secs(5)).await;

    // Pause while old worker is blocked inside GATE_PM1, then clear gate token for new run
    // (keep old request parked via release_gate later? Here we immediately release after
    // observing old worker was cancelled, or switch gate token so new run proceeds freely).
    h.coordinator.pause_translation();
    // Clear gate match for the new run while old request is still parked on gate_release!
    *h.stub_state.gate_token.lock().unwrap() = None;

    let res = h
        .coordinator
        .submit_translation(TranslationTrigger::Manual)
        .await
        .expect("immediate manual restart");
    assert!(res.started);
    wait_until("manual restart completes", Duration::from_secs(10), &h.events, || {
        h.coordinator.translation_snapshot().phase == ContentTranslationPhase::Done
    })
    .await;

    let done_snap = h.coordinator.translation_snapshot();
    assert_eq!((done_snap.succeeded, done_snap.failed), (1, 0));
    let translated_after_new = h
        .db
        .get_feed_item("pm_1")
        .unwrap()
        .unwrap()
        .translated_text
        .clone();
    assert!(translated_after_new.is_some());

    // Now unblock the stale gated request from the previous generation and verify zero clobber.
    h.stub_state.release_gate();
    tokio::time::sleep(Duration::from_millis(60)).await;
    let after_stale = h.coordinator.translation_snapshot();
    assert_eq!(after_stale.phase, ContentTranslationPhase::Done);
    assert_eq!(after_stale.seq, done_snap.seq);
    assert_eq!(
        h.db.get_feed_item("pm_1").unwrap().unwrap().translated_text,
        translated_after_new
    );
}

#[tokio::test]
async fn reread_upgrades_title_only_to_body_backoff_recovery_emits_running_and_migration_guard_cancels() {
    let h = setup_harness(false, true).await;
    seed_untranslated_item(
        &h.db,
        "up_1",
        "rss",
        false,
        true,
        0.9,
        "First Gated Item GATE_UP1",
        "Detailed benchmark report for GATE_UP1.",
    );
    // Seed #2 initially as title-only (empty raw_text).
    seed_untranslated_item(
        &h.db,
        "up_2",
        "rss",
        false,
        true,
        0.5,
        "Upgraded Title Only Entry",
        "",
    );
    h.stub_state.set_gate("GATE_UP1");
    h.coordinator
        .submit_translation(TranslationTrigger::Manual)
        .await
        .expect("submit");
    h.stub_state.wait_for_gate(Duration::from_secs(5)).await;

    // Populate foreign full body for up_2 while it is still queued as title_only.
    h.db.upgrade_feed_item_full_text_if_longer(
        "up_2",
        "Detailed newly fetched English article body that must now be translated completely.",
    )
    .expect("upgrade full text");
    h.stub_state.release_gate();

    wait_until("upgraded item done", Duration::from_secs(10), &h.events, || {
        h.coordinator.translation_snapshot().phase == ContentTranslationPhase::Done
    })
    .await;
    let up2 = h.db.get_feed_item("up_2").unwrap().unwrap();
    assert!(up2.translated_title.is_some(), "up_2 title should be translated");
    assert!(
        up2.translated_text.is_some(),
        "up_2 body upgraded while queued must also be translated on reread"
    );

    // Part B: Backoff recovery with already-queued item must immediately emit a Running snapshot.
    seed_untranslated_item(
        &h.db,
        "bo_1",
        "rss",
        false,
        true,
        0.9,
        "Backoff Recovery Item",
        "Detailed benchmark report for backoff recovery.",
    );
    h.stub_state.set_fail_probe(true);
    h.coordinator
        .submit_translation(TranslationTrigger::Manual)
        .await
        .expect("trigger backoff");
    wait_until("entered backoff", Duration::from_secs(10), &h.events, || {
        h.coordinator.translation_snapshot().phase == ContentTranslationPhase::Backoff
    })
    .await;

    let before_recover = translation_events(&h.events).len();
    h.stub_state.set_fail_probe(false);
    h.stub_state.set_gate("Hello");
    let rec = h
        .coordinator
        .submit_translation(TranslationTrigger::Manual)
        .await
        .expect("manual recover from backoff");
    assert!(rec.started);
    // Even while probe is blocked on gate, Running snapshot must already have been emitted!
    let immediate = &translation_events(&h.events)[before_recover..];
    assert!(
        immediate
            .iter()
            .any(|ev| ev.status.phase == ContentTranslationPhase::Running),
        "expected immediate Running snapshot when recovering from Backoff: {immediate:#?}"
    );
    // Part C: Acquiring try_acquire_storage_migration directly immediately cancels the active worker.
    let _mig = h
        .coordinator
        .try_acquire_storage_migration()
        .expect("acquire migration guard");
    h.stub_state.release_gate();
    let after_mig = &translation_events(&h.events)[before_recover..];
    assert!(
        after_mig.iter().any(|ev| ev.stage == "tq_cancelled"),
        "try_acquire_storage_migration must immediately emit tq_cancelled: {after_mig:#?}"
    );
    assert_eq!(
        h.coordinator.translation_snapshot().phase,
        ContentTranslationPhase::Idle
    );
}

#[tokio::test]
async fn clear_rss_and_active_search_tracks_enforce_guards_clear_logs_and_emit_host_event() {
    use ideadig_core::NewFeedItem;

    let h = setup_harness(false, true).await;
    h.db.upsert_feed_item(&NewFeedItem {
        external_id: "rss_clear_1".to_owned(),
        canonical_url: "https://example.com/rss-clear-1".to_owned(),
        title: "RSS item".to_owned(),
        platform: "rss".to_owned(),
        raw_text: "body".to_owned(),
        full_text_fetched: true,
        is_recommended: Some(true),
        rank_score: 0.5,
        ..Default::default()
    })
    .expect("seed rss");
    h.db.upsert_feed_item(&NewFeedItem {
        external_id: "as_clear_1".to_owned(),
        canonical_url: "https://example.com/as-clear-1".to_owned(),
        title: "Active search item".to_owned(),
        platform: "hn".to_owned(),
        raw_text: "body".to_owned(),
        full_text_fetched: true,
        is_recommended: Some(true),
        rank_score: 0.5,
        ..Default::default()
    })
    .expect("seed active search");

    let rss_dir = h.paths.rss_dir();
    std::fs::create_dir_all(&rss_dir).expect("create rss dir");
    std::fs::write(rss_dir.join("stale.xml"), "<rss/>").expect("write stale xml");

    // Busy rejection via RAII track guard (no leaked status Mutex handles).
    {
        let _guard = h
            .coordinator
            .try_acquire_track_for_test(SyncTrack::Rss)
            .expect("acquire rss track guard");
        assert!(h.coordinator.clear_rss_track().is_err());
    }
    {
        let _guard = h
            .coordinator
            .try_acquire_track_for_test(SyncTrack::ActiveSearch)
            .expect("acquire active search track guard");
        assert!(h.coordinator.clear_active_search_track().is_err());
    }

    // Storage migration rejection.
    {
        let _mig = h
            .coordinator
            .try_acquire_storage_migration()
            .expect("acquire migration guard");
        assert!(h.coordinator.clear_rss_track().is_err());
        assert!(h.coordinator.clear_active_search_track().is_err());
    }

    // Successful clear emits HostEventMessage::RssFeedCleared and clears dir/logs.
    h.events.clear();
    let rss_res = h.coordinator.clear_rss_track().expect("clear_rss_track");
    assert_eq!(rss_res.deleted_items, 1);
    assert!(!rss_dir.join("stale.xml").exists());
    assert!(h.events.events().contains(&HostEventMessage::RssFeedCleared));

    h.events.clear();
    let as_deleted = h
        .coordinator
        .clear_active_search_track()
        .expect("clear_active_search_track");
    assert_eq!(as_deleted, 1);
    assert!(h.events.events().contains(&HostEventMessage::RssFeedCleared));
}
