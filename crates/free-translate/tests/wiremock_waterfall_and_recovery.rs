use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use free_llm::{FreeLlmClient, FreeLlmConfig};
use free_translate::orchestrator::{apply_engine_repairs, validate_slot};
use free_translate::ports::{
    BoxFuture, Clock, HttpError, HttpRequest, HttpResponse, HttpTransport, JsonFileHealthStore,
    ReqwestTransport, RngSource,
};
use free_translate::providers::tier1_deepl::DEEPL_FREE_URL;
use free_translate::providers::tier2_pool::group_a::free_web::VOLCENGINE_FREE_URL;
use free_translate::providers::tier2_pool::group_a::microsoft::MICROSOFT_TRANSLATE_URL;
use free_translate::text::{PlaceholderCodec, decode_sentinel_batch, encode_sentinel_batch};
use free_translate::{
    BatchMode, FreeTranslator, LangCode, PoolRoutingMode, Priority, Tier1Config, Tier1Mode,
    TierKind, TranslateBatchRequest, TranslateError, TranslateRequest, WaterfallConfig,
};
use futures_util::stream;
use parking_lot::Mutex;
use serde_json::json;
use tokio_util::sync::CancellationToken;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

struct FakeClock(AtomicU64);

impl FakeClock {
    fn new(start_ms: u64) -> Self {
        Self(AtomicU64::new(start_ms))
    }

    fn advance(&self, delta_ms: u64) {
        self.0.fetch_add(delta_ms, Ordering::SeqCst);
    }
}

impl Clock for FakeClock {
    fn now_ms(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
}

impl free_llm::ports::Clock for FakeClock {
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

impl free_llm::ports::RngSource for FixedRng {
    fn next_f64(&self) -> f64 {
        self.0
    }
}

/// Routes matched URL prefixes to local Wiremock servers and returns 503 for all unmatched
/// public URLs so tests stay 100% offline and deterministic.
#[derive(Clone)]
struct SelectiveRewriteTransport {
    inner: ReqwestTransport,
    rewrites: Arc<Vec<(String, String)>>,
    hits: Arc<Mutex<Vec<String>>>,
    unmatched_body: &'static [u8],
}

impl SelectiveRewriteTransport {
    fn new(rewrites: Vec<(String, String)>) -> Self {
        Self {
            inner: ReqwestTransport::self_hosted().expect("self_hosted transport"),
            rewrites: Arc::new(rewrites),
            hits: Arc::new(Mutex::new(Vec::new())),
            unmatched_body: b"{\"error\":\"offline\"}",
        }
    }

    fn with_unmatched_body(mut self, body: &'static [u8]) -> Self {
        self.unmatched_body = body;
        self
    }

    fn hits_matching(&self, needle: &str) -> usize {
        self.hits
            .lock()
            .iter()
            .filter(|url| url.contains(needle))
            .count()
    }
}

impl HttpTransport for SelectiveRewriteTransport {
    fn execute<'a>(
        &'a self,
        mut req: HttpRequest,
    ) -> BoxFuture<'a, Result<HttpResponse, HttpError>> {
        let inner = self.inner.clone();
        let rewrites = Arc::clone(&self.rewrites);
        let hits = Arc::clone(&self.hits);
        let unmatched_body = self.unmatched_body;
        Box::pin(async move {
            let orig = req.url.clone();
            hits.lock().push(orig);
            for (prefix, target) in rewrites.iter() {
                if let Some(rest) = req.url.strip_prefix(prefix) {
                    req.url = format!("{target}{rest}");
                    return inner.execute(req).await;
                }
            }
            let body = stream::once(async move { Ok(unmatched_body.to_vec()) });
            Ok(HttpResponse {
                status: 503,
                headers: Vec::new(),
                body: Box::pin(body),
            })
        })
    }
}

/// Offline `free_llm::ports::HttpTransport` forwarding only selected prefixes to Wiremock.
#[derive(Clone)]
struct SelectiveFreeLlmTransport {
    rewrites: Arc<Vec<(String, String)>>,
    requests: Arc<Mutex<Vec<(String, String)>>>,
    call_count: Arc<AtomicUsize>,
}

