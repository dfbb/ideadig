use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use free_translate::ports::{
    BoxFuture, Clock, HttpError, HttpMethod, HttpRequest, HttpResponse, HttpTransport,
    ReqwestTransport, RngSource,
};
use free_translate::{
    EngineContext, FailureCategory, GoogleRequestGate, LangCode, Tier2EngineDeps, TransportLease,
    build_tier2_group_b_engines, find_tier2_engine, translate_tier2_engine_batch,
    translate_tier2_engine_scalar,
};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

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

struct FixedRng;

impl RngSource for FixedRng {
    fn next_f64(&self) -> f64 {
        0.5
    }
}

#[derive(Clone, Debug)]
struct RecordedRequest {
    method: HttpMethod,
    url: String,
    headers: Vec<(String, String)>,
    body: String,
}

impl RecordedRequest {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

#[derive(Clone)]
struct RecordingRewriteTransport {
    inner: ReqwestTransport,
    rewrites: Arc<HashMap<String, String>>,
    recorded: Arc<Mutex<Vec<RecordedRequest>>>,
}

impl RecordingRewriteTransport {
    fn new(rewrites: HashMap<String, String>) -> Self {
        Self {
            inner: ReqwestTransport::self_hosted().expect("self_hosted transport"),
            rewrites: Arc::new(rewrites),
            recorded: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn recorded(&self) -> Vec<RecordedRequest> {
        self.recorded.lock().clone()
    }
}

impl HttpTransport for RecordingRewriteTransport {
    fn execute<'a>(
        &'a self,
        mut req: HttpRequest,
    ) -> BoxFuture<'a, Result<HttpResponse, HttpError>> {
        let recorded = Arc::clone(&self.recorded);
        let rewrites = Arc::clone(&self.rewrites);
        let inner = self.inner.clone();
        Box::pin(async move {
            recorded.lock().push(RecordedRequest {
                method: req.method,
                url: req.url.clone(),
                headers: req.headers.clone(),
                body: req
                    .body
                    .as_deref()
                    .map(|b| String::from_utf8_lossy(b).into_owned())
                    .unwrap_or_default(),
            });
            for (prefix, target) in rewrites.iter() {
                if let Some(rest) = req.url.strip_prefix(prefix) {
                    req.url = format!("{target}{rest}");
                    break;
                }
            }
            inner.execute(req).await
        })
    }
}

fn deps_with(transport: RecordingRewriteTransport, clock: Arc<FakeClock>) -> Tier2EngineDeps {
    let google_gate = GoogleRequestGate::new(clock.clone());
    Tier2EngineDeps {
        transport: Arc::new(transport),
        clock,
        rng: Arc::new(FixedRng),
        google_gate,
        mymemory_email: None,
    }
}

fn ctx<'a>(source: &'a LangCode, target: &'a LangCode, clock: &FakeClock) -> EngineContext<'a> {
    EngineContext {
        source_lang: source,
        target_lang: target,
        attempt_timeout: Duration::from_secs(5),
        deadline_at_ms: clock.now_ms() + 10_000,
        cancel: CancellationToken::new(),
        lease: TransportLease::noop(),
        strict_lines: false,
        split_lines: true,
    }
}

fn form_map(body: &str) -> HashMap<String, String> {
    url::form_urlencoded::parse(body.as_bytes())
        .into_owned()
        .collect()
}

// ---------- Public Web 5 Engines ----------

#[tokio::test]
async fn so360_protocol_whitelist_and_script_guard() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/index/search"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "error": 0,
            "data": { "fanyi": "你好，世界。" }
        })))
        .mount(&server)
        .await;

    let clock = Arc::new(FakeClock::new(1_000));
    let transport = RecordingRewriteTransport::new(HashMap::from([(
        "https://fanyi.so.com:443".to_string(),
        server.uri(),
    )]));
    let engines = build_tier2_group_b_engines(&deps_with(transport.clone(), clock.clone()));
    let engine = find_tier2_engine(&engines, "so360Free").expect("so360Free registered");
    assert_eq!(engine.default_weight(), 3.0);
    assert_eq!(engine.min_interval(), Duration::from_millis(300));
    assert!(engine.supports_direction(&LangCode::En, &LangCode::ZhHans));
    assert!(engine.supports_direction(&LangCode::ZhHans, &LangCode::En));
    assert!(!engine.supports_direction(&LangCode::En, &LangCode::ZhHant));
    assert!(!engine.supports_direction(&LangCode::En, &LangCode::Fr));

    let out = translate_tier2_engine_scalar(
        &engine,
        "Hello world.",
        &ctx(&LangCode::En, &LangCode::ZhHans, &clock),
    )
    .await
    .expect("so360 en->zh-Hans");
    assert_eq!(out, "你好，世界。");

    let recorded = transport.recorded();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].method, HttpMethod::Post);
    assert_eq!(recorded[0].url, "https://fanyi.so.com:443/index/search");
    assert_eq!(recorded[0].header("pro"), Some("fanyi"));
    assert_eq!(
        recorded[0].header("content-type"),
        Some("application/x-www-form-urlencoded")
    );
    let form = form_map(&recorded[0].body);
    assert_eq!(form.get("eng").map(String::as_str), Some("1"));
    assert_eq!(form.get("validate").map(String::as_str), Some(""));
    assert_eq!(form.get("ignore_trans").map(String::as_str), Some("0"));
    assert_eq!(form.get("query").map(String::as_str), Some("Hello world."));

    // zh-Hans -> en uses eng=0
    let _ = translate_tier2_engine_scalar(
        &engine,
        "你好，世界，这是一个测试。",
        &ctx(&LangCode::ZhHans, &LangCode::En, &clock),
    )
    .await
    .expect("so360 zh-Hans->en");
    let form_zh = form_map(&transport.recorded()[1].body);
    assert_eq!(form_zh.get("eng").map(String::as_str), Some("0"));

    // Rejects Traditional Chinese target, non-en/zh languages, and auto non-Latin/Han scripts.
    let before = transport.recorded().len();
    for (text, src, dst) in [
        ("Hello world.", LangCode::En, LangCode::ZhHant),
        ("Bonjour le monde.", LangCode::Fr, LangCode::ZhHans),
        ("こんにちは世界です。", LangCode::Auto, LangCode::En),
        ("這是一個繁體中文測試。", LangCode::Auto, LangCode::En),
        ("Привет мир это тест.", LangCode::Auto, LangCode::ZhHans),
        ("Hello world.", LangCode::Auto, LangCode::En),
    ] {
        let err = translate_tier2_engine_scalar(&engine, text, &ctx(&src, &dst, &clock))
            .await
            .expect_err("must reject unsupported direction/script");
        assert_eq!(err.category(), FailureCategory::Request);
        assert_eq!(err.status(), Some(400));
    }
    assert_eq!(transport.recorded().len(), before);
}

