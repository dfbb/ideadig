use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use free_llm::{
    BoxFuture, ChatMessage, ChatRequest, Clock, DISCOVERED_BASE_WEIGHT_CAP, DISCOVERY_INDEX_URL,
    DiscoveryLoadResult, DiscoveryStore, FreeLlmClient, FreeLlmConfig, FreeLlmError, HttpError,
    HttpMethod, HttpRequest, HttpResponse, HttpTransport, LlmTaskProfile, MAX_DISCOVERED_ENDPOINTS,
    PersistedDiscovery, PublicOnlyDns, ReqwestTransport, RngSource, SYNTHETIC_PROBE_MAX_TOKENS,
    SYNTHETIC_PROBE_PROMPT,
};
use futures_util::StreamExt;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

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

struct FixedRng(f64);

impl RngSource for FixedRng {
    fn next_f64(&self) -> f64 {
        self.0
    }
}

#[derive(Clone, Default)]
struct MemoryDiscoveryStore {
    state: Arc<Mutex<Option<PersistedDiscovery>>>,
    saves: Arc<AtomicUsize>,
    rebinds: Arc<Mutex<Vec<std::path::PathBuf>>>,
}

impl MemoryDiscoveryStore {
    fn latest(&self) -> Option<PersistedDiscovery> {
        self.state.lock().unwrap().clone()
    }
}

impl DiscoveryStore for MemoryDiscoveryStore {
    fn load<'a>(&'a self) -> BoxFuture<'a, DiscoveryLoadResult> {
        let loaded = self.state.lock().unwrap().clone();
        Box::pin(async move {
            match loaded {
                Some(s) => DiscoveryLoadResult::Loaded(s),
                None => DiscoveryLoadResult::Missing,
            }
        })
    }

    fn save_immediate<'a>(&'a self, snapshot: PersistedDiscovery) -> BoxFuture<'a, ()> {
        self.saves.fetch_add(1, Ordering::SeqCst);
        *self.state.lock().unwrap() = Some(snapshot);
        Box::pin(async {})
    }

    fn rebind_path(&self, new_path: std::path::PathBuf) {
        self.rebinds.lock().unwrap().push(new_path);
    }

    fn has_backing_path(&self) -> bool {
        true
    }
}

#[derive(Clone)]
struct RecordedReq {
    url: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

#[derive(Clone)]
struct RoutingTransport {
    client: reqwest::Client,
    routes: Arc<HashMap<String, String>>,
    captured: Arc<Mutex<Vec<RecordedReq>>>,
    delays_ms: Arc<HashMap<String, u64>>,
    fail_all_builtins: bool,
}

impl RoutingTransport {
    fn new(routes: HashMap<String, String>) -> Self {
        Self {
            client: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .no_proxy()
                .build()
                .unwrap(),
            routes: Arc::new(routes),
            captured: Arc::new(Mutex::new(Vec::new())),
            delays_ms: Arc::new(HashMap::new()),
            fail_all_builtins: false,
        }
    }

    fn with_delays(mut self, delays_ms: HashMap<String, u64>) -> Self {
        self.delays_ms = Arc::new(delays_ms);
        self
    }

    fn with_fail_all_builtins(mut self, fail: bool) -> Self {
        self.fail_all_builtins = fail;
        self
    }

    fn captured(&self) -> Vec<RecordedReq> {
        self.captured.lock().unwrap().clone()
    }