impl SelectiveFreeLlmTransport {
    fn new(rewrites: Vec<(String, String)>) -> Self {
        Self {
            rewrites: Arc::new(rewrites),
            requests: Arc::new(Mutex::new(Vec::new())),
            call_count: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn requests(&self) -> Vec<(String, String)> {
        self.requests.lock().clone()
    }
}

impl free_llm::ports::HttpTransport for SelectiveFreeLlmTransport {
    fn execute<'a>(
        &'a self,
        mut req: free_llm::ports::HttpRequest,
    ) -> free_llm::ports::BoxFuture<
        'a,
        Result<free_llm::ports::HttpResponse, free_llm::ports::HttpError>,
    > {
        let rewrites = Arc::clone(&self.rewrites);
        let requests = Arc::clone(&self.requests);
        let call_count = Arc::clone(&self.call_count);
        Box::pin(async move {
            let orig = req.url.clone();
            let body_str = req
                .body
                .as_deref()
                .map(|b| String::from_utf8_lossy(b).into_owned())
                .unwrap_or_default();
            requests.lock().push((orig, body_str));
            call_count.fetch_add(1, Ordering::SeqCst);
            for (prefix, target) in rewrites.iter() {
                if let Some(rest) = req.url.strip_prefix(prefix) {
                    req.url = format!("{target}{rest}");
                    let client = reqwest::Client::builder()
                        .no_proxy()
                        .redirect(reqwest::redirect::Policy::none())
                        .build()
                        .map_err(|_| free_llm::ports::HttpError::Transport("client init"))?;
                    let builder = match req.method {
                        free_llm::ports::HttpMethod::Get => client.get(&req.url),
                        free_llm::ports::HttpMethod::Post => client.post(&req.url),
                    };
                    let mut builder = builder.timeout(req.timeout);
                    for (k, v) in req.headers {
                        builder = builder.header(k, v);
                    }
                    if let Some(b) = req.body {
                        builder = builder.body(b);
                    }
                    let resp = builder
                        .send()
                        .await
                        .map_err(|_| free_llm::ports::HttpError::Transport("send failed"))?;
                    let status = resp.status().as_u16();
                    let mut headers = HashMap::new();
                    for (k, v) in resp.headers() {
                        if let Ok(s) = v.to_str() {
                            headers.insert(k.as_str().to_ascii_lowercase(), s.to_string());
                        }
                    }
                    let bytes = resp
                        .bytes()
                        .await
                        .map_err(|_| free_llm::ports::HttpError::Transport("read failed"))?
                        .to_vec();
                    let body = Box::pin(stream::once(async move { Ok(bytes) }));
                    return Ok(free_llm::ports::HttpResponse {
                        status,
                        headers,
                        body,
                    });
                }
            }
            let body = Box::pin(stream::once(async {
                Ok(b"{\"error\":\"SECRET_LLM_BODY\"}".to_vec())
            }));
            Ok(free_llm::ports::HttpResponse {
                status: 503,
                headers: HashMap::new(),
                body,
            })
        })
    }
}

fn req_en_to_zh(text: &str) -> TranslateRequest {
    TranslateRequest {
        text: text.to_string(),
        source_lang: LangCode::En,
        target_lang: LangCode::ZhHans,
        priority: Priority::Interactive,
        timeout: Some(Duration::from_secs(5)),
        accept_unchanged: false,
        protected_tokens: Vec::new(),
        cancel: None,
    }
}

fn batch_en_to_zh(texts: Vec<String>) -> TranslateBatchRequest {
    TranslateBatchRequest {
        texts,
        source_lang: LangCode::En,
        target_lang: LangCode::ZhHans,
        priority: Priority::Batch,
        batch_mode: BatchMode::Standard,
        timeout: Some(Duration::from_secs(5)),
        accept_unchanged: false,
        cancel: None,
    }
}

#[tokio::test]
async fn tier1_429_cools_down_falls_back_to_tier2_and_next_call_skips_in_zero_ms() {
    let deepl_srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/translate"))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "300"))
        .mount(&deepl_srv)
        .await;

    let ms_srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/translate/translatetext"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "translations": [{ "text": "你好世界" }] }
        ])))
        .mount(&ms_srv)
        .await;

    let transport = Arc::new(SelectiveRewriteTransport::new(vec![
        (
            "https://oneshot-free.www.deepl.com:443".to_string(),
            deepl_srv.uri(),
        ),
        ("https://edge.microsoft.com".to_string(), ms_srv.uri()),
    ]));
    let clock = Arc::new(FakeClock::new(100_000));
    let mut cfg = WaterfallConfig {
        tier1: Tier1Config {
            mode: Tier1Mode::Enabled,
            skip_warm: true,
            ..Default::default()
        },
        ..Default::default()
    };
    cfg.tier3.enabled = false;

    let translator = FreeTranslator::builder()
        .config(cfg)
        .public_transport(transport.clone())
        .self_hosted_transport(transport.clone())
        .clock(clock.clone())
        .rng(Arc::new(FixedRng(0.0)))
        .build()
        .expect("translator");

    let first = translator
        .translate(req_en_to_zh("Hello world"))
        .await
        .expect("tier2 fallback succeeds");
    assert_eq!(first.data, "你好世界");
    assert_eq!(first.tier_used, TierKind::Tier2FreePool);
    assert_eq!(first.provider_id.as_ref(), "microsoft");
    assert_eq!(transport.hits_matching(DEEPL_FREE_URL), 1);
    assert!(transport.hits_matching(MICROSOFT_TRANSLATE_URL) >= 1);

    // Advance past Microsoft's 100ms min_interval while staying inside DeepL's 300s cooldown.
    clock.advance(250);
    let started = Instant::now();
    let second = translator
        .translate(req_en_to_zh("Hello again"))
        .await
        .expect("second call uses tier2");
    assert_eq!(second.tier_used, TierKind::Tier2FreePool);
    assert_eq!(transport.hits_matching(DEEPL_FREE_URL), 1);
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[tokio::test]
async fn tier2_exhausted_falls_back_to_shared_free_llm() {
    let free_ai_srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "model": "Qwen/Qwen3-30B-A3B-Instruct",
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "来自免费大模型的译文"
                }
            }]
        })))
        .mount(&free_ai_srv)
        .await;

    let ft_transport = Arc::new(SelectiveRewriteTransport::new(vec![]));
    let llm_transport = Arc::new(SelectiveFreeLlmTransport::new(vec![(
        "https://api.free.ai:443".to_string(),
        free_ai_srv.uri(),
    )]));
    let clock = Arc::new(FakeClock::new(200_000));
    let free_llm = Arc::new(
        FreeLlmClient::builder()
            .config(FreeLlmConfig {
                auto_discover: false,
                ..Default::default()
            })
            .transport(llm_transport)
            .clock(clock.clone())
            .rng(Arc::new(FixedRng(0.0)))
            .build()
            .expect("free_llm"),
    );

    let translator = FreeTranslator::builder()
        .config(WaterfallConfig::default())
        .public_transport(ft_transport)
        .clock(clock)
        .rng(Arc::new(FixedRng(0.0)))
        .free_llm(free_llm)
        .build()
        .expect("translator");

    let resp = translator
        .translate(req_en_to_zh("Hello from waterfall test"))
        .await
        .expect("tier3 succeeds");
    assert_eq!(resp.data, "来自免费大模型的译文");
    assert_eq!(resp.tier_used, TierKind::Tier3KeylessLlm);
    assert_eq!(resp.provider_id.as_ref(), "free_ai");
}

