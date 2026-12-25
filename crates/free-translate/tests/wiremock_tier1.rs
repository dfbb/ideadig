use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use free_translate::ports::{
    BoxFuture, Clock, HEALTH_LOAD_TIMEOUT, HealthLoadResult, HealthStore, HttpError, HttpMethod,
    HttpRequest, HttpResponse, HttpTransport, JsonFileHealthStore, ReqwestTransport, RngSource,
};
use free_translate::providers::tier1_deepl::{
    DEEPL_FREE_URL, DEEPL_PRO_URL, DEEPL_WARM_URL, DeepLClient, MAX_DEEPL_UTF16_LEN, Tier1Attempt,
    map_deepl_source_lang, map_deepl_target_lang, map_deeplx_lang, parse_deeplx_endpoints,
};
use free_translate::text::{
    ChunkOptions, ChunkUnit, PlaceholderCodec, aes_128_cbc_pkcs7_decrypt_base64url,
    aes_128_cbc_pkcs7_encrypt_base64url, aes_128_ecb_pkcs7_decrypt_base64,
    aes_128_ecb_pkcs7_encrypt_base64, contains_sentinel_marker, decode_compact_batch,
    decode_sentinel_batch, detect_chinese_script, detect_language_high_confidence,
    encode_compact_batch, encode_sentinel_batch, escape_html_entities, fnv1a_32_base36,
    has_non_latin_han_script, is_echo_translation, is_wrong_script_translation, md5_hex,
    measure_len, normalize_frterm_tokens, repair_tartu_trailing_underscore, split_free_text_chunks,
    unescape_html_entities_once, verify_html_entity_multiset, verify_placeholder_multiset,
};
use free_translate::{
    BatchMode, EngineContext, FailureCategory, FreeTranslator, GoogleRequestGate, LangCode,
    PersistedHealth, PersistedMetrics, Priority, Tier1Config, Tier1Mode, Tier2EngineDeps,
    TranslateRequest, TransportLease, WaterfallConfig, build_tier2_all_engines,
    build_tier2_group_a_engines, build_tier2_group_b_engines, find_tier2_engine,
};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[derive(Default)]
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

/// Forwards exact public URLs to a Wiremock server while recording original URL/headers/body.
#[derive(Clone)]
struct RecordingRewriteTransport {
    inner: ReqwestTransport,
    rewrites: Arc<HashMap<String, String>>,
    recorded: Arc<Mutex<Vec<RecordedRequest>>>,
    fail_on_call: Option<usize>,
    calls: Arc<AtomicUsize>,
}

