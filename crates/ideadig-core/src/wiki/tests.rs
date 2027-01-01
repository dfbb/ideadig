use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use llm_wiki_engine::frontmatter;
use serde_json::json;

use super::patch::materialize_append_operations;
use super::store::WikiStore;
use super::updater::{WikiEvolveJob, WikiPatchPlan, WikiSourcePayload, WikiTriggerKind, WikiUpdater};
use crate::db::Database;
use crate::llm::LlmClient;
use crate::paths::AppPaths;

use super::*;

#[tokio::test]
async fn test_wiki_updater_shutdown_drains_and_exits() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::new(tmp.path().to_path_buf());
    paths.ensure_dirs().expect("dirs");
    let store = Arc::new(WikiStore::open(&paths).expect("open wiki"));
    let db = Arc::new(Database::open_in_memory().expect("db"));
    let llm = LlmClient::new("http://127.0.0.1:9", "", "test-model").expect("llm");

    let updater = WikiUpdater::spawn(Arc::clone(&store), db, paths, llm);
    assert_eq!(Arc::strong_count(&store), 2);

    updater.shutdown().await;
    for _ in 0..20 {
        if Arc::strong_count(&store) == 1 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(
        Arc::strong_count(&store),
        1,
        "worker task must exit and drop Arc<WikiStore> after shutdown"
    );
}

#[tokio::test]
async fn test_wiki_updater_abort_and_shutdown_cancels_inflight_and_queued_immediately() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    // Accept connections and hold them open for 30s without responding to simulate
    // slow/backlogged P07 LLM calls from `daily_high_gain_read`.
    let _stalled_server = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((socket, _)) = listener.accept().await {
            held.push(socket);
        }
        tokio::time::sleep(std::time::Duration::from_secs(30)).await;
        drop(held);
    });

    let tmp = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::new(tmp.path().to_path_buf());
    paths.ensure_dirs().expect("dirs");
    let store = Arc::new(WikiStore::open(&paths).expect("open wiki"));
    let db = Arc::new(Database::open_in_memory().expect("db"));
    let llm = LlmClient::new(format!("http://{addr}/v1"), "sk-test", "test-model")
        .expect("llm");

    let updater = WikiUpdater::spawn(Arc::clone(&store), db, paths, llm);
    assert_eq!(Arc::strong_count(&store), 2);

    let mut waiters = Vec::new();
    for idx in 0..5 {
        let u = updater.clone();
        waiters.push(tokio::spawn(async move {
            u.enqueue(WikiEvolveJob {
                trigger_kind: WikiTriggerKind::DailyHighGainRead,
                source: WikiSourcePayload {
                    source_id: format!("item_{idx}"),
                    kind: "feed_item".to_owned(),
                    title: format!("Stalled Article {idx}"),
                    locator: format!("https://example.com/{idx}"),
                    author: None,
                    content: "Long article body".to_owned(),
                    user_note: None,
                },
                hint_query: None,
                doc_sha256: None,
            })
            .await
        }));
    }

    // Let the first request enter `process_evolve` -> `llm.chat_json`.
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    let started = std::time::Instant::now();
    updater.abort_and_shutdown().await;
    let elapsed = started.elapsed();

    assert!(
        elapsed < std::time::Duration::from_millis(500),
        "abort_and_shutdown must cancel in-flight + queued LLM calls immediately, took {elapsed:?}"
    );
    assert_eq!(
        Arc::strong_count(&store),
        1,
        "worker task must immediately release Arc<WikiStore> on abort_and_shutdown"
    );
    for h in waiters {
        assert!(h.await.expect("join").is_err());
    }
}