#[tokio::test]
async fn single_flight_partial_cancel_keeps_shared_http_alive_for_remaining_waiter() {
    let ms_srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/translate/translatetext"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_delay(Duration::from_millis(220))
                .set_body_json(json!([
                    { "translations": [{ "text": "并发单飞成功" }] }
                ])),
        )
        .mount(&ms_srv)
        .await;

    let transport = Arc::new(SelectiveRewriteTransport::new(vec![(
        "https://edge.microsoft.com".to_string(),
        ms_srv.uri(),
    )]));
    let mut cfg = WaterfallConfig::default();
    cfg.tier2.pool_routing_mode = PoolRoutingMode::Sequential;
    cfg.tier3.enabled = false;

    let translator = FreeTranslator::builder()
        .config(cfg)
        .public_transport(transport.clone())
        .clock(Arc::new(FakeClock::new(300_000)))
        .rng(Arc::new(FixedRng(0.0)))
        .build()
        .expect("translator");

    let cancel_a = CancellationToken::new();
    let cancel_a_trigger = cancel_a.clone();
    let t_a = translator.clone();
    let t_b = translator.clone();

    let h_a = tokio::spawn(async move {
        let mut req = req_en_to_zh("Deduplicated phrase");
        req.cancel = Some(cancel_a);
        t_a.translate(req).await
    });
    let h_b = tokio::spawn(async move {
        let req = req_en_to_zh("Deduplicated phrase");
        t_b.translate(req).await
    });

    tokio::time::sleep(Duration::from_millis(50)).await;
    cancel_a_trigger.cancel();

    let res_a = h_a.await.expect("join a");
    let res_b = h_b.await.expect("join b");
    assert!(matches!(res_a, Err(TranslateError::Cancelled)));
    assert_eq!(res_b.expect("waiter b succeeds").data, "并发单飞成功");
    assert_eq!(transport.hits_matching(MICROSOFT_TRANSLATE_URL), 1);
}