impl RecordingRewriteTransport {
    fn new(rewrites: HashMap<String, String>) -> Self {
        Self {
            inner: ReqwestTransport::self_hosted().expect("self_hosted transport"),
            rewrites: Arc::new(rewrites),
            recorded: Arc::new(Mutex::new(Vec::new())),
            fail_on_call: None,
            calls: Arc::new(AtomicUsize::new(0)),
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
        let fail_on = self.fail_on_call;
        let idx = self.calls.fetch_add(1, Ordering::SeqCst);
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
            if fail_on == Some(idx) {
                return Err(HttpError::Transport("injected failure"));
            }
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

#[derive(Clone, Default)]
struct PanicIfCalledTransport(Arc<AtomicUsize>);

impl HttpTransport for PanicIfCalledTransport {
    fn execute<'a>(&'a self, _req: HttpRequest) -> BoxFuture<'a, Result<HttpResponse, HttpError>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Err(HttpError::Transport("must not be called")) })
    }
}

// ---------- Transport security ----------

#[tokio::test]
async fn public_transport_blocks_loopback_and_private_literal_ips() {
    let transport = ReqwestTransport::public_only().expect("public_only transport");
    for url in [
        "http://127.0.0.1:8080/test",
        "http://10.0.0.1/test",
        "http://192.168.1.1/test",
        "http://169.254.169.254/latest/meta-data/",
        "http://[::1]:8080/test",
        "http://[::ffff:127.0.0.1]:8080/test",
        "http://localhost:8080/test",
    ] {
        let res = transport
            .execute(HttpRequest::get(url, Duration::from_secs(2)))
            .await;
        assert!(
            matches!(res, Err(HttpError::BlockedAddress)),
            "expected BlockedAddress for {url}"
        );
    }
}

#[tokio::test]
async fn self_hosted_transport_never_replays_set_cookie_and_disables_redirects() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/seed"))
        .respond_with(
            ResponseTemplate::new(200)
                .append_header("Set-Cookie", "session=secret123; Path=/")
                .append_header("Set-Cookie", "visitor=abc; Path=/")
                .set_body_string("ok"),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/check"))
        .respond_with(ResponseTemplate::new(200).set_body_string("checked"))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/redir"))
        .respond_with(
            ResponseTemplate::new(302).insert_header("Location", format!("{}/check", server.uri())),
        )
        .mount(&server)
        .await;

    let transport = ReqwestTransport::self_hosted().expect("self_hosted transport");
    let seed = transport
        .execute(HttpRequest::get(
            format!("{}/seed", server.uri()),
            Duration::from_secs(2),
        ))
        .await
        .expect("seed ok");
    assert_eq!(seed.set_cookies().len(), 2);
    let _ = seed.collect_bytes().await.expect("seed body");

    let check = transport
        .execute(HttpRequest::get(
            format!("{}/check", server.uri()),
            Duration::from_secs(2),
        ))
        .await
        .expect("check ok");
    assert_eq!(check.status, 200);

    let redir = transport
        .execute(HttpRequest::get(
            format!("{}/redir", server.uri()),
            Duration::from_secs(2),
        ))
        .await
        .expect("redir response returned without following");
    assert_eq!(redir.status, 302);

    let received = server.received_requests().await.expect("requests");
    let check_req = received
        .iter()
        .find(|r| r.url.path() == "/check")
        .expect("/check request");
    assert!(
        !check_req.headers.contains_key("cookie"),
        "persistent cookie must never be replayed"
    );
    assert_eq!(
        received.iter().filter(|r| r.url.path() == "/check").count(),
        1,
        "redirect must not be followed to /check"
    );
}

// ---------- HealthStore ----------

#[tokio::test]
async fn json_health_store_roundtrip_throttle_and_rebind() {
    let dir1 = tempfile::tempdir().expect("dir1");
    let dir2 = tempfile::tempdir().expect("dir2");
    let path1 = dir1.path().join("cache").join("free-translate-health.json");
    let path2 = dir2.path().join("cache").join("free-translate-health.json");
    assert_eq!(HEALTH_LOAD_TIMEOUT, Duration::from_millis(1_000));

    let store = JsonFileHealthStore::with_timings(
        path1.clone(),
        Duration::from_millis(1_000),
        Duration::from_millis(200),
    );
    assert_eq!(store.load().await, HealthLoadResult::Missing);

    let mut snap = PersistedHealth::default();
    snap.providers.insert(
        "microsoft".to_string(),
        PersistedMetrics {
            reliability: Some(0.95),
            latency_ms: Some(320.0),
            observed_at_ms: 1000,
            last_used_ms: 1000,
            failures: 0,
            generation: 1,
            retry_at_ms: 0,
        },
    );
    store.save_immediate(snap.clone());
    store.flush().await;
    assert_eq!(store.load().await, HealthLoadResult::Loaded(snap.clone()));

    // Throttled writes coalesce to latest snapshot.
    let mut snap2 = snap.clone();
    snap2
        .providers
        .get_mut("microsoft")
        .expect("entry")
        .failures = 2;
    let mut snap3 = snap.clone();
    snap3
        .providers
        .get_mut("microsoft")
        .expect("entry")
        .failures = 5;
    store.save_throttled(snap2);
    store.save_throttled(snap3.clone());
    store.flush().await;
    assert_eq!(store.load().await, HealthLoadResult::Loaded(snap3.clone()));

    // Rebind prevents stale pending writes from hitting old directory.
    store.save_throttled(snap);
    store.rebind_path(path2.clone());
    store.flush().await;
    assert!(!path2.exists());
    let mut snap4 = PersistedHealth::default();
    snap4.providers.insert(
        "google".to_string(),
        PersistedMetrics {
            reliability: Some(0.8),
            latency_ms: Some(500.0),
            observed_at_ms: 2000,
            last_used_ms: 2000,
            failures: 1,
            generation: 2,
            retry_at_ms: 9000,
        },
    );
    store.save_immediate(snap4.clone());
    store.flush().await;
    assert_eq!(store.load().await, HealthLoadResult::Loaded(snap4));
    assert_eq!(
        serde_json::from_slice::<PersistedHealth>(&std::fs::read(&path1).expect("read p1"))
            .expect("parse p1"),
        snap3
    );
}

#[tokio::test]
async fn json_health_store_corrupt_file_returns_timed_out_or_error() {
    let dir = tempfile::tempdir().expect("dir");
    let path = dir.path().join("free-translate-health.json");
    std::fs::write(&path, b"{not valid json").expect("write corrupt");
    let store = JsonFileHealthStore::new(path);
    assert_eq!(store.load().await, HealthLoadResult::TimedOutOrError);
}

// ---------- Text layer ----------

#[test]
fn placeholder_codec_tolerance_and_multiset_verification() {
    let mut codec = PlaceholderCodec::from_seed("article-123");
    assert_eq!(codec.nonce().len(), 12);
    assert!(
        codec
            .nonce()
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    );

    let p0 = codec.mask("`cargo test`");
    let p1 = codec.mask("https://example.com/docs");
    assert!(p0.starts_with("__FRTERM_") && p0.ends_with("_0__"));
    assert!(p1.starts_with("__FRTERM_") && p1.ends_with("_1__"));

    let source = format!("Run {p0} and open {p1} now.");
    let upper = format!(
        "运行 {} 并打开 {}。",
        p0.to_uppercase().replace("_0__", "_x0__"),
        p1
    );
    assert_eq!(
        normalize_frterm_tokens(&upper),
        format!("运行 {p0} 并打开 {p1}。")
    );

    let tartu_broken = format!(
        "Run {} and open {p1}.",
        p0.strip_suffix('_').expect("trailing _")
    );
    let repaired = repair_tartu_trailing_underscore(&tartu_broken, &[p0.clone(), p1.clone()]);
    assert!(verify_placeholder_multiset(&source, &repaired));
    assert_eq!(
        codec.restore_with_tolerance(&repaired).expect("restore"),
        "Run `cargo test` and open https://example.com/docs."
    );
    let double_stripped = format!("Run {} and open {p1}.", p0.trim_end_matches('_'));
    assert!(codec.restore_with_tolerance(&double_stripped).is_err());

    let duplicated = format!("Run {p0} {p0} and open {p1}.");
    assert!(!verify_placeholder_multiset(&source, &duplicated));
    assert!(codec.restore_with_tolerance(&duplicated).is_err());
}

#[test]
fn chunks_protect_placeholders_and_grapheme_clusters() {
    let text = "Hello __FRTERM_a1b2c3d4e5f6_0__ 👩‍💻👨‍👩‍👧‍👦 world. Second sentence here.";
    let chunks = split_free_text_chunks(
        text,
        ChunkOptions {
            max_len: 32,
            unit: ChunkUnit::Codepoints,
            split_lines: false,
        },
    )
    .expect("chunks");
    assert!(chunks.len() >= 2);
    assert_eq!(chunks.concat(), text);
    assert!(
        chunks
            .iter()
            .any(|c| c.contains("__FRTERM_a1b2c3d4e5f6_0__"))
    );
    assert!(chunks.iter().any(|c| c.contains("👩‍💻")));
    assert!(chunks.iter().any(|c| c.contains("👨‍👩‍👧‍👦")));

    assert_eq!(measure_len("😀", ChunkUnit::Codepoints), 1);
    assert_eq!(measure_len("😀", ChunkUnit::Utf16), 2);
    assert_eq!(measure_len("😀", ChunkUnit::Utf8Bytes), 4);
    assert!(
        split_free_text_chunks(
            "__FRTERM_a1b2c3d4e5f6_0__",
            ChunkOptions {
                max_len: 10,
                unit: ChunkUnit::Codepoints,
                split_lines: false,
            },
        )
        .is_err()
    );
}

#[test]
fn sentinel_and_compact_batch_roundtrip() {
    assert!(!fnv1a_32_base36("hello").is_empty());
    let inputs = vec!["Hello".to_string(), "World\nline2".to_string()];
    let batch = encode_sentinel_batch(&inputs);
    assert!(contains_sentinel_marker(&batch.prompt_text));
    assert!(
        batch
            .prompt_text
            .contains(&format!("___FLUENTREAD_{}_0_BEGIN___", batch.nonce))
    );

    let fake_out = format!(
        "___FLUENTREAD_{n}_0_BEGIN___\n你好\n___FLUENTREAD_{n}_0_END___\n___FLUENTREAD_{n}_1_BEGIN___\n世界\n第二行\n___FLUENTREAD_{n}_1_END___",
        n = batch.nonce
    );
    assert_eq!(
        decode_sentinel_batch(&fake_out, &batch).expect("sentinel decode"),
        vec!["你好".to_string(), "世界\n第二行".to_string()]
    );

    let encoded = encode_compact_batch(&inputs);
    assert!(encoded.contains("Hello"));
    let llm_fenced = "```json\n[{\"i\":1,\"t\":\"世界\"},{\"i\":0,\"t\":\"你好\"}]\n```";
    assert_eq!(
        decode_compact_batch(llm_fenced, 2).expect("compact decode"),
        vec!["你好".to_string(), "世界".to_string()]
    );
    assert!(decode_compact_batch("[{\"i\":0,\"t\":\"dup\"},{\"i\":0,\"t\":\"x\"}]", 2).is_err());
}

#[test]
fn crypto_md5_aes_cbc_base64url_and_aes_ecb_base64() {
    assert_eq!(md5_hex(b"hello"), "5d41402abc4b2a76b9719d911017c592");
    let key = *b"L4fBtD5fLC9FQw22";
    let iv = *b"0123456789abcdef";
    let pt = b"{\"code\":0,\"translateResult\":[[{\"tgt\":\"ok\"}]]}";

    let cbc = aes_128_cbc_pkcs7_encrypt_base64url(pt, &key, &iv).expect("cbc encrypt");
    assert!(!cbc.contains('+') && !cbc.contains('/'));
    let dec_cbc = aes_128_cbc_pkcs7_decrypt_base64url(&cbc, &key, &iv).expect("cbc decrypt");
    assert_eq!(dec_cbc, pt);

    let ecb = aes_128_ecb_pkcs7_encrypt_base64(b"abcdef0123456789", &key).expect("ecb encrypt");
    let dec_ecb = aes_128_ecb_pkcs7_decrypt_base64(&ecb, &key).expect("ecb decrypt");
    assert_eq!(dec_ecb, b"abcdef0123456789");
}

#[test]
fn language_script_detection_and_validation() {
    assert_eq!(
        detect_chinese_script("這是一個繁體中文測試，裡面包含專業術語。"),
        Some(LangCode::ZhHant)
    );
    assert_eq!(
        detect_chinese_script("这是一个简体中文测试，里面包含专业术语。"),
        Some(LangCode::ZhHans)
    );
    assert_eq!(
        detect_language_high_confidence("こんにちは、これは翻訳テストです。"),
        Some(LangCode::Ja)
    );
    assert_eq!(
        detect_language_high_confidence("안녕하세요, 이것은 무료 번역 테스트입니다."),
        Some(LangCode::Ko)
    );
    assert_eq!(
        detect_language_high_confidence("This is a clear English sentence for testing."),
        Some(LangCode::En)
    );
    assert!(has_non_latin_han_script("日本語テスト"));
    assert!(detect_language_high_confidence("ok").is_none());

    // HTML escaping + single-pass unescaping + entity multiset check.
    assert_eq!(
        escape_html_entities("a & b <c> \"d\" 'e'"),
        "a &amp; b &lt;c&gt; &quot;d&quot; &#39;e&#39;"
    );
    assert_eq!(
        unescape_html_entities_once("&amp;lt; &quot;hi&quot; &#39;x&#39;"),
        "&lt; \"hi\" 'x'"
    );
    assert!(verify_html_entity_multiset(
        "Price &amp; tax &#39;ok&#39;",
        "价格 &amp; 税 &#39;ok&#39;"
    ));
    assert!(!verify_html_entity_multiset("Price &amp; tax", "价格 & 税"));

    // Technical slug masking prevents false echo positives.
    assert!(!is_echo_translation(
        "free-translate-health",
        "free-translate-health",
        &LangCode::En,
        &LangCode::ZhHans
    ));
    assert!(is_echo_translation(
        "Hello world this is a sentence",
        "Hello world this is a sentence",
        &LangCode::En,
        &LangCode::ZhHans
    ));
    assert!(is_wrong_script_translation(
        "Still completely English sentence here",
        &LangCode::ZhHans
    ));
    assert!(!is_wrong_script_translation(
        "这是正常的中文译文",
        &LangCode::ZhHans
    ));
}

// ---------- GoogleRequestGate ----------

#[tokio::test]
async fn google_request_gate_enforces_2_concurrency_and_200ms_interval() {
    let clock = Arc::new(FakeClock::new(10_000));
    let gate = GoogleRequestGate::new(clock.clone());
    let cancel = CancellationToken::new();

    let l1 = gate.acquire(20_000, &cancel).await.expect("lease 1");
    let t0 = Instant::now();
    let l2 = gate.acquire(20_000, &cancel).await.expect("lease 2");
    assert!(t0.elapsed() >= Duration::from_millis(180));
    assert!(gate.is_lease_current(&l1));
    assert!(gate.is_lease_current(&l2));

    let gate_clone = gate.clone();
    let cancel_clone = cancel.clone();
    let acquired_third = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&acquired_third);
    let waiter = tokio::spawn(async move {
        let _l3 = gate_clone
            .acquire(30_000, &cancel_clone)
            .await
            .expect("lease 3");
        flag.store(true, Ordering::SeqCst);
    });
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(
        !acquired_third.load(Ordering::SeqCst),
        "third must wait for concurrency slot 2"
    );
    drop(l1);
    waiter.await.expect("waiter done");
    assert!(acquired_third.load(Ordering::SeqCst));
    drop(l2);
}

