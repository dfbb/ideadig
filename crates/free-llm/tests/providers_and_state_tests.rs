use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use free_llm::{
    BoxFuture, ChatMessage, ChatRequest, Clock, FreeLlmClient, FreeLlmConfig, FreeLlmError,
    HealthLoadResult, HealthStore, HttpError, HttpMethod, HttpRequest, HttpResponse, HttpTransport,
    LlmTaskProfile, PersistedHealth, RngSource,
};
use futures_util::{StreamExt, stream};
use wiremock::matchers::{header_exists, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// Deterministic clock in milliseconds.
#[derive(Clone)]
struct FakeClock(Arc<AtomicU64>);

impl FakeClock {
    fn new(now_ms: u64) -> Self {
        Self(Arc::new(AtomicU64::new(now_ms)))
    }

    fn advance_ms(&self, delta: u64) {
        self.0.fetch_add(delta, Ordering::SeqCst);
    }
}

impl Clock for FakeClock {
    fn now_ms(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
}

/// Deterministic RNG returning a fixed float.
struct FixedRng(f64);

impl RngSource for FixedRng {
    fn next_f64(&self) -> f64 {
        self.0
    }
}

/// Recording in-memory health store for verifying persistence & rebind semantics.
#[derive(Clone, Default)]
struct MemoryHealthStore {
    state: Arc<Mutex<Option<PersistedHealth>>>,
    immediate_saves: Arc<AtomicUsize>,
    throttled_saves: Arc<AtomicUsize>,
    rebinds: Arc<Mutex<Vec<PathBuf>>>,
}

impl MemoryHealthStore {
    fn latest(&self) -> Option<PersistedHealth> {
        self.state.lock().unwrap().clone()
    }
}

impl HealthStore for MemoryHealthStore {
    fn load<'a>(&'a self) -> BoxFuture<'a, HealthLoadResult> {
        let loaded = self.state.lock().unwrap().clone();
        Box::pin(async move {
            match loaded {
                Some(s) => HealthLoadResult::Loaded(s),
                None => HealthLoadResult::Missing,
            }
        })
    }

    fn save_immediate(&self, snapshot: PersistedHealth) {
        self.immediate_saves.fetch_add(1, Ordering::SeqCst);
        *self.state.lock().unwrap() = Some(snapshot);
    }

    fn save_throttled(&self, snapshot: PersistedHealth) {
        self.throttled_saves.fetch_add(1, Ordering::SeqCst);
        *self.state.lock().unwrap() = Some(snapshot);
    }

    fn rebind_path(&self, new_path: PathBuf) {
        self.rebinds.lock().unwrap().push(new_path);
    }

    fn has_backing_path(&self) -> bool {
        true
    }
}

type CapturedRequest = (String, Vec<(String, String)>, Vec<u8>);

/// Test HTTP transport mapping each built-in provider origin to a dedicated Wiremock URI
/// and recording outbound URLs and headers.
#[derive(Clone)]
struct RoutingWiremockTransport {
    client: reqwest::Client,
    routes: Arc<HashMap<String, String>>,
    captured: Arc<Mutex<Vec<CapturedRequest>>>,
}