#[tokio::test]
async fn test_wiki_updater_enqueue_with_timeout_cancels_stalled_job() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let _stalled = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((socket, _)) = listener.accept().await {
            held.push(socket);
        }
        tokio::time::sleep(Duration::from_secs(30)).await;
        drop(held);
    });

    let tmp = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::new(tmp.path().to_path_buf());
    paths.ensure_dirs().expect("dirs");
    let store = Arc::new(WikiStore::open(&paths).expect("open wiki"));
    let db = Arc::new(Database::open_in_memory().expect("db"));
    let llm = LlmClient::new(format!("http://{addr}/v1"), "sk-test", "test-model")
        .expect("llm");

    let updater = WikiUpdater::spawn(Arc::clone(&store), db, paths, llm);
    let started = std::time::Instant::now();
    let err = updater
        .enqueue_with_timeout(
            WikiEvolveJob {
                trigger_kind: WikiTriggerKind::PiChatConfirmed,
                source: WikiSourcePayload {
                    source_id: "pi_session_timeout".to_owned(),
                    kind: "pi_chat".to_owned(),
                    title: "超时测试".to_owned(),
                    locator: "session://timeout".to_owned(),
                    author: Some("user".to_owned()),
                    content: "测试超时取消".to_owned(),
                    user_note: None,
                },
                hint_query: Some("超时测试".to_owned()),
                doc_sha256: None,
            },
            Duration::from_millis(250),
        )
        .await
        .expect_err("stalled request must time out");

    assert!(
        started.elapsed() < Duration::from_secs(2),
        "timeout must fire promptly, took {:?}",
        started.elapsed()
    );
    assert!(
        err.to_string().contains("超时"),
        "error must clearly explain timeout, got: {err}"
    );
    updater.abort_and_shutdown().await;
}

