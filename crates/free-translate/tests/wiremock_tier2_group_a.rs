use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use free_translate::ports::{
    BoxFuture, Clock, HttpError, HttpMethod, HttpRequest, HttpResponse, HttpTransport,
    ReqwestTransport, RngSource,
};
use free_translate::{
    EngineContext, EngineError, FailureCategory, GoogleRequestGate, LangCode, Tier2EngineDeps,
    TransportLease, build_tier2_group_a_engines, find_tier2_engine, translate_tier2_engine_batch,
    translate_tier2_engine_scalar,
};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use url::Url;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[derive(Default)]
struct FakeClock(AtomicU64);

impl FakeClock {
    fn new(start_ms: u64) -> Self {
        Self(AtomicU64::new(start_ms))
    }

    #[allow(dead_code)]
    fn advance(&self, delta_ms: u64) {
        self.0.fetch_add(delta_ms, Ordering::SeqCst);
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

#[derive(Clone, Debug)]
struct RecordedRequest {
    method: HttpMethod,
    url: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl RecordedRequest {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    fn body_str(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

type RouteHandler =
    Arc<dyn Fn(&HttpRequest, usize) -> Option<Result<HttpResponse, HttpError>> + Send + Sync>;

#[derive(Clone)]
struct RewriteTransport {
    inner: ReqwestTransport,
    /// Maps `(host, path)` -> mock server base URL (e.g. `http://127.0.0.1:12345`).
    routes: Arc<HashMap<(String, String), String>>,
    recorded: Arc<Mutex<Vec<RecordedRequest>>>,
    calls: Arc<AtomicUsize>,
    interceptor: Option<RouteHandler>,
}

impl RewriteTransport {
    fn new(routes: Vec<(&str, &str, String)>) -> Self {
        let map = routes
            .into_iter()
            .map(|(host, p, base)| ((host.to_string(), p.to_string()), base))
            .collect();
        Self {
            inner: ReqwestTransport::self_hosted().expect("self_hosted transport"),
            routes: Arc::new(map),
            recorded: Arc::new(Mutex::new(Vec::new())),
            calls: Arc::new(AtomicUsize::new(0)),
            interceptor: None,
        }
    }

    #[allow(dead_code)]
    fn with_interceptor(mut self, handler: RouteHandler) -> Self {
        self.interceptor = Some(handler);
        self
    }

    fn recorded(&self) -> Vec<RecordedRequest> {
        self.recorded.lock().clone()
    }
}

impl HttpTransport for RewriteTransport {
    fn execute<'a>(
        &'a self,
        mut req: HttpRequest,
    ) -> BoxFuture<'a, Result<HttpResponse, HttpError>> {
        let recorded = Arc::clone(&self.recorded);
        let routes = Arc::clone(&self.routes);
        let inner = self.inner.clone();
        let interceptor = self.interceptor.clone();
        let call_idx = self.calls.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            recorded.lock().push(RecordedRequest {
                method: req.method,
                url: req.url.clone(),
                headers: req.headers.clone(),
                body: req.body.clone().unwrap_or_default(),
            });
            if let Some(handler) = interceptor
                && let Some(res) = handler(&req, call_idx)
            {
                return res;
            }
            let parsed = Url::parse(&req.url).map_err(|_| HttpError::InvalidUrl)?;
            let host = parsed.host_str().unwrap_or_default().to_string();
            let req_path = parsed.path().to_string();
            if let Some(base) = routes.get(&(host, req_path.clone())) {
                let mut rewritten = format!("{base}{req_path}");
                if let Some(q) = parsed.query() {
                    rewritten.push('?');
                    rewritten.push_str(q);
                }
                req.url = rewritten;
            }
            inner.execute(req).await
        })
    }
}

fn make_deps(
    transport: RewriteTransport,
    clock: Arc<FakeClock>,
    mymemory_email: Option<String>,
) -> Tier2EngineDeps {
    Tier2EngineDeps {
        transport: Arc::new(transport),
        clock: clock.clone(),
        rng: Arc::new(FixedRng(0.25)),
        google_gate: GoogleRequestGate::new(clock),
        mymemory_email,
    }
}

fn make_ctx<'a>(
    source: &'a LangCode,
    target: &'a LangCode,
    now_ms: u64,
    timeout_ms: u64,
) -> EngineContext<'a> {
    EngineContext {
        source_lang: source,
        target_lang: target,
        attempt_timeout: Duration::from_millis(timeout_ms),
        deadline_at_ms: now_ms + timeout_ms,
        cancel: CancellationToken::new(),
        lease: TransportLease::noop(),
        strict_lines: false,
        split_lines: true,
    }
}

#[tokio::test]
async fn microsoft_escapes_unescapes_once_and_maps_languages() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/translate/translatetext"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"translations": [{"text": "甲 &amp; 乙 &lt;b&gt; &quot;丙&quot; &#39;丁&#039;"}]},
            {"translations": [{"text": "字面 &amp;lt; 保留"}]}
        ])))
        .mount(&server)
        .await;

    let transport = RewriteTransport::new(vec![(
        "edge.microsoft.com",
        "/translate/translatetext",
        server.uri(),
    )]);
    let clock = Arc::new(FakeClock::new(1_700_000_000_000));
    let engines = build_tier2_group_a_engines(&make_deps(transport.clone(), clock.clone(), None));
    let ms = find_tier2_engine(&engines, "microsoft").expect("microsoft registered");
    assert_eq!(ms.default_weight(), 5.0);
    assert_eq!(ms.max_concurrency(), 2);
    assert_eq!(ms.min_interval(), Duration::from_millis(100));

    let ctx = make_ctx(&LangCode::Auto, &LangCode::SrCyrl, clock.now_ms(), 5_000);
    let out = translate_tier2_engine_batch(
        &ms,
        &[
            "A & B <b> \"C\" 'D'".to_string(),
            "Literal &lt; kept".to_string(),
        ],
        None,
        &ctx,
    )
    .await
    .expect("microsoft batch ok");
    assert_eq!(out, vec!["甲 & 乙 <b> \"丙\" '丁'", "字面 &lt; 保留"]);

    let reqs = transport.recorded();
    assert_eq!(reqs.len(), 1);
    let req = &reqs[0];
    assert_eq!(req.method, HttpMethod::Post);
    let parsed = Url::parse(&req.url).unwrap();
    let qs: HashMap<_, _> = parsed.query_pairs().into_owned().collect();
    assert_eq!(qs.get("from").map(String::as_str), Some(""));
    assert_eq!(qs.get("to").map(String::as_str), Some("sr-Cyrl"));
    assert_eq!(
        qs.get("isEnterpriseClient").map(String::as_str),
        Some("false")
    );
    assert!(req.header("cookie").is_none());
    assert!(req.header("origin").is_none());
    assert!(req.header("referer").is_none());
    assert!(req.header("authorization").is_none());
    let body: Value = serde_json::from_str(&req.body_str()).unwrap();
    assert_eq!(
        body,
        json!([
            "A &amp; B &lt;b&gt; &quot;C&quot; &#39;D&#39;",
            "Literal &amp;lt; kept"
        ])
    );
}