#[tokio::test]
async fn placeholder_corruption_preserves_valid_slot_and_retries_corrupt_slot_on_other_engine() {
    let mut codec = PlaceholderCodec::from_seed("recovery-test");
    let tok0 = codec.mask("`cargo test`");
    let tok1 = codec.mask("`clippy`");

    let ms_srv = MockServer::start().await;
    let tok0_ms = tok0.clone();
    Mock::given(method("POST"))
        .and(path("/translate/translatetext"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "translations": [{ "text": format!("运行 {tok0_ms} 通过") }] },
            { "translations": [{ "text": "执行 BAD_TOKEN 失败" }] }
        ])))
        .mount(&ms_srv)
        .await;

    let volc_srv = MockServer::start().await;
    let tok1_volc = tok1.clone();
    Mock::given(method("POST"))
        .and(path("/crx/translate/v1/"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "base_resp": { "status_code": 0 },
            "translation": format!("检查 {tok1_volc} 正常")
        })))
        .mount(&volc_srv)
        .await;

    let transport = Arc::new(SelectiveRewriteTransport::new(vec![
        ("https://edge.microsoft.com".to_string(), ms_srv.uri()),
        (
            "https://translate.volcengine.com".to_string(),
            volc_srv.uri(),
        ),
    ]));
    let mut cfg = WaterfallConfig::default();
    cfg.tier2.pool_routing_mode = PoolRoutingMode::Sequential;
    cfg.tier3.enabled = false;

    let translator = FreeTranslator::builder()
        .config(cfg)
        .public_transport(transport.clone())
        .clock(Arc::new(FakeClock::new(400_000)))
        .rng(Arc::new(FixedRng(0.0)))
        .build()
        .expect("translator");

    let outcome = translator
        .translate_batch_slots(batch_en_to_zh(vec![
            format!("Run {tok0} now"),
            format!("Check {tok1} status"),
        ]))
        .await
        .expect("batch outcome");

    assert_eq!(outcome.slots.len(), 2);
    assert_eq!(
        outcome.slots[0].as_ref().expect("slot 0 ok"),
        &format!("运行 {tok0} 通过")
    );
    assert_eq!(
        outcome.slots[1].as_ref().expect("slot 1 recovered"),
        &format!("检查 {tok1} 正常")
    );
    // Microsoft was hit only once for the batch; slot 1 switched to Volcengine without re-hitting Microsoft.
    assert_eq!(transport.hits_matching(MICROSOFT_TRANSLATE_URL), 1);
    assert_eq!(transport.hits_matching(VOLCENGINE_FREE_URL), 1);

    // Engine-specific repairs: iflyrec uppercase/x* and tartu missing single trailing underscore.
    let ifly_fixed = apply_engine_repairs(
        "iflyrecFree",
        &format!("A {tok0} B"),
        &format!(
            "甲 {} 乙",
            tok0.to_ascii_uppercase().replace("_0__", "_x0__")
        ),
    );
    assert_eq!(ifly_fixed, format!("甲 {tok0} 乙"));
    assert!(
        validate_slot(
            &format!("A {tok0} B"),
            &ifly_fixed,
            &LangCode::En,
            &LangCode::ZhHans,
            false
        )
        .is_none()
    );

    let tartu_fixed = apply_engine_repairs(
        "tartuNlpFree",
        &format!("A {tok0} B"),
        &format!("甲 {} 乙", &tok0[..tok0.len() - 1]),
    );
    assert_eq!(tartu_fixed, format!("甲 {tok0} 乙"));
    assert!(
        validate_slot(
            &format!("A {tok0} B"),
            &tartu_fixed,
            &LangCode::En,
            &LangCode::ZhHans,
            false
        )
        .is_none()
    );
}