#[tokio::test]
async fn google_request_gate_freezes_on_429_rechecks_version_and_fast_fails_past_deadline() {
    let clock = Arc::new(FakeClock::new(50_000));
    let gate = GoogleRequestGate::with_limits(clock.clone(), 2, Duration::from_millis(1));
    let cancel = CancellationToken::new();

    let l1 = gate.acquire(60_000, &cancel).await.expect("l1");
    let l2 = gate.acquire(60_000, &cancel).await.expect("l2");
    gate.record_rate_limit(&l1, Some(Duration::from_secs(10)));
    assert!(!gate.is_lease_current(&l2));
    assert!(gate.verify_before_send(&l2).is_err());
    drop(l1);
    drop(l2);

    // deadline <= retry_at (60_000) fails fast with 429 RateLimit.
    let err = gate
        .acquire(60_000, &cancel)
        .await
        .err()
        .expect("fast fail");
    assert_eq!(err.category(), FailureCategory::RateLimit);
    assert_eq!(err.status(), Some(429));

    // After pause window, exactly one probe is admitted.
    clock.advance(10_000);
    let probe = gate.acquire(80_000, &cancel).await.expect("single probe");
    let gate_clone = gate.clone();
    let cancel_clone = cancel.clone();
    let second_entered = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&second_entered);
    let t = tokio::spawn(async move {
        let _l = gate_clone
            .acquire(80_000, &cancel_clone)
            .await
            .expect("after probe");
        flag.store(true, Ordering::SeqCst);
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        !second_entered.load(Ordering::SeqCst),
        "only one probe allowed"
    );
    gate.record_success(&probe);
    drop(probe);
    t.await.expect("second done");
    assert!(second_entered.load(Ordering::SeqCst));
}

