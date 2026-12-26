use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::post;
use axum::{Json, Router};
use free_llm::{FreeLlmClient, FreeLlmConfig};
use free_translate::{
    BoxFuture as FtBoxFuture, FreeTranslator, HttpError as FtHttpError,
    HttpRequest as FtHttpRequest, HttpResponse as FtHttpResponse, HttpTransport as FtHttpTransport,
    Tier1Config, Tier1Mode, Tier2Config, Tier3Config, WaterfallConfig,
};
use futures_util::stream;
use ideadig_core::{
    ActiveSearchTitleCandidate, AppPaths, ColdStartService, ContentTranslator, Database,
    LlmClient, NewFeedItem, TranslatableKind, can_offer_item_translation, is_translatable_source,
    needs_title_zh_translation, needs_zh_translation,
};
use regex::Regex;
use serde_json::{Value, json};
use tempfile::TempDir;

struct MockDeepLxTransport {
    sent_texts: Arc<Mutex<Vec<String>>>,
    responder: Arc<dyn Fn(&str) -> (u16, Value) + Send + Sync>,
}

impl FtHttpTransport for MockDeepLxTransport {
    fn execute<'a>(
        &'a self,
        req: FtHttpRequest,
    ) -> FtBoxFuture<'a, Result<FtHttpResponse, FtHttpError>> {
        let sent = Arc::clone(&self.sent_texts);
        let responder = Arc::clone(&self.responder);
        Box::pin(async move {
            let body: Value = serde_json::from_slice(req.body.as_deref().unwrap_or(&[]))
                .unwrap_or(Value::Null);
            let text = body["text"].as_str().unwrap_or_default().to_owned();
            sent.lock().unwrap().push(text.clone());
            let (status, payload) = responder(&text);
            let bytes = serde_json::to_vec(&payload).unwrap();
            Ok(FtHttpResponse {
                status,
                headers: vec![("content-type".to_string(), "application/json".to_string())],
                body: Box::pin(stream::once(async move { Ok(bytes) })),
            })
        })
    }
}

struct CountingFreeLlmTransport {
    calls: Arc<AtomicUsize>,
    reply_fn: Arc<dyn Fn(&Value) -> (u16, Value) + Send + Sync>,
}

impl free_llm::HttpTransport for CountingFreeLlmTransport {
    fn execute<'a>(
        &'a self,
        req: free_llm::HttpRequest,
    ) -> free_llm::BoxFuture<'a, Result<free_llm::HttpResponse, free_llm::HttpError>> {
        let calls = Arc::clone(&self.calls);
        let reply_fn = Arc::clone(&self.reply_fn);
        Box::pin(async move {
            calls.fetch_add(1, Ordering::SeqCst);
            let body: Value = serde_json::from_slice(req.body.as_deref().unwrap_or(&[]))
                .unwrap_or(Value::Null);
            let (status, payload) = reply_fn(&body);
            let bytes = serde_json::to_vec(&payload).unwrap();
            let mut headers = HashMap::new();
            headers.insert("content-type".to_string(), "application/json".to_string());
            Ok(free_llm::HttpResponse {
                status,
                headers,
                body: Box::pin(stream::once(async move { Ok(bytes) })),
            })
        })
    }
}