#[tokio::test]
async fn itranslate_v3_contract_and_lang_mapping() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v3/texts/translate"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "target": { "text": "你好，世界，这是一个免费的翻译测试。" }
        })))
        .mount(&server)
        .await;

    let clock = Arc::new(FakeClock::new(1_000));
    let transport = RecordingRewriteTransport::new(HashMap::from([(
        "https://web-api.itranslateapp.com:443".to_string(),
        server.uri(),
    )]));
    let engines = build_tier2_group_b_engines(&deps_with(transport.clone(), clock.clone()));
    let engine = find_tier2_engine(&engines, "itranslateFree").expect("itranslateFree registered");
    assert_eq!(engine.default_weight(), 2.0);
    assert_eq!(engine.min_interval(), Duration::from_millis(300));

    let out = translate_tier2_engine_scalar(
        &engine,
        "Hello world",
        &ctx(&LangCode::Auto, &LangCode::ZhHans, &clock),
    )
    .await
    .expect("itranslate auto->zh-Hans");
    assert_eq!(out, "你好，世界，这是一个免费的翻译测试。");

    let req = &transport.recorded()[0];
    assert_eq!(req.method, HttpMethod::Post);
    assert_eq!(
        req.url,
        "https://web-api.itranslateapp.com:443/v3/texts/translate"
    );
    assert_eq!(req.header("content-type"), Some("application/json"));
    let body: Value = serde_json::from_str(&req.body).expect("json body");
    assert_eq!(body["source"]["dialect"], "auto");
    assert_eq!(body["source"]["text"], "Hello world");
    assert_eq!(body["target"]["dialect"], "zh-CN");

    let _ = translate_tier2_engine_scalar(
        &engine,
        "Hello world",
        &ctx(&LangCode::En, &LangCode::ZhHant, &clock),
    )
    .await
    .expect("itranslate en->zh-Hant");
    let body2: Value = serde_json::from_str(&transport.recorded()[1].body).expect("json body");
    assert_eq!(body2["target"]["dialect"], "zh-TW");
}

#[tokio::test]
async fn translate_com_auto_detect_and_must_log_in_blocked() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/translator/ajax_lang_auto_detect"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "result": "success",
            "language": "en"
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/translator/ajax_translate"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "result": "success",
            "translated_text": "世界好。"
        })))
        .mount(&server)
        .await;

    let clock = Arc::new(FakeClock::new(1_000));
    let transport = RecordingRewriteTransport::new(HashMap::from([(
        "https://www.translate.com:443".to_string(),
        server.uri(),
    )]));
    let engines = build_tier2_group_b_engines(&deps_with(transport.clone(), clock.clone()));
    let engine =
        find_tier2_engine(&engines, "translateComFree").expect("translateComFree registered");
    assert_eq!(engine.default_weight(), 2.0);
    assert_eq!(engine.min_interval(), Duration::from_millis(300));

    let out = translate_tier2_engine_scalar(
        &engine,
        "Hello world.",
        &ctx(&LangCode::Auto, &LangCode::ZhHans, &clock),
    )
    .await
    .expect("translateCom auto->zh-Hans");
    assert_eq!(out, "世界好。");

    let recorded = transport.recorded();
    assert_eq!(recorded.len(), 2);
    assert_eq!(
        recorded[0].url,
        "https://www.translate.com:443/translator/ajax_lang_auto_detect"
    );
    assert_eq!(
        recorded[0].header("x-requested-with"),
        Some("XMLHttpRequest")
    );
    assert_eq!(
        form_map(&recorded[0].body)
            .get("text_to_translate")
            .map(String::as_str),
        Some("Hello world.")
    );
    assert_eq!(
        recorded[1].url,
        "https://www.translate.com:443/translator/ajax_translate"
    );
    assert_eq!(
        recorded[1].header("x-requested-with"),
        Some("XMLHttpRequest")
    );
    let form = form_map(&recorded[1].body);
    assert_eq!(form.get("source_lang").map(String::as_str), Some("en"));
    assert_eq!(form.get("translated_lang").map(String::as_str), Some("zh"));
    assert_eq!(
        form.get("use_cache_only").map(String::as_str),
        Some("false")
    );

    // must_log_in maps to Blocked (403) without leaking upstream message/body
    let blocked_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/translator/ajax_translate"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "result": "error",
            "message": "must_log_in",
            "secret": "UPSTREAM_LEAK"
        })))
        .mount(&blocked_server)
        .await;
    let transport2 = RecordingRewriteTransport::new(HashMap::from([(
        "https://www.translate.com:443".to_string(),
        blocked_server.uri(),
    )]));
    let engines2 = build_tier2_group_b_engines(&deps_with(transport2, clock.clone()));
    let engine2 = find_tier2_engine(&engines2, "translateComFree").expect("translateComFree");
    let err = translate_tier2_engine_scalar(
        &engine2,
        "Hello world.",
        &ctx(&LangCode::En, &LangCode::ZhHant, &clock),
    )
    .await
    .expect_err("must_log_in should fail");
    assert_eq!(err.category(), FailureCategory::Blocked);
    assert_eq!(err.status(), Some(403));
    assert!(!err.to_string().contains("UPSTREAM_LEAK"));
}