#[tokio::test]
async fn microsoft_rejects_entity_multiset_mismatch_as_structural() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/translate/translatetext"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"translations": [{"text": "missing entity"}]}
        ])))
        .mount(&server)
        .await;

    let transport = RewriteTransport::new(vec![(
        "edge.microsoft.com",
        "/translate/translatetext",
        server.uri(),
    )]);
    let clock = Arc::new(FakeClock::new(1_700_000_000_000));
    let engines = build_tier2_group_a_engines(&make_deps(transport, clock.clone(), None));
    let ms = find_tier2_engine(&engines, "microsoft").expect("microsoft registered");
    let ctx = make_ctx(&LangCode::En, &LangCode::ZhHans, clock.now_ms(), 5_000);

    let err = translate_tier2_engine_scalar(&ms, "Use &nbsp; here", &ctx)
        .await
        .expect_err("entity loss must fail");
    match err {
        EngineError::Classified {
            category,
            native_batch_structural,
            ..
        } => {
            assert_eq!(category, FailureCategory::Request);
            assert!(native_batch_structural);
        }
        other => panic!("unexpected error: {other:?}"),
    }
}

fn streaming_response(
    status: u16,
    headers: Vec<(String, String)>,
    chunks: Vec<Vec<u8>>,
    polled_counter: Option<Arc<AtomicUsize>>,
) -> HttpResponse {
    let stream = futures_util::stream::unfold(
        (chunks.into_iter(), polled_counter),
        |(mut iter, counter)| async move {
            let chunk = iter.next()?;
            if let Some(c) = &counter {
                c.fetch_add(1, Ordering::SeqCst);
            }
            Some((Ok::<Vec<u8>, HttpError>(chunk), (iter, counter)))
        },
    );
    HttpResponse {
        status,
        headers,
        body: Box::pin(stream),
    }
}

fn batchexecute_body(entries: &[(usize, &str)]) -> String {
    let mut records = Vec::new();
    for (idx, text) in entries {
        let inner = json!([null, [[[null, null, null, null, null, [[text]]]]]]).to_string();
        records.push(json!([
            "wrb.fr",
            "MkEWBc",
            inner,
            null,
            null,
            null,
            idx.to_string()
        ]));
    }
    let line = serde_json::to_string(&records).unwrap();
    format!(")]}}'\n123\n{line}\n")
}

#[tokio::test]
async fn google_translate_html_wraps_pre_sets_api_key_and_image_context_slots() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/translateHtml"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([[
            "<pre>甲 &amp;lt; &#x4e2d; &apos;ok&apos;</pre>",
            "<pre>乙</pre>"
        ]])))
        .expect(1)
        .mount(&server)
        .await;

    let transport = RewriteTransport::new(vec![(
        "translate-pa.googleapis.com",
        "/v1/translateHtml",
        server.uri(),
    )]);
    let clock = Arc::new(FakeClock::new(1_700_000_000_000));
    let engines = build_tier2_group_a_engines(&make_deps(transport.clone(), clock.clone(), None));
    let google = find_tier2_engine(&engines, "google").expect("google registered");
    assert_eq!(google.default_weight(), 3.0);
    assert_eq!(google.max_concurrency(), 1);
    assert_eq!(google.min_interval(), Duration::from_millis(200));

    let ctx = make_ctx(&LangCode::Nb, &LangCode::ZhHant, clock.now_ms(), 5_000);
    let out = translate_tier2_engine_batch(
        &google,
        &["A &lt; X 'ok'".to_string(), "B".to_string()],
        None,
        &ctx,
    )
    .await
    .expect("google html ok");
    assert_eq!(out, vec!["甲 &lt; 中 'ok'", "乙"]);

    let reqs = transport.recorded();
    assert_eq!(reqs.len(), 1);
    assert_eq!(
        reqs[0].header("content-type"),
        Some("application/json+protobuf")
    );
    let expected_google_aut =
        free_translate::providers::tier2_pool::group_a::google::google_browser_public_aut();
    assert_eq!(expected_google_aut.len(), 39);
    assert_eq!(
        reqs[0].header("x-goog-api-key"),
        Some(expected_google_aut)
    );
    let body: Value = serde_json::from_str(&reqs[0].body_str()).unwrap();
    assert_eq!(
        body,
        json!([
            [
                ["<pre>A &amp;lt; X &#39;ok&#39;</pre>", "<pre>B</pre>"],
                "no",
                "zh-TW"
            ],
            "wt_lib"
        ])
    );

    // Now verify image context mode groups short labels with data-fr-slot and restores text.
    let img_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/translateHtml"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([[
            "<p><span data-fr-slot=\"0\">保存。</span> <span data-fr-slot=\"1\">取消。</span></p>"
        ]])))
        .mount(&img_server)
        .await;
    let img_transport = RewriteTransport::new(vec![(
        "translate-pa.googleapis.com",
        "/v1/translateHtml",
        img_server.uri(),
    )]);
    let img_engines =
        build_tier2_group_a_engines(&make_deps(img_transport.clone(), clock.clone(), None));
    let img_google = find_tier2_engine(&img_engines, "google").expect("google registered");
    let img_ctx = make_ctx(&LangCode::En, &LangCode::ZhHans, clock.now_ms(), 5_000);
    let img_out = translate_tier2_engine_batch(
        &img_google,
        &["Save".to_string(), "Cancel".to_string()],
        Some(&[0, 1]),
        &img_ctx,
    )
    .await
    .expect("google image context ok");
    assert_eq!(img_out, vec!["保存", "取消"]);
    let img_body: Value = serde_json::from_str(&img_transport.recorded()[0].body_str()).unwrap();
    assert_eq!(
        img_body[0][0][0],
        "<p><span data-fr-slot=\"0\">Save.</span> <span data-fr-slot=\"1\">Cancel.</span></p>"
    );
}