#[tokio::test]
async fn test_wiki_updater_interactive_preempts_in_flight_background_job() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let bg_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let bg_hits_srv = Arc::clone(&bg_hits);
    let bg_entered = Arc::new(tokio::sync::Notify::new());
    let bg_entered_srv = Arc::clone(&bg_entered);

    let _server = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let bg_hits_srv = Arc::clone(&bg_hits_srv);
            let bg_entered_srv = Arc::clone(&bg_entered_srv);
            tokio::spawn(async move {
                let mut raw = Vec::new();
                let mut buf = [0u8; 4096];
                let mut header_end = None;
                let mut content_len = 0usize;
                loop {
                    let Ok(n) = stream.read(&mut buf).await else {
                        return;
                    };
                    if n == 0 {
                        break;
                    }
                    raw.extend_from_slice(&buf[..n]);
                    if header_end.is_none()
                        && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        header_end = Some(pos + 4);
                        let head = String::from_utf8_lossy(&raw[..pos]);
                        for line in head.lines() {
                            if let Some((k, v)) = line.split_once(':')
                                && k.eq_ignore_ascii_case("content-length")
                            {
                                content_len = v.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                    if let Some(hend) = header_end
                        && raw.len() >= hend + content_len
                    {
                        break;
                    }
                }
                let body = String::from_utf8_lossy(&raw[header_end.unwrap_or(raw.len())..]);
                let is_interactive = body.contains("Interactive Followup");
                if !is_interactive {
                    let attempt = bg_hits_srv.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    if attempt == 0 {
                        bg_entered_srv.notify_one();
                        // First background attempt stalls long enough to be preempted.
                        tokio::time::sleep(Duration::from_secs(15)).await;
                    }
                }

                let slug = if is_interactive {
                    "claims/interactive-urgent"
                } else {
                    "claims/bg-resumed"
                };
                let stance = if is_interactive {
                    "- 已确认交互立场 [S1]"
                } else {
                    EMPTY_STANCE_PLACEHOLDER
                };
                let plan_json = json!({
                    "commit_summary": format!("wiki({}): test", if is_interactive { "pi_chat_confirmed" } else { "daily_high_gain_read" }),
                    "methodologies_used": ["第一性原理 First Principles"],
                    "operations": [{
                        "action": "upsert",
                        "slug": slug,
                        "frontmatter": {
                            "id": slug,
                            "type": "claim",
                            "title": slug,
                            "directions": ["dir_test"],
                            "confidence": 0.8,
                            "updated_at": "2026-12-28T13:00:00Z",
                            "methodologies_applied": ["第一性原理 First Principles"],
                            "sources": [{
                                "ref_id": "S1",
                                "kind": "pi_chat",
                                "title": "Test",
                                "locator": "session://test",
                                "captured_at": "2026-12-28T13:00:00Z"
                            }],
                            "links": []
                        },
                        "body_md": format!(
                            "## 客观事实 [FACT]\n- Fact [S1]\n\n## 外部观点 [EXT_VIEW]\n- Ext [S1]\n\n## 个人立场 [MY_STANCE]\n{stance}\n\n## AI 方法论推论 [AI_INFERENCE]\n- Inf\n\n## 观点演化记录\n- 2026-12-28: created"
                        )
                    }],
                    "profile_suggestions": []
                });
                let resp_body = json!({
                    "choices": [{
                        "message": { "content": plan_json.to_string() },
                        "finish_reason": "stop"
                    }]
                })
                .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    resp_body.len(),
                    resp_body
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });

    let tmp = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::new(tmp.path().to_path_buf());
    paths.ensure_dirs().expect("dirs");
    let store = Arc::new(WikiStore::open(&paths).expect("open wiki"));
    let db = Arc::new(Database::open_in_memory().expect("db"));
    let llm = LlmClient::new(format!("http://{addr}/v1"), "sk-test", "test-model")
        .expect("llm");

    let updater = WikiUpdater::spawn(Arc::clone(&store), db, paths, llm);

    let u_bg = updater.clone();
    let bg_handle = tokio::spawn(async move {
        u_bg.enqueue(WikiEvolveJob {
            trigger_kind: WikiTriggerKind::DailyHighGainRead,
            source: WikiSourcePayload {
                source_id: "bg_1".to_owned(),
                kind: "rss".to_owned(),
                title: "Slow Background".to_owned(),
                locator: "https://example.com/bg".to_owned(),
                author: None,
                content: "bg content".to_owned(),
                user_note: None,
            },
            hint_query: None,
            doc_sha256: None,
        })
        .await
    });

    // Deterministically wait until the background job is in-flight inside the stalled LLM call.
    tokio::time::timeout(Duration::from_secs(3), bg_entered.notified())
        .await
        .expect("background job must enter mock LLM server");

    let started = std::time::Instant::now();
    let interactive_res = updater
        .enqueue_with_timeout(
            WikiEvolveJob {
                trigger_kind: WikiTriggerKind::PiChatConfirmed,
                source: WikiSourcePayload {
                    source_id: "pi_1".to_owned(),
                    kind: "pi_chat".to_owned(),
                    title: "Interactive Followup".to_owned(),
                    locator: "session://pi_1".to_owned(),
                    author: Some("user".to_owned()),
                    content: "urgent user insight".to_owned(),
                    user_note: None,
                },
                hint_query: Some("Interactive Followup".to_owned()),
                doc_sha256: None,
            },
            Duration::from_secs(5),
        )
        .await
        .expect("interactive job must preempt stalled background job and succeed");

    assert!(
        started.elapsed() < Duration::from_secs(3),
        "interactive job must not wait 15s for background job, took {:?}",
        started.elapsed()
    );
    assert_eq!(interactive_res.touched_slugs, vec!["claims/interactive-urgent"]);

    // Re-queued background job should also complete on its retry after interactive finishes.
    let bg_res = tokio::time::timeout(Duration::from_secs(5), bg_handle)
        .await
        .expect("requeued bg completes promptly")
        .expect("bg join")
        .expect("bg ok");
    assert_eq!(bg_res.touched_slugs, vec!["claims/bg-resumed"]);

    updater.abort_and_shutdown().await;
}

#[test]
fn test_wiki_updater_append_mode_merges_existing_page_without_corruption() {
    let existing_raw = r#"---
id: claims/verification-engineering
type: claim
title: 验证工程决定 Agent 上限
directions:
- dir_ai_infra
confidence: 0.78
updated_at: 2026-12-25T10:00:00Z
methodologies_applied:
- 第一性原理 First Principles
sources:
- ref_id: S1
  kind: rss
  title: Original Source
  locator: https://example.com/s1
  captured_at: 2026-12-25T10:00:00Z
links:
- target: concepts/eval-loop
  relation: supports
---

## 客观事实 [FACT]
- 原有事实保持一字不差：Gartner 预测 2027 年 40% 企业将降级或关停自主代理 [S1]

## 外部观点 [EXT_VIEW]
- 原有外部观点 [S1]

## 个人立场 [MY_STANCE]
（尚无已确认个人立场）

## AI 方法论推论 [AI_INFERENCE]
- [第一性原理] 原有推论

## 观点演化记录
- 2026-12-25: 初始建立
"#;
    let parsed = frontmatter::parse(existing_raw, None);
    let mut existing = HashMap::new();
    existing.insert("claims/verification-engineering".to_owned(), parsed);

    let mut plan: WikiPatchPlan = serde_json::from_value(json!({
        "commit_summary": "wiki(pi_chat_confirmed): 追加追问沉淀",
        "methodologies_used": ["贝叶斯更新 Bayesian Updating"],
        "operations": [{
            "action": "append",
            "slug": "claims/verification-engineering",
            "confidence": 0.85,
            "add_methodologies": ["贝叶斯更新 Bayesian Updating"],
            "add_sources": [{
                "ref_id": "S2",
                "kind": "pi_chat",
                "title": "追问沉淀：Addy Osmani",
                "locator": "session://sess_1",
                "captured_at": "2026-12-28T13:00:00Z"
            }],
            "add_links": [{
                "target": "concepts/harness-engineering",
                "relation": "supports"
            }],
            "append_sections": {
                "fact": ["- Addy Osmani 强调让 AI 具备自验能力 [S2]"],
                "ext_view": ["Addy Osmani 认为人类仍需握主导权 [S2]"],
                "my_stance": ["- 确认验证闭环与人类主导权是核心护城河 [S2]"],
                "ai_inference": ["- [贝叶斯更新] 实操经验强化先验（证伪条件：无验证闭环依然零缺陷）"],
                "evolution_log": ["- 2026-12-28: 追问沉淀，置信度 0.78 -> 0.85"]
            }
        }],
        "profile_suggestions": []
    }))
    .expect("parse append plan");

    materialize_append_operations(&mut plan, &existing, "2026-12-28T13:00:00Z");

    let op = &plan.operations[0];
    assert_eq!(op.action, "upsert");
    assert_eq!(op.frontmatter["confidence"].as_f64(), Some(0.85));
    assert_eq!(op.frontmatter["sources"].as_array().unwrap().len(), 2);
    assert_eq!(op.frontmatter["links"].as_array().unwrap().len(), 2);
    assert!(op.body_md.contains("Gartner 预测 2027 年 40% 企业将降级或关停自主代理 [S1]"));
    assert!(op.body_md.contains("- Addy Osmani 强调让 AI 具备自验能力 [S2]"));
    assert!(op.body_md.contains("- Addy Osmani 认为人类仍需握主导权 [S2]"));
    assert!(op.body_md.contains("- 确认验证闭环与人类主导权是核心护城河 [S2]"));
    assert!(!op.body_md.contains(EMPTY_STANCE_PLACEHOLDER));
    assert!(op.body_md.contains("- 2026-12-25: 初始建立"));
    assert!(op.body_md.contains("- 2026-12-28: 追问沉淀，置信度 0.78 -> 0.85"));
}

#[tokio::test]
async fn test_wiki_updater_set_llm_hot_swaps_without_aborting_inflight_job() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    async fn spawn_patch_server(
        slug: &'static str,
        gate: Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>,
    ) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("addr");
        let handle = tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let gate = gate.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 8192];
                    let _ = socket.read(&mut buf).await;
                    if let Some((entered, release)) = gate {
                        entered.notify_one();
                        release.notified().await;
                    }
                    let plan = json!({
                        "commit_summary": format!("wiki: {slug}"),
                        "methodologies_used": [],
                        "operations": [{
                            "action": "upsert",
                            "slug": slug,
                            "frontmatter": {
                                "id": slug,
                                "type": "claim",
                                "title": slug,
                                "directions": [],
                                "confidence": 0.7,
                                "updated_at": "2026-12-30T00:00:00Z",
                                "methodologies_applied": [],
                                "sources": [],
                                "links": []
                            },
                            "body_md": "## 客观事实 [FACT]\n- fact\n\n## 外部观点 [EXT_VIEW]\n- view\n\n## 个人立场 [MY_STANCE]\n- stance\n\n## AI 方法论推论 [AI_INFERENCE]\n- inf\n\n## 观点演化记录\n- 2026-12-30: init\n"
                        }],
                        "profile_suggestions": []
                    });
                    let body = json!({
                        "choices": [{
                            "message": { "role": "assistant", "content": plan.to_string() }
                        }]
                    })
                    .to_string();
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = socket.write_all(resp.as_bytes()).await;
                });
            }
        });
        (addr, handle)
    }

    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let (addr1, srv1) = spawn_patch_server(
        "claims/old-server",
        Some((Arc::clone(&entered), Arc::clone(&release))),
    )
    .await;
    let (addr2, srv2) = spawn_patch_server("claims/new-server", None).await;

    let tmp = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::new(tmp.path().to_path_buf());
    paths.ensure_dirs().expect("dirs");
    let store = Arc::new(WikiStore::open(&paths).expect("open wiki"));
    let db = Arc::new(Database::open_in_memory().expect("db"));
    let llm1 = LlmClient::new(format!("http://{addr1}/v1"), "", "m1").expect("llm1");
    let llm2 = LlmClient::new(format!("http://{addr2}/v1"), "", "m2").expect("llm2");

    let updater = WikiUpdater::spawn(Arc::clone(&store), db, paths, llm1);
    let make_job = |id: &str| WikiEvolveJob {
        trigger_kind: WikiTriggerKind::PiChatConfirmed,
        source: WikiSourcePayload {
            source_id: id.to_owned(),
            kind: "pi_chat".to_owned(),
            title: id.to_owned(),
            locator: format!("session://{id}"),
            author: None,
            content: "content".to_owned(),
            user_note: None,
        },
        hint_query: None,
        doc_sha256: None,
    };

    let u1 = updater.clone();
    let inflight = tokio::spawn(async move { u1.enqueue(make_job("j1")).await });
    entered.notified().await;

    // Hot-swap LLM while j1 is in flight on server 1.
    updater.set_llm(llm2);
    release.notify_one();

    let r1 = tokio::time::timeout(Duration::from_secs(5), inflight)
        .await
        .expect("inflight timeout")
        .expect("join")
        .expect("inflight job must complete without abort");
    assert_eq!(r1.touched_slugs, vec!["claims/old-server"]);

    // Subsequent job uses server 2 via the exact same worker.
    let r2 = tokio::time::timeout(Duration::from_secs(5), updater.enqueue(make_job("j2")))
        .await
        .expect("second timeout")
        .expect("second job must hit swapped llm");
    assert_eq!(r2.touched_slugs, vec!["claims/new-server"]);

    updater.abort_and_shutdown().await;
    srv1.abort();
    srv2.abort();
}