// ---------- Tier 1 DeepL / DeepLX ----------

#[tokio::test]
async fn tier1_defaults_to_self_hosted_only_and_skips_in_zero_ms() {
    let mut cfg = WaterfallConfig::default();
    assert_eq!(cfg.tier1.mode, Tier1Mode::SelfHostedOnly);
    cfg.tier2.enabled = false;
    cfg.tier3.enabled = false;

    let spy = Arc::new(PanicIfCalledTransport::default());
    let translator = FreeTranslator::builder()
        .config(cfg)
        .public_transport(spy.clone())
        .self_hosted_transport(spy.clone())
        .build()
        .expect("translator");

    let start = Instant::now();
    let err = translator
        .translate(TranslateRequest {
            text: "Hello world".to_string(),
            source_lang: LangCode::En,
            target_lang: LangCode::ZhHans,
            priority: Priority::Interactive,
            timeout: Some(Duration::from_secs(5)),
            accept_unchanged: false,
            protected_tokens: Vec::new(),
            cancel: None,
        })
        .await
        .expect_err("tier1 skipped and tier2 not wired in 05a");
    assert!(start.elapsed() < Duration::from_millis(50));
    assert_eq!(spy.0.load(Ordering::SeqCst), 0);
    assert!(err.to_string().contains("skipped"));
}

