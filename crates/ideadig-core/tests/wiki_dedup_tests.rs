//! Integration tests for Wiki deduplication guardrails, idempotent ledger, and hybrid recall.

use std::fs;
use std::sync::{Arc, Mutex};

use axum::routing::post;
use axum::{Json, Router};
use ideadig_core::{
    AppPaths, Database, LlmClient, SECTION_AI_INFERENCE, SECTION_EVOLUTION, SECTION_EXT_VIEW,
    SECTION_FACT, SECTION_MY_STANCE, WikiEvolveJob, WikiSourcePayload, WikiStore, WikiTriggerKind,
    WikiUpdater, ensure_default_configs,
};
use serde_json::{Value, json};
use tokio::net::TcpListener;

fn valid_body(fact: &str, evo: &str) -> String {
    format!(
        "{SECTION_FACT}\n{fact}\n\n\
         {SECTION_EXT_VIEW}\n- Ext [S1]\n\n\
         {SECTION_MY_STANCE}\n（尚无已确认个人立场）\n\n\
         {SECTION_AI_INFERENCE}\n- Inf\n\n\
         {SECTION_EVOLUTION}\n{evo}\n"
    )
}

fn make_fm(slug: &str, page_type: &str, title: &str, sources: Value, links: Value) -> Value {
    json!({
        "id": slug,
        "type": page_type,
        "title": title,
        "directions": ["dir_test"],
        "confidence": 0.8,
        "updated_at": "2026-12-20T00:00:00Z",
        "methodologies_applied": ["第一性原理"],
        "sources": sources,
        "links": links
    })
}

fn src(ref_id: &str, locator: &str) -> Value {
    json!({
        "ref_id": ref_id,
        "kind": "rss",
        "title": format!("Source {ref_id}"),
        "locator": locator,
        "captured_at": "2026-12-20T00:00:00Z"
    })
}

fn make_job(trigger_kind: WikiTriggerKind, id: &str, locator: &str, title: &str) -> WikiEvolveJob {
    WikiEvolveJob {
        trigger_kind,
        source: WikiSourcePayload {
            source_id: id.to_owned(),
            kind: trigger_kind.as_str().to_owned(),
            title: title.to_owned(),
            locator: locator.to_owned(),
            author: None,
            content: format!("content for {id}"),
            user_note: None,
        },
        hint_query: None,
        doc_sha256: None,
    }
}

async fn spawn_mock_llm(
    responses: Vec<Value>,
) -> (String, Arc<Mutex<Vec<String>>>) {
    let queue = Arc::new(Mutex::new(std::collections::VecDeque::from(responses)));
    let captured_prompts = Arc::new(Mutex::new(Vec::<String>::new()));
    let q_srv = Arc::clone(&queue);
    let p_srv = Arc::clone(&captured_prompts);

    let app = Router::new().route(
        "/chat/completions",
        post(move |Json(body): Json<Value>| {
            let q = Arc::clone(&q_srv);
            let p = Arc::clone(&p_srv);
            async move {
                p.lock().unwrap().push(body.to_string());
                let next = q
                    .lock()
                    .unwrap()
                    .pop_front()
                    .expect("mock LLM received unexpected extra call");
                Json(json!({
                    "choices": [{ "message": { "content": next.to_string() } }]
                }))
            }
        }),
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve");
    });
    (format!("http://{addr}"), captured_prompts)
}

fn setup_env() -> (tempfile::TempDir, AppPaths, Arc<Database>, Arc<WikiStore>) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::new(tmp.path().to_path_buf());
    ensure_default_configs(&paths).expect("configs");
    let db = Arc::new(Database::open(&paths.db_path()).expect("db"));
    let store = Arc::new(WikiStore::open(&paths).expect("store"));
    (tmp, paths, db, store)
}

fn upsert_op(slug: &str, page_type: &str, title: &str, sources: Value, links: Value, body: String) -> Value {
    json!({
        "action": "upsert",
        "slug": slug,
        "frontmatter": make_fm(slug, page_type, title, sources, links),
        "body_md": body
    })
}

#[tokio::test]
async fn t1_new_page_caps_per_trigger_kind_and_p08_fold() {
    assert_eq!(WikiTriggerKind::ExternalBookmark.max_new_pages(), 1);
    assert_eq!(WikiTriggerKind::DailyHighGainRead.max_new_pages(), 1);
    assert_eq!(WikiTriggerKind::FeedbackAgree.max_new_pages(), 1);
    assert_eq!(WikiTriggerKind::FeedbackDisagree.max_new_pages(), 1);
    assert_eq!(WikiTriggerKind::PiChatConfirmed.max_new_pages(), 1);
    assert_eq!(WikiTriggerKind::ColdStartBookmark.max_new_pages(), 2);
    assert_eq!(WikiTriggerKind::PersonalDoc.max_new_pages(), 2);
    assert_eq!(WikiTriggerKind::UserUpload.max_new_pages(), 2);

    assert_eq!(WikiTriggerKind::ExternalBookmark.permission_tier(), 1);
    assert_eq!(WikiTriggerKind::ColdStartBookmark.permission_tier(), 1);
    assert_eq!(WikiTriggerKind::DailyHighGainRead.permission_tier(), 1);
    assert_eq!(WikiTriggerKind::FeedbackAgree.permission_tier(), 2);
    assert_eq!(WikiTriggerKind::FeedbackDisagree.permission_tier(), 2);
    assert_eq!(WikiTriggerKind::PiChatConfirmed.permission_tier(), 2);
    assert_eq!(WikiTriggerKind::PersonalDoc.permission_tier(), 2);
    assert_eq!(WikiTriggerKind::UserUpload.permission_tier(), 2);

    let (_tmp, paths, db, store) = setup_env();
    let s1 = json!([src("S1", "https://example.com/1")]);
    let b = valid_body("- Fact [S1]", "- 2026-12-20: init");

    let over_cap = json!({
        "commit_summary": "over cap",
        "operations": [
            upsert_op("concepts/one", "concept", "Alpha Topic", s1.clone(), json!([]), b.clone()),
            upsert_op("concepts/two", "concept", "Beta Topic", s1.clone(), json!([]), b.clone())
        ]
    });
    let repaired = json!({
        "commit_summary": "folded",
        "operations": [
            upsert_op("concepts/one", "concept", "Alpha Topic", s1.clone(), json!([]), b.clone())
        ]
    });
    let still_over = json!({
        "commit_summary": "still over",
        "operations": [
            upsert_op("concepts/three", "concept", "Gamma", s1.clone(), json!([]), b.clone()),
            upsert_op("concepts/four", "concept", "Delta", s1.clone(), json!([]), b.clone()),
            upsert_op("concepts/five", "concept", "Epsilon", s1.clone(), json!([]), b.clone())
        ]
    });

    let (base_url, calls) = spawn_mock_llm(vec![
        over_cap,
        repaired,
        still_over.clone(),
        still_over,
    ])
    .await;
    let llm = LlmClient::new(base_url, "k", "m").expect("llm");
    let updater = WikiUpdater::spawn(Arc::clone(&store), db, paths, llm);

    let r = updater
        .enqueue(make_job(
            WikiTriggerKind::ExternalBookmark,
            "bm1",
            "https://example.com/1",
            "BM1",
        ))
        .await
        .expect("p08 fold must succeed");
    assert!(r.repaired_via_p08);
    assert_eq!(r.touched_slugs, vec!["concepts/one"]);

    let err = updater
        .enqueue(make_job(
            WikiTriggerKind::PersonalDoc,
            "doc1",
            "corpus://doc1",
            "Doc1",
        ))
        .await
        .expect_err("3 new pages under PersonalDoc must fail after P08");
    assert!(err.to_string().contains("max") || err.to_string().contains("2"), "got: {err}");
    assert_eq!(calls.lock().unwrap().len(), 4);
    assert!(!store.wiki_root().join("concepts/three.md").exists());
    updater.abort_and_shutdown().await;
}