#[tokio::test]
async fn google_fallbacks_list_and_batchexecute_com_and_uk_with_slot_reordering() {
    let html_server = MockServer::start().await;
    let list_server = MockServer::start().await;
    let com_server = MockServer::start().await;
    let uk_server = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/v1/translateHtml"))
        .respond_with(ResponseTemplate::new(500).set_body_string("server error"))
        .mount(&html_server)
        .await;
    Mock::given(method("POST"))
        .and(path("/translate_a/t"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!([["你好", "en"], ["世界", "en"]])),
        )
        .mount(&list_server)
        .await;

    let clock = Arc::new(FakeClock::new(1_700_000_000_000));
    let transport = RewriteTransport::new(vec![
        (
            "translate-pa.googleapis.com",
            "/v1/translateHtml",
            html_server.uri(),
        ),
        (
            "translate.googleapis.com",
            "/translate_a/t",
            list_server.uri(),
        ),
        (
            "translate.google.com",
            "/_/TranslateWebserverUi/data/batchexecute",
            com_server.uri(),
        ),
        (
            "translate.google.co.uk",
            "/_/TranslateWebserverUi/data/batchexecute",
            uk_server.uri(),
        ),
    ]);
    let engines = build_tier2_group_a_engines(&make_deps(transport.clone(), clock.clone(), None));
    let google = find_tier2_engine(&engines, "google").expect("google registered");
    let ctx = make_ctx(&LangCode::Auto, &LangCode::ZhHans, clock.now_ms(), 5_000);
    let list_out = translate_tier2_engine_batch(
        &google,
        &["Hello".to_string(), "World".to_string()],
        None,
        &ctx,
    )
    .await
    .expect("translateList fallback ok");
    assert_eq!(list_out, vec!["你好", "世界"]);
    let list_req = transport
        .recorded()
        .into_iter()
        .find(|r| r.url.contains("translate_a/t"))
        .expect("list request recorded");
    let parsed = Url::parse(&list_req.url).unwrap();
    let qs: HashMap<_, _> = parsed.query_pairs().into_owned().collect();
    assert_eq!(qs.get("client").map(String::as_str), Some("gtx"));
    assert_eq!(qs.get("sl").map(String::as_str), Some("auto"));
    assert_eq!(qs.get("tl").map(String::as_str), Some("zh-CN"));
    assert_eq!(qs.get("dt").map(String::as_str), Some("t"));
    let form_pairs: Vec<(String, String)> = form_urlencoded::parse(list_req.body_str().as_bytes())
        .into_owned()
        .collect();
    assert_eq!(
        form_pairs,
        vec![
            ("q".to_string(), "Hello".to_string()),
            ("q".to_string(), "World".to_string())
        ]
    );

    // Cool down list endpoint and test batchexecute .com out-of-order slot restoration.
    list_server.reset().await;
    Mock::given(method("POST"))
        .and(path("/translate_a/t"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&list_server)
        .await;
    Mock::given(method("POST"))
        .and(path("/_/TranslateWebserverUi/data/batchexecute"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(batchexecute_body(&[(1, "第二个"), (0, "第一个")])),
        )
        .mount(&com_server)
        .await;
    clock.advance(500);
    let ctx2 = make_ctx(&LangCode::En, &LangCode::ZhHans, clock.now_ms(), 5_000);
    let com_out = translate_tier2_engine_batch(
        &google,
        &["First".to_string(), "Second".to_string()],
        None,
        &ctx2,
    )
    .await
    .expect("batchexecute .com ok");
    assert_eq!(com_out, vec!["第一个", "第二个"]);

    // Return duplicate slot on .com and valid out-of-order response on .co.uk -> falls through.
    com_server.reset().await;
    Mock::given(method("POST"))
        .and(path("/_/TranslateWebserverUi/data/batchexecute"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(batchexecute_body(&[(0, "dupA"), (0, "dupB")])),
        )
        .mount(&com_server)
        .await;
    Mock::given(method("POST"))
        .and(path("/_/TranslateWebserverUi/data/batchexecute"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(batchexecute_body(&[(1, "英伦二"), (0, "英伦一")])),
        )
        .mount(&uk_server)
        .await;
    clock.advance(500);
    let ctx3 = make_ctx(&LangCode::En, &LangCode::ZhHans, clock.now_ms(), 5_000);
    let uk_out = translate_tier2_engine_batch(
        &google,
        &["One".to_string(), "Two".to_string()],
        None,
        &ctx3,
    )
    .await
    .expect("batchexecute .co.uk ok");
    assert_eq!(uk_out, vec!["英伦一", "英伦二"]);

    // When both .com and .co.uk return malformed slot IDs while html/list are cooled,
    // verify native_batch_structural = true.
    uk_server.reset().await;
    Mock::given(method("POST"))
        .and(path("/_/TranslateWebserverUi/data/batchexecute"))
        .respond_with(ResponseTemplate::new(200).set_body_string(batchexecute_body(&[(5, "oob")])))
        .mount(&uk_server)
        .await;
    clock.advance(500);
    let ctx4 = make_ctx(&LangCode::En, &LangCode::ZhHans, clock.now_ms(), 5_000);
    let err = translate_tier2_engine_batch(
        &google,
        &["One".to_string(), "Two".to_string()],
        None,
        &ctx4,
    )
    .await
    .expect_err("all structural failures must surface");
    match err {
        EngineError::Classified {
            category,
            native_batch_structural,
            ..
        } => {
            assert_eq!(category, FailureCategory::Request);
            assert!(native_batch_structural);
        }
        other => panic!("unexpected error: {other:?}"),
    }
}

#[tokio::test]
async fn google_429_freezes_gate_before_reading_body() {
    let body_polled = Arc::new(AtomicUsize::new(0));
    let polled_clone = Arc::clone(&body_polled);
    let interceptor: RouteHandler = Arc::new(move |req, _idx| {
        if req.url.contains("translateHtml") {
            Some(Ok(streaming_response(
                429,
                vec![("retry-after".to_string(), "5".to_string())],
                vec![b"should never be read".to_vec()],
                Some(polled_clone.clone()),
            )))
        } else {
            None
        }
    });
    let transport = RewriteTransport::new(vec![]).with_interceptor(interceptor);
    let clock = Arc::new(FakeClock::new(1_700_000_000_000));
    let gate = GoogleRequestGate::new(clock.clone());
    let deps = Tier2EngineDeps {
        transport: Arc::new(transport),
        clock: clock.clone(),
        rng: Arc::new(FixedRng(0.0)),
        google_gate: gate.clone(),
        mymemory_email: None,
    };
    let engines = build_tier2_group_a_engines(&deps);
    let google = find_tier2_engine(&engines, "google").expect("google registered");
    let ctx = make_ctx(&LangCode::En, &LangCode::ZhHans, clock.now_ms(), 5_000);
    let err = translate_tier2_engine_scalar(&google, "Hello", &ctx)
        .await
        .expect_err("429 must fail");
    assert_eq!(err.category(), FailureCategory::RateLimit);
    assert_eq!(err.status(), Some(429));
    assert_eq!(
        body_polled.load(Ordering::SeqCst),
        0,
        "429 response body must not be read"
    );

    // Gate must already be frozen until now + 5000ms.
    let cancel = CancellationToken::new();
    let gate_err = gate
        .acquire(clock.now_ms() + 1_000, &cancel)
        .await
        .err()
        .expect("gate must fast-fail while paused");
    assert_eq!(gate_err.category(), FailureCategory::RateLimit);
    assert_eq!(gate_err.status(), Some(429));
}

#[tokio::test]
async fn google_400_xsrf_cross_chunk_window_cools_endpoint_300s() {
    let html_calls = Arc::new(AtomicUsize::new(0));
    let html_calls_clone = Arc::clone(&html_calls);
    let list_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/translate_a/t"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!(["好"])))
        .mount(&list_server)
        .await;

    let interceptor: RouteHandler = Arc::new(move |req, _idx| {
        if req.url.contains("translateHtml") {
            html_calls_clone.fetch_add(1, Ordering::SeqCst);
            // Split `"xsrf"` across an 8192-byte chunk boundary.
            let mut chunk1 = vec![b'a'; 8192];
            chunk1.extend_from_slice(br#"<!doc"#);
            let mut chunk2 = br#"type html>{"err":"#.to_vec();
            chunk2.extend_from_slice(br#""xs"#);
            let chunk3 = br#"rf"}"#.to_vec();
            Some(Ok(streaming_response(
                400,
                vec![("content-type".to_string(), "text/html".to_string())],
                vec![chunk1, chunk2, chunk3],
                None,
            )))
        } else {
            None
        }
    });
    let com_server = MockServer::start().await;
    let uk_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/_/TranslateWebserverUi/data/batchexecute"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&com_server)
        .await;
    Mock::given(method("POST"))
        .and(path("/_/TranslateWebserverUi/data/batchexecute"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&uk_server)
        .await;
    let transport = RewriteTransport::new(vec![
        (
            "translate.googleapis.com",
            "/translate_a/t",
            list_server.uri(),
        ),
        (
            "translate.google.com",
            "/_/TranslateWebserverUi/data/batchexecute",
            com_server.uri(),
        ),
        (
            "translate.google.co.uk",
            "/_/TranslateWebserverUi/data/batchexecute",
            uk_server.uri(),
        ),
    ])
    .with_interceptor(interceptor);
    let clock = Arc::new(FakeClock::new(1_700_000_000_000));
    let deps = Tier2EngineDeps {
        transport: Arc::new(transport),
        clock: clock.clone(),
        rng: Arc::new(FixedRng(0.0)),
        google_gate: GoogleRequestGate::new(clock.clone()),
        mymemory_email: None,
    };
    let engines = build_tier2_group_a_engines(&deps);
    let google = find_tier2_engine(&engines, "google").expect("google registered");

    // 1st call hits translateHtml (400 + xsrf across chunks -> 300s cooldown), falls back to list.
    let ctx1 = make_ctx(&LangCode::En, &LangCode::ZhHans, clock.now_ms(), 5_000);
    assert_eq!(
        translate_tier2_engine_scalar(&google, "Good", &ctx1)
            .await
            .expect("list fallback ok"),
        "好"
    );
    assert_eq!(html_calls.load(Ordering::SeqCst), 1);

    // 2nd call at +299s: even with list failing 500, html must stay skipped while cooling.
    list_server.reset().await;
    Mock::given(method("POST"))
        .and(path("/translate_a/t"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&list_server)
        .await;
    clock.advance(299_000);
    let ctx2 = make_ctx(&LangCode::En, &LangCode::ZhHans, clock.now_ms(), 5_000);
    let err2 = translate_tier2_engine_scalar(&google, "Good", &ctx2)
        .await
        .expect_err("list 500 and html cooled must fail");
    assert_eq!(err2.category(), FailureCategory::Unavailable);
    assert_eq!(html_calls.load(Ordering::SeqCst), 1);

    // 3rd call at +301s: html cooldown expired, so html must be probed again.
    clock.advance(2_000);
    let ctx3 = make_ctx(&LangCode::En, &LangCode::ZhHans, clock.now_ms(), 5_000);
    let _ = translate_tier2_engine_scalar(&google, "Good", &ctx3).await;
    assert_eq!(html_calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn volcengine_maps_chinese_scripts_and_checks_status_code() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/crx/translate/v1/"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "base_resp": {"status_code": 0},
            "translation": "  你好，世界。  "
        })))
        .mount(&server)
        .await;

    let transport = RewriteTransport::new(vec![(
        "translate.volcengine.com",
        "/crx/translate/v1/",
        server.uri(),
    )]);
    let clock = Arc::new(FakeClock::new(1_700_000_000_000));
    let engines = build_tier2_group_a_engines(&make_deps(transport.clone(), clock.clone(), None));
    let engine = find_tier2_engine(&engines, "volcengineFree").expect("volcengineFree registered");
    assert_eq!(engine.default_weight(), 3.0);
    assert_eq!(engine.max_concurrency(), 1);
    assert_eq!(engine.min_interval(), Duration::from_millis(300));

    let ctx = make_ctx(&LangCode::ZhHant, &LangCode::ZhHans, clock.now_ms(), 5_000);
    let out = translate_tier2_engine_scalar(&engine, "繁體", &ctx)
        .await
        .expect("volcengine ok");
    assert_eq!(out, "你好，世界。");
    let body: Value = serde_json::from_str(&transport.recorded()[0].body_str()).unwrap();
    assert_eq!(
        body,
        json!({"source_language": "zh", "target_language": "zh", "text": "繁體"})
    );

    // Traditional target stays `zh-Hant`.
    let ctx_hant = make_ctx(&LangCode::En, &LangCode::ZhHant, clock.now_ms(), 5_000);
    let _ = translate_tier2_engine_scalar(&engine, "Hello", &ctx_hant)
        .await
        .expect("volcengine hant ok");
    let body_hant: Value = serde_json::from_str(&transport.recorded()[1].body_str()).unwrap();
    assert_eq!(body_hant["target_language"], "zh-Hant");

    // Non-zero status_code fails as Unavailable.
    server.reset().await;
    Mock::given(method("POST"))
        .and(path("/crx/translate/v1/"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "base_resp": {"status_code": 1001},
            "translation": "bad"
        })))
        .mount(&server)
        .await;
    let err = translate_tier2_engine_scalar(&engine, "Hello", &ctx_hant)
        .await
        .expect_err("non-zero status_code must fail");
    assert_eq!(err.category(), FailureCategory::Unavailable);
}

#[tokio::test]
async fn yandex_uses_android_uuid_empty_body_and_rejects_traditional_chinese() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/tr.json/translate"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "code": 200,
            "text": ["你好", "世界"]
        })))
        .mount(&server)
        .await;

    let transport = RewriteTransport::new(vec![(
        "translate.yandex.net",
        "/api/v1/tr.json/translate",
        server.uri(),
    )]);
    let clock = Arc::new(FakeClock::new(1_700_000_000_000));
    let engines = build_tier2_group_a_engines(&make_deps(transport.clone(), clock.clone(), None));
    let engine = find_tier2_engine(&engines, "yandexFree").expect("yandexFree registered");
    assert_eq!(engine.default_weight(), 1.0);
    assert_eq!(engine.max_concurrency(), 1);
    assert_eq!(engine.min_interval(), Duration::from_millis(300));
    assert!(!engine.supports_direction(&LangCode::En, &LangCode::ZhHant));

    // Reject Traditional Chinese target with 400 Request without hitting network.
    let ctx_hant = make_ctx(&LangCode::En, &LangCode::ZhHant, clock.now_ms(), 5_000);
    let err_hant = translate_tier2_engine_scalar(&engine, "Hello", &ctx_hant)
        .await
        .expect_err("yandex must reject zh-Hant target");
    assert_eq!(err_hant.category(), FailureCategory::Request);
    assert_eq!(err_hant.status(), Some(400));
    assert!(transport.recorded().is_empty());

    // Auto source omits source_lang; UUID has no dashes and ends with -0-0; body is empty.
    let ctx_auto = make_ctx(&LangCode::Auto, &LangCode::ZhHans, clock.now_ms(), 5_000);
    let out = translate_tier2_engine_scalar(&engine, "Hello", &ctx_auto)
        .await
        .expect("yandex ok");
    assert_eq!(out, "你好世界");
    let req = &transport.recorded()[0];
    assert!(req.body.is_empty());
    assert_eq!(req.header("content-type"), Some("application/json"));
    let parsed = Url::parse(&req.url).unwrap();
    let qs: HashMap<_, _> = parsed.query_pairs().into_owned().collect();
    assert!(!qs.contains_key("source_lang"));
    assert_eq!(qs.get("srv").map(String::as_str), Some("android"));
    assert_eq!(qs.get("target_lang").map(String::as_str), Some("zh"));
    let id = qs.get("id").expect("id param");
    assert!(id.ends_with("-0-0"));
    let hex_part = id.strip_suffix("-0-0").unwrap();
    assert_eq!(hex_part.len(), 32);
    assert!(hex_part.chars().all(|c| c.is_ascii_hexdigit()));

    // Business code 403 maps to Blocked.
    server.reset().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/tr.json/translate"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"code": 403, "text": []})))
        .mount(&server)
        .await;
    let err_code = translate_tier2_engine_scalar(&engine, "Hello", &ctx_auto)
        .await
        .expect_err("business 403 must fail");
    assert_eq!(err_code.category(), FailureCategory::Blocked);
    assert_eq!(err_code.status(), Some(403));
}

