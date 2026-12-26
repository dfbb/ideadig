//! Headless integration tests for the `HostEvent` port seam and `TaskCoordinator` (C7a).
//!
//! Runs completely without a Tauri window using `MemoryHostEventAdapter`, a lightweight
//! deterministic 256-dim `TextEncoder`, temporary SQLite/app directories, and a local
//! `tokio::net::TcpListener` HTTP stub driving real `LlmClient` and `RssConnector` traffic.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use ideadig_connectors::{RssConnector, SocialConnector};
use ideadig_core::{
    AppPaths, ColdStartService, ContentProfileCatalog, DailySyncService, Database, Direction,
    FeedPoolAndFeedback, INTEREST_EMBED_DIM, InterestDomain, InterestNode, InterestsConfig,
    LlmClient, LocalInterestModel, RecommenderPipeline, Settings, SyncTrigger,
    TextEncoder, WikiStore, save_interests, save_settings,
};
use ideadig_desktop_lib::host_event::{
    HostEvent, HostEventMessage, HostJobKind, InterestGenEventKind, InterestGenerationPayload,
    MemoryHostEventAdapter, SyncTrack,
};
use ideadig_desktop_lib::task_coordinator::{
    CoordinatorServices, CoordinatorTaskKind, InterestGenTrigger, TaskCoordinator,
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
    let resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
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
            .build()
            .expect("build test FreeTranslator"),
    );

    let events = MemoryHostEventAdapter::new();
    let coordinator = Arc::new(TaskCoordinator::new(
        CoordinatorServices {
            paths: paths.clone(),
            resource_dir: None,
            db: Arc::clone(&db),
            wiki_store,
            social,
            rss,
            llm,
            free_translator,
            wiki_updater,
            interest_model: model,
            profile_catalog: catalog,
            interest_domain: domain,
            feed_pool,
            recommender_pipeline: pipeline,
            daily_sync,
            cold_start,
        },
        Arc::new(events.clone()),
    ));

    TestHarness {
        _dir: dir,
        paths,
        db,
        events,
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
        enabled: true,
        last_sync_at: None,
        last_error: None,
    })
    .expect("upsert rss source");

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
        enabled: true,
        last_sync_at: None,
        last_error: None,
    })
    .expect("upsert rss source");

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
        enabled: true,
        last_sync_at: None,
        last_error: None,
    })
    .expect("upsert rss source");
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