#[tokio::test]
async fn t1_duplicate_slug_in_batch_triggers_p08() {
    let (_tmp, paths, db, store) = setup_env();
    let s1 = json!([src("S1", "https://example.com/dup")]);
    let b = valid_body("- Fact [S1]", "- 2026-12-20: init");
    let dup = json!({
        "commit_summary": "dup slug",
        "operations": [
            upsert_op("concepts/same", "concept", "Same", s1.clone(), json!([]), b.clone()),
            upsert_op("concepts/same", "concept", "Same", s1.clone(), json!([]), b.clone())
        ]
    });
    let fixed = json!({
        "commit_summary": "single slug",
        "operations": [
            upsert_op("concepts/same", "concept", "Same", s1.clone(), json!([]), b)
        ]
    });
    let (base_url, _calls) = spawn_mock_llm(vec![dup, fixed]).await;
    let llm = LlmClient::new(base_url, "k", "m").expect("llm");
    let updater = WikiUpdater::spawn(Arc::clone(&store), db, paths, llm);

    let report = updater
        .enqueue(make_job(
            WikiTriggerKind::ExternalBookmark,
            "dup1",
            "https://example.com/dup",
            "Dup",
        ))
        .await
        .expect("repaired duplicate slug must commit");
    assert!(report.repaired_via_p08);
    updater.abort_and_shutdown().await;
}

#[tokio::test]
async fn t1_near_duplicate_new_pages_rejected_but_gpt4_gpt5_allowed() {
    let (_tmp, paths, db, store) = setup_env();
    let s1 = json!([src("S1", "https://example.com/nd")]);
    let b = valid_body("- Fact [S1]", "- 2026-12-20: init");

    let singular_plural = json!({
        "commit_summary": "plural dup",
        "operations": [
            upsert_op("concepts/local-agent", "concept", "Alpha", s1.clone(), json!([]), b.clone()),
            upsert_op("claims/agents-local", "claim", "Beta", s1.clone(), json!([]), b.clone())
        ]
    });
    let punct_title = json!({
        "commit_summary": "punct title dup",
        "operations": [
            upsert_op("concepts/foo", "concept", "AI-First: Notes!", s1.clone(), json!([]), b.clone()),
            upsert_op("claims/bar", "claim", "ai first notes", s1.clone(), json!([]), b.clone())
        ]
    });
    let gpt4_gpt5 = json!({
        "commit_summary": "distinct versions",
        "operations": [
            upsert_op("concepts/gpt-4", "concept", "GPT 4 Notes", s1.clone(), json!([]), b.clone()),
            upsert_op("concepts/gpt-5", "concept", "GPT 5 Notes", s1.clone(), json!([]), b)
        ]
    });

    let (base_url, _calls) = spawn_mock_llm(vec![
        singular_plural.clone(),
        singular_plural,
        punct_title.clone(),
        punct_title,
        gpt4_gpt5,
    ])
    .await;
    let llm = LlmClient::new(base_url, "k", "m").expect("llm");
    let updater = WikiUpdater::spawn(Arc::clone(&store), db, paths, llm);

    assert!(
        updater
            .enqueue(make_job(WikiTriggerKind::PersonalDoc, "d1", "corpus://d1", "D1"))
            .await
            .is_err(),
        "local-agent and agents-local must be rejected as near-duplicate"
    );
    assert!(
        updater
            .enqueue(make_job(WikiTriggerKind::PersonalDoc, "d2", "corpus://d2", "D2"))
            .await
            .is_err(),
        "titles differing only by punctuation/case must be rejected"
    );
    let ok = updater
        .enqueue(make_job(WikiTriggerKind::PersonalDoc, "d3", "corpus://d3", "D3"))
        .await
        .expect("gpt-4 and gpt-5 must be allowed");
    assert_eq!(ok.touched_slugs.len(), 2);
    updater.abort_and_shutdown().await;
}

#[tokio::test]
async fn t1_directory_prefix_enforced_for_new_and_existing_pages() {
    let (_tmp, paths, db, store) = setup_env();
    // Seed a misplaced existing page directly on disk.
    let misplaced_path = store.wiki_root().join("misplaced-concept.md");
    let misplaced_raw = format!(
        "---\nid: misplaced-concept\ntype: concept\ntitle: Misplaced\ndirections: []\nconfidence: 0.7\nupdated_at: 2026-12-01T00:00:00Z\nmethodologies_applied: []\nsources:\n- ref_id: S1\n  kind: rss\n  title: S1\n  locator: https://example.com/m\n  captured_at: 2026-12-01T00:00:00Z\nlinks: []\n---\n\n{}",
        valid_body("- Fact [S1]", "- 2026-12-01: init")
    );
    fs::write(&misplaced_path, &misplaced_raw).expect("write misplaced");
    store.engine().refresh_index(store.wiki_name()).expect("refresh");

    let s1 = json!([src("S1", "https://example.com/new")]);
    let b = valid_body("- Fact [S1]", "- 2026-12-20: init");
    let bad_new = json!({
        "commit_summary": "wrong dir new",
        "operations": [
            upsert_op("concept/wrong-dir", "concept", "Wrong Dir", s1, json!([]), b)
        ]
    });
    let bad_existing_append = json!({
        "commit_summary": "append misplaced",
        "operations": [{
            "action": "append",
            "slug": "misplaced-concept",
            "add_sources": [src("S2", "https://example.com/m2")],
            "append_sections": { "fact": ["- More [S2]"] }
        }]
    });
    let (base_url, _calls) = spawn_mock_llm(vec![
        bad_new.clone(),
        bad_new,
        bad_existing_append.clone(),
        bad_existing_append,
    ])
    .await;
    let llm = LlmClient::new(base_url, "k", "m").expect("llm");
    let updater = WikiUpdater::spawn(Arc::clone(&store), db, paths, llm);

    let err_new = updater
        .enqueue(make_job(WikiTriggerKind::ExternalBookmark, "x1", "https://example.com/x1", "X1"))
        .await
        .expect_err("misplaced new page must fail");
    assert!(err_new.to_string().contains("concepts/"), "got: {err_new}");

    let err_existing = updater
        .enqueue(make_job(WikiTriggerKind::ExternalBookmark, "x2", "https://example.com/x2", "X2"))
        .await
        .expect_err("existing misplaced page must fail without exemption");
    assert!(err_existing.to_string().contains("整理重复"), "got: {err_existing}");
    updater.abort_and_shutdown().await;
}

