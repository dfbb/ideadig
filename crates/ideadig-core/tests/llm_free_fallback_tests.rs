//! Offline integration tests for `LlmClient` free LLM fallback, direct mode,
//! permit release, backoff guardrails, privacy isolation, degraded notices,
//! and pre/post-first-chunk streaming failover.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::post;
use axum::{Json, Router};
use free_llm::{
    BoxFuture, DiscoveredEndpoint, DiscoveryLoadResult, DiscoveryStore, FreeLlmClient,
    FreeLlmConfig, HttpError, HttpRequest, HttpResponse, HttpTransport, InMemoryHealthStore,
    PersistedDiscovery,
};
use futures_util::stream;
use ideadig_core::{
    AgentFreeRoute, AgentTierEndpoint, ChatMessage, ConcurrencyBackoff,
    DEFAULT_OPENROUTER_BASE_URL, DEGRADED_LLM_NOTICE_KEY, LlmClient, LlmConcurrencyLimiter,
    LlmRoutingPlan, LocalGpuPriorityLimiter, LocalModelHealthRegistry, SecretStore, Settings,
    take_degraded_llm_notice, take_total_llm_failure,
};
use serde_json::{Value, json};
use tokio::sync::Notify;

static GLOBAL_NOTICE_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn http_from_bytes(status: u16, content_type: &str, body: Vec<u8>) -> HttpResponse {
    let mut headers = HashMap::new();
    headers.insert("content-type".to_owned(), content_type.to_owned());
    HttpResponse {
        status,
        headers,
        body: Box::pin(stream::once(async move { Ok(body) })),
    }
}

fn json_ok_response(content: &str) -> HttpResponse {
    let body = serde_json::to_vec(&json!({
        "choices": [{
            "message": { "role": "assistant", "content": content },
            "finish_reason": "stop"
        }]
    }))
    .expect("serialize ok body");
    http_from_bytes(200, "application/json", body)
}

fn sse_http_response(chunks: Vec<Result<Vec<u8>, HttpError>>) -> HttpResponse {
    let mut headers = HashMap::new();
    headers.insert("content-type".to_owned(), "text/event-stream".to_owned());
    HttpResponse {
        status: 200,
        headers,
        body: Box::pin(stream::iter(chunks)),
    }
}

struct SeededDiscoveryStore(PersistedDiscovery);

impl DiscoveryStore for SeededDiscoveryStore {
    fn load<'a>(&'a self) -> BoxFuture<'a, DiscoveryLoadResult> {
        let snap = self.0.clone();
        Box::pin(async move { DiscoveryLoadResult::Loaded(snap) })
    }

    fn save_immediate<'a>(&'a self, _snapshot: PersistedDiscovery) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }

    fn rebind_path(&self, _new_path: PathBuf) {}
}

#[derive(Clone)]
struct RecordingTransport {
    urls: Arc<Mutex<Vec<String>>>,
    handler:
        Arc<dyn Fn(HttpRequest) -> BoxFuture<'static, Result<HttpResponse, HttpError>> + Send + Sync>,
}

impl RecordingTransport {
    fn ok(reply: &'static str) -> Self {
        Self::with_handler(move |_req| {
            let reply = reply.to_owned();
            Box::pin(async move { Ok(json_ok_response(&reply)) })
        })
    }

    fn status(code: u16, body: &'static str) -> Self {
        Self::with_handler(move |_req| {
            let raw = body.as_bytes().to_vec();
            Box::pin(async move { Ok(http_from_bytes(code, "application/json", raw)) })
        })
    }

    fn with_handler<F>(handler: F) -> Self
    where
        F: Fn(HttpRequest) -> BoxFuture<'static, Result<HttpResponse, HttpError>>
            + Send
            + Sync
            + 'static,
    {
        Self {
            urls: Arc::new(Mutex::new(Vec::new())),
            handler: Arc::new(handler),
        }
    }

    fn calls(&self) -> Vec<String> {
        self.urls.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }
}

impl HttpTransport for RecordingTransport {
    fn execute<'a>(&'a self, req: HttpRequest) -> BoxFuture<'a, Result<HttpResponse, HttpError>> {
        self.urls
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(req.url.clone());
        (self.handler)(req)
    }
}

fn build_free_client(
    transport: RecordingTransport,
    discovery_transport: RecordingTransport,
    discovered: Vec<DiscoveredEndpoint>,
    enabled: bool,
) -> Arc<FreeLlmClient> {
    let cfg = FreeLlmConfig {
        enabled,
        auto_discover: false,
        cache_dir: None,
        transient_cooldown_base: Duration::from_secs(60),
        default_attempt_timeout_cap: Duration::from_secs(5),
        ..FreeLlmConfig::default()
    };
    let disc_store = SeededDiscoveryStore(PersistedDiscovery {
        etag: None,
        last_checked_ms: 1,
        endpoints: discovered,
    });
    Arc::new(
        FreeLlmClient::builder()
            .config(cfg)
            .transport(Arc::new(transport))
            .discovery_transport(Arc::new(discovery_transport))
            .health_store(Arc::new(InMemoryHealthStore))
            .discovery_store(Arc::new(disc_store))
            .build()
            .expect("build FreeLlmClient"),
    )
}

fn clear_global_notices() {
    let _ = take_degraded_llm_notice();
    let _ = take_total_llm_failure();
}

#[tokio::test]
async fn keyless_client_is_usable_skips_cloud_and_respects_reconfigured_enabled_flag() {
    let _guard = GLOBAL_NOTICE_TEST_LOCK.lock().await;
    clear_global_notices();

    let free_transport = RecordingTransport::ok("FREE_OK");
    let disc_transport = RecordingTransport::ok("DISC_UNUSED");
    let free = build_free_client(free_transport.clone(), disc_transport, Vec::new(), true);

    let client = LlmClient::new(DEFAULT_OPENROUTER_BASE_URL, "", "anthropic/claude-sonnet-4")
        .expect("llm client")
        .with_free_llm(Arc::clone(&free));
    assert_eq!(DEGRADED_LLM_NOTICE_KEY, "model_degraded_to_free");
    assert!(client.is_usable());

    let direct = client.without_free_fallback();
    assert!(!direct.is_usable());

    let started = std::time::Instant::now();
    let out = client
        .chat_text("sys", "hello")
        .await
        .expect("free fallback reply");
    assert_eq!(out, "FREE_OK");
    assert!(started.elapsed() < Duration::from_secs(2));
    assert!(!free_transport.calls().is_empty());
    assert!(
        take_degraded_llm_notice().is_none(),
        "keyless default must not emit degraded notice"
    );
    assert!(take_total_llm_failure().is_none());

    // Live reconfigure(enabled = false) updates is_usable() immediately and skips cloud/free.
    let call_count_before = free_transport.calls().len();
    free.reconfigure(FreeLlmConfig {
        enabled: false,
        auto_discover: false,
        ..FreeLlmConfig::default()
    });
    assert!(!client.is_usable());
    let err = client
        .chat_text("sys", "hello")
        .await
        .expect_err("disabled free llm without primary must fail");
    assert_eq!(err.to_string(), "LLM error: free_llm_disabled");
    assert_eq!(free_transport.calls().len(), call_count_before);
}