#[tokio::test]
async fn deepl_oneshot_free_sends_exact_9_headers_instance_id_and_omits_auto_source() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/translate"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "translations": [{ "text": "你好，世界", "detected_source_language": "en" }]
        })))
        .mount(&server)
        .await;

    let mut rewrites = HashMap::new();
    rewrites.insert(
        "https://oneshot-free.www.deepl.com:443".to_string(),
        server.uri(),
    );
    let transport = Arc::new(RecordingRewriteTransport::new(rewrites));
    let client = DeepLClient::new(
        Tier1Config {
            mode: Tier1Mode::Enabled,
            skip_warm: true,
            ..Default::default()
        },
        transport.clone(),
        transport.clone(),
        Arc::new(FakeClock::new(1_000)),
        Arc::new(FixedRng(0.0)),
    );

    let out = client
        .translate_texts(
            &["Hello, world".to_string()],
            &LangCode::Auto,
            &LangCode::ZhHans,
            &BatchMode::Standard,
            10_000,
        )
        .await;
    match out {
        Tier1Attempt::Translated { texts, .. } => assert_eq!(texts, vec!["你好，世界"]),
        other => panic!("expected Translated, got {other:?}"),
    }

    let reqs = transport.recorded();
    assert_eq!(reqs.len(), 1);
    let req = &reqs[0];
    assert_eq!(req.method, HttpMethod::Post);
    assert_eq!(req.url, DEEPL_FREE_URL);
    assert_eq!(req.header("content-type"), Some("application/json"));
    assert_eq!(req.header("accept"), Some("*/*"));
    assert_eq!(req.header("accept-encoding"), Some("gzip, deflate, br"));
    assert_eq!(req.header("accept-language"), Some("en-US,en;q=0.9"));
    assert_eq!(req.header("authorization"), Some("None"));
    assert_eq!(
        req.header("user-agent"),
        Some("DeepL/26.42 CFNetwork/3826.600.41 Darwin/25.0.0")
    );
    assert_eq!(req.header("x-app-os-version"), Some("26.0"));
    let instance_id = req.header("x-app-instance-id").expect("instance id");
    assert!(!instance_id.is_empty());
    assert!(req.header("x-app-session-id").is_some());
    assert!(req.header("cookie").is_none());

    let body: Value = serde_json::from_str(&req.body).expect("json body");
    assert!(
        body.get("source_lang").is_none(),
        "Auto must omit source_lang"
    );
    assert_eq!(body["target_lang"], "zh-Hans");
    assert_eq!(body["usage_type"], "translate");
    assert_eq!(body["app_information"]["instance_id"], instance_id);
}