#[tokio::test]
async fn t1_sequential_appends_single_related_block_and_line_dedup() {
    let (_tmp, paths, db, store) = setup_env();
    let create = json!({
        "commit_summary": "seed",
        "operations": [upsert_op(
            "concepts/guard",
            "concept",
            "Guard",
            json!([src("S1", "https://example.com/s1")]),
            json!([{ "target": "concepts/rel-a", "relation": "supports" }]),
            format!(
                "{SECTION_FACT}\n- Shared fact [S1]\n```md\n- Fenced fact [S1]\n```\n\n\
                 {SECTION_EXT_VIEW}\n- Ext [S1]\n\n\
                 {SECTION_MY_STANCE}\n（尚无已确认个人立场）\n\n\
                 {SECTION_AI_INFERENCE}\n- Inf\n\n\
                 {SECTION_EVOLUTION}\n- 2026-12-01: init\n"
            ),
        )]
    });
    let append1 = json!({
        "commit_summary": "append 1",
        "operations": [{
            "action": "append",
            "slug": "concepts/guard",
            "add_sources": [src("S2", "https://example.com/s2")],
            "add_links": [{ "target": "concepts/rel-b", "relation": "builds_on" }],
            "append_sections": {
                "fact": ["- Shared fact [S2]", "- Fenced fact [S2]"],
                "evolution_log": ["- 2026-12-02: step1"]
            }
        }]
    });
    let append2 = json!({
        "commit_summary": "append 2",
        "operations": [{
            "action": "append",
            "slug": "concepts/guard",
            "add_sources": [src("S1", "https://example.com/s3")],
            "add_links": [{ "target": "concepts/rel-c", "relation": "inspires" }],
            "append_sections": {
                "fact": ["- New conflict fact [S1]"],
                "evolution_log": ["- 2026-12-03: step2"]
            }
        }]
    });

    let (base_url, _calls) = spawn_mock_llm(vec![create, append1, append2]).await;
    let llm = LlmClient::new(base_url, "k", "m").expect("llm");
    let updater = WikiUpdater::spawn(Arc::clone(&store), db, paths, llm);

    updater.enqueue(make_job(WikiTriggerKind::ExternalBookmark, "a0", "https://example.com/s1", "A0")).await.expect("seed");
    updater.enqueue(make_job(WikiTriggerKind::ExternalBookmark, "a1", "https://example.com/s2", "A1")).await.expect("app1");
    updater.enqueue(make_job(WikiTriggerKind::ExternalBookmark, "a2", "https://example.com/s3", "A2")).await.expect("app2");

    let raw = store.read_raw("concepts/guard").expect("read");
    assert_eq!(raw.matches("### 关联页面").count(), 1);
    assert!(raw.contains("- 2026-12-01: init\n- 2026-12-02: step1\n- 2026-12-03: step2"));
    assert_eq!(raw.matches("Shared fact").count(), 1);
    assert!(raw.contains("- Shared fact [S1] [S2]"));
    assert_eq!(raw.matches("Fenced fact").count(), 2);
    assert!(raw.contains("- New conflict fact [S3]"), "conflicting ref S1 must be remapped to S3: {raw}");
    assert!(raw.ends_with("### 关联页面\n- [[concepts/rel-a]]\n- [[concepts/rel-b]]\n- [[concepts/rel-c]]\n"));
    updater.abort_and_shutdown().await;
}

#[tokio::test]
async fn t1_ref_id_conflict_and_rebind_pass_raw_plan_to_p08_and_tracking_params_allowed() {
    let (_tmp, paths, db, store) = setup_env();
    let seed = json!({
        "commit_summary": "seed",
        "operations": [upsert_op(
            "concepts/refs",
            "concept",
            "Refs",
            json!([src("S1", "https://example.com/orig")]),
            json!([]),
            valid_body("- Orig [S1]", "- 2026-12-01: init"),
        )]
    });
    let append_conflict = json!({
        "commit_summary": "dup ref id in add_sources",
        "operations": [{
            "action": "append",
            "slug": "concepts/refs",
            "add_sources": [
                src("S2", "https://example.com/x"),
                src("S2", "https://example.com/y")
            ],
            "append_sections": { "fact": ["- Conflict [S2]"] }
        }]
    });
    let upsert_rebind = json!({
        "commit_summary": "rebind S1",
        "operations": [upsert_op(
            "concepts/refs",
            "concept",
            "Refs",
            json!([src("S1", "https://example.com/hijacked")]),
            json!([]),
            valid_body("- Hijack [S1]", "- 2026-12-02: bad"),
        )]
    });
    let tracking_ok = json!({
        "commit_summary": "tracking only diff",
        "operations": [upsert_op(
            "concepts/refs",
            "concept",
            "Refs",
            json!([src("S1", "https://example.com/orig?utm_source=newsletter")]),
            json!([]),
            valid_body("- Orig [S1]", "- 2026-12-03: ok"),
        )]
    });

    let (base_url, calls) = spawn_mock_llm(vec![
        seed,
        append_conflict.clone(),
        append_conflict,
        upsert_rebind.clone(),
        upsert_rebind,
        tracking_ok,
    ])
    .await;
    let llm = LlmClient::new(base_url, "k", "m").expect("llm");
    let updater = WikiUpdater::spawn(Arc::clone(&store), db, paths, llm);

    updater.enqueue(make_job(WikiTriggerKind::ExternalBookmark, "r0", "https://example.com/orig", "R0")).await.expect("seed");
    assert!(updater.enqueue(make_job(WikiTriggerKind::ExternalBookmark, "r1", "https://example.com/r1", "R1")).await.is_err());
    let p08_append_req = calls.lock().unwrap()[2].clone();
    assert!(p08_append_req.contains("append_sections"), "P08 must receive unexpanded raw append plan");
    assert!(p08_append_req.contains("https://example.com/y"));

    assert!(updater.enqueue(make_job(WikiTriggerKind::ExternalBookmark, "r2", "https://example.com/r2", "R2")).await.is_err());
    let p08_rebind_req = calls.lock().unwrap()[4].clone();
    assert!(p08_rebind_req.contains("hijacked"), "P08 must receive raw rebind plan");

    let mut r3 = make_job(WikiTriggerKind::ExternalBookmark, "r3", "https://example.com/r3", "R3");
    r3.hint_query = Some("Refs".to_owned());
    updater
        .enqueue(r3)
        .await
        .expect("tracking param diff must not trigger rebind error");
    updater.abort_and_shutdown().await;
}

fn make_job_full(
    trigger_kind: WikiTriggerKind,
    id: &str,
    locator: &str,
    title: &str,
    content: &str,
    user_note: Option<&str>,
    doc_sha256: Option<&str>,
) -> WikiEvolveJob {
    WikiEvolveJob {
        trigger_kind,
        source: WikiSourcePayload {
            source_id: id.to_owned(),
            kind: trigger_kind.as_str().to_owned(),
            title: title.to_owned(),
            locator: locator.to_owned(),
            author: None,
            content: content.to_owned(),
            user_note: user_note.map(str::to_owned),
        },
        hint_query: None,
        doc_sha256: doc_sha256.map(str::to_owned),
    }
}