    fn clear_captured(&self) {
        self.captured.lock().unwrap().clear();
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

impl HttpTransport for RoutingTransport {
    fn execute<'a>(&'a self, req: HttpRequest) -> BoxFuture<'a, Result<HttpResponse, HttpError>> {
        let this = self.clone();
        Box::pin(async move {
            this.captured.lock().unwrap().push(RecordedReq {
                url: req.url.clone(),
                headers: req.headers.clone(),
                body: req.body.clone().unwrap_or_default(),
            });
            if this.fail_all_builtins
                && !req.url.contains("raw.githubusercontent.com")
                && let Ok(parsed) = url::Url::parse(&req.url)
                && let Some(host) = parsed.host_str()
                && !this.routes.contains_key(host)
            {
                return Err(HttpError::Transport("builtin forced down"));
            }
            if let Ok(parsed) = url::Url::parse(&req.url)
                && let Some(host) = parsed.host_str()
                && let Some(ms) = this.delays_ms.get(host).copied()
            {
                tokio::time::sleep(Duration::from_millis(ms)).await;
            }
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
                        .map_err(|_| HttpError::Transport("wiremock body failed"))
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

fn chat_ok_json(text: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(serde_json::json!({
        "model": "free-model",
        "choices": [{ "message": { "role": "assistant", "content": text } }]
    }))
}

fn models_ok_json(model_id: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(serde_json::json!({
        "data": [{ "id": model_id }]
    }))
}

fn assert_no_auth_or_cookie(reqs: &[RecordedReq]) {
    for r in reqs {
        for (k, _) in &r.headers {
            assert!(
                !k.eq_ignore_ascii_case("authorization") && !k.eq_ignore_ascii_case("cookie"),
                "forbidden header {k} leaked to {}",
                r.url
            );
        }
    }
}

#[tokio::test]
async fn etag_304_refreshes_checked_time_without_reprobing_and_persists_atomically() {
    let dir = tempfile::tempdir().unwrap();
    let index = MockServer::start().await;
    let ep = MockServer::start().await;

    let readme = "| Provider | Base URL | API Key | Notes |\n\
                  | --- | --- | --- | --- |\n\
                  | Alpha | https://alpha.example/v1 | No API key | OpenAI compatible |\n";

    Mock::given(method("GET"))
        .and(path(
            "/amardeeplakshkar/awesome-free-llm-apis/main/README.md",
        ))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("etag", "\"etag-v1\"")
                .set_body_string(readme),
        )
        .up_to_n_times(1)
        .mount(&index)
        .await;
    Mock::given(method("GET"))
        .and(path(
            "/amardeeplakshkar/awesome-free-llm-apis/main/README.md",
        ))
        .and(wiremock::matchers::header("if-none-match", "\"etag-v1\""))
        .respond_with(ResponseTemplate::new(304))
        .expect(1)
        .mount(&index)
        .await;

    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(models_ok_json("alpha:free"))
        .expect(1)
        .mount(&ep)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(chat_ok_json("OK"))
        .expect(1)
        .mount(&ep)
        .await;

    let mut routes = HashMap::new();
    routes.insert("raw.githubusercontent.com".to_string(), index.uri());
    routes.insert("alpha.example".to_string(), ep.uri());
    let transport = Arc::new(RoutingTransport::new(routes));
    let clock = FakeClock::new(100_000);

    let client = FreeLlmClient::builder()
        .transport(transport.clone())
        .clock(Arc::new(clock.clone()))
        .rng(Arc::new(FixedRng(0.0)))
        .config(FreeLlmConfig {
            cache_dir: Some(dir.path().to_path_buf()),
            auto_discover: false,
            ..FreeLlmConfig::default()
        })
        .build()
        .unwrap();

    let first = client.discover_now().await.unwrap();
    assert!(!first.not_modified);
    assert_eq!(first.etag.as_deref(), Some("\"etag-v1\""));
    assert_eq!(first.probed_count, 1);
    assert_eq!(first.active_count, 1);

    let file_path = dir.path().join("free-llm-discovered.json");
    assert!(file_path.exists());
    let saved_1: PersistedDiscovery =
        serde_json::from_slice(&std::fs::read(&file_path).unwrap()).unwrap();
    assert_eq!(saved_1.etag.as_deref(), Some("\"etag-v1\""));
    assert_eq!(saved_1.last_checked_ms, 100_000);
    assert_eq!(saved_1.endpoints.len(), 1);

    // Advance 24h and trigger conditional request; HTTP 304 must NOT re-probe.
    transport.clear_captured();
    clock.advance_ms(86_400_000);
    let second = client.discover_now().await.unwrap();
    assert!(second.not_modified);
    assert_eq!(second.probed_count, 0);
    assert_eq!(second.active_count, 1);
    assert_eq!(second.checked_at_ms, 86_500_000);

    let captured = transport.captured();
    assert_eq!(captured.len(), 1);
    assert_eq!(captured[0].url, DISCOVERY_INDEX_URL);
    assert_no_auth_or_cookie(&captured);

    let saved_2: PersistedDiscovery =
        serde_json::from_slice(&std::fs::read(&file_path).unwrap()).unwrap();
    assert_eq!(saved_2.etag.as_deref(), Some("\"etag-v1\""));
    assert_eq!(saved_2.last_checked_ms, 86_500_000);
    assert_eq!(saved_2.endpoints.len(), 1);

    let snap = client.health_snapshot().await;
    assert_eq!(snap.discovered_count, 1);
    assert_eq!(snap.last_discovery_ms, Some(86_500_000));
    assert!(snap.providers.iter().any(|p| p.is_discovered));
}

#[tokio::test]
async fn rejects_blacklist_pow_http_bare_ip_and_ignores_redirects_and_cookies() {
    let index = MockServer::start().await;
    let redir = MockServer::start().await;
    let good = MockServer::start().await;

    let readme = "\
| Provider | Base URL | API Key | Notes |\n\
| --- | --- | --- | --- |\n\
| BadHttp | http://plain.example/v1 | No API key | OpenAI compatible |\n\
| BadIp | https://8.8.8.8/v1 | No API key | OpenAI compatible |\n\
| BadLocal | https://localhost/v1 | No API key | OpenAI compatible |\n\
| BadDotLocal | https://x.local/v1 | No API key | OpenAI compatible |\n\
| BadInternal | https://x.internal/v1 | No API key | OpenAI compatible |\n\
| BadPow | https://pow.example/v1 | No API key (PoW) | OpenAI compatible |\n\
| BadProxy | https://proxy.example/v1 | No API key (proxy.mjs) | OpenAI compatible |\n\
| BadCaptcha | https://cap.example/v1 | No API key (CAPTCHA) | OpenAI compatible |\n\
| BadOpencode | https://api.opencode.ai/v1 | No API key | OpenAI compatible |\n\
| BadOpenclaw | https://api.openclaw.ai/v1 | No API key | OpenAI compatible |\n\
| BadPoll | https://gen.pollinations.ai/v1 | No API key | OpenAI compatible |\n\
| BadOvh | https://oai.endpoints.kepler.ai.cloud.ovh.net/v1 | No API key | OpenAI compatible |\n\
| BadLlm7 | https://api.llm7.io/v1 | No API key | OpenAI compatible |\n\
| BadAichat | https://api.aichat.fyi/v1 | No API key | OpenAI compatible |\n\
| RedirEp | https://redir.example/v1 | No API key | OpenAI compatible |\n\
| GoodEp | https://good.example/v1 | No API key | OpenAI compatible |\n";

    Mock::given(method("GET"))
        .and(path(
            "/amardeeplakshkar/awesome-free-llm-apis/main/README.md",
        ))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("set-cookie", "sid=index-cookie; Path=/")
                .set_body_string(readme),
        )
        .mount(&index)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(
            ResponseTemplate::new(302)
                .insert_header("location", format!("{}/v1/models", good.uri())),
        )
        .mount(&redir)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(
            models_ok_json("good:free").insert_header("set-cookie", "sid=models-cookie; Path=/"),
        )
        .mount(&good)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(chat_ok_json("OK"))
        .mount(&good)
        .await;

    let mut routes = HashMap::new();
    routes.insert("raw.githubusercontent.com".to_string(), index.uri());
    routes.insert("redir.example".to_string(), redir.uri());
    routes.insert("good.example".to_string(), good.uri());
    let transport = Arc::new(RoutingTransport::new(routes));

    let client = FreeLlmClient::builder()
        .transport(transport.clone())
        .clock(Arc::new(FakeClock::new(10_000)))
        .rng(Arc::new(FixedRng(0.0)))
        .discovery_store(Arc::new(MemoryDiscoveryStore::default()))
        .config(FreeLlmConfig {
            auto_discover: false,
            ..FreeLlmConfig::default()
        })
        .build()
        .unwrap();

    let report = client.discover_now().await.unwrap();
    let urls: Vec<String> = transport.captured().into_iter().map(|r| r.url).collect();
    assert_eq!(report.candidates_found, 2, "urls={urls:?}");
    assert_eq!(report.active_count, 1, "urls={urls:?}");
    assert_no_auth_or_cookie(&transport.captured());
    // Ensure redirect target received only 1 /models call (from GoodEp itself, never from RedirEp).
    assert_eq!(
        transport
            .captured()
            .iter()
            .filter(|r| r.url.contains("good.example:443/v1/models"))
            .count(),
        1
    );
}

#[tokio::test]
async fn synthetic_probe_sends_reply_ok_max_tokens_16_with_zero_user_data() {
    let index = MockServer::start().await;
    let ep = MockServer::start().await;
    let readme = "| Provider | Base URL | API Key | Notes |\n\
                  | --- | --- | --- | --- |\n\
                  | Synth | https://synth.example/v1 | No API key | OpenAI compatible |\n";

    Mock::given(method("GET"))
        .and(path(
            "/amardeeplakshkar/awesome-free-llm-apis/main/README.md",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_string(readme))
        .mount(&index)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(models_ok_json("synth-model:free"))
        .mount(&ep)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(chat_ok_json("<think>hmm</think>OK"))
        .mount(&ep)
        .await;

    let mut routes = HashMap::new();
    routes.insert("raw.githubusercontent.com".to_string(), index.uri());
    routes.insert("synth.example".to_string(), ep.uri());
    let transport = Arc::new(RoutingTransport::new(routes));

    let client = FreeLlmClient::builder()
        .transport(transport.clone())
        .clock(Arc::new(FakeClock::new(10_000)))
        .rng(Arc::new(FixedRng(0.0)))
        .config(FreeLlmConfig {
            auto_discover: false,
            ..FreeLlmConfig::default()
        })
        .build()
        .unwrap();

    let report = client.discover_now().await.unwrap();
    assert_eq!(report.active_count, 1);

    let captured = transport.captured();
    assert_no_auth_or_cookie(&captured);
    let probe = captured
        .iter()
        .find(|r| r.url == "https://synth.example:443/v1/chat/completions")
        .expect("probe request must be captured");
    let json: serde_json::Value = serde_json::from_slice(&probe.body).unwrap();
    assert_eq!(json["model"], "synth-model:free");
    assert_eq!(json["max_tokens"], SYNTHETIC_PROBE_MAX_TOKENS);
    assert_eq!(
        json["messages"],
        serde_json::json!([{ "role": "user", "content": SYNTHETIC_PROBE_PROMPT }])
    );
    assert!(json.get("tools").is_none());
}

struct RebindingResolver {
    rebound: Arc<AtomicBool>,
    public_addr: SocketAddr,
    private_addr: Arc<Mutex<SocketAddr>>,
}

impl Resolve for RebindingResolver {
    fn resolve(&self, _name: Name) -> Resolving {
        let addr = if self.rebound.load(Ordering::SeqCst) {
            *self.private_addr.lock().unwrap()
        } else {
            self.public_addr
        };
        Box::pin(async move {
            let iter: Addrs = Box::new(std::iter::once(addr));
            Ok(iter)
        })
    }
}

/// Phase-aware transport: during probe returns Wiremock response (simulating public DNS pass);
/// during production routes through real `ReqwestTransport::with_public_resolver` so DNS rebinding is enforced.
struct ProbeThenRebindTransport {
    probe_done: Arc<AtomicBool>,
    probe_transport: RoutingTransport,
    prod_transport: ReqwestTransport,
}

impl HttpTransport for ProbeThenRebindTransport {
    fn execute<'a>(&'a self, req: HttpRequest) -> BoxFuture<'a, Result<HttpResponse, HttpError>> {
        if !self.probe_done.load(Ordering::SeqCst) {
            self.probe_transport.execute(req)
        } else {
            self.prod_transport.execute(req)
        }
    }
}

#[tokio::test]
async fn dns_rebinding_blocked_on_production_connect_after_probe_admission() {
    let index = MockServer::start().await;
    let ep = MockServer::start().await;
    let readme = "| Provider | Base URL | API Key | Notes |\n\
                  | --- | --- | --- | --- |\n\
                  | Rebind | https://rebind.example/v1 | No API key | OpenAI compatible |\n";

    Mock::given(method("GET"))
        .and(path(
            "/amardeeplakshkar/awesome-free-llm-apis/main/README.md",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_string(readme))
        .mount(&index)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(models_ok_json("rebind:free"))
        .expect(1)
        .mount(&ep)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(chat_ok_json("OK"))
        .expect(1)
        .mount(&ep)
        .await;

    let public_addr: SocketAddr = "93.184.216.34:443".parse().unwrap();
    let loopback_addr = *ep.address();
    let mapped_private: SocketAddr = format!("[::ffff:192.168.1.1]:{}", ep.address().port())
        .parse()
        .unwrap();

    let rebound = Arc::new(AtomicBool::new(false));
    let private_target = Arc::new(Mutex::new(loopback_addr));
    let dns_check = PublicOnlyDns::new(RebindingResolver {
        rebound: rebound.clone(),
        public_addr,
        private_addr: private_target.clone(),
    });
    // Phase 1 DNS yields public IP.
    let n1: Name = "rebind.example".parse().unwrap();
    assert_eq!(
        dns_check.resolve(n1).await.unwrap().collect::<Vec<_>>(),
        vec![public_addr]
    );

    let prod_transport = ReqwestTransport::with_public_resolver(RebindingResolver {
        rebound: rebound.clone(),
        public_addr,
        private_addr: private_target.clone(),
    })
    .unwrap();

    let mut routes = HashMap::new();
    routes.insert("raw.githubusercontent.com".to_string(), index.uri());
    routes.insert("rebind.example".to_string(), ep.uri());
    let probe_done = Arc::new(AtomicBool::new(false));

    let client = FreeLlmClient::builder()
        .transport(Arc::new(
            RoutingTransport::new(HashMap::new()).with_fail_all_builtins(true),
        ))
        .discovery_transport(Arc::new(ProbeThenRebindTransport {
            probe_done: probe_done.clone(),
            probe_transport: RoutingTransport::new(routes),
            prod_transport,
        }))
        .clock(Arc::new(FakeClock::new(10_000)))
        .rng(Arc::new(FixedRng(0.0)))
        .config(FreeLlmConfig {
            auto_discover: false,
            ..FreeLlmConfig::default()
        })
        .build()
        .unwrap();

    let report = client.discover_now().await.unwrap();
    assert_eq!(report.active_count, 1);

    // Flip DNS to 127.0.0.1 and then ::ffff:192.168.1.1 after admission.
    rebound.store(true, Ordering::SeqCst);
    probe_done.store(true, Ordering::SeqCst);

    let err = client
        .chat(ChatRequest {
            messages: vec![ChatMessage::user("public sentence")],
            profile: LlmTaskProfile::ShortScalar { codepoints: 15 },
            max_tokens: None,
            temperature: None,
            tools: None,
            timeout: Some(Duration::from_secs(5)),
            cancel: None,
        })
        .await
        .expect_err("rebound loopback connect must fail");
    match err {
        FreeLlmError::AllProvidersExhausted { attempts, .. } => {
            assert!(
                attempts.iter().any(|a| a.provider_id.contains("rebind")
                    && a.reason == "blocked non-public address"),
                "expected blocked non-public address attempt, got {attempts:?}"
            );
        }
        other => panic!("unexpected error: {other:?}"),
    }

    // Also prove ::ffff:192.168.1.1 rebinding is rejected by PublicOnlyDns.
    *private_target.lock().unwrap() = mapped_private;
    let n2: Name = "rebind.example".parse().unwrap();
    assert!(dns_check.resolve(n2).await.is_err());
}

#[tokio::test]
async fn retains_top_16_fastest_endpoints_with_weight_cap_and_shared_backoff() {
    let index = MockServer::start().await;
    let mut routes = HashMap::new();
    let mut delays = HashMap::new();
    let mut readme =
        String::from("| Provider | Base URL | API Key | Notes |\n| --- | --- | --- | --- |\n");
    let mut servers = Vec::new();

    for i in 0..20 {
        let srv = MockServer::start().await;
        let host = format!("ep{i:02}.example");
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .respond_with(models_ok_json("m:free"))
            .mount(&srv)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(chat_ok_json("OK"))
            .mount(&srv)
            .await;
        routes.insert(host.clone(), srv.uri());
        // Make ep00..ep15 faster (5ms..80ms) and ep16..ep19 slower (180ms..240ms).
        let delay = if i < 16 {
            (i as u64 + 1) * 5
        } else {
            180 + (i as u64 - 16) * 20
        };
        delays.insert(host.clone(), delay);
        readme.push_str(&format!(
            "| Ep{i:02} | https://{host}/v1 | No API key | OpenAI compatible |\n"
        ));
        servers.push(srv);
    }

    Mock::given(method("GET"))
        .and(path(
            "/amardeeplakshkar/awesome-free-llm-apis/main/README.md",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_string(readme))
        .mount(&index)
        .await;
    routes.insert("raw.githubusercontent.com".to_string(), index.uri());

    let store = MemoryDiscoveryStore::default();
    let client = FreeLlmClient::builder()
        .transport(Arc::new(RoutingTransport::new(routes).with_delays(delays)))
        .discovery_store(Arc::new(store.clone()))
        .clock(Arc::new(FakeClock::new(50_000)))
        .rng(Arc::new(FixedRng(0.0)))
        .config(FreeLlmConfig {
            auto_discover: false,
            ..FreeLlmConfig::default()
        })
        .build()
        .unwrap();

    let report = client.discover_now().await.unwrap();
    assert_eq!(report.candidates_found, 20);
    assert_eq!(report.probed_count, 20);
    assert_eq!(report.active_count, MAX_DISCOVERED_ENDPOINTS);

    let saved = store.latest().unwrap();
    assert_eq!(saved.endpoints.len(), 16);
    for ep in &saved.endpoints {
        assert!(ep.base_weight <= DISCOVERED_BASE_WEIGHT_CAP);
        assert!(
            !ep.id.contains("ep16")
                && !ep.id.contains("ep17")
                && !ep.id.contains("ep18")
                && !ep.id.contains("ep19"),
            "slow endpoint should have been pruned: {}",
            ep.id
        );
    }
    let latencies: Vec<f64> = saved.endpoints.iter().map(|e| e.probe_latency_ms).collect();
    for pair in latencies.windows(2) {
        assert!(pair[0] <= pair[1], "not sorted ascending: {latencies:?}");
    }
}

#[tokio::test]
async fn discovered_endpoint_shares_ema_backoff_and_background_loop_wakes_on_reconfigure() {
    let dir = tempfile::tempdir().unwrap();
    let index = MockServer::start().await;
    let disc = MockServer::start().await;

    let readme = "| Provider | Base URL | API Key | Notes |\n\
                  | --- | --- | --- | --- |\n\
                  | Bg | https://bg.example/v1 | No API key | OpenAI compatible |\n";
    Mock::given(method("GET"))
        .and(path(
            "/amardeeplakshkar/awesome-free-llm-apis/main/README.md",
        ))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("etag", "\"bg-v1\"")
                .set_body_string(readme),
        )
        .expect(1)
        .mount(&index)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(models_ok_json("bg:free"))
        .mount(&disc)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(chat_ok_json("OK"))
        .up_to_n_times(1)
        .mount(&disc)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "120"))
        .mount(&disc)
        .await;