fn build_mock_free_translator(
    responder: impl Fn(&str) -> (u16, Value) + Send + Sync + 'static,
    free_llm: Option<Arc<FreeLlmClient>>,
) -> (Arc<FreeTranslator>, Arc<Mutex<Vec<String>>>) {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let transport = Arc::new(MockDeepLxTransport {
        sent_texts: Arc::clone(&sent),
        responder: Arc::new(responder),
    });
    let tier3_enabled = free_llm.is_some();
    let cfg = WaterfallConfig {
        total_timeout: Duration::from_secs(10),
        tier1: Tier1Config {
            mode: Tier1Mode::SelfHostedOnly,
            skip_warm: true,
            self_hosted_deeplx_urls: vec!["http://127.0.0.1:9/translate".to_string()],
            attempt_timeout: Duration::from_secs(3),
            ..Tier1Config::default()
        },
        tier2: Tier2Config {
            enabled: false,
            ..Tier2Config::default()
        },
        tier3: Tier3Config {
            enabled: tier3_enabled,
        },
        ..WaterfallConfig::default()
    };
    let mut builder = FreeTranslator::builder()
        .config(cfg)
        .self_hosted_transport(transport.clone())
        .public_transport(transport);
    if let Some(fl) = free_llm {
        builder = builder.free_llm(fl);
    }
    (Arc::new(builder.build().expect("free translator")), sent)
}

#[test]
fn multilingual_detection_catches_ja_ko_eu_and_spares_zh_tech_posts() {
    let ja_body = "最新のRustコンパイラ最適化について解説します。従来の実装と比較して大幅な高速化を達成しました。";
    assert!(needs_zh_translation("最適化の解説", ja_body));
    assert!(needs_title_zh_translation("日本語のテスト"));
    assert!(!needs_title_zh_translation("漢字専用標題"));

    let ko_body = "최신 언어 모델 추론 최적화 기법을 분석하고 벤치마크 결과를 공유합니다.";
    assert!(needs_zh_translation("모델 최적화", ko_body));
    assert!(needs_title_zh_translation("최신 모델"));

    let fr_body = "Nous présentons une architecture légère pour la traduction fidèle de documents techniques.";
    assert!(needs_zh_translation("Architecture légère", fr_body));
    let ru_body = "Мы представляем быстрый алгоритм сжатия контекста для локальных языковых моделей.";
    assert!(needs_zh_translation("Алгоритм сжатия", ru_body));

    let currency_en = "Our plan costs $10 and $20 per month for teams.";
    assert!(needs_zh_translation("Pricing", currency_en));

    let zh_tech = format!(
        "这是一篇关于本地推理引擎与量化算子融合的中文技术文章，讨论 `` `KV Cache` `` 与 `FlashAttention`。\n\n\
         $$\n\\text{{Attention}}(Q,K,V)=\\text{{softmax}}(QK^T/\\sqrt{{d_k}})V\n$$\n\
         行内公式 $\\mathcal{{L}} = \\alpha \\mathcal{{L}}_{{\\text{{ce}}}} + \\beta \\mathcal{{L}}_{{\\text{{kl}}}}$。\n\n\
         参考：[long english repo name](https://github.com/example/very-long-english-repo-name) \
         与 https://arxiv.org/abs/2612.12345。\n\n\
         ~~~rust\n{}\n~~~\n",
        "pub fn attention_kernel(q: &[f32], k: &[f32]) -> f32 { q.iter().zip(k).map(|(a, b)| a * b).sum() }\n".repeat(40)
    );
    assert!(!needs_zh_translation("端侧推理优化笔记", &zh_tech));
    assert!(!needs_title_zh_translation("用 Rust 和 Transformer 构建本地引擎"));
}