#[tokio::test]
async fn pons_uuid_impression_id_and_omits_auto_source() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/text-translation-web/v4/translate"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "text": "世界好。"
        })))
        .mount(&server)
        .await;

    let clock = Arc::new(FakeClock::new(1_000));
    let transport = RecordingRewriteTransport::new(HashMap::from([(
        "https://api.pons.com:443".to_string(),
        server.uri(),
    )]));
    let engines = build_tier2_group_b_engines(&deps_with(transport.clone(), clock.clone()));
    let engine = find_tier2_engine(&engines, "ponsFree").expect("ponsFree registered");
    assert_eq!(engine.default_weight(), 2.0);
    assert_eq!(engine.min_interval(), Duration::from_millis(300));

    let out = translate_tier2_engine_scalar(
        &engine,
        "Hello world.",
        &ctx(&LangCode::Auto, &LangCode::ZhHans, &clock),
    )
    .await
    .expect("pons auto->zh-Hans");
    assert_eq!(out, "世界好。");

    let req = &transport.recorded()[0];
    assert_eq!(
        req.url,
        "https://api.pons.com:443/text-translation-web/v4/translate?locale=en"
    );
    let body: Value = serde_json::from_str(&req.body).expect("json body");
    let impression = body["impressionId"].as_str().expect("impressionId");
    let parsed = Uuid::parse_str(impression).expect("valid uuid");
    assert_eq!(parsed.get_version_num(), 4);
    assert!(body.get("sourceLanguage").is_none());
    assert_eq!(body["targetLanguage"], "zh-cn");
    assert_eq!(body["text"], "Hello world.");

    let _ = translate_tier2_engine_scalar(
        &engine,
        "Hello world.",
        &ctx(&LangCode::En, &LangCode::ZhHant, &clock),
    )
    .await
    .expect("pons en->zh-Hant");
    let body2: Value = serde_json::from_str(&transport.recorded()[1].body).expect("json body");
    assert_eq!(body2["sourceLanguage"], "en");
    assert_eq!(body2["targetLanguage"], "zh-tw");
}

#[tokio::test]
async fn wikimedia_mint_local_detection_and_rejects_traditional() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/translate"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "translation": "这是一个免费翻译测试。"
        })))
        .mount(&server)
        .await;

    let clock = Arc::new(FakeClock::new(1_000));
    let transport = RecordingRewriteTransport::new(HashMap::from([(
        "https://translate.wmcloud.org:443".to_string(),
        server.uri(),
    )]));
    let engines = build_tier2_group_b_engines(&deps_with(transport.clone(), clock.clone()));
    let engine =
        find_tier2_engine(&engines, "wikimediaMintFree").expect("wikimediaMintFree registered");
    assert_eq!(engine.default_weight(), 2.0);
    assert_eq!(engine.min_interval(), Duration::from_millis(1_000));
    assert!(!engine.supports_direction(&LangCode::En, &LangCode::ZhHant));
    assert!(engine.supports_direction(&LangCode::En, &LangCode::ZhHans));

    let out = translate_tier2_engine_scalar(
        &engine,
        "This is a free translation test for the engine.",
        &ctx(&LangCode::Auto, &LangCode::ZhHans, &clock),
    )
    .await
    .expect("wikimedia auto->zh-Hans");
    assert_eq!(out, "这是一个免费翻译测试。");

    let req = &transport.recorded()[0];
    assert_eq!(req.url, "https://translate.wmcloud.org:443/api/translate");
    let body: Value = serde_json::from_str(&req.body).expect("json body");
    assert_eq!(body["source_language"], "en");
    assert_eq!(body["target_language"], "zh");
    assert_eq!(body["format"], "text");

    let before = transport.recorded().len();
    // Rejects Traditional Chinese target
    let err = translate_tier2_engine_scalar(
        &engine,
        "This is a free translation test.",
        &ctx(&LangCode::En, &LangCode::ZhHant, &clock),
    )
    .await
    .expect_err("must reject zh-Hant target");
    assert_eq!(err.category(), FailureCategory::Request);
    assert_eq!(err.status(), Some(400));

    // Rejects ambiguous short text when source == auto
    let err2 = translate_tier2_engine_scalar(
        &engine,
        "hi ok",
        &ctx(&LangCode::Auto, &LangCode::ZhHans, &clock),
    )
    .await
    .expect_err("must reject low-confidence auto");
    assert_eq!(err2.category(), FailureCategory::Request);
    assert_eq!(err2.status(), Some(400));
    assert_eq!(transport.recorded().len(), before);
}

// ---------- Extended Web 7 Engines ----------

#[tokio::test]
async fn group_b_registers_exact_12_engines_without_bilibili() {
    let clock = Arc::new(FakeClock::new(1_000));
    let transport = RecordingRewriteTransport::new(HashMap::new());
    let engines = build_tier2_group_b_engines(&deps_with(transport, clock));
    let ids: Vec<&str> = engines.iter().map(|e| e.id()).collect();
    assert_eq!(
        ids,
        vec![
            "so360Free",
            "itranslateFree",
            "translateComFree",
            "ponsFree",
            "wikimediaMintFree",
            "iflyrecFree",
            "vivaldiFree",
            "glosbeFree",
            "lindatFree",
            "tartuNlpFree",
            "duckDuckGoFree",
            "miraiFree",
        ]
    );
    assert!(find_tier2_engine(&engines, "bilibiliFree").is_none());
}