#[tokio::test]
async fn native_batch_structural_error_automatically_splits_to_single_slot_retries() {
    let ms_srv = MockServer::start().await;
    // Returns wrong array length (1 item for a 2-slot batch) -> triggers structural split.
    Mock::given(method("POST"))
        .and(path("/translate/translatetext"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "translations": [{ "text": "仅返回一项" }] }
        ])))
        .mount(&ms_srv)
        .await;

    let volc_srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/crx/translate/v1/"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "base_resp": { "status_code": 0 },
            "translation": "拆单条成功"
        })))
        .mount(&volc_srv)
        .await;

    let transport = Arc::new(SelectiveRewriteTransport::new(vec![
        ("https://edge.microsoft.com".to_string(), ms_srv.uri()),
        (
            "https://translate.volcengine.com".to_string(),
            volc_srv.uri(),
        ),
    ]));
    let mut cfg = WaterfallConfig::default();
    cfg.tier2.pool_routing_mode = PoolRoutingMode::Sequential;
    cfg.tier3.enabled = false;

    let translator = FreeTranslator::builder()
        .config(cfg)
        .public_transport(transport.clone())
        .rng(Arc::new(FixedRng(0.0)))
        .build()
        .expect("translator");

    let resp = translator
        .translate_batch(batch_en_to_zh(vec![
            "First sentence".to_string(),
            "Second sentence".to_string(),
        ]))
        .await
        .expect("split retry succeeds");
    assert_eq!(resp.data, vec!["拆单条成功", "拆单条成功"]);
    assert!(transport.hits_matching(VOLCENGINE_FREE_URL) >= 1);
}

struct CompactThenSentinelResponder {
    texts: Vec<String>,
    calls: Arc<AtomicUsize>,
    saw_compact: Arc<AtomicUsize>,
    saw_sentinel: Arc<AtomicUsize>,
}