#[tokio::test]
async fn three_tier_failover_and_sanitized_degraded_and_total_failure_notices() {
    let _guard = GLOBAL_NOTICE_TEST_LOCK.lock().await;
    clear_global_notices();

    let secret_body = format!("UPSTREAM_SECRET_MARKER_{}", "x".repeat(380));
    let secret_for_cloud = secret_body.clone();

    let local_up = Arc::new(AtomicBool::new(true));
    let local_hits = Arc::new(AtomicUsize::new(0));
    let cloud_up = Arc::new(AtomicBool::new(true));
    let cloud_hits = Arc::new(AtomicUsize::new(0));

    let local_app = Router::new()
        .route(
            "/chat/completions",
            post({
                let up = Arc::clone(&local_up);
                let hits = Arc::clone(&local_hits);
                move || {
                    let up = Arc::clone(&up);
                    let hits = Arc::clone(&hits);
                    async move {
                        hits.fetch_add(1, Ordering::SeqCst);
                        if up.load(Ordering::SeqCst) {
                            (
                                StatusCode::OK,
                                Json(json!({
                                    "choices": [{
                                        "message": { "role": "assistant", "content": "LOCAL_OK" }
                                    }]
                                })),
                            )
                        } else {
                            (
                                StatusCode::INTERNAL_SERVER_ERROR,
                                Json(json!({ "error": "LOCAL_SECRET_ERR_BODY" })),
                            )
                        }
                    }
                }
            }),
        );
    let cloud_app = Router::new().route(
        "/chat/completions",
        post({
            let up = Arc::clone(&cloud_up);
            let hits = Arc::clone(&cloud_hits);
            let secret = secret_for_cloud;
            move || {
                let up = Arc::clone(&up);
                let hits = Arc::clone(&hits);
                let secret = secret.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    if up.load(Ordering::SeqCst) {
                        (
                            StatusCode::OK,
                            Json(json!({
                                "choices": [{
                                    "message": { "role": "assistant", "content": "CLOUD_OK" }
                                }]
                            })),
                        )
                    } else {
                        (
                            StatusCode::UNAUTHORIZED,
                            Json(json!({ "error": secret })),
                        )
                    }
                }
            }
        }),
    );

    let local_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind local");
    let local_addr = local_listener.local_addr().expect("local addr");
    let local_srv = tokio::spawn(async move {
        let _ = axum::serve(local_listener, local_app).await;
    });

    let cloud_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind cloud");
    let cloud_addr = cloud_listener.local_addr().expect("cloud addr");
    let cloud_srv = tokio::spawn(async move {
        let _ = axum::serve(cloud_listener, cloud_app).await;
    });

    let free_transport = RecordingTransport::ok("FREE_TAKEOVER");
    let free = build_free_client(
        free_transport.clone(),
        RecordingTransport::ok("DISC"),
        Vec::new(),
        true,
    );
    let registry = LocalModelHealthRegistry::new();
    let client = LlmClient::new(format!("http://{cloud_addr}"), "cloud-key", "cloud-model")
        .expect("cloud client")
        .with_local_primary(
            format!("http://{local_addr}"),
            "local-key",
            "local-model",
            registry.llm.clone(),
        )
        .expect("local primary")
        .with_free_llm(Arc::clone(&free));

    // Tier 1: healthy local wins.
    assert_eq!(client.chat_text("s", "u").await.expect("local"), "LOCAL_OK");
    assert_eq!(local_hits.load(Ordering::SeqCst), 1);
    assert_eq!(cloud_hits.load(Ordering::SeqCst), 0);
    assert!(free_transport.calls().is_empty());
    assert!(take_degraded_llm_notice().is_none());

    // Tier 2: local fails -> cloud succeeds (no degraded-to-free notice).
    local_up.store(false, Ordering::SeqCst);
    assert_eq!(client.chat_text("s", "u").await.expect("cloud"), "CLOUD_OK");
    assert_eq!(local_hits.load(Ordering::SeqCst), 2);
    assert_eq!(cloud_hits.load(Ordering::SeqCst), 1);
    assert!(free_transport.calls().is_empty());
    assert!(take_degraded_llm_notice().is_none());
    assert!(take_total_llm_failure().is_none());

    // Tier 3: cloud fails with 401 + 400-char secret body -> free succeeds + sanitized degraded notice.
    cloud_up.store(false, Ordering::SeqCst);
    assert_eq!(
        client.chat_text("s", "u").await.expect("free"),
        "FREE_TAKEOVER"
    );
    let notice = take_degraded_llm_notice().expect("degraded notice must be recorded");
    assert!(notice.contains("HTTP 401"), "expected status code in notice, got: {notice}");
    assert!(
        !notice.contains("UPSTREAM_SECRET_MARKER"),
        "degraded notice must never leak upstream error body: {notice}"
    );
    assert!(
        take_total_llm_failure().is_none(),
        "total failure slot must remain empty when free fallback succeeds"
    );

    // Local failed with NO cloud key -> 0ms skip cloud -> free succeeds + degraded notice.
    let local_only_free = RecordingTransport::ok("FREE_AFTER_LOCAL");
    let local_only_reg = LocalModelHealthRegistry::new();
    let local_only = LlmClient::new(DEFAULT_OPENROUTER_BASE_URL, "", "unused-cloud")
        .expect("local-only client")
        .with_local_primary(
            format!("http://{local_addr}"),
            "",
            "local-model",
            local_only_reg.llm.clone(),
        )
        .expect("local primary")
        .with_free_llm(build_free_client(
            local_only_free.clone(),
            RecordingTransport::ok("DISC"),
            Vec::new(),
            true,
        ));
    assert_eq!(
        local_only.chat_text("s", "u").await.expect("free after local"),
        "FREE_AFTER_LOCAL"
    );
    let local_notice = take_degraded_llm_notice().expect("local->free degraded notice");
    assert!(local_notice.contains("HTTP 500"), "got: {local_notice}");
    assert!(!local_notice.contains("LOCAL_SECRET_ERR_BODY"));
    assert!(!local_only.without_free_fallback().is_usable());

    // Direct handle strictly never touches free-llm even when primary fails.
    let direct_free_calls = free_transport.calls().len();
    let direct = client.without_free_fallback();
    assert!(direct.is_usable());
    let _ = direct
        .chat_text("s", "u")
        .await
        .expect_err("direct must fail when cloud is 401");
    assert_eq!(free_transport.calls().len(), direct_free_calls);
    clear_global_notices();

    // Primary AND free both fail -> total failure recorded with sanitized summary only.
    let failing_free = build_free_client(
        RecordingTransport::status(503, "FREE_SECRET_RAW_BODY"),
        RecordingTransport::status(503, "FREE_SECRET_RAW_BODY"),
        Vec::new(),
        true,
    );
    let all_fail = LlmClient::new(format!("http://{cloud_addr}"), "cloud-key", "cloud-model")
        .expect("all_fail client")
        .with_free_llm(failing_free);
    let err = all_fail
        .chat_text("s", "u")
        .await
        .expect_err("must fail when primary and free both fail");
    let total = take_total_llm_failure().expect("total failure must be recorded");
    assert!(total.contains("HTTP 401"), "got: {total}");
    assert!(total.contains("free_llm_exhausted"), "got: {total}");
    assert!(!total.contains("UPSTREAM_SECRET_MARKER"));
    assert!(!total.contains("FREE_SECRET_RAW_BODY"));
    assert!(!err.to_string().contains("UPSTREAM_SECRET_MARKER"));
    assert!(!err.to_string().contains("FREE_SECRET_RAW_BODY"));

    local_srv.abort();
    cloud_srv.abort();
}