#[tokio::test]
async fn t2_ledger_skip_content_change_tier_upgrade_downgrade_and_deleted_slug_filter() {
    let (_tmp, paths, db, store) = setup_env();
    let s1 = json!([src("S1", "https://example.com/item")]);
    let b = valid_body("- Fact [S1]", "- 2026-12-20: init");
    let plan = json!({
        "commit_summary": "seed",
        "operations": [upsert_op("concepts/ledger-item", "concept", "Item", s1, json!([]), b)]
    });
    let (base_url, calls) = spawn_mock_llm(vec![plan.clone(), plan.clone(), plan]).await;
    let llm = LlmClient::new(base_url, "k", "m").expect("llm");
    let updater = WikiUpdater::spawn(Arc::clone(&store), db, paths, llm);

    // 1. Tier 1 initial run commits.
    let r1 = updater
        .enqueue(make_job_full(WikiTriggerKind::ExternalBookmark, "i1", "https://example.com/item", "Item", "v1", None, None))
        .await
        .expect("r1");
    assert!(!r1.skipped);
    assert_eq!(calls.lock().unwrap().len(), 1);

    // 2. Identical content + tier 1 skips with 0 LLM call.
    let r2 = updater
        .enqueue(make_job_full(WikiTriggerKind::ExternalBookmark, "i1", "https://example.com/item?utm_source=x", "Item", "v1", None, None))
        .await
        .expect("r2");
    assert!(r2.skipped);
    assert_eq!(r2.commit_hash, r1.commit_hash);
    assert_eq!(r2.touched_slugs, vec!["concepts/ledger-item"]);
    assert_eq!(calls.lock().unwrap().len(), 1);

    // 3. Content changed -> re-evolves.
    let r3 = updater
        .enqueue(make_job_full(WikiTriggerKind::ExternalBookmark, "i1", "https://example.com/item", "Item", "v2", None, None))
        .await
        .expect("r3");
    assert!(!r3.skipped);
    assert_eq!(calls.lock().unwrap().len(), 2);

    // 4. Tier 1 -> Tier 2 upgrade on same content -> re-evolves.
    let r4 = updater
        .enqueue(make_job_full(WikiTriggerKind::FeedbackAgree, "i1", "https://example.com/item", "Item", "v2", Some("good"), None))
        .await
        .expect("r4");
    assert!(!r4.skipped);
    assert_eq!(calls.lock().unwrap().len(), 3);

    // 5. Tier 2 -> Tier 1 downgrade on same content -> skips (and filters deleted slug).
    fs::remove_file(store.wiki_root().join("concepts/ledger-item.md")).expect("remove file");
    let r5 = updater
        .enqueue(make_job_full(WikiTriggerKind::DailyHighGainRead, "i1", "https://example.com/item", "Item", "v2", None, None))
        .await
        .expect("r5");
    assert!(r5.skipped);
    assert!(r5.touched_slugs.is_empty(), "deleted slug must be filtered from skipped report");
    assert_eq!(calls.lock().unwrap().len(), 3);
    updater.abort_and_shutdown().await;
}

#[tokio::test]
async fn t2_stance_fingerprints_and_content_version_isolation() {
    let (_tmp, paths, db, store) = setup_env();
    let s1 = json!([src("S1", "https://example.com/stance")]);
    let b = valid_body("- Fact [S1]", "- 2026-12-20: init");
    let plan = json!({
        "commit_summary": "stance",
        "operations": [upsert_op("concepts/stance-item", "concept", "Stance", s1, json!([]), b)]
    });
    // Expect 5 LLM calls: A-agree, A-disagree, A-agree, B-disagree, A-read? NO! A-read skips! So 4 calls (B-disagree is 4th).
    let (base_url, calls) = spawn_mock_llm(vec![plan.clone(), plan.clone(), plan.clone(), plan]).await;
    let llm = LlmClient::new(base_url, "k", "m").expect("llm");
    let updater = WikiUpdater::spawn(Arc::clone(&store), db, paths, llm);

    // Agree on A.
    assert!(!updater.enqueue(make_job_full(WikiTriggerKind::FeedbackAgree, "s", "https://example.com/stance", "Stance", "contentA", Some("yes"), None)).await.unwrap().skipped);
    // Identical agree on A skips.
    assert!(updater.enqueue(make_job_full(WikiTriggerKind::FeedbackAgree, "s", "https://example.com/stance", "Stance", "contentA", Some("yes"), None)).await.unwrap().skipped);
    // Disagree on A runs.
    assert!(!updater.enqueue(make_job_full(WikiTriggerKind::FeedbackDisagree, "s", "https://example.com/stance", "Stance", "contentA", Some("no"), None)).await.unwrap().skipped);
    // Agree on A again runs (because old agree was cleared when disagree replaced it).
    assert!(!updater.enqueue(make_job_full(WikiTriggerKind::FeedbackAgree, "s", "https://example.com/stance", "Stance", "contentA", Some("yes"), None)).await.unwrap().skipped);
    // Passive read on A skips (contentA row written at tier 2).
    assert!(updater.enqueue(make_job_full(WikiTriggerKind::DailyHighGainRead, "s", "https://example.com/stance", "Stance", "contentA", None, None)).await.unwrap().skipped);
    // Disagree on B runs and does NOT erase contentA ledger entry.
    assert!(!updater.enqueue(make_job_full(WikiTriggerKind::FeedbackDisagree, "s", "https://example.com/stance", "Stance", "contentB", Some("b-no"), None)).await.unwrap().skipped);
    // Passive read on A still skips!
    assert!(updater.enqueue(make_job_full(WikiTriggerKind::DailyHighGainRead, "s", "https://example.com/stance", "Stance", "contentA", None, None)).await.unwrap().skipped);
    assert_eq!(calls.lock().unwrap().len(), 4);
    updater.abort_and_shutdown().await;
}