impl Respond for CompactThenSentinelResponder {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let body = String::from_utf8_lossy(&request.body);
        if body.contains("___FLUENTREAD_") {
            self.saw_sentinel.fetch_add(1, Ordering::SeqCst);
            let batch = encode_sentinel_batch(&self.texts);
            let reply = (0..self.texts.len())
                .map(|i| {
                    format!(
                        "___FLUENTREAD_{}_{}_BEGIN___\n哨兵译文{}\n___FLUENTREAD_{}_{}_END___",
                        batch.nonce, i, i, batch.nonce, i
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            let _ = decode_sentinel_batch(&reply, &batch).expect("valid test sentinel");
            ResponseTemplate::new(200).set_body_json(json!({
                "model": "test",
                "choices": [{ "message": { "role": "assistant", "content": reply } }]
            }))
        } else {
            self.saw_compact.fetch_add(1, Ordering::SeqCst);
            ResponseTemplate::new(200).set_body_json(json!({
                "model": "test",
                "choices": [{ "message": { "role": "assistant", "content": "NOT_VALID_JSON" } }]
            }))
        }
    }
}

#[tokio::test]
async fn compact_batch_invalid_trips_5min_circuit_to_sentinel_and_recovers_after_expiry() {
    let inputs = vec!["Alpha one".to_string(), "Beta two".to_string()];
    let calls = Arc::new(AtomicUsize::new(0));
    let saw_compact = Arc::new(AtomicUsize::new(0));
    let saw_sentinel = Arc::new(AtomicUsize::new(0));

    let free_ai_srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(CompactThenSentinelResponder {
            texts: inputs.clone(),
            calls: calls.clone(),
            saw_compact: saw_compact.clone(),
            saw_sentinel: saw_sentinel.clone(),
        })
        .mount(&free_ai_srv)
        .await;

    let ft_transport = Arc::new(SelectiveRewriteTransport::new(vec![]));
    let llm_transport = Arc::new(SelectiveFreeLlmTransport::new(vec![(
        "https://api.free.ai:443".to_string(),
        free_ai_srv.uri(),
    )]));
    let clock = Arc::new(FakeClock::new(500_000));
    let free_llm = Arc::new(
        FreeLlmClient::builder()
            .config(FreeLlmConfig {
                auto_discover: false,
                ..Default::default()
            })
            .transport(llm_transport.clone())
            .clock(clock.clone())
            .rng(Arc::new(FixedRng(0.0)))
            .build()
            .expect("free_llm"),
    );

    let translator = FreeTranslator::builder()
        .config(WaterfallConfig::default())
        .public_transport(ft_transport)
        .clock(clock.clone())
        .rng(Arc::new(FixedRng(0.0)))
        .free_llm(free_llm)
        .build()
        .expect("translator");

    // 1st call: compactBatch fails JSON parse -> trips 5m circuit -> immediately falls back to sentinel.
    let r1 = translator
        .translate_batch(batch_en_to_zh(inputs.clone()))
        .await
        .expect("sentinel fallback succeeds");
    assert_eq!(r1.data, vec!["哨兵译文0", "哨兵译文1"]);
    assert_eq!(saw_compact.load(Ordering::SeqCst), 1);
    assert_eq!(saw_sentinel.load(Ordering::SeqCst), 1);

    // 2nd call within 5m: skips compactBatch straight to sentinel.
    clock.advance(60_000);
    let r2 = translator
        .translate_batch(batch_en_to_zh(inputs.clone()))
        .await
        .expect("circuit open uses sentinel directly");
    assert_eq!(r2.data, vec!["哨兵译文0", "哨兵译文1"]);
    assert_eq!(saw_compact.load(Ordering::SeqCst), 1);
    assert_eq!(saw_sentinel.load(Ordering::SeqCst), 2);

    // 3rd call after 5m expiry: probes compactBatch again before falling back to sentinel.
    clock.advance(250_000);
    let r3 = translator
        .translate_batch(batch_en_to_zh(inputs))
        .await
        .expect("post-expiry fallback succeeds");
    assert_eq!(r3.data, vec!["哨兵译文0", "哨兵译文1"]);
    assert_eq!(saw_compact.load(Ordering::SeqCst), 2);
    assert_eq!(saw_sentinel.load(Ordering::SeqCst), 3);
    assert!(!llm_transport.requests().is_empty());
}

#[tokio::test]
async fn translate_batch_slots_preserves_partial_success_and_sanitizes_errors() {
    let mut codec = PlaceholderCodec::from_seed("partial-slot");
    let tok0 = codec.mask("`a`");
    let tok1 = codec.mask("`b`");

    let ms_srv = MockServer::start().await;
    let tok0_ok = tok0.clone();
    Mock::given(method("POST"))
        .and(path("/translate/translatetext"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "translations": [{ "text": format!("成功 {tok0_ok}") }] },
            { "translations": [{ "text": "完全丢失占位符" }] }
        ])))
        .mount(&ms_srv)
        .await;

    let transport = Arc::new(
        SelectiveRewriteTransport::new(vec![(
            "https://edge.microsoft.com".to_string(),
            ms_srv.uri(),
        )])
        .with_unmatched_body(b"SECRET_UPSTREAM_BODY_DO_NOT_LEAK"),
    );
    let mut cfg = WaterfallConfig::default();
    cfg.tier2.pool_routing_mode = PoolRoutingMode::Sequential;
    cfg.tier3.enabled = false;

    let translator = FreeTranslator::builder()
        .config(cfg)
        .public_transport(transport.clone())
        .clock(Arc::new(FakeClock::new(600_000)))
        .rng(Arc::new(FixedRng(0.0)))
        .build()
        .expect("translator");

    let outcome = translator
        .translate_batch_slots(batch_en_to_zh(vec![
            format!("Keep {tok0}"),
            format!("Drop {tok1}"),
        ]))
        .await
        .expect("partial outcome returned");

    assert_eq!(outcome.slots.len(), 2);
    assert_eq!(
        outcome.slots[0].as_ref().expect("slot 0 preserved"),
        &format!("成功 {tok0}")
    );
    let slot1_err = outcome.slots[1].as_ref().expect_err("slot 1 failed");
    assert!(!slot1_err.to_string().contains("SECRET_UPSTREAM_BODY"));

    // All-failed path must also strip upstream body completely.
    let fail_transport = Arc::new(
        SelectiveRewriteTransport::new(vec![])
            .with_unmatched_body(b"SECRET_UPSTREAM_BODY_DO_NOT_LEAK"),
    );
    let mut fail_cfg = WaterfallConfig::default();
    fail_cfg.tier3.enabled = false;
    let fail_translator = FreeTranslator::builder()
        .config(fail_cfg)
        .public_transport(fail_transport)
        .clock(Arc::new(FakeClock::new(600_000)))
        .rng(Arc::new(FixedRng(0.0)))
        .build()
        .expect("fail translator");
    let err = fail_translator
        .translate(req_en_to_zh("Must fail sanitized"))
        .await
        .expect_err("exhausted");
    let msg = err.to_string();
    assert!(!msg.contains("SECRET_UPSTREAM_BODY"));
    assert!(matches!(err, TranslateError::AllTiersExhausted { .. }));
}