#[tokio::test]
async fn releases_primary_permits_before_free_llm_and_prevents_backoff_loop_on_exhaustion() {
    let _guard = GLOBAL_NOTICE_TEST_LOCK.lock().await;
    clear_global_notices();

    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let free_transport = RecordingTransport::with_handler({
        let entered = Arc::clone(&entered);
        let release = Arc::clone(&release);
        move |_req| {
            let entered = Arc::clone(&entered);
            let release = Arc::clone(&release);
            Box::pin(async move {
                entered.notify_one();
                release.notified().await;
                Ok(json_ok_response("UNBLOCKED"))
            })
        }
    });
    let free = build_free_client(
        free_transport,
        RecordingTransport::ok("DISC"),
        Vec::new(),
        true,
    );

    // 1. Task-local HELD_LLM_PERMIT_SLOT (Remote limiter) released while free-llm blocks.
    let remote_limiter = LlmConcurrencyLimiter::new(8);
    let keyless = LlmClient::new(DEFAULT_OPENROUTER_BASE_URL, "", "unused")
        .expect("keyless")
        .with_concurrency_limiter(remote_limiter.clone())
        .with_free_llm(Arc::clone(&free));
    let remote_permit = keyless.acquire_concurrency_permit().await;
    assert_eq!(remote_limiter.in_flight(), 1);
    let keyless_task = {
        let c = keyless.clone();
        tokio::spawn(async move { LlmClient::run_with_permit(remote_permit, c.chat_text("s", "u")).await })
    };
    tokio::time::timeout(Duration::from_secs(2), entered.notified())
        .await
        .expect("entered free-llm");
    assert_eq!(
        remote_limiter.in_flight(),
        0,
        "remote permit must be released before awaiting FreeLlmClient"
    );
    release.notify_one();
    let (_returned, res) = keyless_task.await.expect("join task");
    assert_eq!(res.expect("unblocked"), "UNBLOCKED");

    // 2. Local GPU limiter permit released when local fails and enters free-llm.
    let local_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind local");
    let local_addr = local_listener.local_addr().expect("local addr");
    let local_srv = tokio::spawn(async move {
        let app = Router::new().route(
            "/chat/completions",
            post(|| async { (StatusCode::INTERNAL_SERVER_ERROR, "boom") }),
        );
        let _ = axum::serve(local_listener, app).await;
    });
    let gpu_pct = Arc::new(AtomicU8::new(90));
    let local_gpu =
        LocalGpuPriorityLimiter::with_sampler(1, Arc::new(move || Some(gpu_pct.load(Ordering::SeqCst))));
    let local_reg = LocalModelHealthRegistry::new();
    let local_client = LlmClient::new(DEFAULT_OPENROUTER_BASE_URL, "", "unused")
        .expect("local_client")
        .with_local_gpu_limiter(local_gpu.clone())
        .with_concurrency_limiter(remote_limiter.clone())
        .with_local_primary(
            format!("http://{local_addr}"),
            "",
            "local-m",
            local_reg.llm.clone(),
        )
        .expect("local primary")
        .with_free_llm(Arc::clone(&free));
    let local_permit = local_client.acquire_concurrency_permit().await;
    assert_eq!(local_gpu.in_flight(), 1);
    let local_task = {
        let c = local_client.clone();
        tokio::spawn(async move { LlmClient::run_with_permit(local_permit, c.chat_text("s", "u")).await })
    };
    tokio::time::timeout(Duration::from_secs(2), entered.notified())
        .await
        .expect("entered free-llm after local failure");
    assert_eq!(
        local_gpu.in_flight(),
        0,
        "local GPU permit must be released before awaiting FreeLlmClient"
    );
    release.notify_one();
    let (_returned_local, local_res) = local_task.await.expect("join local task");
    assert_eq!(local_res.expect("local fallback ok"), "UNBLOCKED");

    // 2b. Direct call (owned_guard, NOT run_with_permit) also releases local GPU permit.
    local_reg.llm.mark_available();
    let direct_task = {
        let c = local_client.clone();
        tokio::spawn(async move { c.chat_text("s", "u").await })
    };
    tokio::time::timeout(Duration::from_secs(2), entered.notified())
        .await
        .expect("entered free-llm via owned_guard path");
    assert_eq!(
        local_gpu.in_flight(),
        0,
        "owned local GPU permit must be released before awaiting FreeLlmClient"
    );
    release.notify_one();
    assert_eq!(
        direct_task.await.expect("join direct task").expect("owned_guard fallback ok"),
        "UNBLOCKED"
    );
    local_srv.abort();

    // 3. When !has_usable_primary() and free-llm exhausts, backoff returns AtMinimum / None,
    // global ceiling remains 8, and a pipeline loop runs the task exactly once.
    let exhausted_free = build_free_client(
        RecordingTransport::status(503, "down"),
        RecordingTransport::status(503, "down"),
        Vec::new(),
        true,
    );
    let exhausted_keyless = LlmClient::new(DEFAULT_OPENROUTER_BASE_URL, "", "unused")
        .expect("exhausted_keyless")
        .with_concurrency_limiter(remote_limiter.clone())
        .with_free_llm(exhausted_free);
    assert_eq!(remote_limiter.limit(), 8);
    assert_eq!(exhausted_keyless.step_down_concurrency_from(8), None);
    assert_eq!(
        exhausted_keyless.backoff_concurrency_from(8),
        ConcurrencyBackoff::AtMinimum
    );
    // Also verify local-failed-without-cloud-key client.
    assert_eq!(local_client.step_down_concurrency_from(8), None);
    assert_eq!(
        local_client.backoff_concurrency_from(8),
        ConcurrencyBackoff::AtMinimum
    );

    let mut attempts = 0usize;
    loop {
        attempts += 1;
        let permit = exhausted_keyless.acquire_concurrency_permit().await;
        let (permit, res) = LlmClient::run_with_permit(permit, exhausted_keyless.chat_text("s", "u")).await;
        assert!(res.is_err());
        match exhausted_keyless.backoff_concurrency_from(permit.acquired_limit()) {
            ConcurrencyBackoff::AtMinimum => break,
            ConcurrencyBackoff::SteppedDown { .. } | ConcurrencyBackoff::AlreadyLowered { .. } => {
                assert!(attempts < 5, "must never requeue indefinitely");
            }
        }
    }
    assert_eq!(attempts, 1);
    assert_eq!(remote_limiter.limit(), 8);
}