#[tokio::test]
async fn test_wiki_updater_dropping_last_clone_aborts_worker_and_releases_store() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let srv = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((socket, _)) = listener.accept().await {
            held.push(socket);
        }
        tokio::time::sleep(Duration::from_secs(30)).await;
    });

    let tmp = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::new(tmp.path().to_path_buf());
    paths.ensure_dirs().expect("dirs");
    let store = Arc::new(WikiStore::open(&paths).expect("open wiki"));
    let db = Arc::new(Database::open_in_memory().expect("db"));
    let llm = LlmClient::new(format!("http://{addr}/v1"), "", "m").expect("llm");

    let updater = WikiUpdater::spawn(Arc::clone(&store), db, paths, llm);
    assert_eq!(Arc::strong_count(&store), 2);
    let updater_clone = updater.clone();
    drop(updater);
    // Worker must stay alive while one clone remains.
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(Arc::strong_count(&store), 2);

    drop(updater_clone);
    for _ in 0..50 {
        if Arc::strong_count(&store) == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        Arc::strong_count(&store),
        1,
        "dropping last WikiUpdater clone must abort worker and release Arc<WikiStore>"
    );
    srv.abort();
}

#[test]
fn test_type_dir_and_slug_matches_type() {
    assert_eq!(type_dir("direction"), Some("directions"));
    assert_eq!(type_dir("concept"), Some("concepts"));
    assert_eq!(type_dir("claim"), Some("claims"));
    assert_eq!(type_dir("digest"), Some("digests"));
    assert_eq!(type_dir("contradiction"), Some("contradictions"));
    assert_eq!(type_dir("opportunity"), Some("opportunities"));
    assert_eq!(type_dir("unknown"), None);

    assert!(slug_matches_type("opportunities/ai-tools", "opportunity"));
    assert!(slug_matches_type("concepts/sub/topic", "concept"));
    assert!(!slug_matches_type("concepts/", "concept"));
    assert!(!slug_matches_type("concepts/   ", "concept"));
    assert!(!slug_matches_type("concept/foo", "concept"));
    assert!(!slug_matches_type("bare-slug", "concept"));
    assert!(!slug_matches_type("claims/foo", "concept"));
}