#[tokio::test]
async fn iflyrec_native_batch_whitelist_sentinel_reject_and_frterm_case_restore() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/TranslationService/v1/textTranslation"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "code": "000000",
            "biz": [
                { "translateResult": "你好 __FRTERM_ABCDEF123456_0__ 世界" },
                { "translateResult": "测试 __FRTERM_ABCDEF123456_x1__ 完成" }
            ]
        })))
        .mount(&server)
        .await;

    let clock = Arc::new(FakeClock::new(1_000));
    let transport = RecordingRewriteTransport::new(HashMap::from([(
        "https://www.iflyrec.com:443".to_string(),
        server.uri(),
    )]));
    let engines = build_tier2_group_b_engines(&deps_with(transport.clone(), clock.clone()));
    let engine = find_tier2_engine(&engines, "iflyrecFree").expect("iflyrecFree registered");
    assert_eq!(engine.default_weight(), 3.0);
    assert_eq!(engine.min_interval(), Duration::from_millis(300));
    assert!(engine.supports_direction(&LangCode::En, &LangCode::ZhHans));
    assert!(engine.supports_direction(&LangCode::ZhHans, &LangCode::Ja));
    assert!(!engine.supports_direction(&LangCode::En, &LangCode::Ja));
    assert!(!engine.supports_direction(&LangCode::En, &LangCode::ZhHant));

    let inputs = vec![
        "Hello __FRTERM_abcdef123456_0__ world".to_string(),
        "Test __FRTERM_abcdef123456_x1__ done".to_string(),
    ];
    let out = translate_tier2_engine_batch(
        &engine,
        &inputs,
        None,
        &ctx(&LangCode::En, &LangCode::ZhHans, &clock),
    )
    .await
    .expect("iflyrec native batch");
    assert_eq!(
        out,
        vec![
            "你好 __FRTERM_abcdef123456_0__ 世界".to_string(),
            "测试 __FRTERM_abcdef123456_x1__ 完成".to_string(),
        ]
    );

    let req = &transport.recorded()[0];
    assert_eq!(
        req.url,
        "https://www.iflyrec.com:443/TranslationService/v1/textTranslation"
    );
    let body: Value = serde_json::from_str(&req.body).expect("json body");
    assert_eq!(body["from"], "2");
    assert_eq!(body["to"], "1");
    assert_eq!(body["contents"][0]["frontBlankLine"], 0);
    assert_eq!(body["contents"][1]["text"], inputs[1]);

    // Rejects sentinel batch, non-zh-Hans pivot pair, and zh-Hant target without sending HTTP.
    let before = transport.recorded().len();
    let sentinel =
        vec!["___FLUENTREAD_abc123_0_BEGIN___\nhi\n___FLUENTREAD_abc123_0_END___".to_string()];
    let err = translate_tier2_engine_batch(
        &engine,
        &sentinel,
        None,
        &ctx(&LangCode::En, &LangCode::ZhHans, &clock),
    )
    .await
    .expect_err("must reject sentinel batch");
    assert_eq!(err.category(), FailureCategory::Request);

    let err_pair = translate_tier2_engine_batch(
        &engine,
        &["Hello".to_string()],
        None,
        &ctx(&LangCode::En, &LangCode::Ja, &clock),
    )
    .await
    .expect_err("must reject non-zh pivot pair");
    assert_eq!(err_pair.category(), FailureCategory::Request);

    let err_hant = translate_tier2_engine_scalar(
        &engine,
        "Hello world",
        &ctx(&LangCode::En, &LangCode::ZhHant, &clock),
    )
    .await
    .expect_err("must reject zh-Hant target");
    assert_eq!(err_hant.category(), FailureCategory::Request);
    assert_eq!(transport.recorded().len(), before);

    // Code 200004 maps to Request (400), and unknown spoofed placeholder maps to Request (400).
    let err_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/TranslationService/v1/textTranslation"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "code": "200004",
            "msg": "LEAK_SECRET"
        })))
        .mount(&err_server)
        .await;
    let t2 = RecordingRewriteTransport::new(HashMap::from([(
        "https://www.iflyrec.com:443".to_string(),
        err_server.uri(),
    )]));
    let e2 = find_tier2_engine(
        &build_tier2_group_b_engines(&deps_with(t2, clock.clone())),
        "iflyrecFree",
    )
    .expect("iflyrecFree");
    let err2 =
        translate_tier2_engine_scalar(&e2, "Hello", &ctx(&LangCode::En, &LangCode::ZhHans, &clock))
            .await
            .expect_err("code 200004");
    assert_eq!(err2.category(), FailureCategory::Request);
    assert_eq!(err2.status(), Some(400));
    assert!(!err2.to_string().contains("LEAK_SECRET"));

    let bad_tok_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/TranslationService/v1/textTranslation"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "code": "000000",
            "biz": [{ "translateResult": "你好 __FRTERM_DEADBEEF0000_9__ 世界" }]
        })))
        .mount(&bad_tok_server)
        .await;
    let t3 = RecordingRewriteTransport::new(HashMap::from([(
        "https://www.iflyrec.com:443".to_string(),
        bad_tok_server.uri(),
    )]));
    let e3 = find_tier2_engine(
        &build_tier2_group_b_engines(&deps_with(t3, clock.clone())),
        "iflyrecFree",
    )
    .expect("iflyrecFree");
    let err3 = translate_tier2_engine_scalar(
        &e3,
        "Hello __FRTERM_abcdef123456_0__ world",
        &ctx(&LangCode::En, &LangCode::ZhHans, &clock),
    )
    .await
    .expect_err("unknown placeholder must fail");
    assert_eq!(err3.category(), FailureCategory::Request);
}