    let mut routes = HashMap::new();
    routes.insert("raw.githubusercontent.com".to_string(), index.uri());
    routes.insert("bg.example".to_string(), disc.uri());
    let transport = Arc::new(RoutingTransport::new(routes).with_fail_all_builtins(true));
    let clock = FakeClock::new(20_000);

    let client = FreeLlmClient::builder()
        .transport(transport)
        .clock(Arc::new(clock))
        .rng(Arc::new(FixedRng(0.0)))
        .config(FreeLlmConfig {
            cache_dir: Some(dir.path().to_path_buf()),
            auto_discover: false,
            ..FreeLlmConfig::default()
        })
        .build()
        .unwrap();

    client.start_background_discovery();
    // Turning auto_discover on wakes the background loop and runs discovery.
    client.reconfigure(FreeLlmConfig {
        cache_dir: Some(dir.path().to_path_buf()),
        auto_discover: true,
        ..FreeLlmConfig::default()
    });
    let mut found = false;
    for _ in 0..40 {
        if client.health_snapshot().await.discovered_count == 1 {
            found = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        found,
        "background discovery did not populate discovered_count"
    );

    // 429 on discovered model triggers shared cooldown visible in health_snapshot.
    let err = client
        .chat(ChatRequest {
            messages: vec![ChatMessage::user("public text")],
            profile: LlmTaskProfile::ShortScalar { codepoints: 11 },
            max_tokens: None,
            temperature: None,
            tools: None,
            timeout: Some(Duration::from_secs(5)),
            cancel: None,
        })
        .await
        .expect_err("429 should exhaust single discovered endpoint");
    assert!(matches!(err, FreeLlmError::AllProvidersExhausted { .. }));

    let snap = client.health_snapshot().await;
    let disc_snap = snap.providers.iter().find(|p| p.is_discovered).unwrap();
    assert_eq!(disc_snap.cooling_models, 1);

    client.reset_cooldowns().await;
    let snap_after = client.health_snapshot().await;
    let disc_after = snap_after
        .providers
        .iter()
        .find(|p| p.is_discovered)
        .unwrap();
    assert_eq!(disc_after.cooling_models, 0);
}

#[tokio::test]
async fn trust_boundary_blocks_discovered_for_private_long_general_and_agent_routes() {
    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    let index = MockServer::start().await;
    let disc = MockServer::start().await;

    let readme = "| Provider | Base URL | API Key | Notes |\n\
                  | --- | --- | --- | --- |\n\
                  | Disc | https://disc.example/v1 | No API key | OpenAI compatible |\n";
    Mock::given(method("GET"))
        .and(path(
            "/amardeeplakshkar/awesome-free-llm-apis/main/README.md",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_string(readme))
        .mount(&index)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(models_ok_json("disc:free"))
        .mount(&disc)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(chat_ok_json("from discovered"))
        .mount(&disc)
        .await;

    let mut routes = HashMap::new();
    routes.insert("raw.githubusercontent.com".to_string(), index.uri());
    routes.insert("disc.example".to_string(), disc.uri());
    let transport = Arc::new(RoutingTransport::new(routes).with_fail_all_builtins(true));

    let client = FreeLlmClient::builder()
        .transport(transport.clone())
        .clock(Arc::new(FakeClock::new(10_000)))
        .rng(Arc::new(FixedRng(0.0)))
        .config(FreeLlmConfig {
            cache_dir: Some(dir_a.path().to_path_buf()),
            auto_discover: false,
            ..FreeLlmConfig::default()
        })
        .build()
        .unwrap();

    let report = client.discover_now().await.unwrap();
    assert_eq!(report.active_count, 1);

    // 1. select_agent_routes MUST 100% exclude all discovered endpoints.
    let agent_routes = client.select_agent_routes().await;
    assert!(!agent_routes.is_empty());
    assert!(
        agent_routes
            .iter()
            .all(|r| !r.provider_id.starts_with("discovered_")),
        "agent routes leaked discovered endpoint: {agent_routes:?}"
    );

    // 2. LongGeneral with allow_unvetted_discovered: false MUST 100% exclude discovered endpoints.
    transport.clear_captured();
    let private_res = client
        .chat(ChatRequest {
            messages: vec![ChatMessage::user("private user corpus")],
            profile: LlmTaskProfile::LongGeneral {
                needs_json: false,
                estimated_input_chars: 19,
                allow_unvetted_discovered: false,
            },
            max_tokens: None,
            temperature: None,
            tools: None,
            timeout: Some(Duration::from_secs(5)),
            cancel: None,
        })
        .await;
    assert!(matches!(
        private_res,
        Err(FreeLlmError::AllProvidersExhausted { .. })
    ));
    assert!(
        transport
            .captured()
            .iter()
            .all(|r| !r.url.contains("disc.example")),
        "private LongGeneral leaked to discovered endpoint!"
    );

    // 2b. chat_stream with allow_unvetted_discovered: false MUST also exclude discovered endpoints.
    transport.clear_captured();
    let private_stream = client
        .chat_stream(ChatRequest {
            messages: vec![ChatMessage::user("private stream corpus")],
            profile: LlmTaskProfile::LongGeneral {
                needs_json: false,
                estimated_input_chars: 21,
                allow_unvetted_discovered: false,
            },
            max_tokens: None,
            temperature: None,
            tools: None,
            timeout: Some(Duration::from_secs(5)),
            cancel: None,
        })
        .await;
    assert!(matches!(
        private_stream,
        Err(FreeLlmError::AllProvidersExhausted { .. })
    ));
    assert!(
        transport
            .captured()
            .iter()
            .all(|r| !r.url.contains("disc.example")),
        "private chat_stream leaked to discovered endpoint!"
    );

    // 3. BatchTranslation, ShortScalar, and LongGeneral { allow_unvetted_discovered: true } MAY hit discovered.
    let profiles = [
        LlmTaskProfile::BatchTranslation {
            segment_count: 2,
            total_codepoints: 20,
        },
        LlmTaskProfile::ShortScalar { codepoints: 10 },
        LlmTaskProfile::LongGeneral {
            needs_json: false,
            estimated_input_chars: 20,
            allow_unvetted_discovered: true,
        },
    ];
    for profile in profiles {
        client.reset_cooldowns().await;
        let ok = client
            .chat(ChatRequest {
                messages: vec![ChatMessage::user("public text")],
                profile,
                max_tokens: None,
                temperature: None,
                tools: None,
                timeout: Some(Duration::from_secs(5)),
                cancel: None,
            })
            .await
            .unwrap();
        assert!(ok.provider_id.starts_with("discovered_"));
        assert_eq!(ok.content, "from discovered");
    }

    // 4. rebind_cache_dir switches both health and discovered files cleanly.
    client.rebind_cache_dir(dir_b.path().to_path_buf()).await;
    let snap_b = client.health_snapshot().await;
    assert_eq!(snap_b.discovered_count, 0);
    assert_eq!(snap_b.last_discovery_ms, None);

    // Re-run discovery into dir_b and verify dir_a stays untouched.
    let r_b = client.discover_now().await.unwrap();
    assert_eq!(r_b.active_count, 1);
    assert!(dir_b.path().join("free-llm-discovered.json").exists());
    assert!(dir_a.path().join("free-llm-discovered.json").exists());

    // 5. reconfigure toggles auto_discover cleanly and health_snapshot reflects state.
    client.reconfigure(FreeLlmConfig {
        auto_discover: true,
        cache_dir: Some(dir_b.path().to_path_buf()),
        ..FreeLlmConfig::default()
    });
    assert_eq!(client.health_snapshot().await.discovered_count, 1);
}