#[test]
fn manual_translation_offers_general_sources_while_auto_scope_stays_restricted() {
    assert_eq!(TranslatableKind::General.as_label(), "general");

    assert_eq!(
        is_translatable_source("rss", "https://example.com/posts/rust-async"),
        None
    );
    assert_eq!(
        is_translatable_source("hackernews", "https://news.ycombinator.com/item?id=123"),
        None
    );
    assert_eq!(
        is_translatable_source("reddit", "https://www.reddit.com/r/rust/comments/abc"),
        None
    );
    assert_eq!(
        is_translatable_source("twitter", "https://x.com/alice/status/42"),
        Some(TranslatableKind::Twitter)
    );
    assert_eq!(
        is_translatable_source("rss", "https://arxiv.org/abs/2612.00001"),
        Some(TranslatableKind::Arxiv)
    );
    assert_eq!(
        is_translatable_source("youtube", "https://www.youtube.com/watch?v=dQw4w9WgXcQ"),
        Some(TranslatableKind::Youtube)
    );

    let en_body = "This blog post explains zero-copy parsing strategies in modern systems languages.";
    assert!(can_offer_item_translation(
        "rss",
        "https://example.com/posts/rust-async",
        "Zero-Copy Parsing",
        en_body,
        true
    ));
    assert!(can_offer_item_translation(
        "reddit",
        "https://www.reddit.com/r/rust/comments/abc",
        "Zero-Copy Parsing",
        en_body,
        true
    ));
    assert!(can_offer_item_translation(
        "hackernews",
        "https://news.ycombinator.com/item?id=123",
        "Zero-Copy Parsing",
        en_body,
        true
    ));
    assert!(!can_offer_item_translation(
        "rss",
        "https://example.com/posts/zh-note",
        "中文技术笔记",
        "这是一篇纯中文的系统设计总结文章，包含足够的汉字字符。",
        true
    ));
    assert!(can_offer_item_translation(
        "youtube",
        "https://youtu.be/dQw4w9WgXcQ",
        "中文标题",
        "两行简介",
        false
    ));
}