#[tokio::test]
async fn vivaldi_native_batch_scalar_and_sentinel_reject() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/translate"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "translatedText": ["你好", "世界"]
        })))
        .mount(&server)
        .await;

    let clock = Arc::new(FakeClock::new(1_000));
    let transport = RecordingRewriteTransport::new(HashMap::from([(
        "https://mimir.vivaldi.com:443".to_string(),
        server.uri(),
    )]));
    let engines = build_tier2_group_b_engines(&deps_with(transport.clone(), clock.clone()));
    let engine = find_tier2_engine(&engines, "vivaldiFree").expect("vivaldiFree registered");
    assert_eq!(engine.default_weight(), 2.0);
    assert_eq!(engine.min_interval(), Duration::from_millis(1_000));

    let batch = translate_tier2_engine_batch(
        &engine,
        &["Hello".to_string(), "World".to_string()],
        None,
        &ctx(&LangCode::Auto, &LangCode::ZhHans, &clock),
    )
    .await
    .expect("vivaldi batch");
    assert_eq!(batch, vec!["你好".to_string(), "世界".to_string()]);

    let body: Value = serde_json::from_str(&transport.recorded()[0].body).expect("json body");
    assert_eq!(body["q"], json!(["Hello", "World"]));
    assert!(body.get("source").is_none());
    assert_eq!(body["target"], "zh-Hans");

    // Rejects sentinel batch without HTTP call
    let before = transport.recorded().len();
    let err = translate_tier2_engine_batch(
        &engine,
        &["___FLUENTREAD_zz99_0_BEGIN___\nhi\n___FLUENTREAD_zz99_0_END___".to_string()],
        None,
        &ctx(&LangCode::En, &LangCode::ZhHant, &clock),
    )
    .await
    .expect_err("must reject sentinel batch");
    assert_eq!(err.category(), FailureCategory::Request);
    assert_eq!(transport.recorded().len(), before);

    // Scalar request
    let scalar_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/translate"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "translatedText": "你好世界"
        })))
        .mount(&scalar_server)
        .await;
    let t2 = RecordingRewriteTransport::new(HashMap::from([(
        "https://mimir.vivaldi.com:443".to_string(),
        scalar_server.uri(),
    )]));
    let e2 = find_tier2_engine(
        &build_tier2_group_b_engines(&deps_with(t2.clone(), clock.clone())),
        "vivaldiFree",
    )
    .expect("vivaldiFree");
    let out = translate_tier2_engine_scalar(
        &e2,
        "Hello world",
        &ctx(&LangCode::En, &LangCode::ZhHant, &clock),
    )
    .await
    .expect("vivaldi scalar");
    assert_eq!(out, "你好世界");
    let b2: Value = serde_json::from_str(&t2.recorded()[0].body).expect("json body");
    assert_eq!(b2["q"], "Hello world");
    assert_eq!(b2["source"], "en");
    assert_eq!(b2["target"], "zh-Hant");
}

#[tokio::test]
async fn glosbe_plain_text_body_local_detection_and_rejects_traditional() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/translateByLang"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "translation": "这是免费的翻译测试。"
        })))
        .mount(&server)
        .await;

    let clock = Arc::new(FakeClock::new(1_000));
    let transport = RecordingRewriteTransport::new(HashMap::from([(
        "https://translator-api.glosbe.com:443".to_string(),
        server.uri(),
    )]));
    let engines = build_tier2_group_b_engines(&deps_with(transport.clone(), clock.clone()));
    let engine = find_tier2_engine(&engines, "glosbeFree").expect("glosbeFree registered");
    assert_eq!(engine.default_weight(), 2.0);
    assert_eq!(engine.min_interval(), Duration::from_millis(1_000));
    assert!(!engine.supports_direction(&LangCode::En, &LangCode::ZhHant));

    let out = translate_tier2_engine_scalar(
        &engine,
        "This is a free translation test for the engine.",
        &ctx(&LangCode::Auto, &LangCode::ZhHans, &clock),
    )
    .await
    .expect("glosbe auto->zh-Hans");
    assert_eq!(out, "这是免费的翻译测试。");

    let req = &transport.recorded()[0];
    assert_eq!(
        req.url,
        "https://translator-api.glosbe.com:443/translateByLang?sourceLang=en&targetLang=zh"
    );
    assert_eq!(req.header("content-type"), Some("text/plain;charset=UTF-8"));
    assert_eq!(req.body, "This is a free translation test for the engine.");

    let before = transport.recorded().len();
    let err = translate_tier2_engine_scalar(
        &engine,
        "This is a free translation test.",
        &ctx(&LangCode::En, &LangCode::ZhHant, &clock),
    )
    .await
    .expect_err("must reject zh-Hant target");
    assert_eq!(err.category(), FailureCategory::Request);
    assert_eq!(transport.recorded().len(), before);
}