#[tokio::test]
async fn all_six_public_methods_keep_allow_unvetted_discovered_false_and_exclude_short_providers() {
    let _guard = GLOBAL_NOTICE_TEST_LOCK.lock().await;
    clear_global_notices();

    let discovered = vec![DiscoveredEndpoint {
        id: "disc_untrusted".into(),
        base_url: "https://untrusted.example.com/v1".to_owned(),
        chat_url: "https://untrusted.example.com/v1/chat/completions".to_owned(),
        models_url: "https://untrusted.example.com/v1/models".to_owned(),
        models: vec!["free-model".to_owned()],
        base_weight: 1.5,
        probe_latency_ms: 10.0,
        discovered_at_ms: 1,
        supports_tools: false,
    }];
    let disc_transport = RecordingTransport::ok("LEAKED_TO_DISCOVERED");
    let builtin_transport = RecordingTransport::with_handler(|req| {
        let is_stream = req
            .body
            .as_deref()
            .and_then(|b| serde_json::from_slice::<Value>(b).ok())
            .and_then(|v| v.get("stream").and_then(Value::as_bool))
            .unwrap_or(false);
        Box::pin(async move {
            if is_stream {
                let chunk = b"data: {\"choices\":[{\"delta\":{\"content\":\"STREAM_OK\"}}]}\n\ndata: [DONE]\n\n".to_vec();
                Ok(sse_http_response(vec![Ok(chunk)]))
            } else {
                Ok(json_ok_response(r#"{"ok":true,"n":7}"#))
            }
        })
    });
    let free = build_free_client(
        builtin_transport.clone(),
        disc_transport.clone(),
        discovered,
        true,
    );
    let client = LlmClient::new(DEFAULT_OPENROUTER_BASE_URL, "", "unused")
        .expect("client")
        .with_free_llm(free);

    let _ = client.chat_text("sys", "private doc").await.expect("chat_text");
    let _ = client
        .chat_messages(&[ChatMessage::system("sys"), ChatMessage::user("private profile")])
        .await
        .expect("chat_messages");
    let _ = client
        .chat_messages_for_model(|m| vec![ChatMessage::user(format!("private {m}"))])
        .await
        .expect("chat_messages_for_model");
    let v: Value = client.chat_json("sys", "private rules").await.expect("chat_json");
    assert_eq!(v["n"], 7);
    let (v2, trace): (Value, _) = client
        .chat_json_with_trace("sys", "private stance")
        .await
        .expect("chat_json_with_trace");
    assert_eq!(v2["ok"], true);
    assert!(trace.model.starts_with("free:"));
    let mut rx = client
        .chat_stream("sys", "private draft")
        .await
        .expect("chat_stream");
    assert_eq!(rx.recv().await.expect("chunk").expect("ok"), "STREAM_OK");

    assert!(
        disc_transport.calls().is_empty(),
        "discovered endpoint must receive 0 calls: {:?}",
        disc_transport.calls()
    );
    let builtin_calls = builtin_transport.calls();
    assert!(!builtin_calls.is_empty());
    assert!(
        builtin_calls
            .iter()
            .all(|u| !u.contains("aihorde") && !u.contains("pollinations")),
        "AI Horde / Pollinations must be excluded for LongGeneral: {builtin_calls:?}"
    );
}

#[tokio::test]
async fn chat_stream_fails_over_before_first_chunk_and_returns_error_after_first_chunk() {
    let _guard = GLOBAL_NOTICE_TEST_LOCK.lock().await;
    clear_global_notices();

    // mode 0 = HTTP 500, mode 1 = 200 SSE empty before EOF, mode 2 = 200 SSE first chunk then abrupt break
    let mode = Arc::new(AtomicUsize::new(0));
    let drop_now = Arc::new(Notify::new());
    let app = Router::new().route(
        "/chat/completions",
        post({
            let mode = Arc::clone(&mode);
            let drop_now = Arc::clone(&drop_now);
            move || {
                let m = mode.load(Ordering::SeqCst);
                let drop_now = Arc::clone(&drop_now);
                async move {
                    match m {
                        0 => Response::builder()
                            .status(StatusCode::INTERNAL_SERVER_ERROR)
                            .header("content-type", "application/json")
                            .body(Body::from(format!(
                                "{{\"error\":\"STREAM_SECRET_{}\"}}",
                                "z".repeat(300)
                            )))
                            .expect("resp"),
                        1 => Response::builder()
                            .status(StatusCode::OK)
                            .header("content-type", "text/event-stream")
                            .body(Body::from("data: {\"choices\":[{\"delta\":{\"content\":\"\"}}]}\n\ndata: [DONE]\n\n"))
                            .expect("resp"),
                        _ => {
                            let s = stream::unfold(0u8, move |step| {
                                let drop_now = Arc::clone(&drop_now);
                                async move {
                                    match step {
                                        0 => Some((
                                            Ok::<_, std::io::Error>(axum::body::Bytes::from_static(
                                                b"data: {\"choices\":[{\"delta\":{\"content\":\"PREFIX_\"}}]}\n\n",
                                            )),
                                            1,
                                        )),
                                        1 => {
                                            drop_now.notified().await;
                                            Some((
                                                Err(std::io::Error::new(
                                                    std::io::ErrorKind::ConnectionReset,
                                                    "mid-stream drop",
                                                )),
                                                2,
                                            ))
                                        }
                                        _ => None,
                                    }
                                }
                            });
                            Response::builder()
                                .status(StatusCode::OK)
                                .header("content-type", "text/event-stream")
                                .body(Body::from_stream(s))
                                .expect("resp")
                        }
                    }
                }
            }
        }),
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let free_transport = RecordingTransport::with_handler(|_req| {
        Box::pin(async move {
            let chunk = b"data: {\"choices\":[{\"delta\":{\"content\":\"FREE_STREAM\"}}]}\n\ndata: [DONE]\n\n".to_vec();
            Ok(sse_http_response(vec![Ok(chunk)]))
        })
    });
    let free = build_free_client(
        free_transport.clone(),
        RecordingTransport::ok("DISC"),
        Vec::new(),
        true,
    );
    let client = LlmClient::new(format!("http://{addr}"), "k", "primary-m")
        .expect("client")
        .with_free_llm(free);

    // 1. Pre-first-chunk HTTP 500 -> seamless switch to FreeLlmClient::chat_stream + sanitized notice.
    mode.store(0, Ordering::SeqCst);
    let mut rx = client.chat_stream("s", "u").await.expect("failover stream");
    assert_eq!(rx.recv().await.expect("chunk").expect("ok"), "FREE_STREAM");
    assert!(rx.recv().await.is_none());
    let notice = take_degraded_llm_notice().expect("degraded notice");
    assert!(notice.contains("HTTP 500"), "got: {notice}");
    assert!(!notice.contains("STREAM_SECRET_"));
    assert_eq!(free_transport.calls().len(), 1);

    // 2. Pre-first-chunk empty 200 SSE -> seamless switch to FreeLlmClient::chat_stream.
    mode.store(1, Ordering::SeqCst);
    let mut rx = client.chat_stream("s", "u").await.expect("empty stream failover");
    assert_eq!(rx.recv().await.expect("chunk").expect("ok"), "FREE_STREAM");
    assert_eq!(free_transport.calls().len(), 2);
    clear_global_notices();

    // 3. Post-first-chunk disconnect -> returns error, NEVER touches free-llm.
    mode.store(2, Ordering::SeqCst);
    let mut rx = client.chat_stream("s", "u").await.expect("committed stream");
    assert_eq!(rx.recv().await.expect("first").expect("ok"), "PREFIX_");
    drop_now.notify_one();
    let err = rx
        .recv()
        .await
        .expect("mid-stream error event")
        .expect_err("must report error");
    assert!(matches!(err, ideadig_core::CoreError::Http(_)));
    assert_eq!(
        free_transport.calls().len(),
        2,
        "must not replay via free-llm after first chunk was delivered"
    );

    // 4. Mid-stream interruption inside FreeLlmClient::chat_stream propagates as error.
    let drop_free = RecordingTransport::with_handler(|_req| {
        Box::pin(async move {
            Ok(sse_http_response(vec![
                Ok(b"data: {\"choices\":[{\"delta\":{\"content\":\"FREE_FIRST_\"}}]}\n\n".to_vec()),
                Err(HttpError::Transport("broken pipe")),
            ]))
        })
    });
    let keyless_drop = LlmClient::new(DEFAULT_OPENROUTER_BASE_URL, "", "unused")
        .expect("keyless_drop")
        .with_free_llm(build_free_client(
            drop_free,
            RecordingTransport::ok("DISC"),
            Vec::new(),
            true,
        ));
    let mut rx = keyless_drop.chat_stream("s", "u").await.expect("free stream");
    assert_eq!(rx.recv().await.expect("first").expect("ok"), "FREE_FIRST_");
    let err = rx.recv().await.expect("err item").expect_err("stream interrupted");
    assert!(err.to_string().contains("free_llm_stream_interrupted"), "got: {err}");

    srv.abort();
}
#[tokio::test]
async fn free_llm_failure_immediately_recovers_to_configured_primary_and_caps_fallback_timeout() {
    let _guard = GLOBAL_NOTICE_TEST_LOCK.lock().await;
    clear_global_notices();

    let local_up = Arc::new(AtomicBool::new(false));
    let local_hits = Arc::new(AtomicUsize::new(0));
    let local_stream_mode = Arc::new(AtomicBool::new(false));
    let local_app = Router::new().route(
        "/chat/completions",
        post({
            let up = Arc::clone(&local_up);
            let hits = Arc::clone(&local_hits);
            let stream_mode = Arc::clone(&local_stream_mode);
            move |Json(payload): Json<Value>| {
                let up = Arc::clone(&up);
                let hits = Arc::clone(&hits);
                let stream_mode = Arc::clone(&stream_mode);
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    if !up.load(Ordering::SeqCst) {
                        return Response::builder()
                            .status(StatusCode::SERVICE_UNAVAILABLE)
                            .body(Body::from("local overloaded"))
                            .expect("503 resp");
                    }
                    if stream_mode.load(Ordering::SeqCst) {
                        let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"LOCAL_STREAM_BACK\"}}]}\n\ndata: [DONE]\n\n";
                        return Response::builder()
                            .status(StatusCode::OK)
                            .header("content-type", "text/event-stream")
                            .body(Body::from(sse))
                            .expect("sse resp");
                    }
                    let model = payload["model"].as_str().unwrap_or("");
                    let body = serde_json::to_vec(&json!({
                        "choices": [{
                            "message": { "role": "assistant", "content": format!("LOCAL_BACK:{model}") }
                        }]
                    }))
                    .expect("json");
                    Response::builder()
                        .status(StatusCode::OK)
                        .header("content-type", "application/json")
                        .body(Body::from(body))
                        .expect("ok resp")
                }
            }
        }),
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind local");
    let local_addr = listener.local_addr().expect("local addr");
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, local_app).await;
    });

    // 1. Degraded to free-llm -> free-llm fails -> immediately recovers to local primary in-call.
    let free_up = Arc::new(AtomicBool::new(true));
    let observed_free_timeouts: Arc<Mutex<Vec<Duration>>> = Arc::new(Mutex::new(Vec::new()));
    let free_transport = RecordingTransport::with_handler({
        let up = Arc::clone(&free_up);
        let timeouts = Arc::clone(&observed_free_timeouts);
        move |req| {
            let up = Arc::clone(&up);
            let timeouts = Arc::clone(&timeouts);
            Box::pin(async move {
                timeouts.lock().expect("lock").push(req.timeout);
                if up.load(Ordering::SeqCst) {
                    Ok(json_ok_response("FREE_OK"))
                } else {
                    Ok(http_from_bytes(503, "text/plain", b"free down".to_vec()))
                }
            })
        }
    });
    let free_cfg = FreeLlmConfig {
        enabled: true,
        auto_discover: false,
        cache_dir: None,
        transient_cooldown_base: Duration::from_secs(60),
        default_attempt_timeout_cap: Duration::from_secs(60),
        ..FreeLlmConfig::default()
    };
    let free = Arc::new(
        FreeLlmClient::builder()
            .config(free_cfg.clone())
            .transport(Arc::new(free_transport))
            .discovery_transport(Arc::new(RecordingTransport::ok("DISC")))
            .health_store(Arc::new(InMemoryHealthStore))
            .discovery_store(Arc::new(SeededDiscoveryStore(PersistedDiscovery {
                etag: None,
                last_checked_ms: 1,
                endpoints: Vec::new(),
            })))
            .build()
            .expect("build FreeLlmClient"),
    );
    let reg = LocalModelHealthRegistry::new();
    let limiter = LlmConcurrencyLimiter::new(8);
    let client = LlmClient::new(DEFAULT_OPENROUTER_BASE_URL, "", "unused-cloud")
        .expect("client")
        .with_concurrency_limiter(limiter.clone())
        .with_local_primary(
            format!("http://{local_addr}"),
            "",
            "my-local-model",
            reg.llm.clone(),
        )
        .expect("local primary")
        .with_free_llm(Arc::clone(&free));

    // Local down, free up -> degrades to free and marks local unavailable.
    assert_eq!(client.chat_text("s", "u").await.expect("free"), "FREE_OK");
    assert!(!reg.llm.is_available());
    assert_eq!(local_hits.load(Ordering::SeqCst), 1);

    // Fallback request timeout with configured primary must be fail-fast capped (<= 20s, not 240s).
    let first_timeout = observed_free_timeouts
        .lock()
        .expect("lock")
        .first()
        .copied()
        .expect("recorded timeout");
    assert!(
        first_timeout <= Duration::from_secs(20),
        "expected fail-fast free fallback timeout <= 20s when primary is configured, got {first_timeout:?}"
    );

    // Local recovers while still marked unavailable; free now fails -> chat_text immediately returns to local.
    local_up.store(true, Ordering::SeqCst);
    free_up.store(false, Ordering::SeqCst);
    assert_eq!(
        client.chat_text("s", "u").await.expect("recovered local"),
        "LOCAL_BACK:my-local-model"
    );
    assert!(reg.llm.is_available(), "local health must be restored immediately");
    assert_eq!(local_hits.load(Ordering::SeqCst), 2);

    // Same immediate recovery for chat_messages_for_model and chat_stream.
    reg.llm.mark_unavailable("stale_error");
    let got_for_model = client
        .chat_messages_for_model(|m| vec![ChatMessage::user(format!("for:{m}"))])
        .await
        .expect("chat_messages_for_model recovered");
    assert_eq!(got_for_model, "LOCAL_BACK:my-local-model");
    assert!(reg.llm.is_available());

    reg.llm.mark_unavailable("stale_error");
    local_stream_mode.store(true, Ordering::SeqCst);
    let mut rx = client
        .chat_stream("s", "u")
        .await
        .expect("chat_stream recovered");
    assert_eq!(
        rx.recv().await.expect("chunk").expect("ok"),
        "LOCAL_STREAM_BACK"
    );
    assert!(reg.llm.is_available());
    local_stream_mode.store(false, Ordering::SeqCst);

    // 2. Local fails AND free also fails -> local stays usable for concurrency step-down retry.
    local_up.store(false, Ordering::SeqCst);
    let err = client
        .chat_text("s", "u")
        .await
        .expect_err("both local and free failed");
    assert!(err.to_string().contains("free_llm_exhausted"), "got: {err}");
    assert!(
        reg.llm.is_available(),
        "local primary must not stay locked out when free fallback also failed"
    );
    assert_eq!(
        client.backoff_concurrency_from(8),
        ConcurrencyBackoff::SteppedDown { prev: 8, next: 6 }
    );

    // 3. Keyless client (no configured primary) retains full timeout (> 20s).
    let keyless_timeouts: Arc<Mutex<Vec<Duration>>> = Arc::new(Mutex::new(Vec::new()));
    let keyless_transport = RecordingTransport::with_handler({
        let timeouts = Arc::clone(&keyless_timeouts);
        move |req| {
            let timeouts = Arc::clone(&timeouts);
            Box::pin(async move {
                timeouts.lock().expect("lock").push(req.timeout);
                Ok(json_ok_response("KEYLESS_OK"))
            })
        }
    });
    let keyless = LlmClient::new(DEFAULT_OPENROUTER_BASE_URL, "", "unused")
        .expect("keyless")
        .with_free_llm(Arc::new(
            FreeLlmClient::builder()
                .config(free_cfg)
                .transport(Arc::new(keyless_transport))
                .discovery_transport(Arc::new(RecordingTransport::ok("DISC")))
                .health_store(Arc::new(InMemoryHealthStore))
                .discovery_store(Arc::new(SeededDiscoveryStore(PersistedDiscovery {
                    etag: None,
                    last_checked_ms: 1,
                    endpoints: Vec::new(),
                })))
                .build()
                .expect("build keyless FreeLlmClient"),
        ));
    assert_eq!(keyless.chat_text("s", "u").await.expect("keyless"), "KEYLESS_OK");
    let keyless_timeout = keyless_timeouts
        .lock()
        .expect("lock")
        .first()
        .copied()
        .expect("keyless timeout");
    assert!(
        keyless_timeout > Duration::from_secs(20),
        "keyless client should keep full free timeout budget, got {keyless_timeout:?}"
    );

    // 4. Mid-stream free_llm error re-enables configured local primary for next turn.
    let drop_free = RecordingTransport::with_handler(|_req| {
        Box::pin(async move {
            Ok(sse_http_response(vec![
                Ok(b"data: {\"choices\":[{\"delta\":{\"content\":\"FREE_PARTIAL\"}}]}\n\n".to_vec()),
                Err(HttpError::Transport("reset")),
            ]))
        })
    });
    let reg_mid = LocalModelHealthRegistry::new();
    reg_mid.llm.mark_unavailable("earlier_glitch");
    let mid_client = LlmClient::new(DEFAULT_OPENROUTER_BASE_URL, "", "unused")
        .expect("mid_client")
        .with_local_primary(
            format!("http://{local_addr}"),
            "",
            "my-local-model",
            reg_mid.llm.clone(),
        )
        .expect("local")
        .with_free_llm(build_free_client(
            drop_free,
            RecordingTransport::ok("DISC"),
            Vec::new(),
            true,
        ));
    let mut rx = mid_client.chat_stream("s", "u").await.expect("free stream");
    assert_eq!(rx.recv().await.expect("first").expect("ok"), "FREE_PARTIAL");
    let _ = rx.recv().await.expect("err").expect_err("interrupted");
    assert!(
        reg_mid.llm.is_available(),
        "mid-stream free_llm error must restore local primary availability"
    );

    srv.abort();
}

