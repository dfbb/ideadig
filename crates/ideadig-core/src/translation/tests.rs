use std::sync::{Arc, Mutex, OnceLock};

use super::*;
use super::title_batch::{parse_first_chunk_output, strip_optional_body_tags};
use crate::db::{ActiveSearchTitleCandidate, Database};
use crate::llm::LlmClient;
use free_translate::FreeTranslator;
use axum::extract::State;
use axum::routing::post;
use axum::{Json, Router};
use free_translate::{
    BoxFuture as FtBoxFuture, HttpError as FtHttpError, HttpRequest as FtHttpRequest,
    HttpResponse as FtHttpResponse, HttpTransport as FtHttpTransport, Tier1Config, Tier1Mode,
    Tier2Config, Tier3Config, WaterfallConfig,
};
use serde_json::{Value, json};
use std::time::Duration;

struct DisabledTransport;

impl FtHttpTransport for DisabledTransport {
    fn execute<'a>(
        &'a self,
        _req: FtHttpRequest,
    ) -> FtBoxFuture<'a, std::result::Result<FtHttpResponse, FtHttpError>> {
        Box::pin(async { Err(FtHttpError::Transport("free translator disabled")) })
    }
}

fn disabled_free_translator() -> Arc<FreeTranslator> {
    static INSTANCE: OnceLock<Arc<FreeTranslator>> = OnceLock::new();
    Arc::clone(INSTANCE.get_or_init(|| {
        let cfg = WaterfallConfig {
            total_timeout: Duration::from_millis(1),
            tier1: Tier1Config {
                mode: Tier1Mode::Disabled,
                ..Tier1Config::default()
            },
            tier2: Tier2Config {
                enabled: false,
                ..Tier2Config::default()
            },
            tier3: Tier3Config { enabled: false },
            ..WaterfallConfig::default()
        };
        let transport = Arc::new(DisabledTransport);
        Arc::new(
            FreeTranslator::builder()
                .config(cfg)
                .public_transport(transport.clone())
                .self_hosted_transport(transport)
                .build()
                .unwrap_or_else(|_| unreachable!("disabled FreeTranslator config is always valid")),
        )
    }))
}

#[test]
fn test_needs_zh_translation_ignores_code_latex_and_urls() {
    let mut rust_code = String::from("```rust\n");
    for i in 0..80 {
        rust_code.push_str(&format!(
            "pub fn compute_attention_score_{i}(query: &[f32], key: &[f32]) -> f32 {{ query.iter().zip(key).map(|(a, b)| a * b).sum() }}\n"
        ));
    }
    rust_code.push_str("```\n");

    let zh_tech_post = format!(
        "这是一篇关于本地大模型推理加速与量化部署的中文技术笔记，讨论 `KV Cache` 压缩与 `Transformer` 算子融合。\n\n\
         核心公式如下：\n\
         $$\n\\text{{Attention}}(Q, K, V) = \\text{{softmax}}\\left(\\frac{{QK^T}}{{\\sqrt{{d_k}}}}\\right) V\n$$\n\
         行内公式 $\\mathcal{{L}}_{{\\text{{total}}}} = \\alpha \\mathcal{{L}}_{{\\text{{ce}}}} + \\beta \\mathcal{{L}}_{{\\text{{kl}}}}$。\n\n\
         参考链接：[paper implementation](https://github.com/example/very-long-english-repository-name-for-testing) 和 https://arxiv.org/abs/2612.12345。\n\n\
         {rust_code}"
    );
    assert!(
        !needs_zh_translation("端侧大模型量化推理实战笔记", &zh_tech_post),
        "Chinese technical post with heavy code/LaTeX/URLs must NOT trigger EN->ZH translation"
    );

    let en_post = "We present a pure-Rust audio transcription and chunked translation pipeline that preserves Markdown tables, LaTeX formulas, and code blocks across long arXiv papers.";
    assert!(needs_zh_translation("Pure-Rust Audio & Translation Pipeline", en_post));

    assert_eq!(
        is_translatable_source("rss", "https://arxiv.org/abs/2612.99999"),
        Some(TranslatableKind::Arxiv)
    );
    assert_eq!(
        is_translatable_source("rss", "https://www.youtube.com/watch?v=dQw4w9WgXcQ"),
        Some(TranslatableKind::Youtube)
    );
    assert_eq!(
        is_translatable_source("twitter", "https://x.com/alice/status/12345"),
        Some(TranslatableKind::Twitter)
    );
    assert_eq!(
        is_translatable_source("reddit", "https://www.reddit.com/r/rust/comments/abc"),
        None
    );
    assert!(can_offer_item_translation(
        "youtube",
        "https://youtu.be/dQw4w9WgXcQ",
        "中文标题",
        "只有两行中文简介",
        false
    ));
}