#[tokio::test]
async fn lindat_15_model_whitelist_and_array_join() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/services/translation/api/v2/models/en-de"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!(["Hallo Welt, ", "dies ist ein Test."])),
        )
        .mount(&server)
        .await;

    let clock = Arc::new(FakeClock::new(1_000));
    let transport = RecordingRewriteTransport::new(HashMap::from([(
        "https://lindat.mff.cuni.cz:443".to_string(),
        server.uri(),
    )]));
    let engines = build_tier2_group_b_engines(&deps_with(transport.clone(), clock.clone()));
    let engine = find_tier2_engine(&engines, "lindatFree").expect("lindatFree registered");
    assert_eq!(engine.default_weight(), 1.0);
    assert_eq!(engine.min_interval(), Duration::from_millis(1_000));

    let allowed = [
        (LangCode::En, LangCode::Cs),
        (LangCode::Cs, LangCode::En),
        (LangCode::En, LangCode::Hi),
        (LangCode::En, LangCode::Fr),
        (LangCode::Fr, LangCode::En),
        (LangCode::En, LangCode::De),
        (LangCode::De, LangCode::En),
        (LangCode::Ru, LangCode::En),
        (LangCode::En, LangCode::Ru),
        (LangCode::En, LangCode::Pl),
        (LangCode::Pl, LangCode::En),
        (LangCode::Uk, LangCode::Cs),
        (LangCode::Cs, LangCode::Uk),
        (LangCode::Ru, LangCode::Cs),
        (LangCode::Cs, LangCode::Ru),
    ];
    for (s, t) in &allowed {
        assert!(
            engine.supports_direction(s, t),
            "expected {s:?}->{t:?} allowed"
        );
    }
    assert!(!engine.supports_direction(&LangCode::Hi, &LangCode::En));
    assert!(!engine.supports_direction(&LangCode::De, &LangCode::Fr));
    assert!(!engine.supports_direction(&LangCode::En, &LangCode::ZhHans));

    let out = translate_tier2_engine_scalar(
        &engine,
        "Hello world, this is a test.",
        &ctx(&LangCode::En, &LangCode::De, &clock),
    )
    .await
    .expect("lindat en->de");
    assert_eq!(out, "Hallo Welt, dies ist ein Test.");

    let req = &transport.recorded()[0];
    assert_eq!(
        req.url,
        "https://lindat.mff.cuni.cz:443/services/translation/api/v2/models/en-de"
    );
    assert_eq!(
        req.header("content-type"),
        Some("application/x-www-form-urlencoded")
    );
    assert_eq!(req.header("accept"), Some("application/json"));
    assert_eq!(
        form_map(&req.body).get("input_text").map(String::as_str),
        Some("Hello world, this is a test.")
    );

    let before = transport.recorded().len();
    let err = translate_tier2_engine_scalar(
        &engine,
        "Hello world",
        &ctx(&LangCode::Hi, &LangCode::En, &clock),
    )
    .await
    .expect_err("must reject hi->en");
    assert_eq!(err.category(), FailureCategory::Request);
    assert_eq!(transport.recorded().len(), before);
}

#[tokio::test]
async fn tartu_8_euro_whitelist_and_trailing_underscore_repair() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/translation/v2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "result": "Hallo __FRTERM_abcdef123456_0_ Welt"
        })))
        .mount(&server)
        .await;

    let clock = Arc::new(FakeClock::new(1_000));
    let transport = RecordingRewriteTransport::new(HashMap::from([(
        "https://api.tartunlp.ai:443".to_string(),
        server.uri(),
    )]));
    let engines = build_tier2_group_b_engines(&deps_with(transport.clone(), clock.clone()));
    let engine = find_tier2_engine(&engines, "tartuNlpFree").expect("tartuNlpFree registered");
    assert_eq!(engine.default_weight(), 1.0);
    assert_eq!(engine.min_interval(), Duration::from_millis(1_000));

    assert!(engine.supports_direction(&LangCode::En, &LangCode::De));
    assert!(engine.supports_direction(&LangCode::from_tag("et"), &LangCode::from_tag("fi")));
    assert!(engine.supports_direction(&LangCode::from_tag("lv"), &LangCode::from_tag("lt")));
    assert!(engine.supports_direction(&LangCode::Ru, &LangCode::Uk));
    assert!(!engine.supports_direction(&LangCode::En, &LangCode::Fr));
    assert!(!engine.supports_direction(&LangCode::En, &LangCode::ZhHans));

    let out = translate_tier2_engine_scalar(
        &engine,
        "Hello __FRTERM_abcdef123456_0__ world",
        &ctx(&LangCode::En, &LangCode::De, &clock),
    )
    .await
    .expect("tartu en->de with underscore repair");
    assert_eq!(out, "Hallo __FRTERM_abcdef123456_0__ Welt");

    let body: Value = serde_json::from_str(&transport.recorded()[0].body).expect("json body");
    assert_eq!(body["src"], "en");
    assert_eq!(body["tgt"], "de");
    assert_eq!(body["application"], "fluentread");

    // Corrupt/unknown placeholder fails as Request (400).
    let bad_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/translation/v2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "result": "Hallo __FRTERM_deadbeef0000_9_ Welt"
        })))
        .mount(&bad_server)
        .await;
    let t2 = RecordingRewriteTransport::new(HashMap::from([(
        "https://api.tartunlp.ai:443".to_string(),
        bad_server.uri(),
    )]));
    let e2 = find_tier2_engine(
        &build_tier2_group_b_engines(&deps_with(t2, clock.clone())),
        "tartuNlpFree",
    )
    .expect("tartuNlpFree");
    let err = translate_tier2_engine_scalar(
        &e2,
        "Hello __FRTERM_abcdef123456_0__ world",
        &ctx(&LangCode::En, &LangCode::De, &clock),
    )
    .await
    .expect_err("unknown placeholder must fail");
    assert_eq!(err.category(), FailureCategory::Request);
}