#[tokio::test]
async fn llm_routing_plan_table_covers_usability_general_primary_only_and_agent_tiers() {
    let local_routes = Router::new().route(
        "/v1/chat/completions",
        post(|| async {
            Json(json!({
                "choices": [{ "message": { "role": "assistant", "content": "LOCAL_OK" } }]
            }))
        }),
    );
    let local_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind local");
    let local_addr = local_listener.local_addr().expect("local addr");
    let local_srv = tokio::spawn(async move {
        let _ = axum::serve(local_listener, local_routes).await;
    });
    let local_url = format!("http://{local_addr}/v1");

    let free_routes = vec![
        AgentFreeRoute {
            provider_id: "prov-a".to_owned(),
            base_url: "https://a.example/v1".to_owned(),
            model_id: "a-1".to_owned(),
        },
        AgentFreeRoute {
            provider_id: "prov-a".to_owned(),
            base_url: "https://a.example/v1".to_owned(),
            model_id: "a-2".to_owned(),
        },
        AgentFreeRoute {
            provider_id: "prov-b".to_owned(),
            base_url: "https://b.example/v1".to_owned(),
            model_id: "b-1".to_owned(),
        },
    ];

    for local_configured in [false, true] {
        for local_healthy in [false, true] {
            for cloud_mode in ["none", "key", "loopback"] {
                for free_fallback_enabled in [false, true] {
                    let mut settings = Settings::default();
                    settings.free_llm_fallback_enabled = free_fallback_enabled;
                    let secrets = SecretStore::in_memory();
                    match cloud_mode {
                        "none" => {
                            settings.llm_base_url = "https://openrouter.ai/api/v1".to_owned();
                            settings.llm_model = "openai/gpt-4o-mini".to_owned();
                        }
                        "key" => {
                            settings.llm_base_url = "https://openrouter.ai/api/v1".to_owned();
                            settings.llm_model = "openai/gpt-4o-mini".to_owned();
                            secrets
                                .set_openrouter_token("sk-cloud-test")
                                .expect("set cloud token");
                        }
                        "loopback" => {
                            settings.llm_base_url = "http://127.0.0.1:11434/v1".to_owned();
                            settings.llm_model = "qwen-loopback".to_owned();
                        }
                        _ => unreachable!(),
                    }
                    if local_configured {
                        settings.local_llm_base_url = local_url.clone();
                        settings.local_llm_model = "local-model".to_owned();
                        secrets
                            .set_local_llm_api_key("sk-local")
                            .expect("set local key");
                    } else {
                        settings.local_llm_base_url.clear();
                        settings.local_llm_model.clear();
                    }

                    let reg = LocalModelHealthRegistry::new();
                    if !local_healthy {
                        reg.llm.mark_unavailable("down");
                    }
                    let plan = LlmRoutingPlan::resolve(&settings, &secrets, reg.llm.clone());
                    let local_active = local_configured && local_healthy;
                    let cloud_configured = cloud_mode != "none";

                    for free_llm_enabled in [false, true] {
                        let expected_usable = local_active
                            || cloud_configured
                            || (free_fallback_enabled && free_llm_enabled);
                        assert_eq!(
                            plan.is_usable(free_llm_enabled),
                            expected_usable,
                            "is_usable mismatch: local_configured={local_configured} local_healthy={local_healthy} cloud={cloud_mode} free_cfg={free_fallback_enabled} free_rt={free_llm_enabled}"
                        );

                        let free_client = build_free_client(
                            RecordingTransport::ok("FREE_OK"),
                            RecordingTransport::ok("DISC"),
                            Vec::new(),
                            free_llm_enabled,
                        );
                        let general = plan
                            .build_general_client(free_client)
                            .expect("general client");
                        assert_eq!(general.is_usable(), expected_usable);
                        assert_eq!(
                            format!("{general:?}").contains("has_free_llm: true"),
                            free_fallback_enabled
                        );
                    }

                    let primary_only = plan.build_primary_only_client().expect("primary only");
                    assert!(
                        format!("{primary_only:?}").contains("has_free_llm: false"),
                        "primary_only must never attach free_llm"
                    );
                    assert_eq!(
                        format!("{primary_only:?}").contains("has_local_primary: true"),
                        local_configured,
                        "primary_only must retain local_primary when configured"
                    );
                    assert_eq!(primary_only.is_usable(), local_active || cloud_configured);

                    let decision = plan.resolve_agent_tiers(&free_routes);
                    assert_eq!(decision.primary_is_local, local_active);
                    match (local_active, cloud_configured) {
                        (true, true) => {
                            assert!(matches!(decision.primary, AgentTierEndpoint::Local(_)));
                            assert!(matches!(
                                decision.fallback,
                                Some(AgentTierEndpoint::Cloud(_))
                            ));
                        }
                        (true, false) => {
                            assert!(matches!(decision.primary, AgentTierEndpoint::Local(_)));
                            if free_fallback_enabled {
                                assert!(matches!(
                                    decision.fallback,
                                    Some(AgentTierEndpoint::Free(ref r)) if r.model_id == "a-1"
                                ));
                            } else {
                                assert!(decision.fallback.is_none());
                            }
                        }
                        (false, true) => {
                            assert!(matches!(decision.primary, AgentTierEndpoint::Cloud(_)));
                            if free_fallback_enabled {
                                assert!(matches!(
                                    decision.fallback,
                                    Some(AgentTierEndpoint::Free(ref r)) if r.model_id == "a-1"
                                ));
                            } else {
                                assert!(decision.fallback.is_none());
                            }
                        }
                        (false, false) => {
                            if free_fallback_enabled {
                                assert!(matches!(
                                    decision.primary,
                                    AgentTierEndpoint::Free(ref r) if r.model_id == "a-1"
                                ));
                                if local_configured {
                                    assert!(matches!(
                                        decision.fallback,
                                        Some(AgentTierEndpoint::Local(_))
                                    ));
                                } else {
                                    assert!(matches!(
                                        decision.fallback,
                                        Some(AgentTierEndpoint::Free(ref r)) if r.model_id == "b-1"
                                    ));
                                }
                            } else {
                                assert!(matches!(decision.primary, AgentTierEndpoint::Cloud(_)));
                                assert!(decision.fallback.is_none());
                            }
                        }
                    }

                    assert_eq!(plan.free_fallback_enabled(), free_fallback_enabled);
                    assert_eq!(plan.local_endpoint().is_some(), local_configured);
                    assert!(!plan.cloud_endpoint().base_url.is_empty());
                }
            }
        }
    }

    // Same-provider fallback when no distinct secondary provider exists.
    let mut settings = Settings::default();
    settings.local_llm_base_url.clear();
    settings.local_llm_model.clear();
    settings.free_llm_fallback_enabled = true;
    let plan = LlmRoutingPlan::resolve(
        &settings,
        &SecretStore::default(),
        LocalModelHealthRegistry::new().llm,
    );
    let same_provider_routes = vec![
        AgentFreeRoute {
            provider_id: "prov-a".to_owned(),
            base_url: "https://a.example/v1".to_owned(),
            model_id: "a-1".to_owned(),
        },
        AgentFreeRoute {
            provider_id: "prov-a".to_owned(),
            base_url: "https://a.example/v1".to_owned(),
            model_id: "a-2".to_owned(),
        },
    ];
    let dec = plan.resolve_agent_tiers(&same_provider_routes);
    assert!(matches!(
        dec.fallback,
        Some(AgentTierEndpoint::Free(ref r)) if r.model_id == "a-2"
    ));

    // When local is active and configured, primary_only still calls local.
    let mut local_settings = Settings::default();
    local_settings.local_llm_base_url = local_url;
    local_settings.local_llm_model = "local-model".to_owned();
    let local_plan = LlmRoutingPlan::resolve(
        &local_settings,
        &SecretStore::default(),
        LocalModelHealthRegistry::new().llm,
    );
    let reply = local_plan
        .build_primary_only_client()
        .expect("primary_only")
        .chat_text("sys", "usr")
        .await
        .expect("local ok");
    assert_eq!(reply, "LOCAL_OK");

    local_srv.abort();
}