#[tokio::test]
async fn deepl_pro_and_warmup_cookie_plus_language_mapping() {
    assert_eq!(map_deepl_source_lang(&LangCode::En), Some("en"));
    assert_eq!(map_deepl_target_lang(&LangCode::En), Some("en-US"));
    assert_eq!(map_deepl_source_lang(&LangCode::Pt), Some("pt"));
    assert_eq!(map_deepl_target_lang(&LangCode::Pt), Some("pt-BR"));
    assert_eq!(map_deepl_source_lang(&LangCode::ZhHant), Some("zh"));
    assert_eq!(map_deepl_target_lang(&LangCode::ZhHant), Some("zh-Hant"));
    assert_eq!(map_deepl_source_lang(&LangCode::Hi), None);
    assert_eq!(map_deeplx_lang(&LangCode::Auto), "AUTO");
    assert_eq!(map_deeplx_lang(&LangCode::ZhHans), "ZH");
    assert_eq!(map_deeplx_lang(&LangCode::ZhHant), "ZH-HANT");
    assert_eq!(map_deeplx_lang(&LangCode::Fil), "TL");

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/translator"))
        .respond_with(
            ResponseTemplate::new(200)
                .append_header("Set-Cookie", "userCountry=US; Path=/")
                .append_header("Set-Cookie", "verifiedBot=0; Path=/")
                .append_header("Set-Cookie", "other=ignored; Path=/"),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/translate"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "translations": [{ "text": "Olá" }]
        })))
        .mount(&server)
        .await;

    let mut rewrites = HashMap::new();
    rewrites.insert("https://www.deepl.com:443".to_string(), server.uri());
    rewrites.insert(
        "https://oneshot-pro.www.deepl.com:443".to_string(),
        server.uri(),
    );
    let transport = Arc::new(RecordingRewriteTransport::new(rewrites));
    let client = DeepLClient::new(
        Tier1Config {
            mode: Tier1Mode::SelfHostedOnly,
            skip_warm: false,
            dl_session: Some("pro-session-tok".to_string()),
            ..Default::default()
        },
        transport.clone(),
        transport.clone(),
        Arc::new(FakeClock::new(1_000)),
        Arc::new(FixedRng(0.0)),
    );

    let out = client
        .translate_texts(
            &["Hello".to_string()],
            &LangCode::En,
            &LangCode::Pt,
            &BatchMode::Standard,
            10_000,
        )
        .await;
    assert!(matches!(out, Tier1Attempt::Translated { .. }));
    let reqs = transport.recorded();
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[0].method, HttpMethod::Get);
    assert_eq!(reqs[0].url, DEEPL_WARM_URL);
    assert_eq!(reqs[1].method, HttpMethod::Post);
    assert_eq!(reqs[1].url, DEEPL_PRO_URL);
    assert_eq!(
        reqs[1].header("authorization"),
        Some("Bearer pro-session-tok")
    );
    assert_eq!(
        reqs[1].header("cookie"),
        Some("userCountry=US; verifiedBot=0")
    );
    let body: Value = serde_json::from_str(&reqs[1].body).expect("json body");
    assert_eq!(body["source_lang"], "en");
    assert_eq!(body["target_lang"], "pt-BR");
}