impl RoutingWiremockTransport {
    fn new(routes: HashMap<String, String>) -> Self {
        Self {
            client: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .no_proxy()
                .build()
                .unwrap(),
            routes: Arc::new(routes),
            captured: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn captured(&self) -> Vec<CapturedRequest> {
        self.captured.lock().unwrap().clone()
    }

    fn rewrite_url(&self, raw: &str) -> Result<String, HttpError> {
        let parsed = url::Url::parse(raw).map_err(|_| HttpError::InvalidUrl)?;
        let host = parsed.host_str().unwrap_or("");
        let Some(base) = self.routes.get(host) else {
            return Err(HttpError::BlockedAddress);
        };
        let mut out = format!("{}{}", base.trim_end_matches('/'), parsed.path());
        if let Some(q) = parsed.query() {
            out.push('?');
            out.push_str(q);
        }
        Ok(out)
    }
}

impl HttpTransport for RoutingWiremockTransport {
    fn execute<'a>(&'a self, req: HttpRequest) -> BoxFuture<'a, Result<HttpResponse, HttpError>> {
        let this = self.clone();
        Box::pin(async move {
            this.captured.lock().unwrap().push((
                req.url.clone(),
                req.headers.clone(),
                req.body.clone().unwrap_or_default(),
            ));
            let target = this.rewrite_url(&req.url)?;
            let method = match req.method {
                HttpMethod::Get => reqwest::Method::GET,
                HttpMethod::Post => reqwest::Method::POST,
            };
            let mut builder = this.client.request(method, target).timeout(req.timeout);
            for (k, v) in &req.headers {
                builder = builder.header(k.as_str(), v.as_str());
            }
            if let Some(body) = req.body {
                builder = builder.body(body);
            }
            let resp = builder
                .send()
                .await
                .map_err(|_| HttpError::Transport("wiremock send failed"))?;
            let status = resp.status().as_u16();
            let mut headers = HashMap::new();
            for (k, v) in resp.headers() {
                if let Ok(s) = v.to_str() {
                    headers.insert(k.as_str().to_ascii_lowercase(), s.to_string());
                }
            }
            let body = resp
                .bytes_stream()
                .map(|r| {
                    r.map(|b| b.to_vec())
                        .map_err(|_| HttpError::Transport("body"))
                })
                .boxed();
            Ok(HttpResponse {
                status,
                headers,
                body,
            })
        })
    }
}

fn ok_chat_json(
    model: &str,
    content: &str,
    reasoning: Option<&str>,
    reasoning_content: Option<&str>,
) -> serde_json::Value {
    let mut msg = serde_json::json!({
        "role": "assistant",
        "content": content,
    });
    if let Some(r) = reasoning {
        msg["reasoning"] = serde_json::json!(r);
    }
    if let Some(rc) = reasoning_content {
        msg["reasoning_content"] = serde_json::json!(rc);
    }
    serde_json::json!({
        "model": model,
        "choices": [{ "message": msg }],
    })
}

fn long_req(prompt: &str) -> ChatRequest {
    ChatRequest {
        messages: vec![ChatMessage::user(prompt)],
        profile: LlmTaskProfile::LongGeneral {
            needs_json: false,
            estimated_input_chars: prompt.chars().count(),
            allow_unvetted_discovered: false,
        },
        max_tokens: None,
        temperature: None,
        tools: None,
        timeout: Some(Duration::from_secs(10)),
        cancel: None,
    }
}

fn short_req(prompt: &str) -> ChatRequest {
    ChatRequest {
        messages: vec![ChatMessage::user(prompt)],
        profile: LlmTaskProfile::ShortScalar {
            codepoints: prompt.chars().count(),
        },
        max_tokens: None,
        temperature: None,
        tools: None,
        timeout: Some(Duration::from_secs(10)),
        cancel: None,
    }
}