#[tokio::test]
async fn alibaba_caches_csrf_5min_submits_multipart_and_refreshes_once() {
    let csrf_hits = Arc::new(AtomicUsize::new(0));
    let text_hits = Arc::new(AtomicUsize::new(0));
    let csrf_hits_c = Arc::clone(&csrf_hits);
    let text_hits_c = Arc::clone(&text_hits);

    let interceptor: RouteHandler = Arc::new(move |req, _idx| {
        if req.url.ends_with("/api/translate/csrftoken") {
            let n = csrf_hits_c.fetch_add(1, Ordering::SeqCst) + 1;
            let body = json!({
                "token": format!("csrf-tok-{n}"),
                "headerName": "X-XSRF-TOKEN_PROPERTY_ITEM"
            })
            .to_string();
            return Some(Ok(streaming_response(
                200,
                vec![("content-type".to_string(), "application/json".to_string())],
                vec![body.into_bytes()],
                None,
            )));
        }
        if req.url.ends_with("/api/translate/text") {
            let n = text_hits_c.fetch_add(1, Ordering::SeqCst) + 1;
            let hdr = req
                .headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("x-xsrf-token_property_item"))
                .map(|(_, v)| v.as_str())
                .unwrap_or("");
            if n == 2 {
                // Simulate business XSRF rejection on cached token -> triggers 1 refresh retry.
                let body = json!({
                    "success": false,
                    "httpStatusCode": 403,
                    "code": "CSRF_INVALID",
                    "message": "invalid csrf"
                })
                .to_string();
                return Some(Ok(streaming_response(
                    200,
                    vec![("content-type".to_string(), "application/json".to_string())],
                    vec![body.into_bytes()],
                    None,
                )));
            }
            let body = json!({
                "success": true,
                "data": {"translateText": format!("译文-{hdr}")}
            })
            .to_string();
            return Some(Ok(streaming_response(
                200,
                vec![("content-type".to_string(), "application/json".to_string())],
                vec![body.into_bytes()],
                None,
            )));
        }
        None
    });

    let transport = RewriteTransport::new(vec![]).with_interceptor(interceptor);
    let clock = Arc::new(FakeClock::new(1_700_000_000_000));
    let engines = build_tier2_group_a_engines(&make_deps(transport.clone(), clock.clone(), None));
    let engine = find_tier2_engine(&engines, "alibabaFree").expect("alibabaFree registered");
    assert_eq!(engine.default_weight(), 3.0);
    assert_eq!(engine.max_concurrency(), 1);
    assert_eq!(engine.min_interval(), Duration::from_millis(300));

    // 1st call fetches csrf-tok-1 and posts multipart/form-data.
    let ctx1 = make_ctx(&LangCode::En, &LangCode::ZhHans, clock.now_ms(), 5_000);
    let out1 = translate_tier2_engine_scalar(&engine, "Hello", &ctx1)
        .await
        .expect("alibaba 1st ok");
    assert_eq!(out1, "译文-csrf-tok-1");
    assert_eq!(csrf_hits.load(Ordering::SeqCst), 1);

    let first_post = &transport.recorded()[1];
    assert_eq!(
        first_post.header("x-xsrf-token_property_item"),
        Some("csrf-tok-1")
    );
    assert!(
        first_post
            .header("content-type")
            .unwrap_or("")
            .starts_with("multipart/form-data; boundary=")
    );
    let multipart = first_post.body_str();
    assert!(multipart.contains("name=\"query\"\r\n\r\nHello"));
    assert!(multipart.contains("name=\"srcLang\"\r\n\r\nen"));
    assert!(multipart.contains("name=\"tgtLang\"\r\n\r\nzh"));
    assert!(multipart.contains("name=\"domain\"\r\n\r\ngeneral"));
    assert!(multipart.contains("name=\"_csrf\"\r\n\r\ncsrf-tok-1"));

    // 2nd call within 5min reuses cached token -> gets XSRF rejection -> clears cache, fetches tok-2, retries once.
    clock.advance(60_000);
    let ctx2 = make_ctx(&LangCode::En, &LangCode::ZhHant, clock.now_ms(), 5_000);
    let out2 = translate_tier2_engine_scalar(&engine, "World", &ctx2)
        .await
        .expect("alibaba refresh retry ok");
    assert_eq!(out2, "译文-csrf-tok-2");
    assert_eq!(csrf_hits.load(Ordering::SeqCst), 2);
    assert_eq!(text_hits.load(Ordering::SeqCst), 3);

    // 3rd call after 5min TTL expiry refreshes automatically to tok-3.
    clock.advance(5 * 60_000 + 1);
    let ctx3 = make_ctx(&LangCode::En, &LangCode::ZhHans, clock.now_ms(), 5_000);
    let out3 = translate_tier2_engine_scalar(&engine, "Again", &ctx3)
        .await
        .expect("alibaba expired csrf refresh ok");
    assert_eq!(out3, "译文-csrf-tok-3");
    assert_eq!(csrf_hits.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn lara_sends_webapp_header_maps_languages_and_joins_segments() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/translate/segmented"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": 200,
            "content": {
                "translations": [
                    {"translation": "大家好，"},
                    {"translation": "世界。"}
                ]
            }
        })))
        .mount(&server)
        .await;

    let transport = RewriteTransport::new(vec![(
        "webapi.laratranslate.com",
        "/translate/segmented",
        server.uri(),
    )]);
    let clock = Arc::new(FakeClock::new(1_700_000_000_000));
    let engines = build_tier2_group_a_engines(&make_deps(transport.clone(), clock.clone(), None));
    let engine = find_tier2_engine(&engines, "laraFree").expect("laraFree registered");
    assert_eq!(engine.default_weight(), 2.0);
    assert_eq!(engine.max_concurrency(), 1);
    assert_eq!(engine.min_interval(), Duration::from_millis(1_000));

    let ctx = make_ctx(&LangCode::Auto, &LangCode::ZhHans, clock.now_ms(), 5_000);
    let out = translate_tier2_engine_scalar(&engine, "Hi world", &ctx)
        .await
        .expect("lara ok");
    assert_eq!(out, "大家好，世界。");
    let req = &transport.recorded()[0];
    assert_eq!(req.header("x-lara-client"), Some("Webapp"));
    let body: Value = serde_json::from_str(&req.body_str()).unwrap();
    assert_eq!(
        body,
        json!({
            "q": "Hi world",
            "source": "",
            "target": "zh-CN",
            "source_hint": "",
            "style": "faithful",
            "content_type": "text/plain",
            "adapt_to": [],
            "glossaries": [],
            "instructions": []
        })
    );
}