#[tokio::test]
async fn markdown_fidelity_preserves_code_math_tables_urls_and_arxiv_refs_only() {
    let frterm_re = Regex::new(r"__FRTERM_[a-f0-9]{12}_\d+__").unwrap();
    let (ft, sent) = build_mock_free_translator(
        move |text| {
            // Translate prose deterministically while preserving every __FRTERM_ token verbatim.
            let translated = if text == "Fast Engine Paper" {
                "高速引擎论文".to_string()
            } else if text == "Introduction" {
                "引言".to_string()
            } else if text == "Finish benchmark" {
                "完成基准测试".to_string()
            } else if text == "Quoted note" {
                "引用说明".to_string()
            } else if text == "Ordered step" {
                "有序步骤".to_string()
            } else if text == "Metric" {
                "指标".to_string()
            } else if text == "Value" {
                "数值".to_string()
            } else if text == "Speedup" {
                "加速比".to_string()
            } else if text.starts_with("We keep ") {
                text.replace("We keep ", "我们保留 ")
                    .replace(" and ", " 与 ")
                    .replace(" plus ", " 以及 ")
                    .replace(" costs $10 and $20", " 价格为 $10 和 $20")
            } else if text.starts_with("See [Rust docs]") {
                text.replace("See [Rust docs]", "参见 [Rust 文档]")
                    .replace(" and ", " 与 ")
                    .replace(" at ", " 于 ")
            } else if text == "References" {
                "参考文献".to_string()
            } else if text.contains("Original Citation") {
                "中文原始引用条目。".to_string()
            } else {
                format!("译文：{text}")
            };
            (200, json!({ "code": 200, "data": translated }))
        },
        None,
    );

    let unconfigured_primary = LlmClient::new("https://openrouter.ai/api/v1", "", "unused-model")
        .expect("llm");
    let translator = ContentTranslator::with_free_translator(ft, unconfigured_primary);

    let code_fence = "```rust\nfn main() { println!(\"keep exact\"); }\n```";
    let tilde_fence = "~~~python\ndef f(x): return x * 2\n~~~";
    let block_math = "$$\nE = mc^2 + \\sum_{i=1}^n x_i\n$$";
    let refs_tail = "## References\n\n[1] Original Citation Untouched.";

    let arxiv_md = format!(
        "# Introduction\n\n\
         We keep `` `KV Cache` `` and $x_1 + y_1$ plus costs $10 and $20.\n\n\
         See [Rust docs](https://doc.rust-lang.org/std/) and ![diagram](https://img.example.com/a_(1).png) at https://arxiv.org/abs/2612.12345.\n\n\
         - [x] Finish benchmark\n\
         1. Ordered step\n\
         > Quoted note\n\n\
         ---\n\n\
         | Metric | Value |\n\
         | :--- | ---: |\n\
         | Speedup | 3.2x |\n\n\
         {code_fence}\n\n\
         {tilde_fence}\n\n\
         {block_math}\n\n\
         {refs_tail}"
    );

    let out = translator
        .translate_item(TranslatableKind::Arxiv, "Fast Engine Paper", &arxiv_md)
        .await
        .expect("arxiv translate");

    assert_eq!(out.translated_title.as_deref(), Some("高速引擎论文"));
    assert!(out.translated_text.contains("# 引言"));
    assert!(out.translated_text.contains("`` `KV Cache` ``"));
    assert!(out.translated_text.contains("$x_1 + y_1$"));
    assert!(out.translated_text.contains("$10"));
    assert!(out.translated_text.contains("$20"));
    assert!(
        out.translated_text
            .contains("[Rust 文档](https://doc.rust-lang.org/std/)")
    );
    assert!(
        out.translated_text
            .contains("![diagram](https://img.example.com/a_(1).png)")
            || out
                .translated_text
                .contains("(https://img.example.com/a_(1).png)")
    );
    assert!(
        out.translated_text
            .contains("https://arxiv.org/abs/2612.12345.")
    );
    assert!(out.translated_text.contains("- [x] 完成基准测试"));
    assert!(out.translated_text.contains("1. 有序步骤"));
    assert!(out.translated_text.contains("> 引用说明"));
    assert!(out.translated_text.contains("\n---\n"));
    assert!(out.translated_text.contains("| 指标 | 数值 |"));
    assert!(out.translated_text.contains("| :--- | ---: |"));
    assert!(out.translated_text.contains("| 加速比 | 3.2x |"));
    assert!(out.translated_text.contains(code_fence));
    assert!(out.translated_text.contains(tilde_fence));
    assert!(out.translated_text.contains(block_math));
    assert!(out.translated_text.ends_with(refs_tail));

    // Verify skipped blocks, outer prefixes, and raw inline code/math/URLs were never sent upstream.
    let sent_snapshot = sent.lock().unwrap().clone();
    assert!(
        sent_snapshot
            .iter()
            .any(|s| frterm_re.is_match(s) && s.contains("$10") && s.contains("$20")),
        "expected __FRTERM_ placeholders while keeping currency $10 and $20 unmasked: {sent_snapshot:?}"
    );
    for s in &sent_snapshot {
        assert!(!s.contains("println!"));
        assert!(!s.contains("def f(x)"));
        assert!(!s.contains("E = mc^2"));
        assert!(!s.contains("Original Citation"));
        assert!(!s.contains("https://arxiv.org/abs/2612.12345"));
        assert!(!s.contains("doc.rust-lang.org"));
        assert!(!s.starts_with("# "));
        assert!(!s.starts_with("- [x] "));
        assert!(!s.starts_with("> "));
        assert!(!s.contains(":---"));
        assert!(!s.contains('|'));
    }

    // General source MUST NOT strip trailing `## References`.
    sent.lock().unwrap().clear();
    let general_out = translator
        .translate_item(
            TranslatableKind::General,
            "Fast Engine Paper",
            "We keep `foo` intact.\n\n## References\n\n[1] Original Citation Untouched.",
        )
        .await
        .expect("general translate");
    assert!(general_out.translated_text.contains("参考文献"));
    assert!(general_out.translated_text.contains("中文原始引用条目。"));
}