#[tokio::test]
async fn t2_doc_sha256_keys_pi_chat_bypass_and_failure_leaves_no_ledger_row() {
    let (_tmp, paths, db, store) = setup_env();
    let s1 = json!([src("S1", "https://example.com/doc")]);
    let b = valid_body("- Fact [S1]", "- 2026-12-20: init");
    let bad_plan = json!({ "commit_summary": "bad", "operations": [] });
    let good_plan = json!({
        "commit_summary": "good",
        "operations": [upsert_op("concepts/doc-page", "concept", "Doc", s1, json!([]), b)]
    });
    // 1: bad, 2: P08 bad, 3: retry good (doc1), 4: doc_no_sha, 5: pi_chat_confirmed
    let (base_url, calls) = spawn_mock_llm(vec![
        bad_plan.clone(),
        bad_plan,
        good_plan.clone(),
        good_plan.clone(),
        good_plan,
    ])
    .await;
    let llm = LlmClient::new(base_url, "k", "m").expect("llm");
    let updater = WikiUpdater::spawn(Arc::clone(&store), Arc::clone(&db), paths, llm);

    // Failed job leaves no ledger row -> retry succeeds.
    assert!(updater.enqueue(make_job_full(WikiTriggerKind::PersonalDoc, "d1", "corpus://doc_1", "Doc", "body1", None, Some("deadbeef"))).await.is_err());
    // Mutate DB doc row sha256 while job carries original hash -> ledger still keys on job's doc_sha256.
    let _ = db.upsert_corpus_doc(&ideadig_core::NewCorpusDoc {
        id: Some("doc_1".to_owned()),
        path: "/tmp/doc1.md".to_owned(),
        sha256: "mutatedhash".to_owned(),
        format: "markdown".to_owned(),
        origin: "uploaded".to_owned(),
        title: "Doc".to_owned(),
        extracted_text: "body1".to_owned(),
        word_count: 1,
        ingested_at: None,
        status: Some("active".to_owned()),
    }).expect("upsert doc");
    assert!(!updater.enqueue(make_job_full(WikiTriggerKind::PersonalDoc, "d1", "corpus://doc_1", "Doc", "body1", None, Some("deadbeef"))).await.unwrap().skipped);
    // Same doc_sha256 with different doc_id / filename skips!
    assert!(updater.enqueue(make_job_full(WikiTriggerKind::UserUpload, "d2", "corpus://doc_renamed", "Doc2", "body1", None, Some("deadbeef"))).await.unwrap().skipped);
    // Without doc_sha256 uses corpus://<id> + sha256(content).
    assert!(!updater.enqueue(make_job_full(WikiTriggerKind::PersonalDoc, "d3", "corpus://doc_no_sha", "Doc", "body3", None, None)).await.unwrap().skipped);
    assert!(updater.enqueue(make_job_full(WikiTriggerKind::PersonalDoc, "d3", "corpus://doc_no_sha", "Doc", "body3", None, None)).await.unwrap().skipped);
    // pi_chat_confirmed keys on source_id, NOT article URL locator.
    assert!(!updater.enqueue(make_job_full(WikiTriggerKind::PiChatConfirmed, "pi_session_42", "https://example.com/doc", "Doc", "content", None, None)).await.unwrap().skipped);
    assert!(updater.enqueue(make_job_full(WikiTriggerKind::PiChatConfirmed, "pi_session_42", "https://example.com/other", "Doc", "content", None, None)).await.unwrap().skipped);
    assert_eq!(calls.lock().unwrap().len(), 5);
    updater.abort_and_shutdown().await;
}

#[tokio::test]
async fn t2_backfill_wildcard_upgrade_empty_clear_and_reset_clears_ledger_and_wiki_vecs() {
    let (_tmp, paths, db, store) = setup_env();
    // Insert a wiki embedding and a corpus doc before backfill.
    let doc_id = db.upsert_corpus_doc(&ideadig_core::NewCorpusDoc {
        id: Some("hist_doc".to_owned()),
        path: "/tmp/hist.md".to_owned(),
        sha256: "cafebabe".to_owned(),
        format: "markdown".to_owned(),
        origin: "watched_dir".to_owned(),
        title: "Hist".to_owned(),
        extracted_text: "hist body".to_owned(),
        word_count: 2,
        ingested_at: None,
        status: Some("active".to_owned()),
    }).expect("doc");
    db.upsert_embeddings_batch("test-model", &[
        ("wiki:concepts/hist".to_owned(), "h1".to_owned(), vec![1.0, 0.0]),
        ("feed:keep".to_owned(), "h2".to_owned(), vec![0.0, 1.0]),
    ]).expect("emb");

    // Seed two pages: one without stance (tier 1 URL), one with stance (tier 2 URL + corpus).
    let p1 = format!(
        "---\nid: concepts/hist\ntype: concept\ntitle: Hist\ndirections: []\nconfidence: 0.7\nupdated_at: 2026-12-01T00:00:00Z\nmethodologies_applied: []\nsources:\n- ref_id: S1\n  kind: rss\n  title: U1\n  locator: https://example.com/u1?utm_source=a\n  captured_at: 2026-12-01T00:00:00Z\n- ref_id: S2\n  kind: personal_doc\n  title: D\n  locator: corpus://{doc_id}\n  captured_at: 2026-12-01T00:00:00Z\nlinks: []\n---\n\n{}",
        format!("{SECTION_FACT}\n- F [S1]\n\n{SECTION_EXT_VIEW}\n- E [S1]\n\n{SECTION_MY_STANCE}\n- Confirmed stance [S2]\n\n{SECTION_AI_INFERENCE}\n- I\n\n{SECTION_EVOLUTION}\n- 2026-12-01: init\n")
    );
    let p2 = format!(
        "---\nid: concepts/hist2\ntype: concept\ntitle: Hist2\ndirections: []\nconfidence: 0.7\nupdated_at: 2026-12-01T00:00:00Z\nmethodologies_applied: []\nsources:\n- ref_id: S1\n  kind: rss\n  title: U2\n  locator: https://example.com/u2\n  captured_at: 2026-12-01T00:00:00Z\nlinks: []\n---\n\n{}",
        valid_body("- F [S1]", "- 2026-12-01: init")
    );
    fs::create_dir_all(store.wiki_root().join("concepts")).expect("create concepts dir");
    fs::write(store.wiki_root().join("concepts/hist.md"), &p1).expect("write p1");
    fs::write(store.wiki_root().join("concepts/hist2.md"), &p2).expect("write p2");
    store.engine().refresh_index(store.wiki_name()).expect("refresh");

    let (base_url, calls) = spawn_mock_llm(vec![
        json!({
            "commit_summary": "u2 changed",
            "operations": [upsert_op(
                "concepts/hist2",
                "concept",
                "Hist2",
                json!([src("S1", "https://example.com/u2")]),
                json!([]),
                valid_body("- F [S1]", "- 2026-12-01: init"),
            )]
        }),
    ])
    .await;
    let llm = LlmClient::new(base_url, "k", "m").expect("llm");
    let updater = WikiUpdater::spawn(Arc::clone(&store), Arc::clone(&db), paths.clone(), llm.clone());

    // U2 (tier 1 wildcard) skips on tier 1 read and upgrades wildcard to concrete content hash!
    let r_u2 = updater.enqueue(make_job_full(WikiTriggerKind::ExternalBookmark, "u2", "https://example.com/u2", "U2", "body-u2", None, None)).await.expect("u2 skip");
    assert!(r_u2.skipped);
    assert!(r_u2.commit_hash.is_empty());
    // U1 (tier 2 wildcard because p1 has real stance) skips on tier 1 read.
    let r_u1 = updater.enqueue(make_job_full(WikiTriggerKind::DailyHighGainRead, "u1", "https://example.com/u1", "U1", "body-u1", None, None)).await.expect("u1 skip");
    assert!(r_u1.skipped);
    // Hist doc skips via corpus://cafebabe tier 2.
    let r_doc = updater.enqueue(make_job_full(WikiTriggerKind::PersonalDoc, "hist", "corpus://hist_doc", "Hist", "hist body", None, Some("cafebabe"))).await.expect("doc skip");
    assert!(r_doc.skipped);
    assert_eq!(calls.lock().unwrap().len(), 0);
    // Wildcard for u2 was replaced by hash("body-u2"), so changed content re-evolves!
    assert!(db.get_wiki_ingest_ledger("https://example.com/u2", "").unwrap().is_none());
    let r_u2_changed = updater.enqueue(make_job_full(WikiTriggerKind::ExternalBookmark, "u2", "https://example.com/u2", "Hist2", "body-u2-changed", None, None)).await.expect("u2 changed");
    assert!(!r_u2_changed.skipped);
    assert_eq!(calls.lock().unwrap().len(), 1);
    updater.abort_and_shutdown().await;

    // Second startup sees backfill_done marker and does NOT re-backfill even if we remove u1 row.
    assert!(db.wiki_ingest_backfill_done().unwrap());
    // Clear via clear_generated_profile_db_state WITHOUT spawning WikiUpdater.
    db.clear_generated_profile_db_state().expect("clear generated");
    assert!(db.get_wiki_ingest_ledger("https://example.com/u1", "").unwrap().is_none());
    assert!(db.get_embeddings_batch("test-model", &["wiki:concepts/hist".to_owned()]).unwrap().is_empty());
    assert!(!db.get_embeddings_batch("test-model", &["feed:keep".to_owned()]).unwrap().is_empty());

    // Re-insert wiki embedding and test clear_for_cold_start_reset.
    db.upsert_embeddings_batch("test-model", &[("wiki:concepts/hist".to_owned(), "h1".to_owned(), vec![1.0, 0.0])]).unwrap();
    db.clear_for_cold_start_reset().expect("clear cold start");
    assert!(db.get_embeddings_batch("test-model", &["wiki:concepts/hist".to_owned()]).unwrap().is_empty());

    // Empty wiki clears any existing ledger rows on updater startup.
    let (_empty_tmp, empty_paths, empty_db, empty_store) = setup_env();
    empty_db
        .record_wiki_ingest(
            "https://example.com/stale",
            "abc",
            None,
            1,
            "dead",
            &["concepts/gone".to_owned()],
            "2026-12-01T00:00:00Z",
        )
        .unwrap();
    let empty_updater = WikiUpdater::spawn(Arc::clone(&empty_store), Arc::clone(&empty_db), empty_paths, llm);
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(empty_db.get_wiki_ingest_ledger("https://example.com/stale", "abc").unwrap().is_none());
    assert!(empty_db.wiki_ingest_backfill_done().unwrap());
    empty_updater.abort_and_shutdown().await;
}