#[tokio::test]
async fn deepl_chunk_failure_falls_back_full_unsplit_text_to_self_hosted_deeplx() {
    let deepl_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/translate"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "translations": [{ "text": "part1" }]
        })))
        .up_to_n_times(1)
        .mount(&deepl_server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/translate"))
        .respond_with(ResponseTemplate::new(429).set_body_string("rate limited"))
        .mount(&deepl_server)
        .await;

    let deeplx_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/k/secret-tok/translate"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "code": 200,
            "data": "完整自建译文"
        })))
        .mount(&deeplx_server)
        .await;

    let parsed = parse_deeplx_endpoints(
        &[format!(
            "{}/k/{{{{token}}}}/translate, {}/backup/{{{{apiKey}}}}",
            deeplx_server.uri(),
            deeplx_server.uri()
        )],
        Some("secret-tok"),
    );
    assert_eq!(parsed.len(), 2);
    assert!(parsed[0].ends_with("/k/secret-tok/translate"));
    assert!(parsed[1].ends_with("/backup/secret-tok"));

    let mut rewrites = HashMap::new();
    rewrites.insert(
        "https://oneshot-free.www.deepl.com:443".to_string(),
        deepl_server.uri(),
    );
    let transport = Arc::new(RecordingRewriteTransport::new(rewrites));
    let client = DeepLClient::new(
        Tier1Config {
            mode: Tier1Mode::Enabled,
            skip_warm: true,
            self_hosted_deeplx_urls: vec![format!(
                "{}/k/{{{{token}}}}/translate",
                deeplx_server.uri()
            )],
            self_hosted_token: Some("secret-tok".to_string()),
            ..Default::default()
        },
        transport.clone(),
        transport.clone(),
        Arc::new(FakeClock::new(1_000)),
        Arc::new(FixedRng(0.0)),
    );

    // > MAX_DEEPL_UTF16_LEN forces 2 chunks.
    let long_text = "alpha ".repeat((MAX_DEEPL_UTF16_LEN / 5) + 10);
    let out = client
        .translate_texts(
            std::slice::from_ref(&long_text),
            &LangCode::En,
            &LangCode::ZhHans,
            &BatchMode::Standard,
            20_000,
        )
        .await;
    match out {
        Tier1Attempt::Translated {
            texts, provider_id, ..
        } => {
            assert_eq!(provider_id, "deeplx_self_hosted");
            assert_eq!(texts, vec!["完整自建译文"]);
        }
        other => panic!("expected self-hosted fallback translation, got {other:?}"),
    }
    assert!(client.is_cooling());

    let reqs = transport.recorded();
    let deeplx_req = reqs
        .iter()
        .find(|r| r.url.contains("/k/secret-tok/translate"))
        .expect("deeplx request");
    let body: Value = serde_json::from_str(&deeplx_req.body).expect("deeplx body");
    assert_eq!(body["text"], long_text);
    assert_eq!(body["source_lang"], "EN");
    assert_eq!(body["target_lang"], "ZH");
}

#[tokio::test]
async fn self_hosted_deeplx_sends_bearer_token_only_when_configured() {
    let deepl_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/translate"))
        .respond_with(ResponseTemplate::new(429).set_body_string("rate limited"))
        .mount(&deepl_server)
        .await;

    let deeplx_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/translate"))
        .and(header("authorization", "Bearer std-deeplx-tok"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "code": 200,
            "data": "鉴权成功译文"
        })))
        .mount(&deeplx_server)
        .await;

    let mut rewrites = HashMap::new();
    rewrites.insert(
        "https://oneshot-free.www.deepl.com:443".to_string(),
        deepl_server.uri(),
    );
    let public_transport = Arc::new(RecordingRewriteTransport::new(rewrites));
    let self_hosted_transport = Arc::new(RecordingRewriteTransport::new(HashMap::new()));
    let client = DeepLClient::new(
        Tier1Config {
            mode: Tier1Mode::Enabled,
            skip_warm: true,
            self_hosted_deeplx_urls: vec![format!("{}/translate", deeplx_server.uri())],
            self_hosted_token: Some("  std-deeplx-tok  ".to_string()),
            ..Default::default()
        },
        public_transport.clone(),
        self_hosted_transport.clone(),
        Arc::new(FakeClock::new(1_000)),
        Arc::new(FixedRng(0.0)),
    );

    let out = client
        .translate_texts(
            &["Hello".to_string()],
            &LangCode::En,
            &LangCode::ZhHans,
            &BatchMode::Standard,
            20_000,
        )
        .await;
    match out {
        Tier1Attempt::Translated {
            texts, provider_id, ..
        } => {
            assert_eq!(provider_id, "deeplx_self_hosted");
            assert_eq!(texts, vec!["鉴权成功译文"]);
        }
        other => panic!("expected self-hosted bearer auth translation, got {other:?}"),
    }

    let public_reqs = public_transport.recorded();
    assert_eq!(public_reqs.len(), 1);
    assert_eq!(public_reqs[0].url, DEEPL_FREE_URL);
    assert_eq!(public_reqs[0].header("authorization"), Some("None"));

    let self_reqs = self_hosted_transport.recorded();
    assert_eq!(self_reqs.len(), 1);
    assert_eq!(
        self_reqs[0].header("authorization"),
        Some("Bearer std-deeplx-tok")
    );

    // Blank token must omit the Authorization header entirely.
    let no_auth_server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/translate"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "code": 200,
            "data": "无鉴权译文"
        })))
        .mount(&no_auth_server)
        .await;
    let no_auth_transport = Arc::new(RecordingRewriteTransport::new(HashMap::new()));
    let no_auth_client = DeepLClient::new(
        Tier1Config {
            mode: Tier1Mode::SelfHostedOnly,
            skip_warm: true,
            self_hosted_deeplx_urls: vec![format!("{}/translate", no_auth_server.uri())],
            self_hosted_token: Some("   ".to_string()),
            ..Default::default()
        },
        Arc::new(PanicIfCalledTransport::default()),
        no_auth_transport.clone(),
        Arc::new(FakeClock::new(1_000)),
        Arc::new(FixedRng(0.0)),
    );

    let out = no_auth_client
        .translate_texts(
            &["Hello".to_string()],
            &LangCode::En,
            &LangCode::ZhHans,
            &BatchMode::Standard,
            20_000,
        )
        .await;
    match out {
        Tier1Attempt::Translated {
            texts, provider_id, ..
        } => {
            assert_eq!(provider_id, "deeplx_self_hosted");
            assert_eq!(texts, vec!["无鉴权译文"]);
        }
        other => panic!("expected self-hosted no-auth translation, got {other:?}"),
    }
    let no_auth_reqs = no_auth_transport.recorded();
    assert_eq!(no_auth_reqs.len(), 1);
    assert_eq!(no_auth_reqs[0].header("authorization"), None);
}