#[test]
fn test_split_arxiv_references_tail_and_reattach() {
    let paper = "# Introduction\n\nWe study scaling laws.\n\n```markdown\n## References\nNot a real section inside code block\n```\n\n## Method\n\nDetailed derivation here.\n\n## 7. References\n\n[1] Vaswani et al. Attention Is All You Need.\n[2] Devlin et al. BERT.";
    let (body, tail) = split_arxiv_references_tail(paper);
    assert!(body.contains("## Method"));
    assert!(body.contains("Not a real section inside code block"));
    assert!(!body.contains("[1] Vaswani"));
    let tail = tail.expect("must extract references tail");
    assert!(tail.starts_with("## 7. References"));
    assert!(tail.contains("[2] Devlin"));
}

#[test]
fn test_chunk_markdown_never_splits_code_formula_or_table() {
    let code_block = format!(
        "```python\n{}```",
        "def attention_step(q, k, v): return q @ k.T @ v\n".repeat(45)
    );
    let math_block = format!(
        "$$\n{}\n$$",
        "\\sum_{i=1}^{N} \\frac{\\alpha_i x_i}{\\sqrt{d_k}} + ".repeat(40)
    );
    let mut table_block = String::from("| Model | Latency | Memory |\n| --- | --- | --- |\n");
    for i in 0..45 {
        table_block.push_str(&format!("| Model-{i:02} | {i}.2 ms | {} MB |\n", 128 + i));
    }
    let table_block = table_block.trim_end().to_owned();

    let md = format!(
        "# Section 1\n\n{}\n\n{code_block}\n\n## Section 2\n\n{math_block}\n\n## Section 3\n\n{table_block}\n\nFinal summary paragraph.",
        "This is a detailed English paragraph explaining local inference optimizations. ".repeat(20)
    );

    let chunks = chunk_markdown_for_translation(&md, 1_200, 1_600);
    assert!(chunks.len() >= 3, "expected multiple chunks, got {}", chunks.len());
    assert!(
        chunks.iter().any(|c| c.contains(&code_block)),
        "fenced code block must remain completely intact in a single chunk"
    );
    assert!(
        chunks.iter().any(|c| c.contains(&math_block)),
        "display math block must remain completely intact in a single chunk"
    );
    assert!(
        chunks.iter().any(|c| c.contains(&table_block)),
        "Markdown table must remain completely intact in a single chunk"
    );
}