#[tokio::test]
async fn single_corrupted_slot_falls_back_only_that_slot_to_primary_only_llm() {
    let seen_primary_prompts: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let state = Arc::clone(&seen_primary_prompts);
    let app = Router::new()
        .route(
            "/v1/chat/completions",
            post(
                |State(seen): State<Arc<Mutex<Vec<String>>>>, Json(req): Json<Value>| async move {
                    let msg = req["messages"]
                        .as_array()
                        .and_then(|arr| arr.last())
                        .and_then(|m| m["content"].as_str())
                        .unwrap_or_default()
                        .to_owned();
                    seen.lock().unwrap().push(msg);
                    Json(json!({
                        "choices": [{
                            "message": { "content": "主模型补译的第二段，保留 `beta`。" }
                        }]
                    }))
                },
            ),
        )
        .with_state(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let free_llm_calls = Arc::new(AtomicUsize::new(0));
    let free_llm = Arc::new(
        FreeLlmClient::builder()
            .config(FreeLlmConfig::default())
            .transport(Arc::new(CountingFreeLlmTransport {
                calls: Arc::clone(&free_llm_calls),
                reply_fn: Arc::new(|_| {
                    (503, json!({ "error": { "message": "temporary outage" } }))
                }),
            }))
            .build()
            .expect("free llm"),
    );

    let (ft, _) = build_mock_free_translator(
        |text| {
            if text.contains("Alpha paragraph") {
                // Slot 0 succeeds with valid placeholder preservation.
                (
                    200,
                    json!({ "code": 200, "data": text.replace("Alpha paragraph keeps", "免费译文第一段保留") }),
                )
            } else {
                // Slot 1 drops its placeholder token!
                (200, json!({ "code": 200, "data": "损坏译文丢失占位符" }))
            }
        },
        Some(Arc::clone(&free_llm)),
    );

    // Even if caller passes an LlmClient WITH free_llm attached, ContentTranslator must strip it!
    let primary_with_free = LlmClient::new(format!("http://{addr}/v1"), "sk-test", "gpt-test")
        .expect("llm")
        .with_free_llm(Arc::clone(&free_llm));
    let translator = ContentTranslator::with_free_translator(ft, primary_with_free);

    let md = "Alpha paragraph keeps `alpha`.\n\nBeta paragraph keeps `beta`.";
    let res = translator
        .translate_item(TranslatableKind::General, "中文标题", md)
        .await
        .expect("partial fallback translate");

    server.abort();

    assert!(res.translated_text.contains("免费译文第一段保留 `alpha`"));
    assert!(res.translated_text.contains("主模型补译的第二段，保留 `beta`"));

    let prompts = seen_primary_prompts.lock().unwrap();
    assert_eq!(prompts.len(), 1, "only the single failed slot may hit primary LLM");
    assert!(prompts[0].contains("Beta paragraph"));
    assert!(!prompts[0].contains("Alpha paragraph"));
}

#[tokio::test]
async fn unconfigured_or_failing_primary_never_loops_back_into_free_llm() {
    // Case 1: Primary LLM is usable but returns 500 — FreeLlmClient calls MUST NOT grow!
    let primary_hit_free_calls = Arc::new(AtomicUsize::new(usize::MAX));
    let primary_hit_clone = Arc::clone(&primary_hit_free_calls);
    let free_llm_calls = Arc::new(AtomicUsize::new(0));
    let free_llm_calls_for_axum = Arc::clone(&free_llm_calls);

    let app = Router::new().route(
        "/v1/chat/completions",
        post(move || {
            let calls_now = free_llm_calls_for_axum.load(Ordering::SeqCst);
            let _ = primary_hit_clone.compare_exchange(
                usize::MAX,
                calls_now,
                Ordering::SeqCst,
                Ordering::SeqCst,
            );
            async move {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({ "error": { "message": "primary down" } })),
                )
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let free_llm = Arc::new(
        FreeLlmClient::builder()
            .config(FreeLlmConfig::default())
            .transport(Arc::new(CountingFreeLlmTransport {
                calls: Arc::clone(&free_llm_calls),
                reply_fn: Arc::new(|_| (503, json!({ "error": { "message": "down" } }))),
            }))
            .build()
            .expect("free llm"),
    );

    let (ft, _) = build_mock_free_translator(
        |_| (503, json!({ "error": { "message": "deeplx down" } })),
        Some(Arc::clone(&free_llm)),
    );
    let failing_primary = LlmClient::new(format!("http://{addr}/v1"), "sk-test", "gpt-test")
        .expect("llm")
        .with_free_llm(Arc::clone(&free_llm));
    let translator = ContentTranslator::with_free_translator(ft, failing_primary);

    let err = translator
        .translate_item(
            TranslatableKind::General,
            "中文标题",
            "This paragraph cannot be translated when every tier fails.",
        )
        .await
        .expect_err("must fail when both free and primary fail");
    assert!(!err.to_string().is_empty());

    let at_primary_hit = primary_hit_free_calls.load(Ordering::SeqCst);
    assert_ne!(at_primary_hit, usize::MAX, "failing primary must have been attempted");
    assert_eq!(
        free_llm_calls.load(Ordering::SeqCst),
        at_primary_hit,
        "failing primary (even with free_llm attached) must never loop back into FreeLlmClient"
    );
    assert!(at_primary_hit >= 1);

    // Case 2: Unconfigured primary (with free_llm attached!) must make 0 FreeLlmClient calls on fallback.
    let free_llm_calls_2 = Arc::new(AtomicUsize::new(0));
    let free_llm_2 = Arc::new(
        FreeLlmClient::builder()
            .config(FreeLlmConfig::default())
            .transport(Arc::new(CountingFreeLlmTransport {
                calls: Arc::clone(&free_llm_calls_2),
                reply_fn: Arc::new(|_| (503, json!({ "error": { "message": "down" } }))),
            }))
            .build()
            .expect("free llm 2"),
    );
    let (ft2, _) = build_mock_free_translator(
        |_| (200, json!({ "code": 200, "data": "损坏丢占位符" })),
        None,
    );
    let unconfigured = LlmClient::new("https://openrouter.ai/api/v1", "", "unused-model")
        .expect("llm")
        .with_free_llm(Arc::clone(&free_llm_2));
    let translator2 = ContentTranslator::with_free_translator(ft2, unconfigured);
    let err2 = translator2
        .translate_item(
            TranslatableKind::General,
            "中文标题",
            "Broken slot with `code` token.",
        )
        .await
        .expect_err("must fail without usable primary");
    assert!(!err2.to_string().is_empty());
    assert_eq!(
        free_llm_calls_2.load(Ordering::SeqCst),
        0,
        "unconfigured primary (even with free_llm attached) must never enter FreeLlmClient"
    );
    server.abort();
}

#[tokio::test]
async fn batch_titles_via_free_translator_dedupes_by_url_or_uid_not_title() {
    let counter = Arc::new(AtomicUsize::new(0));
    let counter_clone = Arc::clone(&counter);
    let (ft, sent) = build_mock_free_translator(
        move |text| {
            let n = counter_clone.fetch_add(1, Ordering::SeqCst) + 1;
            let zh = if text.contains("Nvidia") {
                "英伟达软件生态护城河".to_string()
            } else {
                format!("AI 框架标题 #{n}")
            };
            (200, json!({ "code": 200, "data": zh }))
        },
        None,
    );

    let db = Database::open_in_memory().expect("db");
    let r1 = db
        .upsert_feed_item(&NewFeedItem {
            external_id: "uid-1".to_owned(),
            canonical_url: "https://www.reddit.com/r/LocalLLaMA/comments/uid1/ai_harness"
                .to_owned(),
            title: "AI harness".to_owned(),
            platform: "reddit".to_owned(),
            raw_text: "Body 1".to_owned(),
            is_bookmark: false,
            is_recommended: Some(false),
            ..Default::default()
        })
        .unwrap()
        .item_id()
        .to_owned();
    let r2 = db
        .upsert_feed_item(&NewFeedItem {
            external_id: "uid-2".to_owned(),
            canonical_url: "https://www.reddit.com/r/MachineLearning/comments/uid2/ai_harness"
                .to_owned(),
            title: "AI harness".to_owned(),
            platform: "reddit".to_owned(),
            raw_text: "Body 2".to_owned(),
            is_bookmark: false,
            is_recommended: Some(false),
            ..Default::default()
        })
        .unwrap()
        .item_id()
        .to_owned();
    let tw = db
        .upsert_feed_item(&NewFeedItem {
            external_id: "999888".to_owned(),
            canonical_url: "https://x.com/nvidia/status/999888".to_owned(),
            title: "Software has been Nvidia's moat".to_owned(),
            platform: "twitter".to_owned(),
            raw_text: "Tweet".to_owned(),
            is_bookmark: false,
            is_recommended: Some(false),
            ..Default::default()
        })
        .unwrap()
        .item_id()
        .to_owned();

    let mut candidates = db.list_untranslated_active_search_title_items().unwrap();
    candidates.push(ActiveSearchTitleCandidate {
        id: tw.clone(),
        platform: "twitter".to_owned(),
        external_id: "999888".to_owned(),
        canonical_url: "https://twitter.com/i/web/status/999888".to_owned(),
        title: "Software has been Nvidia's moat (alt)".to_owned(),
    });

    let unconfigured = LlmClient::new("https://openrouter.ai/api/v1", "", "unused").unwrap();
    let translator = ContentTranslator::with_free_translator(ft, unconfigured);
    let updated = translator
        .translate_active_search_titles_batch(&db, &candidates, |_, _| {})
        .await;

    assert_eq!(updated, 3);
    assert_eq!(sent.lock().unwrap().len(), 3, "dedupe only by URL/UID, never by title");
    assert!(db.get_feed_item(&r1).unwrap().unwrap().translated_title.is_some());
    assert!(db.get_feed_item(&r2).unwrap().unwrap().translated_title.is_some());
    assert_eq!(
        db.get_feed_item(&tw)
            .unwrap()
            .unwrap()
            .translated_title
            .as_deref(),
        Some("英伟达软件生态护城河")
    );
}

#[test]
fn cold_start_service_supports_free_translator() {
    let dir = TempDir::new().unwrap();
    let paths = AppPaths::new(dir.path());
    let db = Arc::new(Database::open_in_memory().unwrap());
    let llm = LlmClient::new("https://openrouter.ai/api/v1", "", "unused").unwrap();
    let (ft, _) = build_mock_free_translator(
        |_| (200, json!({ "code": 200, "data": "ok" })),
        None,
    );
    let _svc = ColdStartService::new(paths, db, llm, None, None).with_free_translator(ft);
}

#[tokio::test]
async fn rss_backfill_translates_general_rss_and_title_only_without_primary_llm() {
    use std::collections::HashSet;
    use ideadig_core::probe_free_translator;

    let db = Database::open_in_memory().unwrap();

    // 1. Recommended English general RSS (body + title).
    let en_rec = db
        .upsert_feed_item(&NewFeedItem {
            external_id: "rss_rec_en".to_owned(),
            canonical_url: "https://simonwillison.net/2026/rust-rss".to_owned(),
            title: "Building reliable local-first RSS readers in Rust".to_owned(),
            platform: "rss".to_owned(),
            raw_text: "This engineering post explains how local-first RSS readers index articles quickly without cloud sync.".to_owned(),
            full_text_fetched: true,
            is_bookmark: false,
            is_recommended: Some(true),
            feed_date: Some("2026-12-25".to_owned()),
            ..Default::default()
        })
        .unwrap()
        .item_id()
        .to_owned();

    // 2. Non-recommended English RSS with empty body (title-only).
    let en_title_only = db
        .upsert_feed_item(&NewFeedItem {
            external_id: "rss_title_only".to_owned(),
            canonical_url: "https://news.ycombinator.com/item?id=424242".to_owned(),
            title: "Show HN: Zero-allocation SQLite query planner".to_owned(),
            platform: "rss".to_owned(),
            raw_text: String::new(),
            full_text_fetched: false,
            is_bookmark: false,
            is_recommended: Some(false),
            feed_date: Some("2026-12-24".to_owned()),
            ..Default::default()
        })
        .unwrap()
        .item_id()
        .to_owned();

    // 3. Already-Chinese RSS item (must be skipped by list_untranslated_rss_items).
    let zh_rss = db
        .upsert_feed_item(&NewFeedItem {
            external_id: "rss_zh_only".to_owned(),
            canonical_url: "https://example.cn/post/1".to_owned(),
            title: "深入解析本地向量索引与增量排序架构".to_owned(),
            platform: "rss".to_owned(),
            raw_text: "本文系统介绍本地嵌入式向量模型在桌面端内容推荐管线中的实践与性能调优经验。".to_owned(),
            full_text_fetched: true,
            is_bookmark: false,
            is_recommended: Some(true),
            feed_date: Some("2026-12-25".to_owned()),
            ..Default::default()
        })
        .unwrap()
        .item_id()
        .to_owned();

    // 4. English bookmark (is_bookmark = true; must NOT be included in RSS library backfill).
    let _en_bm = db
        .upsert_feed_item(&NewFeedItem {
            external_id: "bm_en_1".to_owned(),
            canonical_url: "https://blog.example.com/bm".to_owned(),
            title: "Bookmarked English article on distributed systems".to_owned(),
            platform: "rss".to_owned(),
            raw_text: "Distributed consensus protocols require careful failure detector design and timeout bounds.".to_owned(),
            full_text_fetched: true,
            is_bookmark: true,
            is_recommended: Some(false),
            feed_date: Some("2026-12-25".to_owned()),
            ..Default::default()
        })
        .unwrap();

    let empty = HashSet::new();
    let pending = db.list_untranslated_rss_items(20, &empty).unwrap();
    let pending_ids: Vec<&str> = pending.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(pending_ids, vec![en_rec.as_str(), en_title_only.as_str()]);

    let (ft, _) = build_mock_free_translator(
        |text| {
            let zh = if text == "Hello" {
                "你好"
            } else if text.contains("Building reliable") {
                "使用 Rust 构建可靠的本地优先 RSS 阅读器"
            } else if text.contains("Show HN") {
                "Show HN：零分配 SQLite 查询规划器"
            } else {
                "这篇工程文章介绍了本地优先 RSS 阅读器如何在无云同步情况下快速索引文章。"
            };
            (200, json!({ "code": 200, "data": zh }))
        },
        None,
    );

    probe_free_translator(&ft, None).await.expect("probe should succeed");

    let translator = ContentTranslator::free_only(ft);
    let res = translator
        .translate_rss_backfill_rows(&db, &pending, None, |_, _, _| {})
        .await;
    assert_eq!(res.translated, 2);
    assert_eq!(res.failed, 0);
    assert!(!res.cancelled);
    assert!(!res.stopped_on_unavailable);

    let rec_row = db.get_feed_item(&en_rec).unwrap().unwrap();
    assert_eq!(
        rec_row.translated_title.as_deref(),
        Some("使用 Rust 构建可靠的本地优先 RSS 阅读器")
    );
    assert!(
        rec_row
            .translated_text
            .as_deref()
            .is_some_and(|t| t.contains("本地优先 RSS 阅读器"))
    );

    let title_only_row = db.get_feed_item(&en_title_only).unwrap().unwrap();
    assert_eq!(
        title_only_row.translated_title.as_deref(),
        Some("Show HN：零分配 SQLite 查询规划器")
    );
    assert!(title_only_row.translated_text.is_none());

    let zh_row = db.get_feed_item(&zh_rss).unwrap().unwrap();
    assert!(zh_row.translated_title.is_none());
    assert!(zh_row.translated_text.is_none());

    // After backfill, querying again returns empty (zero infinite re-selection).
    let after = db.list_untranslated_rss_items(20, &empty).unwrap();
    assert!(after.is_empty());
}