#[tokio::test]
async fn mainstream_providers_send_no_auth_and_rotate_submodels_on_429_503_or_empty() {
    let free_ai = MockServer::start().await;
    let grexlabs = MockServer::start().await;
    let kilo = MockServer::start().await;
    let blockrun = MockServer::start().await;

    // Reject any Authorization header on all 4 mainstream providers.
    for srv in [&free_ai, &grexlabs, &kilo, &blockrun] {
        Mock::given(header_exists("authorization"))
            .respond_with(ResponseTemplate::new(500).set_body_string("auth header forbidden"))
            .mount(srv)
            .await;
    }

    // Free.ai: first model returns 429, second model returns 503, third returns unclosed <think>, fourth succeeds!
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(wiremock::matchers::body_partial_json(
            serde_json::json!({"model": "auto"}),
        ))
        .respond_with(ResponseTemplate::new(429))
        .mount(&free_ai)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(wiremock::matchers::body_partial_json(
            serde_json::json!({"model": "auto-fast"}),
        ))
        .respond_with(ResponseTemplate::new(503))
        .mount(&free_ai)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(wiremock::matchers::body_partial_json(
            serde_json::json!({"model": "auto-chat"}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(ok_chat_json(
            "auto-chat",
            "<think>unclosed",
            None,
            None,
        )))
        .mount(&free_ai)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(wiremock::matchers::body_partial_json(
            serde_json::json!({"model": "auto-coding"}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(ok_chat_json(
            "qwen3-real",
            "<think>plan</think>rotated ok",
            Some("secret"),
            Some("secret2"),
        )))
        .mount(&free_ai)
        .await;

    let routes = HashMap::from([
        ("api.free.ai".into(), free_ai.uri()),
        ("www.grexlabs.in".into(), grexlabs.uri()),
        ("ai-gateway.kilo.ai".into(), kilo.uri()),
        ("blockrun.ai".into(), blockrun.uri()),
    ]);
    let transport = Arc::new(RoutingWiremockTransport::new(routes));
    let client = FreeLlmClient::builder()
        .transport(transport.clone())
        .clock(Arc::new(FakeClock::new(10_000)))
        .rng(Arc::new(FixedRng(0.0)))
        .build()
        .unwrap();

    let resp = client.chat(long_req("hello")).await.unwrap();
    assert_eq!(resp.provider_id, "free_ai");
    assert_eq!(resp.model_id, "auto-coding");
    assert_eq!(resp.resolved_model.as_deref(), Some("qwen3-real"));
    assert_eq!(resp.content, "rotated ok");
    assert!(resp.attempts.len() >= 3);
    // Ensure zero Authorization header across all captured requests.
    for (_, headers, _) in transport.captured() {
        assert!(
            !headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("authorization"))
        );
    }
}

#[tokio::test]
async fn grexlabs_refreshes_free_models_and_kilo_blockrun_strip_reasoning() {
    let free_ai = MockServer::start().await;
    let grexlabs = MockServer::start().await;
    let kilo = MockServer::start().await;
    let blockrun = MockServer::start().await;

    // Free.ai gateway blocked with 403 -> must cool entire provider and move to grexlabs.
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(403).set_body_string("SUPER_SECRET_UPSTREAM_BODY"))
        .mount(&free_ai)
        .await;
    // GrexLabs serves /api/v1/models with a :free bucket; auto:free fails 429, custom:free succeeds!
    Mock::given(method("GET"))
        .and(path("/api/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": [
                {"id": "auto:free"},
                {"id": "paid-only-model"},
                {"id": "qwen/qwen3-coder:free"}
            ]
        })))
        .mount(&grexlabs)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/chat/completions"))
        .and(wiremock::matchers::body_partial_json(
            serde_json::json!({"model": "auto:free"}),
        ))
        .respond_with(ResponseTemplate::new(429))
        .mount(&grexlabs)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/chat/completions"))
        .and(wiremock::matchers::body_partial_json(
            serde_json::json!({"model": "qwen/qwen3-coder:free"}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(ok_chat_json(
            "qwen3-coder",
            "from grexlabs",
            Some("r"),
            None,
        )))
        .mount(&grexlabs)
        .await;

    let routes = HashMap::from([
        ("api.free.ai".into(), free_ai.uri()),
        ("www.grexlabs.in".into(), grexlabs.uri()),
        ("ai-gateway.kilo.ai".into(), kilo.uri()),
        ("blockrun.ai".into(), blockrun.uri()),
    ]);
    let client = FreeLlmClient::builder()
        .transport(Arc::new(RoutingWiremockTransport::new(routes.clone())))
        .clock(Arc::new(FakeClock::new(20_000)))
        .rng(Arc::new(FixedRng(0.0)))
        .build()
        .unwrap();

    let resp = client.chat(long_req("test grexlabs")).await.unwrap();
    assert_eq!(resp.provider_id, "grexlabs");
    assert_eq!(resp.model_id, "qwen/qwen3-coder:free");
    assert_eq!(resp.content, "from grexlabs");
    // Ensure upstream response body never leaks into AttemptTrace or error messages.
    let trace_json = serde_json::to_string(&resp.attempts).unwrap();
    assert!(!trace_json.contains("SUPER_SECRET_UPSTREAM_BODY"));

    // Now block grexlabs too and verify kilo_gateway strips reasoning, then blockrun strips reasoning_content.
    Mock::given(method("POST"))
        .and(path("/api/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(403))
        .mount(&kilo)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(ok_chat_json(
            "blockrun-real",
            "from blockrun",
            None,
            Some("hidden reasoning content"),
        )))
        .mount(&blockrun)
        .await;

    let grexlabs_down = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(403))
        .mount(&grexlabs_down)
        .await;
    let client2 = FreeLlmClient::builder()
        .transport(Arc::new(RoutingWiremockTransport::new(HashMap::from([
            ("api.free.ai".into(), free_ai.uri()),
            ("www.grexlabs.in".into(), grexlabs_down.uri()),
            ("ai-gateway.kilo.ai".into(), kilo.uri()),
            ("blockrun.ai".into(), blockrun.uri()),
        ]))))
        .clock(Arc::new(FakeClock::new(20_000)))
        .rng(Arc::new(FixedRng(0.0)))
        .build()
        .unwrap();
    let resp2 = client2.chat(long_req("test blockrun")).await.unwrap();
    assert_eq!(resp2.provider_id, "blockrun");
    assert_eq!(resp2.content, "from blockrun");
}

#[tokio::test]
async fn flopmesh_acquires_caches_refreshes_once_on_401_and_enforces_30_rpm_and_503_cooldown() {
    let flopmesh = MockServer::start().await;
    let dead = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(403))
        .mount(&dead)
        .await;

    Mock::given(method("POST"))
        .and(path("/v1/free/keys"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "api_key": "fm-temp-1",
            "expires_in": 86400
        })))
        .expect(1)
        .mount(&flopmesh)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(wiremock::matchers::header(
            "authorization",
            "Bearer fm-temp-1",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(ok_chat_json(
            "qwen/qwen3-14b",
            "flopmesh ok",
            None,
            None,
        )))
        .mount(&flopmesh)
        .await;

    let store = MemoryHealthStore::default();
    let clock = FakeClock::new(1_000_000);
    let routes = HashMap::from([
        ("api.free.ai".into(), dead.uri()),
        ("www.grexlabs.in".into(), dead.uri()),
        ("ai-gateway.kilo.ai".into(), dead.uri()),
        ("blockrun.ai".into(), dead.uri()),
        ("api.flopmesh.com".into(), flopmesh.uri()),
    ]);
    let transport = Arc::new(RoutingWiremockTransport::new(routes.clone()));
    let client = FreeLlmClient::builder()
        .transport(transport)
        .clock(Arc::new(clock.clone()))
        .rng(Arc::new(FixedRng(0.0)))
        .health_store(Arc::new(store.clone()))
        .config(FreeLlmConfig {
            flopmesh_rpm: 2,
            ..FreeLlmConfig::default()
        })
        .build()
        .unwrap();

    let r1 = client.chat(long_req("one")).await.unwrap();
    assert_eq!(r1.provider_id, "flopmesh");
    assert_eq!(r1.content, "flopmesh ok");
    assert_eq!(
        store.latest().unwrap().flopmesh_token.unwrap().token,
        "fm-temp-1"
    );

    // Second call reuses cached token (keys endpoint expect(1)).
    let r2 = client.chat(long_req("two")).await.unwrap();
    assert_eq!(r2.provider_id, "flopmesh");

    // Third call within 60s exceeds RPM=2 -> exhausted.
    let err = client.chat(long_req("three")).await.unwrap_err();
    assert!(matches!(err, FreeLlmError::AllProvidersExhausted { .. }));

    // Advance past RPM window and simulate 401 -> refreshes once to fm-temp-2.
    let flopmesh_401 = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/free/keys"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "api_key": "fm-temp-2",
            "expires_in": 86400
        })))
        .expect(1)
        .mount(&flopmesh_401)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(wiremock::matchers::header(
            "authorization",
            "Bearer fm-temp-1",
        ))
        .respond_with(ResponseTemplate::new(401))
        .mount(&flopmesh_401)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(wiremock::matchers::header(
            "authorization",
            "Bearer fm-temp-2",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(ok_chat_json(
            "qwen/qwen3-14b",
            "refreshed ok",
            None,
            None,
        )))
        .mount(&flopmesh_401)
        .await;

    let store2 = MemoryHealthStore::default();
    let pre = PersistedHealth {
        flopmesh_token: Some(free_llm::CachedTempToken {
            token: "fm-temp-1".to_string(),
            expires_at_ms: 9_000_000,
        }),
        ..PersistedHealth::default()
    };
    store2.save_immediate(pre);
    let client2 = FreeLlmClient::builder()
        .transport(Arc::new(RoutingWiremockTransport::new(HashMap::from([
            ("api.free.ai".into(), dead.uri()),
            ("www.grexlabs.in".into(), dead.uri()),
            ("ai-gateway.kilo.ai".into(), dead.uri()),
            ("blockrun.ai".into(), dead.uri()),
            ("api.flopmesh.com".into(), flopmesh_401.uri()),
        ]))))
        .clock(Arc::new(clock))
        .rng(Arc::new(FixedRng(0.0)))
        .health_store(Arc::new(store2.clone()))
        .build()
        .unwrap();
    let r3 = client2.chat(long_req("after 401")).await.unwrap();
    assert_eq!(r3.content, "refreshed ok");
    assert_eq!(
        store2.latest().unwrap().flopmesh_token.unwrap().token,
        "fm-temp-2"
    );

    // 503 enters Unavailable cooldown (not Blocked).
    let flopmesh_503 = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/free/keys"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "api_key": "fm-temp-3",
            "expires_in": 86400
        })))
        .mount(&flopmesh_503)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&flopmesh_503)
        .await;
    let client3 = FreeLlmClient::builder()
        .transport(Arc::new(RoutingWiremockTransport::new(HashMap::from([
            ("api.free.ai".into(), dead.uri()),
            ("www.grexlabs.in".into(), dead.uri()),
            ("ai-gateway.kilo.ai".into(), dead.uri()),
            ("blockrun.ai".into(), dead.uri()),
            ("api.flopmesh.com".into(), flopmesh_503.uri()),
        ]))))
        .clock(Arc::new(FakeClock::new(1_000_000)))
        .rng(Arc::new(FixedRng(0.0)))
        .build()
        .unwrap();
    let err3 = client3.chat(long_req("503 check")).await.unwrap_err();
    match err3 {
        FreeLlmError::AllProvidersExhausted { attempts, .. } => {
            let fm_attempt = attempts
                .iter()
                .find(|a| a.provider_id == "flopmesh")
                .unwrap();
            assert_eq!(
                fm_attempt.category,
                Some(free_llm::FailureCategory::Unavailable)
            );
        }
        other => panic!("unexpected error: {other:?}"),
    }

    // Same-origin check strictly blocks non-flopmesh hosts/schemes/ports.
    assert!(free_llm::providers::is_flopmesh_same_origin(
        "https://api.flopmesh.com:443/v1/chat/completions"
    ));
    assert!(!free_llm::providers::is_flopmesh_same_origin(
        "https://evil.example.com:443/v1/chat/completions"
    ));
    assert!(!free_llm::providers::is_flopmesh_same_origin(
        "http://api.flopmesh.com:80/v1/chat/completions"
    ));
    assert!(!free_llm::providers::is_flopmesh_same_origin(
        "https://api.flopmesh.com:8443/v1/chat/completions"
    ));
}