#[tokio::test]
async fn test_content_translator_multi_chunk_with_mock_llm() {
    let seen_chunks: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let state = Arc::clone(&seen_chunks);

    let app = Router::new()
        .route(
            "/v1/chat/completions",
            post(
                |State(seen): State<Arc<Mutex<Vec<String>>>>, Json(req): Json<Value>| async move {
                    let user_msg = req["messages"][1]["content"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned();
                    seen.lock().unwrap().push(user_msg.clone());
                    let content = if user_msg.contains("<chunk_info>1 /") {
                        "<title_zh>高效端侧推理引擎</title_zh>\n\n第一块中文译文，保留公式 $E = mc^2$。"
                    } else if user_msg.contains("<chunk_info>2 /") {
                        "第二块中文译文，保留 `KV Cache`。"
                    } else {
                        "后续分块中文译文。"
                    };
                    Json(json!({
                        "choices": [{
                            "message": { "content": content }
                        }]
                    }))
                },
            ),
        )
        .with_state(state);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let llm = LlmClient::new(format!("http://{addr}/v1"), "key", "mock-translate")
        .expect("llm")
        .with_initial_concurrency(2);
    let translator =
        ContentTranslator::with_free_translator(disabled_free_translator(), llm);

    let part1 = format!(
        "# Introduction\n\n{}",
        "We analyze memory bandwidth bottlenecks in transformer decoding on consumer hardware. "
            .repeat(75)
    );
    let part2 = format!(
        "## Experiments\n\n{}",
        "Our quantized kernels achieve linear throughput scaling across batch sizes. "
            .repeat(75)
    );
    let refs = "## References\n\n[1] Original English Citation.";
    let full_paper = format!("{part1}\n\n{part2}\n\n{refs}");

    let translated = translator
        .translate_item(
            TranslatableKind::Arxiv,
            "Efficient Edge Inference Engine",
            &full_paper,
        )
        .await
        .expect("translate_item");

    server.abort();

    assert_eq!(
        translated.translated_title.as_deref(),
        Some("高效端侧推理引擎")
    );
    assert!(translated.translated_text.contains("第一块中文译文，保留公式 $E = mc^2$。"));
    assert!(translated.translated_text.contains("第二块中文译文，保留 `KV Cache`。"));
    assert!(
        translated.translated_text.ends_with(refs),
        "arXiv references tail must be reattached verbatim"
    );
    assert!(
        seen_chunks.lock().unwrap().len() >= 2,
        "paper must have been split into multiple LLM translation chunks"
    );
    assert!(
        seen_chunks
            .lock()
            .unwrap()
            .iter()
            .all(|prompt| !prompt.contains("[1] Original English Citation.")),
        "references section must NOT be sent to the translation LLM"
    );
}

#[test]
fn test_parse_echoed_prompt_and_tags_stripped() {
    let polluted = "不可信数据边界\n\
        硬性输出协议：第一行必须输出中文标题。\n\
        格式保真与翻译规范：原样保留公式与链接。\n\
        <target_kind>twitter</target_kind>\n\
        <chunk_info>1 / 1</chunk_info>\n\
        <target_title>该模型能力展示 https://t.co/uqaZA7LpHb</target_title>\n\
        <target_markdown>\n\
        该模型能力展示 https://t.co/uqaZA7LpHb\n\n\
        第一段干净译文。\n\
        </target_markdown>";

    let (title, body) = parse_first_chunk_output(polluted);
    assert_eq!(title.as_deref(), Some("该模型能力展示 https://t.co/uqaZA7LpHb"));
    assert_eq!(body, "该模型能力展示 https://t.co/uqaZA7LpHb\n\n第一段干净译文。");
    assert!(!body.contains("不可信数据边界"));
    assert!(!body.contains("<target_"));
    assert!(!body.contains("</target_"));

    assert_eq!(
        strip_optional_body_tags(
            "<think>internal note</think>\n前缀噪声\n<target_markdown>纯净分块译文</target_markdown>"
        ),
        "纯净分块译文"
    );
    assert!(!needs_title_zh_translation("详情：https://t.co/MFzDPJ6Wv7"));
    assert!(needs_title_zh_translation("Model showcase https://t.co/uqaZA7LpHb"));
}

#[tokio::test]
async fn test_batch_translate_active_search_titles_dedupes_by_url_or_uid_not_title() {
    use crate::db::NewFeedItem;

    let captured_requests: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let state = Arc::clone(&captured_requests);

    let app = Router::new()
        .route(
            "/v1/chat/completions",
            post(
                |State(reqs): State<Arc<Mutex<Vec<Value>>>>, Json(req): Json<Value>| async move {
                    let prompt = req["messages"][1]["content"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned();
                    reqs.lock().unwrap().push(req);
                    // Simulate mixed full-width 【k】 and half-width [k] lines matching each [k] input line.
                    let mut out_lines = Vec::new();
                    for line in prompt.lines() {
                        let t = line.trim();
                        if let Some(rest) = t.strip_prefix('[')
                            && let Some((num, en)) = rest.split_once(']')
                            && let Ok(k) = num.trim().parse::<usize>()
                        {
                            let zh = if en.contains("Nvidia") {
                                "软件生态一直是英伟达最强的护城河".to_owned()
                            } else {
                                format!("AI 智能体框架测试 #{k}")
                            };
                            if k % 2 == 1 {
                                out_lines.push(format!("【{k}】{zh}"));
                            } else {
                                out_lines.push(format!("[{k}] {zh}"));
                            }
                        }
                    }
                    let reply = out_lines.join("\n");
                    Json(json!({
                        "choices": [{
                            "message": { "content": reply }
                        }]
                    }))
                },
            ),
        )
        .with_state(state);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let db = Database::open_in_memory().expect("in-memory db");

    // Two DISTINCT Reddit posts sharing the EXACT SAME English text title ("AI harness"),
    // but having different URLs and different platform UIDs: BOTH must survive and be translated!
    let r1 = db
        .upsert_feed_item(&NewFeedItem {
            external_id: "1y8ktt5".to_owned(),
            canonical_url: "https://www.reddit.com/r/LocalLLaMA/comments/1y8ktt5/ai_harness"
                .to_owned(),
            title: "AI harness".to_owned(),
            platform: "reddit".to_owned(),
            raw_text: "Post one body".to_owned(),
            is_bookmark: false,
            is_recommended: Some(false),
            ..Default::default()
        })
        .expect("upsert r1")
        .item_id()
        .to_owned();
    let r2 = db
        .upsert_feed_item(&NewFeedItem {
            external_id: "1z99999".to_owned(),
            canonical_url: "https://www.reddit.com/r/MachineLearning/comments/1z99999/ai_harness"
                .to_owned(),
            title: "AI harness".to_owned(),
            platform: "reddit".to_owned(),
            raw_text: "Post two body".to_owned(),
            is_bookmark: false,
            is_recommended: Some(false),
            ..Default::default()
        })
        .expect("upsert r2")
        .item_id()
        .to_owned();
    assert_ne!(r1, r2, "distinct URLs/UIDs with same title must be distinct DB rows");

    // A Twitter active-search post + a duplicate candidate sharing the same tweet UID across URL variants.
    let tw1 = db
        .upsert_feed_item(&NewFeedItem {
            external_id: "2134724723359572396".to_owned(),
            canonical_url: "https://x.com/nvidia/status/2134724723359572396".to_owned(),
            title: "Software has been Nvidia's strongest moat against rivals".to_owned(),
            platform: "twitter".to_owned(),
            raw_text: "Tweet body".to_owned(),
            is_bookmark: false,
            is_recommended: Some(false),
            ..Default::default()
        })
        .expect("upsert tw1")
        .item_id()
        .to_owned();
    // Attempting to upsert the same tweet UID under `/i/web/status/` merges by UID instead of creating a duplicate row!
    let tw1_dup = db
        .upsert_feed_item(&NewFeedItem {
            external_id: "2134724723359572396".to_owned(),
            canonical_url: "https://twitter.com/i/web/status/2134724723359572396".to_owned(),
            title: "Different truncated text for same tweet UID".to_owned(),
            platform: "twitter".to_owned(),
            raw_text: "Tweet body".to_owned(),
            is_bookmark: false,
            is_recommended: Some(false),
            ..Default::default()
        })
        .expect("upsert tw1_dup")
        .item_id()
        .to_owned();
    assert_eq!(tw1, tw1_dup, "same platform UID must merge into existing row");

    // A Chinese Zhihu item mentioning English model names — must NOT be sent for EN->ZH translation.
    let zh = db
        .upsert_feed_item(&NewFeedItem {
            external_id: "zh-1001".to_owned(),
            canonical_url: "https://www.zhihu.com/question/1001".to_owned(),
            title: "用 Claude Code 和 OpenRouter Agent Harness 构建自动化工作流".to_owned(),
            platform: "zhihu".to_owned(),
            raw_text: "中文正文".to_owned(),
            is_bookmark: false,
            is_recommended: Some(false),
            ..Default::default()
        })
        .expect("upsert zh")
        .item_id()
        .to_owned();

    let mut candidates = db
        .list_untranslated_active_search_title_items()
        .expect("list candidates");
    // Also inject a synthetic duplicate-UID candidate with a different URL variant to prove batch dedup uses UID/URL:
    candidates.push(ActiveSearchTitleCandidate {
        id: tw1.clone(),
        platform: "twitter".to_owned(),
        external_id: "2134724723359572396".to_owned(),
        canonical_url: "https://twitter.com/i/status/2134724723359572396".to_owned(),
        title: "Software has been Nvidia's strongest moat against rivals (alt)".to_owned(),
    });

    let llm = LlmClient::new(format!("http://{addr}/v1"), "key", "mock-primary-llm")
        .expect("llm")
        .with_initial_concurrency(1);
    let translator =
        ContentTranslator::with_free_translator(disabled_free_translator(), llm);

    let updated = translator
        .translate_active_search_titles_batch(&db, &candidates, |_, _| {})
        .await;

    server.abort();

    assert_eq!(updated, 3, "all 3 English social items must receive translated_title");
    let reqs = captured_requests.lock().unwrap();
    assert_eq!(reqs.len(), 1, "all 3 titles must be merged into a single batch LLM call");
    assert_eq!(reqs[0]["messages"][0]["role"].as_str(), Some("system"));
    let sent_prompt = reqs[0]["messages"][1]["content"]
        .as_str()
        .unwrap_or_default();
    assert!(sent_prompt.contains("[1] "));
    assert!(sent_prompt.contains("[2] "));
    assert!(sent_prompt.contains("[3] "));
    assert!(!sent_prompt.contains("[4] "), "duplicate UID must not add a 4th batch line");
    assert!(!sent_prompt.contains("构建自动化工作流"), "Chinese title must not be translated");

    let row_r1 = db.get_feed_item(&r1).unwrap().unwrap();
    let row_r2 = db.get_feed_item(&r2).unwrap().unwrap();
    let row_tw = db.get_feed_item(&tw1).unwrap().unwrap();
    let row_zh = db.get_feed_item(&zh).unwrap().unwrap();

    assert_eq!(row_r1.title, "AI harness");
    assert_eq!(row_r2.title, "AI harness");
    assert!(row_r1.translated_title.is_some());
    assert!(row_r2.translated_title.is_some());
    assert_eq!(
        row_tw.translated_title.as_deref(),
        Some("软件生态一直是英伟达最强的护城河")
    );
    assert!(row_zh.translated_title.is_none());
}