#[test]
fn test_rewrite_citations_boundaries_swap_and_code_blocks() {
    let mut map = HashMap::new();
    map.insert("S1".to_owned(), "S2".to_owned());
    map.insert("S2".to_owned(), "S1".to_owned());

    let input = concat!(
        "Alpha [S1], Beta [S2], Ten [S10], Link [S1](https://example.com).\n",
        "Inline `[S1]` and double ``keep `[S2]` here`` and unclosed `tail [S1].\n",
        "```md\n",
        "Fenced [S1] and [S2]\n",
        "```\n",
        "After [S1]\n",
    );
    let expected = concat!(
        "Alpha [S2], Beta [S1], Ten [S10], Link [S1](https://example.com).\n",
        "Inline `[S1]` and double ``keep `[S2]` here`` and unclosed `tail [S2].\n",
        "```md\n",
        "Fenced [S1] and [S2]\n",
        "```\n",
        "After [S2]\n",
    );
    assert_eq!(super::patch::rewrite_citations(input, &map), expected);

    // Inline code stops at paragraph boundary.
    let para_input = "Unclosed `foo [S1]\n\nNext para [S1] with `\n";
    let para_expected = "Unclosed `foo [S2]\n\nNext para [S2] with `\n";
    assert_eq!(super::patch::rewrite_citations(para_input, &map), para_expected);
}