#[tokio::test]
async fn reconfigure_rebind_cache_dir_reset_cooldowns_and_health_snapshot_work_in_place() {
    let deepl_srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/translate"))
        .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "300"))
        .mount(&deepl_srv)
        .await;

    let ms_srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/translate/translatetext"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            { "translations": [{ "text": "热更新正常" }] }
        ])))
        .mount(&ms_srv)
        .await;

    let dir_a = tempfile::tempdir().expect("dir_a");
    let dir_b = tempfile::tempdir().expect("dir_b");
    let path_a = dir_a.path().join("free-translate-health.json");
    let path_b = dir_b.path().join("free-translate-health.json");
    let store = Arc::new(JsonFileHealthStore::with_timings(
        path_a.clone(),
        Duration::from_secs(1),
        Duration::from_secs(5),
    ));

    let transport = Arc::new(SelectiveRewriteTransport::new(vec![
        (
            "https://oneshot-free.www.deepl.com:443".to_string(),
            deepl_srv.uri(),
        ),
        ("https://edge.microsoft.com".to_string(), ms_srv.uri()),
    ]));
    let clock = Arc::new(FakeClock::new(700_000));
    let mut cfg = WaterfallConfig {
        tier1: Tier1Config {
            mode: Tier1Mode::Enabled,
            skip_warm: true,
            ..Default::default()
        },
        ..Default::default()
    };
    cfg.tier2.pool_routing_mode = PoolRoutingMode::Sequential;
    cfg.tier3.enabled = false;
    cfg.persist_path = Some(path_a.clone());

    let translator = FreeTranslator::builder()
        .config(cfg.clone())
        .public_transport(transport.clone())
        .self_hosted_transport(transport.clone())
        .health_store(store.clone())
        .clock(clock.clone())
        .rng(Arc::new(FixedRng(0.0)))
        .build()
        .expect("translator");

    let snap = translator.health_snapshot().await;
    assert_eq!(snap.providers.len(), 21);
    let total_weight: u32 = snap
        .providers
        .iter()
        .map(|p| u32::from(p.weight_tenths_percent))
        .sum();
    assert_eq!(total_weight, 1000);

    // First call hits DeepL (429 -> cooldown) and succeeds on Microsoft.
    let r1 = translator
        .translate(req_en_to_zh("First call"))
        .await
        .expect("first ok");
    assert_eq!(r1.data, "热更新正常");
    assert_eq!(transport.hits_matching(DEEPL_FREE_URL), 1);

    // In-place reconfigure with unchanged tier1 keeps DeepL cooldown intact.
    let mut updated_cfg = cfg.clone();
    updated_cfg.total_timeout = Duration::from_secs(20);
    translator.reconfigure(updated_cfg);
    assert_eq!(translator.config().total_timeout, Duration::from_secs(20));

    clock.advance(250);
    let _ = translator
        .translate(req_en_to_zh("Second call"))
        .await
        .expect("second ok");
    assert_eq!(transport.hits_matching(DEEPL_FREE_URL), 1);

    // Rebind cache dir and verify subsequent immediate persist writes ONLY to dir_b.
    store.flush().await;
    let _ = std::fs::remove_file(&path_a);
    translator
        .rebind_cache_dir(dir_b.path().to_path_buf())
        .await;
    translator.reset_cooldowns().await;
    store.flush().await;
    assert!(!path_a.exists());
    assert!(path_b.exists());

    // After reset_cooldowns, DeepL is no longer cooling and is hit again.
    clock.advance(250);
    let _ = translator
        .translate(req_en_to_zh("Third call"))
        .await
        .expect("third ok");
    assert_eq!(transport.hits_matching(DEEPL_FREE_URL), 2);
}