#[tokio::test]
async fn youdao_jsonapi_verifies_md5_sign_direction_and_repairs_frterm() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/jsonapi_s"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "fanyi": {
                "type": "en2zh-CHS",
                "tran": "使用 FRTERM aabbccddeeff 0 和 __FRTERM_aabbccddeeff_1__"
            }
        })))
        .mount(&server)
        .await;

    let transport = RewriteTransport::new(vec![("dict.youdao.com", "/jsonapi_s", server.uri())]);
    let clock = Arc::new(FakeClock::new(1_700_000_000_120));
    let engines = build_tier2_group_a_engines(&make_deps(transport.clone(), clock.clone(), None));
    let engine = find_tier2_engine(&engines, "youdaoFree").expect("youdaoFree registered");
    assert_eq!(engine.default_weight(), 2.0);
    assert_eq!(engine.max_concurrency(), 1);
    assert_eq!(engine.min_interval(), Duration::from_millis(300));

    let query = "Use __FRTERM_aabbccddeeff_0__ and __FRTERM_aabbccddeeff_1__";
    let ctx = make_ctx(&LangCode::En, &LangCode::ZhHans, clock.now_ms(), 5_000);
    let out = translate_tier2_engine_scalar(&engine, query, &ctx)
        .await
        .expect("youdao jsonapi ok");
    assert_eq!(
        out,
        "使用 __FRTERM_aabbccddeeff_0__ 和 __FRTERM_aabbccddeeff_1__"
    );

    let req = &transport.recorded()[0];
    let parsed = Url::parse(&req.url).unwrap();
    let qs: HashMap<_, _> = parsed.query_pairs().into_owned().collect();
    let expected_ts =
        (1_700_000_000_120_u64 + ((query.encode_utf16().count() + 16) % 10) as u64).to_string();
    let q_digest = free_translate::text::md5_hex(format!("{query}webfanyi.webmain").as_bytes());
    let expected_sign = free_translate::text::md5_hex(
        format!("webmain{query}{expected_ts}t2he2k4m2g6QKRigK0KAmSpXKgAezyWg{q_digest}").as_bytes(),
    );
    assert_eq!(qs.get("t").map(String::as_str), Some(expected_ts.as_str()));
    assert_eq!(
        qs.get("sign").map(String::as_str),
        Some(expected_sign.as_str())
    );
    assert_eq!(qs.get("from").map(String::as_str), Some("en"));
    assert_eq!(qs.get("to").map(String::as_str), Some("zh-CHS"));

    // Reversed fanyi.type must be rejected as Request error.
    server.reset().await;
    Mock::given(method("GET"))
        .and(path("/jsonapi_s"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "fanyi": {"type": "zh-CHS2en", "tran": "reversed"}
        })))
        .mount(&server)
        .await;
    let err = translate_tier2_engine_scalar(&engine, "Hello", &ctx)
        .await
        .expect_err("reversed direction must fail");
    assert_eq!(err.category(), FailureCategory::Request);
}