#[tokio::test]
async fn duckduckgo_vqd_cache_5min_and_single_refresh_on_403() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/"))
        .respond_with(
            ResponseTemplate::new(200).set_body_string(r#"<script>vqd="4-111111111";</script>"#),
        )
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/"))
        .respond_with(
            ResponseTemplate::new(200).set_body_string(r#"<script>vqd='4-222222222';</script>"#),
        )
        .mount(&server)
        .await;
    // First translate succeeds with vqd 4-111111111
    Mock::given(method("POST"))
        .and(path("/translation.js"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "translated": "世界好。"
        })))
        .up_to_n_times(2)
        .mount(&server)
        .await;
    // Third translate returns 403 -> clears cache, re-fetches vqd 4-222222222, retries once and succeeds!
    Mock::given(method("POST"))
        .and(path("/translation.js"))
        .respond_with(ResponseTemplate::new(403).set_body_string("expired vqd"))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/translation.js"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "translated": "刷新成功。"
        })))
        .mount(&server)
        .await;

    let clock = Arc::new(FakeClock::new(10_000));
    let transport = RecordingRewriteTransport::new(HashMap::from([(
        "https://duckduckgo.com:443".to_string(),
        server.uri(),
    )]));
    let engines = build_tier2_group_b_engines(&deps_with(transport.clone(), clock.clone()));
    let engine = find_tier2_engine(&engines, "duckDuckGoFree").expect("duckDuckGoFree registered");
    assert_eq!(engine.default_weight(), 1.0);
    assert_eq!(engine.min_interval(), Duration::from_millis(1_000));

    let out1 = translate_tier2_engine_scalar(
        &engine,
        "Hello world.",
        &ctx(&LangCode::Auto, &LangCode::ZhHans, &clock),
    )
    .await
    .expect("ddg first call");
    assert_eq!(out1, "世界好。");

    // Advance 4 minutes -> cached vqd reused (no extra GET).
    clock.advance(4 * 60_000);
    let out2 = translate_tier2_engine_scalar(
        &engine,
        "Hello again.",
        &ctx(&LangCode::En, &LangCode::ZhHans, &clock),
    )
    .await
    .expect("ddg cached call");
    assert_eq!(out2, "世界好。");

    let recorded_after_2 = transport.recorded();
    assert_eq!(recorded_after_2.len(), 3);
    assert_eq!(recorded_after_2[0].method, HttpMethod::Get);
    assert_eq!(
        recorded_after_2[0].url,
        "https://duckduckgo.com:443/?q=translate&ia=web"
    );
    assert!(recorded_after_2[1].url.contains("vqd=4-111111111"));
    assert!(!recorded_after_2[1].url.contains("from="));
    assert_eq!(
        recorded_after_2[1].header("content-type"),
        Some("text/plain")
    );
    assert!(recorded_after_2[2].url.contains("vqd=4-111111111"));
    assert!(recorded_after_2[2].url.contains("from=en"));

    // Next call gets 403 -> clears vqd, fetches 4-222222222, retries once and succeeds.
    let out3 = translate_tier2_engine_scalar(
        &engine,
        "Refresh me.",
        &ctx(&LangCode::En, &LangCode::ZhHans, &clock),
    )
    .await
    .expect("ddg refresh on 403");
    assert_eq!(out3, "刷新成功。");
    let recorded_after_3 = transport.recorded();
    assert_eq!(recorded_after_3.len(), 6);
    assert_eq!(recorded_after_3[4].method, HttpMethod::Get);
    assert!(recorded_after_3[5].url.contains("vqd=4-222222222"));

    // Advance past 5min TTL -> re-fetches vqd even without 400/403.
    clock.advance(5 * 60_000 + 1);
    let _ = translate_tier2_engine_scalar(
        &engine,
        "After ttl.",
        &ctx(&LangCode::En, &LangCode::ZhHans, &clock),
    )
    .await
    .expect("ddg ttl refresh");
    assert_eq!(transport.recorded()[6].method, HttpMethod::Get);

    // Double 400 fails after exactly one refresh retry (no loop).
    let fail_server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/"))
        .respond_with(ResponseTemplate::new(200).set_body_string(r#"vqd="4-333333333""#))
        .mount(&fail_server)
        .await;
    Mock::given(method("POST"))
        .and(path("/translation.js"))
        .respond_with(ResponseTemplate::new(400).set_body_string("BAD_VQD_BODY"))
        .mount(&fail_server)
        .await;
    let tf = RecordingRewriteTransport::new(HashMap::from([(
        "https://duckduckgo.com:443".to_string(),
        fail_server.uri(),
    )]));
    let ef = find_tier2_engine(
        &build_tier2_group_b_engines(&deps_with(tf.clone(), clock.clone())),
        "duckDuckGoFree",
    )
    .expect("duckDuckGoFree");
    let err =
        translate_tier2_engine_scalar(&ef, "Fail.", &ctx(&LangCode::En, &LangCode::ZhHans, &clock))
            .await
            .expect_err("double 400 must fail");
    assert_eq!(err.category(), FailureCategory::Request);
    assert_eq!(err.status(), Some(400));
    assert_eq!(tf.recorded().len(), 4); // GET, POST(400), GET, POST(400)
    assert!(!err.to_string().contains("BAD_VQD_BODY"));
}

#[tokio::test]
async fn mirai_session_bootstrap_refresh_limit_and_blocked() {
    let home = MockServer::start().await;
    let api = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/trial/"))
        .respond_with(
            ResponseTemplate::new(200)
                .append_header("Set-Cookie", "translate_session=sess_token_1; Path=/")
                .set_body_string(r#"<script>var tran = "abcdefghijklmnop1234";</script>"#),
        )
        .up_to_n_times(1)
        .mount(&home)
        .await;
    Mock::given(method("GET"))
        .and(path("/trial/"))
        .respond_with(
            ResponseTemplate::new(200)
                .append_header("Set-Cookie", "translate_session=sess_token_2; Path=/")
                .set_body_string(r#"<script>var tran = "zyxwvutsrqponmlk5678";</script>"#),
        )
        .mount(&home)
        .await;

    Mock::given(method("POST"))
        .and(path("/trial/api/translate.php"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "failed",
            "error_msg": "unauthorized_access"
        })))
        .up_to_n_times(1)
        .mount(&api)
        .await;
    Mock::given(method("POST"))
        .and(path("/trial/api/translate.php"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "success",
            "outputs": [{ "output": [{ "translation": "こんにちは。" }] }]
        })))
        .mount(&api)
        .await;

    let clock = Arc::new(FakeClock::new(1_000));
    let transport = RecordingRewriteTransport::new(HashMap::from([
        ("https://miraitranslate.com:443".to_string(), home.uri()),
        (
            "https://trial.miraitranslate.com:443".to_string(),
            api.uri(),
        ),
    ]));
    let engines = build_tier2_group_b_engines(&deps_with(transport.clone(), clock.clone()));
    let engine = find_tier2_engine(&engines, "miraiFree").expect("miraiFree registered");
    assert_eq!(engine.default_weight(), 1.0);
    assert_eq!(engine.min_interval(), Duration::from_millis(1_000));
    assert!(engine.supports_direction(&LangCode::En, &LangCode::Ja));
    assert!(engine.supports_direction(&LangCode::Ja, &LangCode::ZhHans));
    assert!(!engine.supports_direction(&LangCode::En, &LangCode::ZhHans));
    assert!(!engine.supports_direction(&LangCode::Ja, &LangCode::ZhHant));

    let out = translate_tier2_engine_scalar(
        &engine,
        "Hello.",
        &ctx(&LangCode::En, &LangCode::Ja, &clock),
    )
    .await
    .expect("mirai unauthorized refresh retry");
    assert_eq!(out, "こんにちは。");

    let recorded = transport.recorded();
    assert_eq!(recorded.len(), 4); // GET1, POST1(unauth), GET2, POST2(ok)
    assert_eq!(recorded[0].url, "https://miraitranslate.com:443/trial/");
    assert_eq!(
        recorded[1].url,
        "https://trial.miraitranslate.com:443/trial/api/translate.php"
    );
    assert_eq!(
        recorded[1].header("cookie"),
        Some("translate_session=sess_token_1")
    );
    assert_eq!(
        recorded[1].header("origin"),
        Some("https://miraitranslate.com")
    );
    assert_eq!(
        recorded[1].header("referer"),
        Some("https://miraitranslate.com/trial/")
    );
    let b1: Value = serde_json::from_str(&recorded[1].body).expect("json body");
    assert_eq!(b1["tran"], "abcdefghijklmnop1234");
    assert_eq!(b1["profile"], "inmt");
    assert_eq!(b1["filter_profile"], "nmt");
    assert_eq!(b1["use_glex"], false);
    assert_eq!(
        recorded[3].header("cookie"),
        Some("translate_session=sess_token_2")
    );
    let b2: Value = serde_json::from_str(&recorded[3].body).expect("json body");
    assert_eq!(b2["tran"], "zyxwvutsrqponmlk5678");

    // status == "limit" -> RateLimit (429)
    let api_limit = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/trial/api/translate.php"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "limit"
        })))
        .mount(&api_limit)
        .await;
    let tl = RecordingRewriteTransport::new(HashMap::from([
        ("https://miraitranslate.com:443".to_string(), home.uri()),
        (
            "https://trial.miraitranslate.com:443".to_string(),
            api_limit.uri(),
        ),
    ]));
    let el = find_tier2_engine(
        &build_tier2_group_b_engines(&deps_with(tl, clock.clone())),
        "miraiFree",
    )
    .expect("miraiFree");
    let err_limit =
        translate_tier2_engine_scalar(&el, "Hello.", &ctx(&LangCode::En, &LangCode::Ja, &clock))
            .await
            .expect_err("limit status");
    assert_eq!(err_limit.category(), FailureCategory::RateLimit);
    assert_eq!(err_limit.status(), Some(429));

    // Repeated unauthorized_access -> Blocked (403) after single refresh
    let api_unauth = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/trial/api/translate.php"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "failed",
            "error_msg": "unauthorized_access"
        })))
        .mount(&api_unauth)
        .await;
    let tu = RecordingRewriteTransport::new(HashMap::from([
        ("https://miraitranslate.com:443".to_string(), home.uri()),
        (
            "https://trial.miraitranslate.com:443".to_string(),
            api_unauth.uri(),
        ),
    ]));
    let eu = find_tier2_engine(
        &build_tier2_group_b_engines(&deps_with(tu.clone(), clock.clone())),
        "miraiFree",
    )
    .expect("miraiFree");
    let err_blocked =
        translate_tier2_engine_scalar(&eu, "Hello.", &ctx(&LangCode::En, &LangCode::Ja, &clock))
            .await
            .expect_err("repeated unauthorized_access");
    assert_eq!(err_blocked.category(), FailureCategory::Blocked);
    assert_eq!(err_blocked.status(), Some(403));
    assert_eq!(tu.recorded().len(), 4); // GET1, POST1, GET2, POST2

    // Rejects zh-Hant target and non-ja pivot without HTTP call
    let before = tu.recorded().len();
    let err_hant = translate_tier2_engine_scalar(
        &eu,
        "こんにちは。",
        &ctx(&LangCode::Ja, &LangCode::ZhHant, &clock),
    )
    .await
    .expect_err("must reject zh-Hant target");
    assert_eq!(err_hant.category(), FailureCategory::Request);
    let err_non_ja = translate_tier2_engine_scalar(
        &eu,
        "Hello.",
        &ctx(&LangCode::En, &LangCode::ZhHans, &clock),
    )
    .await
    .expect_err("must reject non-ja pivot");
    assert_eq!(err_non_ja.category(), FailureCategory::Request);
    assert_eq!(tu.recorded().len(), before);
}