#[test]
fn test_normalize_related_block_dedup_evolution_and_idempotent() {
    let fm = json!({
        "links": [
            { "target": "concepts/alpha", "relation": "supports" },
            { "target": "concepts/in-body", "relation": "builds_on" }
        ]
    });
    let body = concat!(
        "## 客观事实 [FACT]\n",
        "- See [[concepts/in-body]] [S1]\n\n",
        "```md\n",
        "### 关联页面\n",
        "- [[concepts/in-code]]\n",
        "```\n\n",
        "## 观点演化记录\n",
        "- 2026-12-01: first\n\n",
        "### 关联页面\n",
        "- [[concepts/beta]]\n\n",
        "- 2026-12-02: second\n\n",
        "### 关联页面\n",
        "- [[concepts/alpha]]\n",
        "- [[concepts/gamma]]\n",
    );

    let once = super::patch::normalize_related_block(&fm, body);
    let twice = super::patch::normalize_related_block(&fm, &once);
    assert_eq!(once, twice, "normalize_related_block must be idempotent");
    assert_eq!(
        once.matches("\n### 关联页面\n").count(),
        2,
        "one literal heading inside fenced code + one canonical trailing block"
    );
    assert!(once.contains("```md\n### 关联页面\n- [[concepts/in-code]]\n```"));
    assert!(once.contains("- 2026-12-01: first\n- 2026-12-02: second"));
    assert!(once.ends_with(
        "\n\n### 关联页面\n- [[concepts/alpha]]\n- [[concepts/beta]]\n- [[concepts/gamma]]\n"
    ));
}

#[test]
fn test_normalize_line_markers_signs_citations_and_whitespace() {
    assert_eq!(
        super::patch::normalize_line("  - Hello   world [S1] [S12]  "),
        "Hello world"
    );
    assert_eq!(super::patch::normalize_line("* Hello world [S2]"), "Hello world");
    assert_eq!(super::patch::normalize_line("+ Hello\tworld"), "Hello world");
    assert_eq!(super::patch::normalize_line("12. Hello world"), "Hello world");
    assert_ne!(
        super::patch::normalize_line("-5% growth [S1]"),
        super::patch::normalize_line("+5% growth [S2]")
    );
    assert_eq!(super::patch::normalize_line("- [S1]"), "");
    // Code-block citation is preserved in key.
    assert_eq!(super::patch::normalize_line("- token `[S1]` [S2]"), "token `[S1]`");
}