#[tokio::test]
async fn youdao_webtranslate_bootstraps_key_sends_guest_headers_decrypts_cbc_and_maps_code_50() {
    let server = MockServer::start().await;
    let key16 = free_translate::text::md5_bytes(b"my-aes-key");
    let iv16 = free_translate::text::md5_bytes(b"my-aes-iv");
    let ok_ct = free_translate::text::aes_128_cbc_pkcs7_encrypt_base64url(
        json!({
            "code": 0,
            "translateResult": [
                [{"tgt": "第一行"}, {"tgt": "續"}],
                [{"tgt": "第二行"}]
            ]
        })
        .to_string()
        .as_bytes(),
        &key16,
        &iv16,
    )
    .unwrap();

    Mock::given(method("GET"))
        .and(path("/webtranslate/key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "code": 0,
            "data": {
                "secretKey": "sec-123",
                "aesKey": "my-aes-key",
                "aesIv": "my-aes-iv"
            }
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/webtranslate"))
        .respond_with(ResponseTemplate::new(200).set_body_string(ok_ct))
        .mount(&server)
        .await;

    let transport = RewriteTransport::new(vec![
        ("dict.youdao.com", "/webtranslate/key", server.uri()),
        ("dict.youdao.com", "/webtranslate", server.uri()),
    ]);
    let clock = Arc::new(FakeClock::new(1_700_000_000_500));
    let engines = build_tier2_group_a_engines(&make_deps(transport.clone(), clock.clone(), None));
    let engine = find_tier2_engine(&engines, "youdaoFree").expect("youdaoFree registered");

    // Traditional target routes to webtranslate.
    let ctx = make_ctx(&LangCode::En, &LangCode::ZhHant, clock.now_ms(), 5_000);
    let out = translate_tier2_engine_scalar(&engine, "Hello", &ctx)
        .await
        .expect("youdao webtranslate ok");
    assert_eq!(out, "第一行續\n第二行");

    let recs = transport.recorded();
    assert_eq!(recs.len(), 2);
    let key_qs: HashMap<_, _> = Url::parse(&recs[0].url)
        .unwrap()
        .query_pairs()
        .into_owned()
        .collect();
    let expected_key_sign = free_translate::text::md5_hex(
        b"client=fanyideskweb&mysticTime=1700000000500&product=webfanyi&key=asdjnjfenknafdfsdfsd",
    );
    assert_eq!(
        key_qs.get("sign").map(String::as_str),
        Some(expected_key_sign.as_str())
    );
    let post = &recs[1];
    assert_eq!(post.header("origin"), Some("https://fanyi.youdao.com"));
    assert_eq!(post.header("referer"), Some("https://fanyi.youdao.com/"));
    let cookie = post.header("cookie").expect("guest cookie required");
    assert!(cookie.starts_with("OUTFOX_SEARCH_USER_ID=-"));
    assert!(cookie.ends_with("@10.108.162.139"));
    let digits = cookie
        .strip_prefix("OUTFOX_SEARCH_USER_ID=-")
        .unwrap()
        .strip_suffix("@10.108.162.139")
        .unwrap();
    assert_eq!(digits.len(), 10);
    assert!(digits.chars().all(|c| c.is_ascii_digit()));

    let form: HashMap<_, _> = form_urlencoded::parse(post.body_str().as_bytes())
        .into_owned()
        .collect();
    assert_eq!(form.get("to").map(String::as_str), Some("zh-CHT"));
    let expected_post_sign = free_translate::text::md5_hex(
        b"client=fanyideskweb&mysticTime=1700000000500&product=webfanyi&key=sec-123",
    );
    assert_eq!(
        form.get("sign").map(String::as_str),
        Some(expected_post_sign.as_str())
    );

    // code == 50 inside AES-CBC ciphertext maps to Blocked.
    let blocked_ct = free_translate::text::aes_128_cbc_pkcs7_encrypt_base64url(
        json!({"code": 50}).to_string().as_bytes(),
        &key16,
        &iv16,
    )
    .unwrap();
    server.reset().await;
    Mock::given(method("GET"))
        .and(path("/webtranslate/key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "code": 0,
            "data": {"secretKey": "sec-123", "aesKey": "my-aes-key", "aesIv": "my-aes-iv"}
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/webtranslate"))
        .respond_with(ResponseTemplate::new(200).set_body_string(blocked_ct))
        .mount(&server)
        .await;
    let err = translate_tier2_engine_scalar(&engine, "Hello", &ctx)
        .await
        .expect_err("code 50 must map to Blocked");
    assert_eq!(err.category(), FailureCategory::Blocked);
}

#[tokio::test]
async fn iciba_uses_dual_key_ecb_and_rejects_traditional_chinese() {
    let server = MockServer::start().await;
    let ok_ct = free_translate::text::aes_128_ecb_pkcs7_encrypt_base64(
        json!({"err_no": 0, "out": "你好，词霸"})
            .to_string()
            .as_bytes(),
        b"aahc3TfyfCEmER33",
    )
    .unwrap();
    Mock::given(method("POST"))
        .and(path("/index.php"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"content": ok_ct})))
        .mount(&server)
        .await;

    let transport = RewriteTransport::new(vec![("ifanyi.iciba.com", "/index.php", server.uri())]);
    let clock = Arc::new(FakeClock::new(1_700_000_000_000));
    let engines = build_tier2_group_a_engines(&make_deps(transport.clone(), clock.clone(), None));
    let engine = find_tier2_engine(&engines, "icibaFree").expect("icibaFree registered");
    assert_eq!(engine.default_weight(), 2.0);
    assert_eq!(engine.max_concurrency(), 1);
    assert_eq!(engine.min_interval(), Duration::from_millis(300));
    assert!(!engine.supports_direction(&LangCode::En, &LangCode::ZhHant));

    // Reject zh-Hant target with 400 Request without network call.
    let ctx_hant = make_ctx(&LangCode::En, &LangCode::ZhHant, clock.now_ms(), 5_000);
    let err_hant = translate_tier2_engine_scalar(&engine, "Hello", &ctx_hant)
        .await
        .expect_err("iciba must reject zh-Hant target");
    assert_eq!(err_hant.category(), FailureCategory::Request);
    assert_eq!(err_hant.status(), Some(400));
    assert!(transport.recorded().is_empty());

    let ctx = make_ctx(&LangCode::En, &LangCode::ZhHans, clock.now_ms(), 5_000);
    let out = translate_tier2_engine_scalar(&engine, "Hello", &ctx)
        .await
        .expect("iciba ok");
    assert_eq!(out, "你好，词霸");
    let form: HashMap<_, _> = form_urlencoded::parse(transport.recorded()[0].body_str().as_bytes())
        .into_owned()
        .collect();
    let digest = free_translate::text::md5_hex(b"6key_web_new_fanyi6dVjYLFyzfkFkkHello");
    let expected_sign = free_translate::text::aes_128_ecb_pkcs7_encrypt_base64(
        &digest.as_bytes()[..16],
        b"L4fBtD5fLC9FQw22",
    )
    .unwrap();
    assert_eq!(
        form.get("sign").map(String::as_str),
        Some(expected_sign.as_str())
    );
    assert_eq!(form.get("client").map(String::as_str), Some("6"));
    assert_eq!(
        form.get("auth_user").map(String::as_str),
        Some("key_web_new_fanyi")
    );

    // Map business err_no 402 -> Quota, 403 -> Blocked, 429 -> RateLimit.
    for (code, expected_cat) in [
        (402, FailureCategory::Quota),
        (403, FailureCategory::Blocked),
        (429, FailureCategory::RateLimit),
    ] {
        server.reset().await;
        let ct = free_translate::text::aes_128_ecb_pkcs7_encrypt_base64(
            json!({"err_no": code, "out": ""}).to_string().as_bytes(),
            b"aahc3TfyfCEmER33",
        )
        .unwrap();
        Mock::given(method("POST"))
            .and(path("/index.php"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"content": ct})))
            .mount(&server)
            .await;
        let err = translate_tier2_engine_scalar(&engine, "Hello", &ctx)
            .await
            .expect_err("business error must fail");
        assert_eq!(err.category(), expected_cat);
        assert_eq!(err.status(), Some(code as u16));
    }
}