#[tokio::test]
async fn t2_ingest_uploaded_doc_returns_report_and_skips_duplicate_upload() {
    let (tmp, paths, db, store) = setup_env();
    let s1 = json!([src("S1", "corpus://u1")]);
    let b = valid_body("- Fact [S1]", "- 2026-12-20: init");
    let plan = json!({
        "commit_summary": "upload",
        "operations": [upsert_op("concepts/upload-doc", "concept", "Upload", s1, json!([]), b)]
    });
    let (base_url, calls) = spawn_mock_llm(vec![plan]).await;
    let llm = LlmClient::new(base_url, "k", "m").expect("llm");
    let updater = WikiUpdater::spawn(Arc::clone(&store), Arc::clone(&db), paths.clone(), llm.clone());
    let svc = ideadig_core::ColdStartService::new(paths, Arc::clone(&db), llm, Some(updater.clone()), None);

    let f1 = tmp.path().join("note-v1.md");
    let f2 = tmp.path().join("note-renamed.md");
    fs::write(&f1, "# Upload Note\n\nSame body content.\n").unwrap();
    fs::write(&f2, "# Upload Note\n\nSame body content.\n").unwrap();

    let (_row1, rep1) = svc.ingest_uploaded_doc(&f1).await.expect("first upload");
    assert!(!rep1.expect("report 1").skipped);
    let (_row2, rep2) = svc.ingest_uploaded_doc(&f2).await.expect("second upload");
    assert!(rep2.expect("report 2").skipped);
    assert_eq!(calls.lock().unwrap().len(), 1);
    updater.abort_and_shutdown().await;
}

struct KeywordVecEncoder;

impl ideadig_core::TextEncoder for KeywordVecEncoder {
    fn model_id(&self) -> &str {
        "fake-kw-v1"
    }

    fn dim(&self) -> usize {
        4
    }

    fn encode_batch(&self, texts: &[String]) -> Vec<Vec<f32>> {
        texts
            .iter()
            .map(|t| {
                let lower = t.to_lowercase();
                if lower.contains("crosslang") || lower.contains("跨语言") {
                    vec![1.0, 0.0, 0.0, 0.0]
                } else if lower.contains("vec2") {
                    vec![0.9, 0.1, 0.0, 0.0]
                } else if lower.contains("vec_only") {
                    vec![0.8, 0.2, 0.0, 0.0]
                } else {
                    vec![0.0, 0.0, 0.0, 1.0]
                }
            })
            .collect()
    }
}

fn seed_raw_page(store: &WikiStore, slug: &str, page_type: &str, title: &str, body_fact: &str) {
    let dir = slug.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
    if !dir.is_empty() {
        fs::create_dir_all(store.wiki_root().join(dir)).expect("create page dir");
    }
    let raw = format!(
        "---\nid: {slug}\ntype: {page_type}\ntitle: \"{title}\"\ndirections: []\nconfidence: 0.7\nupdated_at: 2026-12-01T00:00:00Z\nmethodologies_applied: []\nsources:\n- ref_id: S1\n  kind: rss\n  title: Seed\n  locator: https://example.com/{slug}\n  captured_at: 2026-12-01T00:00:00Z\nlinks: []\n---\n\n{}",
        valid_body(&format!("- {body_fact} [S1]"), "- 2026-12-01: init")
    );
    fs::write(store.wiki_root().join(format!("{slug}.md")), raw).expect("write page");
}