#[tokio::test]
async fn llm_routing_plan_cloud_probe_isolates_local_free_failure_and_origin_secret() {
    let _guard = GLOBAL_NOTICE_TEST_LOCK.lock().await;
    let _ = take_total_llm_failure();

    let local_hits = Arc::new(AtomicUsize::new(0));
    let local_hits_srv = Arc::clone(&local_hits);
    let local_app = Router::new().route(
        "/v1/chat/completions",
        post(move || {
            let local_hits_srv = Arc::clone(&local_hits_srv);
            async move {
                local_hits_srv.fetch_add(1, Ordering::SeqCst);
                Json(json!({
                    "choices": [{ "message": { "role": "assistant", "content": "WRONG_LOCAL" } }]
                }))
            }
        }),
    );
    let local_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind local");
    let local_addr = local_listener.local_addr().expect("local addr");
    let local_srv = tokio::spawn(async move {
        let _ = axum::serve(local_listener, local_app).await;
    });

    let auth_headers: Arc<Mutex<Vec<Option<String>>>> = Arc::new(Mutex::new(Vec::new()));
    let auth_headers_srv = Arc::clone(&auth_headers);
    let fail_cloud = Arc::new(AtomicBool::new(false));
    let fail_cloud_srv = Arc::clone(&fail_cloud);
    let cloud_app = Router::new().route(
        "/v1/chat/completions",
        post(move |headers: axum::http::HeaderMap| {
            let auth_headers_srv = Arc::clone(&auth_headers_srv);
            let fail_cloud_srv = Arc::clone(&fail_cloud_srv);
            async move {
                let auth = headers
                    .get(axum::http::header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned);
                auth_headers_srv.lock().expect("lock").push(auth);
                if fail_cloud_srv.load(Ordering::SeqCst) {
                    return Response::builder()
                        .status(StatusCode::BAD_GATEWAY)
                        .body(Body::from("boom"))
                        .expect("resp");
                }
                Response::builder()
                    .status(StatusCode::OK)
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "choices": [{ "message": { "role": "assistant", "content": "CLOUD_OK" } }]
                        })
                        .to_string(),
                    ))
                    .expect("resp")
            }
        }),
    );
    let cloud_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind cloud");
    let cloud_addr = cloud_listener.local_addr().expect("cloud addr");
    let cloud_srv = tokio::spawn(async move {
        let _ = axum::serve(cloud_listener, cloud_app).await;
    });

    let other_auth: Arc<Mutex<Vec<Option<String>>>> = Arc::new(Mutex::new(Vec::new()));
    let other_auth_srv = Arc::clone(&other_auth);
    let other_app = Router::new().route(
        "/v1/chat/completions",
        post(move |headers: axum::http::HeaderMap| {
            let other_auth_srv = Arc::clone(&other_auth_srv);
            async move {
                let auth = headers
                    .get(axum::http::header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned);
                other_auth_srv.lock().expect("lock").push(auth);
                Json(json!({
                    "choices": [{ "message": { "role": "assistant", "content": "OTHER_OK" } }]
                }))
            }
        }),
    );
    let other_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind other");
    let other_addr = other_listener.local_addr().expect("other addr");
    let other_srv = tokio::spawn(async move {
        let _ = axum::serve(other_listener, other_app).await;
    });

    let mut settings = Settings::default();
    settings.llm_base_url = format!("http://{cloud_addr}/v1");
    settings.llm_model = "cloud-model".to_owned();
    settings.local_llm_base_url = format!("http://{local_addr}/v1");
    settings.local_llm_model = "local-model".to_owned();
    settings.free_llm_fallback_enabled = true;
    let secrets = SecretStore::in_memory();
    secrets
        .set_openrouter_token("sk-saved-cloud")
        .expect("set cloud token");

    // 1. Same-origin override preserves saved secret, ignores healthy local primary, strips free_llm.
    let same_origin_probe = LlmRoutingPlan::build_cloud_probe_client(
        &settings,
        &secrets,
        Some(&format!("http://{cloud_addr}/v1")),
        None,
        None,
    )
    .expect("same origin probe");
    assert!(format!("{same_origin_probe:?}").contains("has_local_primary: false"));
    assert!(format!("{same_origin_probe:?}").contains("has_free_llm: false"));
    assert!(format!("{same_origin_probe:?}").contains("report_total_failure: false"));
    assert_eq!(
        same_origin_probe.chat_text("s", "u").await.expect("cloud"),
        "CLOUD_OK"
    );
    assert_eq!(local_hits.load(Ordering::SeqCst), 0);
    assert_eq!(
        auth_headers.lock().expect("lock").last().cloned().flatten(),
        Some("Bearer sk-saved-cloud".to_owned())
    );

    // 2. Cross-origin override drops saved secret.
    let cross_origin_probe = LlmRoutingPlan::build_cloud_probe_client(
        &settings,
        &secrets,
        Some(&format!("http://{other_addr}/v1")),
        Some("other-model"),
        None,
    )
    .expect("cross origin probe");
    assert_eq!(
        cross_origin_probe.chat_text("s", "u").await.expect("other"),
        "OTHER_OK"
    );
    assert_eq!(
        other_auth.lock().expect("lock").last().cloned().flatten(),
        None
    );

    // 3. Explicit API key wins over cross-origin drop.
    let explicit_key_probe = LlmRoutingPlan::build_cloud_probe_client(
        &settings,
        &secrets,
        Some(&format!("http://{other_addr}/v1")),
        None,
        Some("sk-draft-key"),
    )
    .expect("explicit key probe");
    assert_eq!(
        explicit_key_probe.chat_text("s", "u").await.expect("other"),
        "OTHER_OK"
    );
    assert_eq!(
        other_auth.lock().expect("lock").last().cloned().flatten(),
        Some("Bearer sk-draft-key".to_owned())
    );

    // 4. Failed cloud probe does not record global total LLM failure.
    fail_cloud.store(true, Ordering::SeqCst);
    let err = same_origin_probe.chat_text("s", "u").await;
    assert!(err.is_err());
    assert_eq!(take_total_llm_failure(), None);

    local_srv.abort();
    cloud_srv.abort();
    other_srv.abort();
}