#[tokio::test]
async fn mymemory_enforces_500_utf8_bytes_auto_detect_quota_and_email() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/get"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "responseStatus": 200,
            "quotaFinished": false,
            "responseData": {"translatedText": "译文片段"}
        })))
        .mount(&server)
        .await;

    let transport =
        RewriteTransport::new(vec![("api.mymemory.translated.net", "/get", server.uri())]);
    let clock = Arc::new(FakeClock::new(1_700_000_000_000));
    let engines = build_tier2_group_a_engines(&make_deps(
        transport.clone(),
        clock.clone(),
        Some("dev@example.com".to_string()),
    ));
    let engine = find_tier2_engine(&engines, "myMemory").expect("myMemory registered");
    assert_eq!(engine.default_weight(), 1.0);
    assert_eq!(engine.max_concurrency(), 1);
    assert_eq!(engine.min_interval(), Duration::from_millis(1_000));

    // Low-confidence auto source must fail with 400 Request without hitting network.
    let ctx_auto = make_ctx(&LangCode::Auto, &LangCode::ZhHans, clock.now_ms(), 5_000);
    let err_short = translate_tier2_engine_scalar(&engine, "hi", &ctx_auto)
        .await
        .expect_err("ambiguous auto source must fail");
    assert_eq!(err_short.category(), FailureCategory::Request);
    assert_eq!(err_short.status(), Some(400));
    assert!(transport.recorded().is_empty());

    // High-confidence English auto source splits UTF-8 input > 500 bytes across multiple GETs.
    let long_input = "The quick brown fox is walking in the garden with the dog. ".repeat(12);
    assert!(long_input.len() > 500);
    let out = translate_tier2_engine_scalar(&engine, &long_input, &ctx_auto)
        .await
        .expect("mymemory chunked ok");
    assert!(out.contains("译文片段"));
    let recs = transport.recorded();
    assert!(recs.len() >= 2);
    for rec in &recs {
        let parsed = Url::parse(&rec.url).unwrap();
        let qs: HashMap<_, _> = parsed.query_pairs().into_owned().collect();
        let q = qs.get("q").expect("q param");
        assert!(
            q.len() <= 500,
            "chunk exceeded 500 UTF-8 bytes: {}",
            q.len()
        );
        assert_eq!(qs.get("langpair").map(String::as_str), Some("en|zh-CN"));
        assert_eq!(qs.get("de").map(String::as_str), Some("dev@example.com"));
        assert!(rec.header("authorization").is_none());
        assert!(rec.header("cookie").is_none());
    }

    // quotaFinished == true maps to Quota (429).
    server.reset().await;
    Mock::given(method("GET"))
        .and(path("/get"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "responseStatus": 200,
            "quotaFinished": true,
            "responseData": {"translatedText": "MYMEMORY WARNING"}
        })))
        .mount(&server)
        .await;
    let ctx_en = make_ctx(&LangCode::En, &LangCode::ZhHant, clock.now_ms(), 5_000);
    let err_quota = translate_tier2_engine_scalar(&engine, "Hello world", &ctx_en)
        .await
        .expect_err("quotaFinished must map to Quota");
    assert_eq!(err_quota.category(), FailureCategory::Quota);
    assert_eq!(err_quota.status(), Some(429));
}

#[test]
fn group_a_registers_all_nine_engines() {
    let clock = Arc::new(FakeClock::new(1_700_000_000_000));
    let transport = RewriteTransport::new(vec![]);
    let engines = build_tier2_group_a_engines(&make_deps(transport, clock, None));
    let ids: Vec<&str> = engines.iter().map(|e| e.id()).collect();
    assert_eq!(
        ids,
        vec![
            "microsoft",
            "google",
            "volcengineFree",
            "yandexFree",
            "alibabaFree",
            "laraFree",
            "youdaoFree",
            "icibaFree",
            "myMemory",
        ]
    );
}