#[derive(Clone)]
struct CancelSpyTransport {
    cancelled_upstream: Arc<AtomicUsize>,
    started: Arc<tokio::sync::Notify>,
}

impl HttpTransport for CancelSpyTransport {
    fn execute<'a>(&'a self, _req: HttpRequest) -> BoxFuture<'a, Result<HttpResponse, HttpError>> {
        let cancelled_upstream = Arc::clone(&self.cancelled_upstream);
        let started = Arc::clone(&self.started);
        Box::pin(async move {
            started.notify_waiters();
            struct DropGuard(Arc<AtomicUsize>, bool);
            impl Drop for DropGuard {
                fn drop(&mut self) {
                    if !self.1 {
                        self.0.fetch_add(1, Ordering::SeqCst);
                    }
                }
            }
            let _guard = DropGuard(cancelled_upstream, false);
            tokio::time::sleep(Duration::from_secs(10)).await;
            Err(HttpError::Timeout)
        })
    }
}

#[tokio::test]
async fn single_flight_all_waiters_cancel_aborts_shared_upstream() {
    let cancelled_upstream = Arc::new(AtomicUsize::new(0));
    let started = Arc::new(tokio::sync::Notify::new());
    let transport = Arc::new(CancelSpyTransport {
        cancelled_upstream: cancelled_upstream.clone(),
        started: started.clone(),
    });
    let mut cfg = WaterfallConfig::default();
    cfg.tier2.pool_routing_mode = PoolRoutingMode::Sequential;
    cfg.tier3.enabled = false;
    let translator = FreeTranslator::builder()
        .config(cfg)
        .public_transport(transport)
        .rng(Arc::new(FixedRng(0.0)))
        .build()
        .expect("translator");

    let c1 = CancellationToken::new();
    let c2 = CancellationToken::new();
    let c1_trig = c1.clone();
    let c2_trig = c2.clone();
    let t1 = translator.clone();
    let t2 = translator.clone();

    let h1 = tokio::spawn(async move {
        let mut r = req_en_to_zh("Abort me");
        r.cancel = Some(c1);
        t1.translate(r).await
    });
    let h2 = tokio::spawn(async move {
        let mut r = req_en_to_zh("Abort me");
        r.cancel = Some(c2);
        t2.translate(r).await
    });

    started.notified().await;
    c1_trig.cancel();
    assert!(matches!(
        h1.await.expect("h1"),
        Err(TranslateError::Cancelled)
    ));
    // Waiter 2 is still alive so the upstream future must still be running.
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(cancelled_upstream.load(Ordering::SeqCst), 0);

    c2_trig.cancel();
    assert!(matches!(
        h2.await.expect("h2"),
        Err(TranslateError::Cancelled)
    ));
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(cancelled_upstream.load(Ordering::SeqCst) >= 1);
}