#[tokio::test]
async fn t3_hybrid_recall_interleaves_vector_and_bm25_top8_and_budgets() {
    let (_tmp, paths, db, store) = setup_env();
    let long_fact = "长文本".repeat(1600); // > 4000 chars
    // Vector-only cross-language hit (English query "crosslang" won't BM25-match Chinese).
    seed_raw_page(&store, "concepts/zh-crosslang-hit", "concept", "跨语言旧页", &long_fact);
    // Vector hit #2.
    seed_raw_page(&store, "concepts/vec-second", "concept", "vec2 second", &long_fact);
    // BM25-only hits + extra pages so total > 8.
    for i in 0..8 {
        seed_raw_page(
            &store,
            &format!("concepts/bm25-hit-{i}"),
            "concept",
            &format!("BM25 uniqueterm {i}"),
            &long_fact,
        );
    }
    // Vector-only lower-ranked pages.
    for i in 0..3 {
        seed_raw_page(
            &store,
            &format!("concepts/vec-extra-{i}"),
            "concept",
            &format!("vec_only_{i}"),
            "extra",
        );
    }
    store.engine().rebuild_index(store.wiki_name()).expect("rebuild");

    let plan = json!({
        "commit_summary": "recall test",
        "operations": [upsert_op(
            "concepts/new-recall-check",
            "concept",
            "Recall Check",
            json!([src("S1", "https://example.com/q")]),
            json!([]),
            valid_body("- F [S1]", "- 2026-12-20: init"),
        )]
    });
    let (base_url, calls) = spawn_mock_llm(vec![plan]).await;
    let llm = LlmClient::new(base_url, "k", "m").expect("llm");
    let enc: Arc<dyn ideadig_core::TextEncoder> = Arc::new(KeywordVecEncoder);
    let updater = WikiUpdater::spawn_with_encoder(Arc::clone(&store), db, paths, llm, Some(enc));
    assert_eq!(Arc::strong_count(&store), 2, "WikiUpdater handle must NOT hold Arc<WikiStore>");

    let mut job = make_job_full(
        WikiTriggerKind::ExternalBookmark,
        "q1",
        "https://example.com/q",
        "crosslang query",
        "crosslang body",
        None,
        None,
    );
    job.hint_query = Some("uniqueterm".to_owned());
    updater.enqueue(job).await.expect("enqueue");

    let req_body: Value = serde_json::from_str(&calls.lock().unwrap()[0]).expect("json req");
    let sys = req_body["messages"][0]["content"].as_str().unwrap();
    let user = req_body["messages"][1]["content"].as_str().unwrap();
    assert!(sys.contains("至多 8 篇"));
    assert!(sys.contains("可归并严禁新建"));
    assert!(sys.contains("max_new_pages"));
    assert!(user.contains("\"max_new_pages\": 1"));

    let cat_pos = user.find("<wiki_page_catalog>").expect("catalog tag");
    let rel_pos = user.find("<related_wiki_pages>").expect("related tag");
    assert!(cat_pos < rel_pos, "<wiki_page_catalog> must precede <related_wiki_pages>");

    let rel_end = user.find("</related_wiki_pages>").expect("related close");
    let rel_json_str = user[rel_pos + "<related_wiki_pages>".len()..rel_end].trim();
    let rel_pages: Vec<Value> = serde_json::from_str(rel_json_str).expect("related json");
    assert_eq!(rel_pages.len(), 8, "must cap at 8 unique pages");
    // Interleaving: v1 (zh-crosslang-hit), b1 (bm25-hit-*), v2 (vec-second), ...
    assert_eq!(rel_pages[0]["slug"].as_str(), Some("concepts/zh-crosslang-hit"));
    assert!(rel_pages[1]["slug"].as_str().unwrap().starts_with("concepts/bm25-hit-"));
    assert_eq!(rel_pages[2]["slug"].as_str(), Some("concepts/vec-second"));
    // First 2 pages use 3500-char budget; 3rd uses 1500-char budget.
    assert!(rel_pages[0]["body_md"].as_str().unwrap().chars().count() > 3000);
    assert!(rel_pages[1]["body_md"].as_str().unwrap().chars().count() > 3000);
    assert!(rel_pages[2]["body_md"].as_str().unwrap().chars().count() < 2000);
    updater.abort_and_shutdown().await;
}

#[tokio::test]
async fn t3_catalog_400_full_401_truncates_to_300_and_lexical_fallback() {
    let (_tmp, paths, db, store) = setup_env();
    fs::create_dir_all(store.wiki_root().join("concepts")).unwrap();
    for i in 0..400 {
        let slug = format!("concepts/p-{i:03}");
        let extra = if i == 399 { " uniquelexicaltoken" } else { "" };
        let raw = format!(
            "---\nid: {slug}\ntype: concept\ntitle: \"Title {i}{extra} | line\\nbreak\"\ndirections: []\nconfidence: 0.7\nupdated_at: 2026-12-01T00:00:00Z\nmethodologies_applied: []\nsources: []\nlinks: []\n---\n\n{}",
            valid_body("- F", "- 2026-12-01: init")
        );
        fs::write(store.wiki_root().join(format!("{slug}.md")), raw).unwrap();
    }
    store.engine().rebuild_index(store.wiki_name()).expect("rebuild 400");

    let plan = json!({
        "commit_summary": "cat",
        "operations": [upsert_op(
            "concepts/cat-new",
            "concept",
            "Cat New",
            json!([src("S1", "https://example.com/c1")]),
            json!([]),
            valid_body("- F [S1]", "- 2026-12-20: init"),
        )]
    });
    let plan2 = json!({
        "commit_summary": "cat2",
        "operations": [upsert_op(
            "concepts/cat-new-2",
            "concept",
            "Cat New 2",
            json!([src("S1", "https://example.com/c2")]),
            json!([]),
            valid_body("- F [S1]", "- 2026-12-20: init"),
        )]
    });
    let (base_url, calls) = spawn_mock_llm(vec![plan, plan2]).await;
    let llm = LlmClient::new(base_url, "k", "m").expect("llm");
    let updater = WikiUpdater::spawn(Arc::clone(&store), db, paths, llm);

    // 400 pages -> full 400 lines, pipe & newline cleaned.
    updater.enqueue(make_job_full(WikiTriggerKind::ExternalBookmark, "c1", "https://example.com/c1", "Title", "body", None, None)).await.expect("400");
    let req400: Value = serde_json::from_str(&calls.lock().unwrap()[0]).unwrap();
    let u400 = req400["messages"][1]["content"].as_str().unwrap();
    let c400 = u400
        .split("<wiki_page_catalog>")
        .nth(1)
        .unwrap()
        .split("</wiki_page_catalog>")
        .next()
        .unwrap()
        .trim();
    assert_eq!(c400.lines().count(), 400);
    assert!(c400.lines().next().unwrap().starts_with("concepts/p-000 | concept | "));
    assert_eq!(c400.lines().next().unwrap().matches('|').count(), 2, "title pipe must be replaced");

    // Now 401 pages (400 + concepts/cat-new) -> truncated to 300 sorted by slug asc.
    updater.enqueue(make_job_full(WikiTriggerKind::ExternalBookmark, "c2", "https://example.com/c2", "Title uniquelexicaltoken", "body", None, None)).await.expect("401");
    let req401: Value = serde_json::from_str(&calls.lock().unwrap()[1]).unwrap();
    let u401 = req401["messages"][1]["content"].as_str().unwrap();
    let c401 = u401
        .split("<wiki_page_catalog>")
        .nth(1)
        .unwrap()
        .split("</wiki_page_catalog>")
        .next()
        .unwrap()
        .trim();
    let lines: Vec<&str> = c401.lines().collect();
    assert_eq!(lines.len(), 300);
    assert!(lines.iter().any(|l| l.starts_with("concepts/p-399 |")), "lexical overlap hit must be kept");
    let slugs: Vec<&str> = lines.iter().map(|l| l.split(" | ").next().unwrap()).collect();
    let mut sorted = slugs.clone();
    sorted.sort();
    assert_eq!(slugs, sorted, "catalog must be sorted by slug asc");
    updater.abort_and_shutdown().await;
}