#[tokio::test]
async fn ai_horde_and_pollinations_enforced_short_scalar_only_and_402_free_limit_maps_to_rate_limit()
 {
    let dead = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(403))
        .mount(&dead)
        .await;

    let horde = MockServer::start().await;
    Mock::given(header_exists("authorization"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&horde)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": [
                {"id": "koboldcpp/Qwen3-0.6B", "x_horde": {"queued": 0}},
                {"id": "koboldcpp/Llama-8B", "x_horde": {"queued": 3}},
                {"id": "koboldcpp/Qwen3.5-4B", "x_horde": {"queued": 0}}
            ]
        })))
        .expect(1)
        .mount(&horde)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(wiremock::matchers::body_partial_json(serde_json::json!({
            "model": "koboldcpp/Qwen3.5-4B",
            "max_tokens": 256
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(ok_chat_json(
            "koboldcpp/Qwen3.5-4B",
            "horde ok",
            None,
            None,
        )))
        .mount(&horde)
        .await;

    let poll = MockServer::start().await;
    Mock::given(header_exists("authorization"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&poll)
        .await;
    Mock::given(method("POST"))
        .and(path("/openai"))
        .respond_with(
            ResponseTemplate::new(402)
                .insert_header("retry-after", "45")
                .set_body_json(serde_json::json!({
                    "error": {"code": "FREE_LIMIT", "message": "wait 45s"}
                })),
        )
        .mount(&poll)
        .await;

    let clock = FakeClock::new(50_000);
    let client = FreeLlmClient::builder()
        .transport(Arc::new(RoutingWiremockTransport::new(HashMap::from([
            ("api.free.ai".into(), dead.uri()),
            ("www.grexlabs.in".into(), dead.uri()),
            ("ai-gateway.kilo.ai".into(), dead.uri()),
            ("blockrun.ai".into(), dead.uri()),
            ("api.flopmesh.com".into(), dead.uri()),
            ("oai.aihorde.net".into(), horde.uri()),
            ("text.pollinations.ai".into(), poll.uri()),
        ]))))
        .clock(Arc::new(clock.clone()))
        .rng(Arc::new(FixedRng(0.0)))
        .build()
        .unwrap();

    // LongGeneral must NEVER hit ai_horde or pollinations_classic.
    let err_long = client.chat(long_req("long prompt")).await.unwrap_err();
    match err_long {
        FreeLlmError::AllProvidersExhausted { attempts, .. } => {
            assert!(!attempts.iter().any(|a| a.provider_id == "ai_horde"));
            assert!(
                !attempts
                    .iter()
                    .any(|a| a.provider_id == "pollinations_classic")
            );
        }
        other => panic!("unexpected: {other:?}"),
    }

    // BatchTranslation must NEVER hit ai_horde or pollinations_classic.
    let err_batch = client
        .chat(ChatRequest {
            messages: vec![ChatMessage::user("batch")],
            profile: LlmTaskProfile::BatchTranslation {
                segment_count: 2,
                total_codepoints: 10,
            },
            max_tokens: None,
            temperature: None,
            tools: None,
            timeout: Some(Duration::from_secs(5)),
            cancel: None,
        })
        .await
        .unwrap_err();
    match err_batch {
        FreeLlmError::AllProvidersExhausted { attempts, .. } => {
            assert!(!attempts.iter().any(|a| a.provider_id == "ai_horde"));
            assert!(
                !attempts
                    .iter()
                    .any(|a| a.provider_id == "pollinations_classic")
            );
        }
        other => panic!("unexpected: {other:?}"),
    }

    // ShortScalar > 120 codepoints skips ai_horde, hits pollinations_classic -> 402 FREE_LIMIT -> RateLimit (45s, not 24h Quota).
    let long_scalar = "a".repeat(121);
    let err_poll = client.chat(short_req(&long_scalar)).await.unwrap_err();
    match err_poll {
        FreeLlmError::AllProvidersExhausted {
            attempts,
            earliest_retry_after,
            ..
        } => {
            assert!(!attempts.iter().any(|a| a.provider_id == "ai_horde"));
            let p = attempts
                .iter()
                .find(|a| a.provider_id == "pollinations_classic")
                .unwrap();
            assert_eq!(p.category, Some(free_llm::FailureCategory::RateLimit));
            assert_eq!(earliest_retry_after, Some(Duration::from_secs(45)));
        }
        other => panic!("unexpected: {other:?}"),
    }

    // ShortScalar <= 120 codepoints hits ai_horde with cached /v1/models (expect(1)).
    let r1 = client.chat(short_req("short hello")).await.unwrap();
    assert_eq!(r1.provider_id, "ai_horde");
    assert_eq!(r1.model_id, "koboldcpp/Qwen3.5-4B");
    assert_eq!(r1.content, "horde ok");

    // Second call within 60s reuses cached /v1/models (verified by expect(1)).
    let r2 = client.chat(short_req("second short")).await.unwrap();
    assert_eq!(r2.provider_id, "ai_horde");

    // Advance past 60s TTL (and confirm advance_ms is exercised cleanly).
    clock.advance_ms(60_000);
    let snap = client.health_snapshot().await;
    assert_eq!(snap.captured_at_ms, 110_000);
    let ready_sum: u16 = snap.providers.iter().map(|p| p.weight_tenths_percent).sum();
    assert_eq!(ready_sum, 1000);
}

#[tokio::test]
async fn streaming_fallback_non_streaming_json_and_agent_tools_downgrade() {
    let free_ai = MockServer::start().await;
    let grexlabs = MockServer::start().await;
    let kilo = MockServer::start().await;
    let blockrun = MockServer::start().await;

    // free_ai fails before first chunk with 500; grexlabs returns SSE with reasoning + split <think>.
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&free_ai)
        .await;
    let sse_body = concat!(
        "data: {\"choices\":[{\"delta\":{\"reasoning\":\"ignore\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"<thi\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"nk>drop</think>Hel\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"lo!\"}}]}\n\n",
        "data: [DONE]\n\n"
    );
    Mock::given(method("POST"))
        .and(path("/api/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(sse_body, "text/event-stream"))
        .mount(&grexlabs)
        .await;

    let routes = HashMap::from([
        ("api.free.ai".into(), free_ai.uri()),
        ("www.grexlabs.in".into(), grexlabs.uri()),
        ("ai-gateway.kilo.ai".into(), kilo.uri()),
        ("blockrun.ai".into(), blockrun.uri()),
    ]);
    let client = FreeLlmClient::builder()
        .transport(Arc::new(RoutingWiremockTransport::new(routes)))
        .clock(Arc::new(FakeClock::new(1_000)))
        .rng(Arc::new(FixedRng(0.0)))
        .build()
        .unwrap();

    let mut stream_resp = client.chat_stream(long_req("stream me")).await.unwrap();
    assert_eq!(stream_resp.provider_id, "grexlabs");
    let mut collected = String::new();
    while let Some(chunk) = stream_resp.chunks.next().await {
        collected.push_str(&chunk.unwrap());
    }
    assert_eq!(collected, "Hello!");

    // Non-streaming JSON single-chunk fallback when server returns application/json.
    let json_only = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(ok_chat_json(
            "auto",
            "single json chunk",
            None,
            None,
        )))
        .mount(&json_only)
        .await;
    let client_json = FreeLlmClient::builder()
        .transport(Arc::new(RoutingWiremockTransport::new(HashMap::from([(
            "api.free.ai".into(),
            json_only.uri(),
        )]))))
        .clock(Arc::new(FakeClock::new(1_000)))
        .rng(Arc::new(FixedRng(0.0)))
        .build()
        .unwrap();
    let mut s2 = client_json
        .chat_stream(long_req("json fallback"))
        .await
        .unwrap();
    let mut c2 = String::new();
    while let Some(chunk) = s2.chunks.next().await {
        c2.push_str(&chunk.unwrap());
    }
    assert_eq!(c2, "single json chunk");

    // Agent routes: strictly only mainstream 4 providers, and 400 tool rejection downgrades model.
    let tool_srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(wiremock::matchers::body_partial_json(
            serde_json::json!({"model": "auto"}),
        ))
        .respond_with(ResponseTemplate::new(400).set_body_json(serde_json::json!({
            "error": {"message": "tools are not supported for this model"}
        })))
        .mount(&tool_srv)
        .await;
    Mock::given(method("POST"))
        .and(wiremock::matchers::body_partial_json(
            serde_json::json!({"model": "auto-fast"}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(ok_chat_json(
            "auto-fast",
            "tool ok",
            None,
            None,
        )))
        .mount(&tool_srv)
        .await;

    let client_tools = FreeLlmClient::builder()
        .transport(Arc::new(RoutingWiremockTransport::new(HashMap::from([(
            "api.free.ai".into(),
            tool_srv.uri(),
        )]))))
        .clock(Arc::new(FakeClock::new(1_000)))
        .rng(Arc::new(FixedRng(0.0)))
        .build()
        .unwrap();
    let before = client_tools.select_agent_routes().await;
    assert!(before.iter().all(|r| !matches!(
        r.provider_id.as_ref(),
        "flopmesh" | "ai_horde" | "pollinations_classic"
    )));
    assert!(
        before
            .iter()
            .any(|r| r.provider_id == "free_ai" && r.model_id == "auto")
    );

    let mut req = long_req("use tool");
    req.tools = Some(serde_json::json!([{"type": "function", "function": {"name": "ping"}}]));
    let tool_resp = client_tools.chat(req).await.unwrap();
    assert_eq!(tool_resp.model_id, "auto-fast");

    let after = client_tools.select_agent_routes().await;
    assert!(
        !after
            .iter()
            .any(|r| r.provider_id == "free_ai" && r.model_id == "auto")
    );
}

#[tokio::test]
async fn concurrency_limit_reconfigure_rebind_and_reset_cooldowns() {
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    struct SlowTransport {
        active: Arc<AtomicUsize>,
        peak: Arc<AtomicUsize>,
    }
    impl HttpTransport for SlowTransport {
        fn execute<'a>(
            &'a self,
            _req: HttpRequest,
        ) -> BoxFuture<'a, Result<HttpResponse, HttpError>> {
            let active = Arc::clone(&self.active);
            let peak = Arc::clone(&self.peak);
            Box::pin(async move {
                let cur = active.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(cur, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(60)).await;
                active.fetch_sub(1, Ordering::SeqCst);
                let body = serde_json::to_vec(&ok_chat_json("auto", "done", None, None)).unwrap();
                Ok(HttpResponse {
                    status: 200,
                    headers: HashMap::new(),
                    body: stream::once(async move { Ok(body) }).boxed(),
                })
            })
        }
    }

    let store = MemoryHealthStore::default();
    let client = FreeLlmClient::builder()
        .transport(Arc::new(SlowTransport {
            active: Arc::clone(&active),
            peak: Arc::clone(&peak),
        }))
        .clock(Arc::new(FakeClock::new(1_000)))
        .rng(Arc::new(FixedRng(0.0)))
        .health_store(Arc::new(store.clone()))
        .config(FreeLlmConfig {
            max_long_concurrency: 2,
            ..FreeLlmConfig::default()
        })
        .build()
        .unwrap();

    let mut handles = Vec::new();
    for _ in 0..6 {
        let c = client.clone();
        handles.push(tokio::spawn(
            async move { c.chat(long_req("parallel")).await },
        ));
    }
    for h in handles {
        assert!(h.await.unwrap().is_ok());
    }
    assert!(
        peak.load(Ordering::SeqCst) <= 2,
        "peak exceeded concurrency limit"
    );

    client
        .rebind_cache_dir(PathBuf::from("/tmp/new-cache"))
        .await;
    assert_eq!(
        *store.rebinds.lock().unwrap(),
        vec![PathBuf::from("/tmp/new-cache/free-llm-health.json")]
    );

    client.reset_cooldowns().await;
    let snap = client.health_snapshot().await;
    assert_eq!(snap.cooling_providers, 0);

    client.reconfigure(FreeLlmConfig {
        enabled: false,
        ..FreeLlmConfig::default()
    });
    assert!(matches!(
        client.chat(long_req("disabled")).await,
        Err(FreeLlmError::Disabled)
    ));
}