#[test]
fn parse_deeplx_endpoints_percent_encodes_token_placeholders() {
    let urls = vec![
        "https://deeplx.example.com/k/{{token}}/translate?key={{apiKey}}".to_string(),
        "https://backup.example.com/translate?token={{token}}".to_string(),
    ];

    let special = parse_deeplx_endpoints(&urls, Some("  a#b&c?d%e f  "));
    assert_eq!(
        special,
        vec![
            "https://deeplx.example.com/k/a%23b%26c%3Fd%25e%20f/translate?key=a%23b%26c%3Fd%25e%20f",
            "https://backup.example.com/translate?token=a%23b%26c%3Fd%25e%20f",
        ]
    );

    let unreserved = parse_deeplx_endpoints(
        &["https://deeplx.example.com/translate?token={{token}}".to_string()],
        Some("AZaz09-._~"),
    );
    assert_eq!(
        unreserved,
        vec!["https://deeplx.example.com/translate?token=AZaz09-._~"]
    );

    let base64_like = parse_deeplx_endpoints(
        &["https://deeplx.example.com/translate?token={{apiKey}}".to_string()],
        Some("a+b/c=d"),
    );
    assert_eq!(
        base64_like,
        vec!["https://deeplx.example.com/translate?token=a%2Bb%2Fc%3Dd"]
    );

    for empty_tok in [None, Some(""), Some("   ")] {
        let cleared = parse_deeplx_endpoints(&urls, empty_tok);
        assert_eq!(
            cleared,
            vec![
                "https://deeplx.example.com/k//translate?key=",
                "https://backup.example.com/translate?token=",
            ]
        );
    }
}

#[test]
fn tier2_external_test_hooks_compile_cleanly() {
    let clock = Arc::new(FakeClock::new(0));
    let deps = Tier2EngineDeps {
        transport: Arc::new(PanicIfCalledTransport::default()),
        clock: clock.clone(),
        rng: Arc::new(FixedRng(0.5)),
        google_gate: GoogleRequestGate::new(clock),
        mymemory_email: None,
    };
    let a = build_tier2_group_a_engines(&deps);
    let b = build_tier2_group_b_engines(&deps);
    let all = build_tier2_all_engines(&deps);
    assert_eq!(all.len(), a.len() + b.len());
    assert!(find_tier2_engine(&all, "nonexistent").is_none());
    let _ctx = EngineContext {
        source_lang: &LangCode::En,
        target_lang: &LangCode::ZhHans,
        attempt_timeout: Duration::from_secs(2),
        deadline_at_ms: 5_000,
        cancel: CancellationToken::new(),
        lease: TransportLease::noop(),
        strict_lines: false,
        split_lines: true,
    };
}