#[tokio::test]
async fn t3_embedding_db_error_degrades_gracefully_to_bm25_and_p08_prompt_has_repair_rules() {
    let (_tmp, paths, db, store) = setup_env();
    seed_raw_page(&store, "concepts/fallback-hit", "concept", "AlphaFallback", "AlphaFallback body");
    store.engine().rebuild_index(store.wiki_name()).expect("rebuild");

    // Drop text_embeddings table to force embed_title_body_cached Err.
    let conn = rusqlite::Connection::open(paths.db_path()).expect("open raw");
    conn.execute("DROP TABLE text_embeddings", []).expect("drop text_embeddings");
    drop(conn);

    let bad = json!({ "commit_summary": "bad", "operations": [] });
    let ok = json!({
        "commit_summary": "ok",
        "operations": [upsert_op(
            "concepts/fallback-new",
            "concept",
            "Fallback New",
            json!([src("S1", "https://example.com/fb")]),
            json!([]),
            valid_body("- F [S1]", "- 2026-12-20: init"),
        )]
    });
    let (base_url, calls) = spawn_mock_llm(vec![bad, ok]).await;
    let llm = LlmClient::new(base_url, "k", "m").expect("llm");
    let enc: Arc<dyn ideadig_core::TextEncoder> = Arc::new(KeywordVecEncoder);
    let updater = WikiUpdater::spawn_with_encoder(Arc::clone(&store), db, paths, llm, Some(enc));

    let rep = updater
        .enqueue(make_job_full(
            WikiTriggerKind::ExternalBookmark,
            "fb1",
            "https://example.com/fb",
            "AlphaFallback",
            "content",
            None,
            None,
        ))
        .await
        .expect("must degrade gracefully when embedding cache DB fails");
    assert!(rep.repaired_via_p08);
    let p07_req: Value = serde_json::from_str(&calls.lock().unwrap()[0]).unwrap();
    assert!(p07_req["messages"][1]["content"].as_str().unwrap().contains("concepts/fallback-hit"));
    let p08_req: Value = serde_json::from_str(&calls.lock().unwrap()[1]).unwrap();
    let p08_sys = p08_req["messages"][0]["content"].as_str().unwrap();
    assert!(p08_sys.contains("新建页面超限或同批近义"));
    assert!(p08_sys.contains("同一 slug 出现多个操作"));
    assert!(p08_sys.contains("slug 目录与 type 不符"));
    assert!(p08_sys.contains("ref_id 改指其他来源"));
    updater.abort_and_shutdown().await;
}

#[tokio::test]
async fn s3_s4_s5_s8_review_regressions() {
    let (_tmp, paths, db, store) = setup_env();
    // Seed a valid page NOT recalled by BM25 for unrelated query ("zzqnomatch"), and a misplaced page.
    seed_raw_page(&store, "concepts/catalog-only", "concept", "HiddenAlpha", "HiddenAlpha fact");
    seed_raw_page(&store, "claims/misplaced-as-claim", "concept", "WrongDir", "WrongDir fact");
    seed_raw_page(&store, "concepts/list-dedup", "concept", "ListDedupTarget", "Shared bullet");
    store.engine().rebuild_index(store.wiki_name()).expect("rebuild");

    // S3: catalog-only upsert fails into P08; P08 returning append succeeds.
    let s3_bad = json!({
        "commit_summary": "bad upsert catalog-only",
        "operations": [upsert_op(
            "concepts/catalog-only",
            "concept",
            "HiddenAlpha",
            json!([src("S1", "https://example.com/concepts/catalog-only")]),
            json!([]),
            valid_body("- Overwritten [S1]", "- 2026-12-20: bad"),
        )]
    });
    let s3_fixed = json!({
        "commit_summary": "append catalog-only",
        "operations": [{
            "action": "append",
            "slug": "concepts/catalog-only",
            "add_sources": [src("S2", "https://example.com/s3-new")],
            "append_sections": { "fact": ["- Added via append [S2]"] }
        }]
    });
    // S4: new page upsert with missing/blank ref_id must NOT be silently stripped to sources: [].
    let s4_bad = json!({
        "commit_summary": "blank ref_id",
        "operations": [upsert_op(
            "concepts/s4-page",
            "concept",
            "S4 Page",
            json!([{ "kind": "rss", "title": "Bad", "locator": "https://example.com/s4", "captured_at": "2026-12-20T00:00:00Z" }]),
            json!([]),
            valid_body("- No cite", "- 2026-12-20: bad"),
        )]
    });
    // S5: upsert changing type from `concept` -> `claim` must NOT bypass existing misplaced disk page.
    let s5_bad = json!({
        "commit_summary": "bypass dir by changing type",
        "operations": [upsert_op(
            "claims/misplaced-as-claim",
            "claim",
            "WrongDir",
            json!([src("S1", "https://example.com/claims/misplaced-as-claim")]),
            json!([]),
            valid_body("- Bypass [S1]", "- 2026-12-20: bad"),
        )]
    });
    // S8: `+ ` and `1. ` bullets deduplicate against existing `- ` bullet and merge `[S2]`/`[S3]`.
    let s8_append = json!({
        "commit_summary": "s8 list dedup",
        "operations": [{
            "action": "append",
            "slug": "concepts/list-dedup",
            "add_sources": [
                src("S2", "https://example.com/s8-plus"),
                src("S3", "https://example.com/s8-num")
            ],
            "append_sections": {
                "fact": ["+ Shared bullet [S2]", "1. Shared bullet [S3]", "-5% delta [S2]", "+5% delta [S3]"]
            }
        }]
    });

    let (base_url, calls) = spawn_mock_llm(vec![
        s3_bad,
        s3_fixed,
        s4_bad.clone(),
        s4_bad,
        s5_bad.clone(),
        s5_bad,
        s8_append,
    ])
    .await;
    let llm = LlmClient::new(base_url, "k", "m").expect("llm");
    let updater = WikiUpdater::spawn(Arc::clone(&store), db, paths, llm);

    // S3
    let r_s3 = updater
        .enqueue(make_job_full(WikiTriggerKind::ExternalBookmark, "s3", "https://example.com/s3-new", "zzqnomatch", "zzqnomatch", None, None))
        .await
        .expect("S3 P08 repair to append must succeed");
    assert!(r_s3.repaired_via_p08);
    let p08_s3 = calls.lock().unwrap()[1].clone();
    assert!(p08_s3.contains("catalog-only") && p08_s3.contains("append"));
    let s3_raw = store.read_raw("concepts/catalog-only").unwrap();
    assert!(s3_raw.contains("HiddenAlpha fact") && s3_raw.contains("Added via append [S2]"));

    // S4
    let err_s4 = updater
        .enqueue(make_job_full(WikiTriggerKind::ExternalBookmark, "s4", "https://example.com/s4", "S4", "s4 body", None, None))
        .await
        .expect_err("S4 missing ref_id must fail");
    assert!(err_s4.to_string().contains("ref_id"), "got: {err_s4}");
    assert!(!store.wiki_root().join("concepts/s4-page.md").exists());

    // S5
    let err_s5 = updater
        .enqueue(make_job_full(WikiTriggerKind::ExternalBookmark, "s5", "https://example.com/s5", "WrongDir", "s5 body", None, None))
        .await
        .expect_err("S5 type-flip bypass on misplaced disk page must fail");
    assert!(err_s5.to_string().contains("整理重复"), "got: {err_s5}");

    // S8
    let mut s8_job = make_job_full(WikiTriggerKind::ExternalBookmark, "s8", "https://example.com/s8", "ListDedupTarget", "ListDedupTarget", None, None);
    s8_job.hint_query = Some("ListDedupTarget".to_owned());
    updater.enqueue(s8_job).await.expect("S8 append");
    let s8_raw = store.read_raw("concepts/list-dedup").unwrap();
    assert_eq!(s8_raw.matches("Shared bullet").count(), 1, "got: {s8_raw}");
    assert!(s8_raw.contains("- Shared bullet [S1] [S2] [S3]"), "got: {s8_raw}");
    assert!(s8_raw.contains("-5% delta") && s8_raw.contains("+5% delta"), "signed numbers stay distinct");
    updater.abort_and_shutdown().await;
}