#[test]
fn test_append_lines_to_section_dedups_and_merges_citations_outside_code() {
    let body = concat!(
        "## 客观事实 [FACT]\n",
        "- Fact alpha [S1]\n",
        "```md\n",
        "- Fact fenced [S1]\n",
        "```\n\n",
        "## 外部观点 [EXT_VIEW]\n",
        "- View\n",
    );
    let merged = super::patch::append_lines_to_section(
        body,
        SECTION_FACT,
        &[
            "- Fact alpha [S1] [S2]".to_owned(),
            "- Fact alpha [S3]".to_owned(),
            "- Fact fenced [S4]".to_owned(),
            "-   [S5]".to_owned(),
        ],
    );
    assert_eq!(merged.matches("Fact alpha").count(), 1);
    assert!(merged.contains("- Fact alpha [S1] [S2] [S3]"));
    assert_eq!(merged.matches("Fact fenced").count(), 2, "fenced code lines ignored");
    assert!(!merged.contains("[S5]"), "empty normalized key skipped");
}

#[test]
fn test_merge_json_sources_dedups_locator_and_remaps_conflicting_ref_ids() {
    let mut target = vec![json!({
        "ref_id": "S1",
        "kind": "rss",
        "title": "A",
        "locator": "https://example.com/a?utm_source=x",
        "captured_at": "2026-12-01T00:00:00Z"
    })];
    let additions = vec![
        json!({
            "ref_id": "S2",
            "kind": "rss",
            "title": "A dup",
            "locator": "https://example.com/a/",
            "captured_at": "2026-12-02T00:00:00Z"
        }),
        json!({
            "ref_id": "S1",
            "kind": "rss",
            "title": "B conflict",
            "locator": "https://example.com/b",
            "captured_at": "2026-12-02T00:00:00Z"
        }),
    ];
    let map = super::patch::merge_json_sources(&mut target, &additions);
    assert_eq!(target.len(), 2);
    assert_eq!(map.get("S2").map(String::as_str), Some("S1"));
    assert_eq!(map.get("S1").map(String::as_str), Some("S2"));
    assert_eq!(target[1]["ref_id"].as_str(), Some("S2"));
}

#[test]
fn test_operation_conflicts_keeps_conflicted_append_unexpanded() {
    let existing_raw = r#"---
id: claims/a
type: claim
title: A
directions: []
confidence: 0.7
updated_at: 2026-12-01T00:00:00Z
methodologies_applied: []
sources:
- ref_id: S1
  kind: rss
  title: A
  locator: https://example.com/a
  captured_at: 2026-12-01T00:00:00Z
links: []
---

## 客观事实 [FACT]
- old [S1]

## 外部观点 [EXT_VIEW]
- ext [S1]

## 个人立场 [MY_STANCE]
（尚无已确认个人立场）

## AI 方法论推论 [AI_INFERENCE]
- inf

## 观点演化记录
- 2026-12-01: init
"#;
    let mut existing = HashMap::new();
    existing.insert("claims/a".to_owned(), frontmatter::parse(existing_raw, None));

    let mut plan: WikiPatchPlan = serde_json::from_value(json!({
        "commit_summary": "conflict test",
        "operations": [{
            "action": "append",
            "slug": "claims/a",
            "add_sources": [
                {
                    "ref_id": "S2",
                    "kind": "rss",
                    "title": "X",
                    "locator": "https://example.com/x",
                    "captured_at": "2026-12-02T00:00:00Z"
                },
                {
                    "ref_id": "S2",
                    "kind": "rss",
                    "title": "Y",
                    "locator": "https://example.com/y",
                    "captured_at": "2026-12-02T00:00:00Z"
                }
            ],
            "append_sections": { "fact": ["new [S2]"] }
        }]
    }))
    .expect("plan");

    let conflicts = super::patch::operation_conflicts(&plan.operations, &existing);
    assert!(conflicts.contains_key(&0));
    materialize_append_operations(&mut plan, &existing, "2026-12-02T00:00:00Z");
    assert_eq!(plan.operations[0].action, "append");
    assert!(plan.operations[0].body_md.is_empty());
    assert_eq!(plan.operations[0].add_sources.len(), 2);
}
