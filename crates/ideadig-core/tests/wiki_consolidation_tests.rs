//! Integration tests for two-phase Wiki consolidation scan, apply, reference rewrite, and rollback.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};

use axum::routing::post;
use axum::{Json, Router};
use ideadig_core::{
    AppPaths, Database, EMPTY_STANCE_PLACEHOLDER, LlmClient, NewProfileSuggestion,
    SECTION_AI_INFERENCE, SECTION_EVOLUTION, SECTION_EXT_VIEW, SECTION_FACT, SECTION_MY_STANCE,
    TextEncoder, WikiConsolidationPlan, WikiEvolveJob, WikiMergeReason, WikiRepairKind,
    WikiSemanticStatus, WikiSourcePayload, WikiStore, WikiTriggerKind, WikiUpdater,
    ensure_default_configs,
};
use serde_json::{Value, json};
use tokio::net::TcpListener;

fn setup_env() -> (tempfile::TempDir, AppPaths, Arc<Database>, Arc<WikiStore>) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths::new(tmp.path().to_path_buf());
    ensure_default_configs(&paths).expect("configs");
    let db = Arc::new(Database::open(&paths.db_path()).expect("db"));
    let store = Arc::new(WikiStore::open(&paths).expect("store"));
    (tmp, paths, db, store)
}

fn write_and_commit_page(store: &WikiStore, slug: &str, content: &str) {
    let full = store.wiki_root().join(format!("{slug}.md"));
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).expect("mkdir");
    }
    fs::write(&full, content).expect("write page");
    let rel = full.strip_prefix(store.repo_root()).expect("rel");
    let repo = git2::Repository::open(store.repo_root()).expect("open repo");
    let mut index = repo.index().expect("index");
    index.add_path(rel).expect("add path");
    index.write().expect("write index");
    let tree_id = index.write_tree().expect("write tree");
    let tree = repo.find_tree(tree_id).expect("tree");
    let sig = git2::Signature::now("test", "test@local").expect("sig");
    let parent_commit = repo.head().ok().and_then(|h| h.peel_to_commit().ok());
    if let Some(parent) = parent_commit {
        repo.commit(Some("HEAD"), &sig, &sig, &format!("seed {slug}"), &tree, &[&parent])
            .expect("commit");
    } else {
        repo.commit(Some("HEAD"), &sig, &sig, &format!("seed {slug}"), &tree, &[])
            .expect("init commit");
    }
}

fn head_oid(store: &WikiStore) -> String {
    let repo = git2::Repository::open(store.repo_root()).expect("repo");
    repo.head().unwrap().target().unwrap().to_string()
}

fn page_md(
    slug: &str,
    page_type: &str,
    title: &str,
    sources_yaml: &str,
    links_yaml: &str,
    fact: &str,
    ext: &str,
    stance: &str,
    inf: &str,
    evo: &str,
) -> String {
    let links_block = if links_yaml.trim() == "[]" {
        "links: []\n".to_owned()
    } else {
        format!("links:\n{links_yaml}")
    };
    format!(
        "---\n\
         id: {slug}\n\
         type: {page_type}\n\
         title: \"{title}\"\n\
         directions:\n\
         - dir_test\n\
         confidence: 0.8\n\
         updated_at: 2026-12-01T00:00:00Z\n\
         methodologies_applied:\n\
         - 第一性原理\n\
         sources:\n{sources_yaml}\
         {links_block}\
         ---\n\n\
         {SECTION_FACT}\n{fact}\n\n\
         {SECTION_EXT_VIEW}\n{ext}\n\n\
         {SECTION_MY_STANCE}\n{stance}\n\n\
         {SECTION_AI_INFERENCE}\n{inf}\n\n\
         {SECTION_EVOLUTION}\n{evo}\n"
    )
}

fn src_yaml(ref_id: &str, locator: &str) -> String {
    format!(
        "- ref_id: {ref_id}\n  kind: rss\n  title: \"Src {ref_id}\"\n  locator: {locator}\n  captured_at: 2026-12-01T00:00:00Z\n"
    )
}

async fn spawn_mock_llm(responses: Vec<Option<Value>>) -> (String, Arc<Mutex<Vec<String>>>) {
    let queue = Arc::new(Mutex::new(std::collections::VecDeque::from(responses)));
    let calls = Arc::new(Mutex::new(Vec::<String>::new()));
    let q_srv = Arc::clone(&queue);
    let c_srv = Arc::clone(&calls);

    let app = Router::new().route(
        "/chat/completions",
        post(move |Json(body): Json<Value>| {
            let q = Arc::clone(&q_srv);
            let c = Arc::clone(&c_srv);
            async move {
                c.lock().unwrap().push(body.to_string());
                match q.lock().unwrap().pop_front() {
                    Some(Some(val)) => (
                        axum::http::StatusCode::OK,
                        Json(json!({ "choices": [{ "message": { "content": val.to_string() } }] })),
                    ),
                    _ => (
                        axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({ "error": { "message": "mock failure" } })),
                    ),
                }
            }
        }),
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve");
    });
    (format!("http://{addr}"), calls)
}

struct GroupVecEncoder;

impl TextEncoder for GroupVecEncoder {
    fn model_id(&self) -> &str {
        "group-enc-v1"
    }

    fn dim(&self) -> usize {
        4
    }

    fn encode_batch(&self, texts: &[String]) -> Vec<Vec<f32>> {
        texts
            .iter()
            .map(|t| {
                if t.contains("CLUSTER_A") {
                    vec![1.0, 0.0, 0.0, 0.0]
                } else if t.contains("CLUSTER_B") {
                    vec![0.0, 1.0, 0.0, 0.0]
                } else if t.contains("BIGCLUSTER") {
                    vec![0.0, 0.0, 1.0, 0.0]
                } else {
                    vec![0.0, 0.0, 0.0, 1.0]
                }
            })
            .collect()
    }
}

fn read_bytes(path: &Path) -> Vec<u8> {
    fs::read(path).expect("read bytes")
}

#[tokio::test]
async fn scan_is_readonly_and_covers_repairs_collisions_cluster_cap_and_canonical_tiebreak() {
    let (_tmp, paths, db, store) = setup_env();
    // 1. Misplaced page -> move_slug to claims/solo-moved
    write_and_commit_page(
        &store,
        "solo-moved",
        &page_md("solo-moved", "claim", "Solo", &src_yaml("S1", "https://e.com/solo"), "[]\n", "- f [S1]", "- e [S1]", EMPTY_STANCE_PLACEHOLDER, "- i", "- 2026-12-01: init"),
    );
    // 2. Same-type collision: bad/col -> claims/col (which exists!)
    write_and_commit_page(
        &store,
        "claims/col",
        &page_md("claims/col", "claim", "Col Keep", &src_yaml("S1", "https://e.com/col1"), "[]\n", "- f [S1]", "- e [S1]", EMPTY_STANCE_PLACEHOLDER, "- i", "- 2026-12-01: init"),
    );
    write_and_commit_page(
        &store,
        "col",
        &page_md("col", "claim", "Col Old", &src_yaml("S1", "https://e.com/col2"), "[]\n", "- f [S1]", "- e [S1]", EMPTY_STANCE_PLACEHOLDER, "- i", "- 2026-12-01: init"),
    );
    // 3. Cross-type collision: digest at concept/xt -> skipped
    write_and_commit_page(
        &store,
        "digests/xt",
        &page_md("digests/xt", "digest", "XT Digest", &src_yaml("S1", "https://e.com/xt1"), "[]\n", "- f [S1]", "- e [S1]", EMPTY_STANCE_PLACEHOLDER, "- i", "- 2026-12-01: init"),
    );
    write_and_commit_page(
        &store,
        "concepts/xt",
        &page_md("concepts/xt", "concept", "XT Concept", &src_yaml("S1", "https://e.com/xt2"), "[]\n", "- f [S1]", "- e [S1]", EMPTY_STANCE_PLACEHOLDER, "- i", "- 2026-12-01: init"),
    );
    write_and_commit_page(
        &store,
        "xt",
        &page_md("xt", "digest", "XT Misplaced", &src_yaml("S1", "https://e.com/xt3"), "[]\n", "- f [S1]", "- e [S1]", EMPTY_STANCE_PLACEHOLDER, "- i", "- 2026-12-01: init"),
    );
    // 4. Two misplaced pages pointing to non-existent concepts/twin -> only smallest slug moves
    write_and_commit_page(
        &store,
        "alpha/twin",
        &page_md("alpha/twin", "concept", "Twin A", &src_yaml("S1", "https://e.com/t1"), "[]\n", "- f [S1]", "- e [S1]", EMPTY_STANCE_PLACEHOLDER, "- i", "- 2026-12-01: init"),
    );
    write_and_commit_page(
        &store,
        "beta/twin",
        &page_md("beta/twin", "concept", "Twin B", &src_yaml("S1", "https://e.com/t2"), "[]\n", "- f [S1]", "- e [S1]", EMPTY_STANCE_PLACEHOLDER, "- i", "- 2026-12-01: init"),
    );
    // 5. Related block + duplicate locator page
    write_and_commit_page(
        &store,
        "concepts/messy",
        &page_md(
            "concepts/messy",
            "concept",
            "Messy",
            &format!("{}{}", src_yaml("S1", "https://e.com/dup?utm_source=a"), src_yaml("S2", "https://e.com/dup/")),
            "[]\n",
            "- f [S1] [S2]",
            "- e [S1]",
            EMPTY_STANCE_PLACEHOLDER,
            "- i",
            "- 2026-12-01: init\n\n### 关联页面\n- [[concepts/xt]]\n\n- 2026-12-02: after",
        ),
    );
    // 6. Semantic cluster A: one claim (cross-type must NOT group) + 2 concepts (more sources wins canonical)
    write_and_commit_page(
        &store,
        "concepts/a-one",
        &page_md("concepts/a-one", "concept", "CLUSTER_A one", &src_yaml("S1", "https://e.com/a1"), "[]\n", "- f [S1]", "- e [S1]", EMPTY_STANCE_PLACEHOLDER, "- i", "- 2026-12-01: init"),
    );
    write_and_commit_page(
        &store,
        "concepts/a-two",
        &page_md("concepts/a-two", "concept", "CLUSTER_A two", &format!("{}{}", src_yaml("S1", "https://e.com/a2"), src_yaml("S2", "https://e.com/a3")), "[]\n", "- f [S1]", "- e [S2]", EMPTY_STANCE_PLACEHOLDER, "- i", "- 2026-12-01: init"),
    );
    write_and_commit_page(
        &store,
        "claims/a-cross-type",
        &page_md("claims/a-cross-type", "claim", "CLUSTER_A claim", &src_yaml("S1", "https://e.com/a4"), "[]\n", "- f [S1]", "- e [S1]", EMPTY_STANCE_PLACEHOLDER, "- i", "- 2026-12-01: init"),
    );
    // 7. Big cluster of 10 concepts -> must be split at max 8 per P29 cluster!
    for i in 0..10 {
        write_and_commit_page(
            &store,
            &format!("concepts/big-{i:02}"),
            &page_md(&format!("concepts/big-{i:02}"), "concept", &format!("BIGCLUSTER {i}"), &src_yaml("S1", &format!("https://e.com/big{i}")), "[]\n", "- f [S1]", "- e [S1]", EMPTY_STANCE_PLACEHOLDER, "- i", "- 2026-12-01: init"),
        );
    }
    store.engine().rebuild_index(store.wiki_name()).expect("rebuild");
    let head_before = head_oid(&store);
    let messy_before = read_bytes(&store.wiki_root().join("concepts/messy.md"));

    let p29_a = json!({
        "groups": [{ "slugs": ["concepts/a-one", "concepts/a-two"], "rationale": "same concept", "preview_summary": "merged A" }]
    });
    let p29_big_ok = json!({ "groups": [] });
    let (base_url, calls) = spawn_mock_llm(vec![Some(p29_a), Some(p29_big_ok.clone()), Some(p29_big_ok)]).await;
    let llm = LlmClient::new(base_url, "k", "m").expect("llm");
    let enc: Arc<dyn TextEncoder> = Arc::new(GroupVecEncoder);
    let updater = WikiUpdater::spawn_with_encoder(Arc::clone(&store), Arc::clone(&db), paths, llm, Some(enc));

    let plan = updater.scan_consolidation(&store, &db).await.expect("scan");
    assert_eq!(plan.semantic_status, WikiSemanticStatus::Complete);
    assert_eq!(head_oid(&store), head_before, "scan must not commit");
    assert_eq!(read_bytes(&store.wiki_root().join("concepts/messy.md")), messy_before, "scan must not edit files");

    // Verify repairs
    let has_repair = |k: WikiRepairKind, s: &str| plan.structural_repairs.iter().any(|r| r.kind == k && r.slug == s);
    assert!(has_repair(WikiRepairKind::MoveSlug, "solo-moved"));
    assert!(has_repair(WikiRepairKind::MoveSlug, "alpha/twin"));
    assert!(!has_repair(WikiRepairKind::MoveSlug, "beta/twin"));
    assert!(!has_repair(WikiRepairKind::MoveSlug, "xt"), "cross-type target must be skipped");
    assert!(has_repair(WikiRepairKind::RelatedBlock, "concepts/messy"));
    assert!(has_repair(WikiRepairKind::DuplicateLocator, "concepts/messy"));

    // Verify collision group + semantic group (a-two wins because 2 sources > 1)
    let col = plan.merge_groups.iter().find(|g| g.reason == WikiMergeReason::SlugCollision).expect("collision");
    assert_eq!(col.canonical_slug, "claims/col");
    assert_eq!(col.merge_slugs, vec!["col"]);
    let sem = plan.merge_groups.iter().find(|g| g.reason == WikiMergeReason::Semantic).expect("semantic");
    assert_eq!(sem.canonical_slug, "concepts/a-two");
    assert_eq!(sem.merge_slugs, vec!["concepts/a-one"]);

    // Verify 10-page cluster capped at <= 8 pages per P29 call
    let reqs = calls.lock().unwrap().clone();
    assert_eq!(reqs.len(), 3, "big(8) + big(2) + clusterA(2) = 3 P29 calls");
    for r in &reqs {
        let count = r.matches("concepts/big-").count();
        assert!(count <= 8, "cluster exceeded 8 pages: {count}");
    }
    updater.abort_and_shutdown().await;
}

#[tokio::test]
async fn scan_degrades_on_missing_encoder_and_partial_llm_failure() {
    let (_tmp, paths, db, store) = setup_env();
    write_and_commit_page(
        &store,
        "solo",
        &page_md("solo", "concept", "Solo", &src_yaml("S1", "https://e.com/s"), "[]\n", "- f [S1]", "- e [S1]", EMPTY_STANCE_PLACEHOLDER, "- i", "- 2026-12-01: init"),
    );
    write_and_commit_page(&store, "concepts/a1", &page_md("concepts/a1", "concept", "CLUSTER_A 1", &src_yaml("S1", "https://e.com/a1"), "[]\n", "- CLUSTER_A f [S1]", "- e [S1]", EMPTY_STANCE_PLACEHOLDER, "- i", "- 2026-12-01: init"));
    write_and_commit_page(&store, "concepts/a2", &page_md("concepts/a2", "concept", "CLUSTER_A 2", &src_yaml("S1", "https://e.com/a2"), "[]\n", "- CLUSTER_A f [S1]", "- e [S1]", EMPTY_STANCE_PLACEHOLDER, "- i", "- 2026-12-01: init"));
    write_and_commit_page(&store, "concepts/b1", &page_md("concepts/b1", "concept", "CLUSTER_B 1", &src_yaml("S1", "https://e.com/b1"), "[]\n", "- CLUSTER_B f [S1]", "- e [S1]", EMPTY_STANCE_PLACEHOLDER, "- i", "- 2026-12-01: init"));
    write_and_commit_page(&store, "concepts/b2", &page_md("concepts/b2", "concept", "CLUSTER_B 2", &src_yaml("S1", "https://e.com/b2"), "[]\n", "- CLUSTER_B f [S1]", "- e [S1]", EMPTY_STANCE_PLACEHOLDER, "- i", "- 2026-12-01: init"));
    store.engine().rebuild_index(store.wiki_name()).expect("rebuild");

    let (base_url, _) = spawn_mock_llm(vec![
        Some(json!({ "groups": [{ "slugs": ["concepts/a1", "concepts/a2"], "rationale": "ok", "preview_summary": "A" }] })),
        None, // cluster B fails
    ]).await;
    let llm = LlmClient::new(base_url, "k", "m").expect("llm");

    let no_enc = WikiUpdater::spawn(Arc::clone(&store), Arc::clone(&db), paths.clone(), llm.clone());
    let p_no_enc = no_enc.scan_consolidation(&store, &db).await.expect("scan no enc");
    assert_eq!(p_no_enc.semantic_status, WikiSemanticStatus::EmbedderUnavailable);
    assert_eq!(p_no_enc.structural_repairs.len(), 1);
    no_enc.abort_and_shutdown().await;

    let enc: Arc<dyn TextEncoder> = Arc::new(GroupVecEncoder);
    let with_enc = WikiUpdater::spawn_with_encoder(Arc::clone(&store), Arc::clone(&db), paths, llm, Some(enc));
    let p_llm_fail = with_enc.scan_consolidation(&store, &db).await.expect("scan partial fail");
    assert_eq!(p_llm_fail.semantic_status, WikiSemanticStatus::LlmFailed);
    assert_eq!(p_llm_fail.structural_repairs.len(), 1);
    assert_eq!(p_llm_fail.merge_groups.len(), 1, "successful cluster A must be kept");
    with_enc.abort_and_shutdown().await;
}

#[tokio::test]
async fn apply_merges_losslessly_sorts_evolution_preserves_stances_and_drops_dangling_cites() {
    let (_tmp, paths, db, store) = setup_env();
    write_and_commit_page(
        &store,
        "claims/keep",
        &page_md(
            "claims/keep",
            "claim",
            "Keep Claim",
            &src_yaml("S1", "https://e.com/shared"),
            "- target: concepts/ext1\n  relation: supports\n",
            "- Shared fact [S1]\n- Keep fact [S1]",
            "- Keep ext [S1]",
            "- My first stance [S1]",
            "- Keep inf",
            "- Undated intro\n- 2026-12-05: Keep update\n\n### 关联页面\n- [[concepts/rel-keep]]",
        ),
    );
    write_and_commit_page(
        &store,
        "claims/drop",
        &page_md(
            "claims/drop",
            "claim",
            "Drop Claim",
            &format!("{}{}", src_yaml("S1", "https://e.com/shared?utm_source=x"), src_yaml("S2", "https://e.com/unique")),
            "- target: concepts/ext2\n  relation: builds_on\n",
            "- Shared fact [S1]\n- Drop fact [S2] and dangling [S9]",
            "- Drop ext [S2]",
            "- My second stance [S2]",
            "- Drop inf",
            "- 2026-12-01: Earlier drop event\n  indented detail\n\n### 关联页面\n- [[concepts/rel-drop]]",
        ),
    );
    store.engine().rebuild_index(store.wiki_name()).expect("rebuild");

    let (base_url, _) = spawn_mock_llm(vec![
        Some(json!({ "groups": [{ "slugs": ["claims/keep", "claims/drop"], "rationale": "same", "preview_summary": "merged" }] })),
    ]).await;
    let llm = LlmClient::new(base_url, "k", "m").expect("llm");
    let enc: Arc<dyn TextEncoder> = Arc::new(GroupVecEncoder);
    // Give both identical vectors via GroupVecEncoder? Use titles containing CLUSTER_A!
    let mut plan = WikiConsolidationPlan {
        page_hashes: BTreeMap::new(),
        structural_repairs: Vec::new(),
        merge_groups: vec![ideadig_core::WikiMergeGroup {
            group_id: "merge:claims/keep".to_owned(),
            reason: WikiMergeReason::Semantic,
            canonical_slug: "claims/keep".to_owned(),
            merge_slugs: vec!["claims/drop".to_owned()],
            rationale: "same".to_owned(),
            preview_summary: "merged".to_owned(),
        }],
        semantic_status: WikiSemanticStatus::Complete,
    };
    for s in ["claims/keep", "claims/drop"] {
        use sha2::{Digest, Sha256};
        let raw = store.read_raw(s).unwrap();
        let mut h = Sha256::new();
        h.update(raw.as_bytes());
        plan.page_hashes.insert(s.to_owned(), hex::encode(h.finalize()));
    }
    // Insert stale vector key for dropped page.
    db.upsert_embeddings_batch("group-enc-v1", &[("wiki:claims/drop".to_owned(), "old".to_owned(), vec![1.0, 0.0, 0.0, 0.0])]).unwrap();

    let updater = WikiUpdater::spawn_with_encoder(Arc::clone(&store), Arc::clone(&db), paths, llm, Some(enc));
    let report = updater.apply_consolidation(plan).await.expect("apply");
    assert!(!report.skipped);
    assert_eq!(report.commit_hash, head_oid(&store));
    assert_eq!(report.commit_summary, "wiki(consolidate): 合并 1 组、修复 0 处");
    assert_eq!(report.touched_slugs, vec!["claims/keep"]);
    assert!(!store.wiki_root().join("claims/drop.md").exists());
    assert!(
        !store
            .search("Drop Claim", None, 5)
            .unwrap()
            .iter()
            .any(|h| h.slug == "claims/drop"),
        "deleted page must not appear in search"
    );
    assert!(db.get_embeddings_batch("group-enc-v1", &["wiki:claims/drop".to_owned()]).unwrap().is_empty(), "old vec deleted");
    assert!(!db.get_embeddings_batch("group-enc-v1", &["wiki:claims/keep".to_owned()]).unwrap().is_empty(), "kept vec refreshed");

    let merged = store.read_raw("claims/keep").expect("read merged");
    assert!(merged.contains("My first stance [S1]"));
    assert!(merged.contains("My second stance [S2]"));
    assert!(!merged.contains(EMPTY_STANCE_PLACEHOLDER));
    assert!(merged.contains("- Drop fact [S2] and dangling"));
    assert!(!merged.contains("[S9]"), "dangling cite must be stripped before merge");
    let pos_undated = merged.find("- Undated intro").unwrap();
    let pos_early = merged.find("- 2026-12-01: Earlier drop event\n  indented detail").unwrap();
    let pos_late = merged.find("- 2026-12-05: Keep update").unwrap();
    let pos_merge_note = merged.find("知识合并：并入 `claims/drop`").unwrap();
    assert!(pos_undated < pos_early && pos_early < pos_late && pos_late < pos_merge_note);
    assert_eq!(merged.matches("### 关联页面").count(), 1);
    assert!(!merged[merged.find(SECTION_EVOLUTION).unwrap()..pos_merge_note].contains("[[concepts/rel-drop]]"));
    assert!(merged.ends_with("### 关联页面\n- [[concepts/ext1]]\n- [[concepts/ext2]]\n- [[concepts/rel-keep]]\n- [[concepts/rel-drop]]\n"));
    updater.abort_and_shutdown().await;
}

#[tokio::test]
async fn apply_rewrites_all_reference_syntaxes_source_refs_chained_rename_and_skips_code_and_untouched() {
    let (_tmp, paths, db, store) = setup_env();
    // Chain: old-a merges into mid-b, mid-b (misplaced concept) moves to concepts/mid-b!
    write_and_commit_page(&store, "old-a", &page_md("old-a", "concept", "Old A", &src_yaml("S1", "https://e.com/a"), "[]\n", "- A [S1]", "- E [S1]", EMPTY_STANCE_PLACEHOLDER, "- I", "- 2026-12-01: a"));
    write_and_commit_page(&store, "mid-b", &page_md("mid-b", "concept", "Mid B", &src_yaml("S1", "https://e.com/b"), "- target: old-a\n  relation: supports\n", "- Self [[old-a|MyLabel]] [S1]", "- E [S1]", EMPTY_STANCE_PLACEHOLDER, "- I", "- 2026-12-02: b"));
    // Referrer uses every supported syntax + code block + inline code.
    let ref_body = concat!(
        "Links: [[old-a]], [[mid-b|Label]], [[pages/old-a.md]], [W:old-a], W:mid-b, [doc](old-a.md#sec).\n",
        "Code: `[[old-a]]` and ``W:mid-b``.\n",
        "```md\n",
        "[[old-a]] W:old-a [x](old-a.md)\n",
        "```\n",
    );
    write_and_commit_page(
        &store,
        "concepts/referrer",
        &page_md(
            "concepts/referrer",
            "concept",
            "Referrer",
            &src_yaml("S1", "https://e.com/ref"),
            "- target: old-a\n  relation: supports\n- target: mid-b\n  relation: supports\n",
            ref_body,
            "- E [S1]",
            EMPTY_STANCE_PLACEHOLDER,
            "- I",
            "- 2026-12-01: ref",
        ),
    );
    write_and_commit_page(&store, "concepts/untouched", &page_md("concepts/untouched", "concept", "Untouched", &src_yaml("S1", "https://e.com/u"), "[]\n", "- U [S1]", "- E [S1]", EMPTY_STANCE_PLACEHOLDER, "- I", "- 2026-12-01: u"));
    let untouched_before = read_bytes(&store.wiki_root().join("concepts/untouched.md"));
    store.engine().rebuild_index(store.wiki_name()).expect("rebuild");

    let sug_id = db.insert_profile_suggestion(&NewProfileSuggestion {
        id: None,
        kind: "stance_add".to_owned(),
        payload_json: "{}".to_owned(),
        source_ref: "old-a".to_owned(),
        created_at: None,
    }).unwrap();

    let (base_url, _) = spawn_mock_llm(vec![]).await;
    let llm = LlmClient::new(base_url, "k", "m").expect("llm");
    let updater = WikiUpdater::spawn(Arc::clone(&store), Arc::clone(&db), paths, llm);
    let mut plan = WikiConsolidationPlan {
        page_hashes: BTreeMap::new(),
        structural_repairs: vec![ideadig_core::WikiStructuralRepair {
            repair_id: "move_slug:mid-b".to_owned(),
            kind: WikiRepairKind::MoveSlug,
            slug: "mid-b".to_owned(),
            target_slug: Some("concepts/mid-b".to_owned()),
        }],
        merge_groups: vec![ideadig_core::WikiMergeGroup {
            group_id: "merge:mid-b".to_owned(),
            reason: WikiMergeReason::Semantic,
            canonical_slug: "mid-b".to_owned(),
            merge_slugs: vec!["old-a".to_owned()],
            rationale: "chain".to_owned(),
            preview_summary: "chain".to_owned(),
        }],
        semantic_status: WikiSemanticStatus::Complete,
    };
    for s in ["old-a", "mid-b"] {
        use sha2::{Digest, Sha256};
        let raw = store.read_raw(s).unwrap();
        let mut h = Sha256::new();
        h.update(raw.as_bytes());
        plan.page_hashes.insert(s.to_owned(), hex::encode(h.finalize()));
    }

    let rep = updater.apply_consolidation(plan).await.expect("chain apply");
    assert_eq!(rep.touched_slugs, vec!["concepts/mid-b"]);
    assert!(!store.wiki_root().join("old-a.md").exists());
    assert!(!store.wiki_root().join("mid-b.md").exists());
    let final_mid = store.read_raw("concepts/mid-b").expect("read mid-b");
    assert!(final_mid.contains("id: concepts/mid-b"));
    assert!(final_mid.contains("- Self MyLabel [S1]"), "self-reference becomes plain label");

    let ref_after = store.read_raw("concepts/referrer").expect("read ref");
    assert!(ref_after.contains("Links: [[concepts/mid-b]], [[concepts/mid-b|Label]], [[pages/concepts/mid-b.md]], [W:concepts/mid-b], W:concepts/mid-b, [doc](concepts/mid-b.md#sec)."));
    assert!(ref_after.contains("Code: `[[old-a]]` and ``W:mid-b``."));
    assert!(ref_after.contains("```md\n[[old-a]] W:old-a [x](old-a.md)\n```"));
    assert_eq!(ref_after.matches("target: concepts/mid-b").count(), 1, "links deduped by (target, relation)");
    assert!(ref_after.contains("updated_at: 2026-12-01T00:00:00Z"), "ref-only page must not bump updated_at");
    assert_eq!(read_bytes(&store.wiki_root().join("concepts/untouched.md")), untouched_before);

    let sugs = db.list_profile_suggestions(None).unwrap();
    let updated_sug = sugs.iter().find(|s| s.id == sug_id).unwrap();
    assert_eq!(updated_sug.source_ref, "concepts/mid-b");
    updater.abort_and_shutdown().await;
}

#[tokio::test]
async fn apply_selection_isolation_and_git_cleanliness_with_subsequent_evolution() {
    let (_tmp, paths, db, store) = setup_env();
    write_and_commit_page(
        &store,
        "concepts/messy",
        &page_md(
            "concepts/messy",
            "concept",
            "Messy",
            &format!("{}{}", src_yaml("S1", "https://e.com/d"), src_yaml("S2", "https://e.com/d?utm_medium=email")),
            "[]\n",
            "- Fact [S2]",
            "- E [S1]",
            EMPTY_STANCE_PLACEHOLDER,
            "- I",
            "- 2026-12-01: init\n\n### 关联页面\n- [[concepts/keep]]\n\n- 2026-12-02: after",
        ),
    );
    write_and_commit_page(&store, "concepts/keep", &page_md("concepts/keep", "concept", "Keep", &src_yaml("S1", "https://e.com/k"), "[]\n", "- K [S1]", "- E [S1]", EMPTY_STANCE_PLACEHOLDER, "- I", "- 2026-12-01: k"));
    write_and_commit_page(&store, "concepts/del", &page_md("concepts/del", "concept", "Del", &src_yaml("S1", "https://e.com/del"), "[]\n", "- D [S1]", "- E [S1]", EMPTY_STANCE_PLACEHOLDER, "- I", "- 2026-12-01: d"));
    store.engine().rebuild_index(store.wiki_name()).expect("rebuild");

    // Stage an unrelated file and leave another unstaged modification.
    let staged_path = store.repo_root().join("unrelated-staged.txt");
    fs::write(&staged_path, "staged").unwrap();
    let repo = git2::Repository::open(store.repo_root()).unwrap();
    let mut index = repo.index().unwrap();
    index.add_path(Path::new("unrelated-staged.txt")).unwrap();
    index.write().unwrap();
    let unstaged_path = store.repo_root().join("unrelated-unstaged.txt");
    fs::write(&unstaged_path, "unstaged").unwrap();

    // 1. Apply ONLY duplicate_locator repair on concepts/messy -> related_block must remain untouched!
    let mut hash_map = BTreeMap::new();
    for s in ["concepts/messy", "concepts/keep", "concepts/del"] {
        use sha2::{Digest, Sha256};
        let raw = store.read_raw(s).unwrap();
        let mut h = Sha256::new();
        h.update(raw.as_bytes());
        hash_map.insert(s.to_owned(), hex::encode(h.finalize()));
    }
    let only_dup_plan = WikiConsolidationPlan {
        page_hashes: hash_map.clone(),
        structural_repairs: vec![ideadig_core::WikiStructuralRepair {
            repair_id: "duplicate_locator:concepts/messy".to_owned(),
            kind: WikiRepairKind::DuplicateLocator,
            slug: "concepts/messy".to_owned(),
            target_slug: None,
        }],
        merge_groups: Vec::new(),
        semantic_status: WikiSemanticStatus::Complete,
    };

    let (base_url, _) = spawn_mock_llm(vec![Some(json!({
        "commit_summary": "follow up evolve",
        "operations": [{
            "action": "append",
            "slug": "concepts/keep",
            "add_sources": [{ "ref_id": "S2", "kind": "rss", "title": "Follow", "locator": "https://e.com/follow", "captured_at": "2026-12-20T00:00:00Z" }],
            "append_sections": { "fact": ["- Follow [S2]"], "evolution_log": ["- 2026-12-20: follow"] }
        }]
    }))]).await;
    let llm = LlmClient::new(base_url, "k", "m").expect("llm");
    let updater = WikiUpdater::spawn(Arc::clone(&store), Arc::clone(&db), paths, llm);

    updater.apply_consolidation(only_dup_plan).await.expect("only dup");
    let messy_after = store.read_raw("concepts/messy").unwrap();
    assert!(messy_after.contains("- Fact [S1]"));
    assert!(!messy_after.contains("ref_id: S2"));
    assert!(messy_after.contains("### 关联页面\n- [[concepts/keep]]\n\n- 2026-12-02: after"), "unselected related_block must NOT change");

    // 2. Now merge concepts/del into concepts/keep and verify git cleanliness + staged preservation.
    let head_before = head_oid(&store);
    let merge_plan = WikiConsolidationPlan {
        page_hashes: hash_map,
        structural_repairs: Vec::new(),
        merge_groups: vec![ideadig_core::WikiMergeGroup {
            group_id: "merge:concepts/keep".to_owned(),
            reason: WikiMergeReason::Semantic,
            canonical_slug: "concepts/keep".to_owned(),
            merge_slugs: vec!["concepts/del".to_owned()],
            rationale: "same".to_owned(),
            preview_summary: "same".to_owned(),
        }],
        semantic_status: WikiSemanticStatus::Complete,
    };
    let rep = updater.apply_consolidation(merge_plan).await.expect("merge");
    let head_after = repo.find_commit(git2::Oid::from_str(&rep.commit_hash).unwrap()).unwrap();
    assert_eq!(head_after.parent_id(0).unwrap().to_string(), head_before, "exactly one commit");
    let tree = head_after.tree().unwrap();
    assert!(tree.get_path(Path::new("unrelated-staged.txt")).is_err(), "staged unrelated file must NOT enter commit");
    assert!(tree.get_path(Path::new("unrelated-unstaged.txt")).is_err(), "unstaged unrelated file must NOT enter commit");
    assert!(repo.index().unwrap().get_path(Path::new("unrelated-staged.txt"), 0).is_some(), "unrelated staged item stays staged");

    // 3. Subsequent evolution must NOT resurrect deleted page in HEAD tree!
    updater.enqueue(WikiEvolveJob {
        trigger_kind: WikiTriggerKind::ExternalBookmark,
        source: WikiSourcePayload {
            source_id: "follow1".to_owned(),
            kind: "bookmark".to_owned(),
            title: "Follow".to_owned(),
            locator: "https://e.com/follow".to_owned(),
            author: None,
            content: "follow".to_owned(),
            user_note: None,
        },
        hint_query: None,
        doc_sha256: None,
    }).await.expect("follow evolve");
    let latest_tree = repo.head().unwrap().peel_to_tree().unwrap();
    let del_rel = store.wiki_root().join("concepts/del.md");
    let del_rel = del_rel.strip_prefix(store.repo_root()).unwrap();
    assert!(latest_tree.get_path(del_rel).is_err(), "deleted page must not resurrect on next evolve");
    updater.abort_and_shutdown().await;
}

#[tokio::test]
async fn apply_rejects_stale_forged_overlapping_double_move_and_conflicting_ref_id() {
    let (_tmp, paths, db, store) = setup_env();
    write_and_commit_page(&store, "concepts/a", &page_md("concepts/a", "concept", "A", &src_yaml("S1", "https://e.com/a"), "[]\n", "- A [S1]", "- E [S1]", EMPTY_STANCE_PLACEHOLDER, "- I", "- 2026-12-01: a"));
    write_and_commit_page(&store, "concepts/b", &page_md("concepts/b", "concept", "B", &src_yaml("S1", "https://e.com/b"), "[]\n", "- B [S1]", "- E [S1]", EMPTY_STANCE_PLACEHOLDER, "- I", "- 2026-12-01: b"));
    write_and_commit_page(&store, "concepts/c", &page_md("concepts/c", "concept", "C", &src_yaml("S1", "https://e.com/c"), "[]\n", "- C [S1]", "- E [S1]", EMPTY_STANCE_PLACEHOLDER, "- I", "- 2026-12-01: c"));
    write_and_commit_page(&store, "concepts/unrelated", &page_md("concepts/unrelated", "concept", "U", &src_yaml("S1", "https://e.com/u"), "[]\n", "- U [S1]", "- E [S1]", EMPTY_STANCE_PLACEHOLDER, "- I", "- 2026-12-01: u"));
    write_and_commit_page(&store, "x/m", &page_md("x/m", "concept", "M1", &src_yaml("S1", "https://e.com/m1"), "[]\n", "- M1 [S1]", "- E [S1]", EMPTY_STANCE_PLACEHOLDER, "- I", "- 2026-12-01: m1"));
    write_and_commit_page(&store, "y/m", &page_md("y/m", "concept", "M2", &src_yaml("S1", "https://e.com/m2"), "[]\n", "- M2 [S1]", "- E [S1]", EMPTY_STANCE_PLACEHOLDER, "- I", "- 2026-12-01: m2"));
    write_and_commit_page(&store, "concepts/badref", &page_md("concepts/badref", "concept", "BadRef", &format!("{}{}", src_yaml("S1", "https://e.com/r1"), src_yaml("S1", "https://e.com/r2")), "[]\n", "- R [S1]", "- E [S1]", EMPTY_STANCE_PLACEHOLDER, "- I", "- 2026-12-01: r"));
    store.engine().rebuild_index(store.wiki_name()).expect("rebuild");

    let hash_of = |s: &str| {
        use sha2::{Digest, Sha256};
        let mut h = Sha256::new();
        h.update(store.read_raw(s).unwrap().as_bytes());
        hex::encode(h.finalize())
    };
    let (base_url, _) = spawn_mock_llm(vec![]).await;
    let llm = LlmClient::new(base_url, "k", "m").expect("llm");
    let updater = WikiUpdater::spawn(Arc::clone(&store), Arc::clone(&db), paths, llm);

    // 1. Forged traversal slug
    assert!(updater.apply_consolidation(WikiConsolidationPlan {
        page_hashes: BTreeMap::new(),
        structural_repairs: vec![ideadig_core::WikiStructuralRepair { repair_id: "r".into(), kind: WikiRepairKind::RelatedBlock, slug: "../secret".into(), target_slug: None }],
        merge_groups: vec![],
        semantic_status: WikiSemanticStatus::Complete,
    }).await.is_err());

    // 2. Overlapping merge groups
    let mut h_abc = BTreeMap::new();
    for s in ["concepts/a", "concepts/b", "concepts/c"] { h_abc.insert(s.to_owned(), hash_of(s)); }
    assert!(updater.apply_consolidation(WikiConsolidationPlan {
        page_hashes: h_abc,
        structural_repairs: vec![],
        merge_groups: vec![
            ideadig_core::WikiMergeGroup { group_id: "g1".into(), reason: WikiMergeReason::Semantic, canonical_slug: "concepts/a".into(), merge_slugs: vec!["concepts/b".into()], rationale: "".into(), preview_summary: "".into() },
            ideadig_core::WikiMergeGroup { group_id: "g2".into(), reason: WikiMergeReason::Semantic, canonical_slug: "concepts/b".into(), merge_slugs: vec!["concepts/c".into()], rationale: "".into(), preview_summary: "".into() },
        ],
        semantic_status: WikiSemanticStatus::Complete,
    }).await.is_err());

    // 3. Double move to same target path
    let mut h_m = BTreeMap::new();
    h_m.insert("x/m".into(), hash_of("x/m"));
    h_m.insert("y/m".into(), hash_of("y/m"));
    assert!(updater.apply_consolidation(WikiConsolidationPlan {
        page_hashes: h_m,
        structural_repairs: vec![
            ideadig_core::WikiStructuralRepair { repair_id: "m1".into(), kind: WikiRepairKind::MoveSlug, slug: "x/m".into(), target_slug: Some("concepts/m".into()) },
            ideadig_core::WikiStructuralRepair { repair_id: "m2".into(), kind: WikiRepairKind::MoveSlug, slug: "y/m".into(), target_slug: Some("concepts/m".into()) },
        ],
        merge_groups: vec![],
        semantic_status: WikiSemanticStatus::Complete,
    }).await.is_err());

    // 4. Tampered target_slug
    let mut h_xm = BTreeMap::new();
    h_xm.insert("x/m".into(), hash_of("x/m"));
    assert!(updater.apply_consolidation(WikiConsolidationPlan {
        page_hashes: h_xm.clone(),
        structural_repairs: vec![ideadig_core::WikiStructuralRepair { repair_id: "m1".into(), kind: WikiRepairKind::MoveSlug, slug: "x/m".into(), target_slug: Some("claims/m".into()) }],
        merge_groups: vec![],
        semantic_status: WikiSemanticStatus::Complete,
    }).await.is_err());

    // 5. Same-page ref_id conflict
    let mut h_br = BTreeMap::new();
    h_br.insert("concepts/badref".into(), hash_of("concepts/badref"));
    h_br.insert("concepts/a".into(), hash_of("concepts/a"));
    let err_br = updater.apply_consolidation(WikiConsolidationPlan {
        page_hashes: h_br,
        structural_repairs: vec![],
        merge_groups: vec![ideadig_core::WikiMergeGroup { group_id: "br".into(), reason: WikiMergeReason::Semantic, canonical_slug: "concepts/a".into(), merge_slugs: vec!["concepts/badref".into()], rationale: "".into(), preview_summary: "".into() }],
        semantic_status: WikiSemanticStatus::Complete,
    }).await.expect_err("ref_id conflict must reject");
    assert!(err_br.to_string().contains("concepts/badref"));

    // 6. Unrelated edit is allowed; relevant edit is rejected!
    fs::write(store.wiki_root().join("concepts/unrelated.md"), "external edit").unwrap();
    updater.apply_consolidation(WikiConsolidationPlan {
        page_hashes: h_xm,
        structural_repairs: vec![ideadig_core::WikiStructuralRepair { repair_id: "m1".into(), kind: WikiRepairKind::MoveSlug, slug: "x/m".into(), target_slug: Some("concepts/m".into()) }],
        merge_groups: vec![],
        semantic_status: WikiSemanticStatus::Complete,
    }).await.expect("unrelated external edit must not block apply");

    let mut h_a = BTreeMap::new();
    h_a.insert("concepts/a".into(), hash_of("concepts/a"));
    fs::write(store.wiki_root().join("concepts/a.md"), "modified after scan").unwrap();
    let stale_err = updater.apply_consolidation(WikiConsolidationPlan {
        page_hashes: h_a,
        structural_repairs: vec![ideadig_core::WikiStructuralRepair { repair_id: "ra".into(), kind: WikiRepairKind::RelatedBlock, slug: "concepts/a".into(), target_slug: None }],
        merge_groups: vec![],
        semantic_status: WikiSemanticStatus::Complete,
    }).await.expect_err("stale hash must fail");
    assert!(stale_err.to_string().contains("知识库在扫描后已更新，请重新扫描"));
    updater.abort_and_shutdown().await;
}

#[tokio::test]
async fn apply_rolls_back_files_head_index_and_source_refs_on_git_and_sqlite_failures() {
    let (_tmp, paths, db, store) = setup_env();
    write_and_commit_page(&store, "concepts/k", &page_md("concepts/k", "concept", "K", &src_yaml("S1", "https://e.com/k"), "[]\n", "- K [S1]", "- E [S1]", EMPTY_STANCE_PLACEHOLDER, "- I", "- 2026-12-01: k"));
    write_and_commit_page(&store, "concepts/d", &page_md("concepts/d", "concept", "D", &src_yaml("S1", "https://e.com/d"), "[]\n", "- D [S1]", "- E [S1]", EMPTY_STANCE_PLACEHOLDER, "- I", "- 2026-12-01: d"));
    store.engine().rebuild_index(store.wiki_name()).expect("rebuild");

    let staged_path = store.repo_root().join("keep-staged.txt");
    fs::write(&staged_path, "keep").unwrap();
    let repo = git2::Repository::open(store.repo_root()).unwrap();
    let mut index = repo.index().unwrap();
    index.add_path(Path::new("keep-staged.txt")).unwrap();
    index.write().unwrap();

    let sug_id = db.insert_profile_suggestion(&NewProfileSuggestion {
        id: None,
        kind: "stance_add".to_owned(),
        payload_json: "{}".to_owned(),
        source_ref: "concepts/d".to_owned(),
        created_at: None,
    }).unwrap();

    let k_before = read_bytes(&store.wiki_root().join("concepts/k.md"));
    let d_before = read_bytes(&store.wiki_root().join("concepts/d.md"));
    let head_before = head_oid(&store);

    let mut hashes = BTreeMap::new();
    for s in ["concepts/k", "concepts/d"] {
        use sha2::{Digest, Sha256};
        let mut h = Sha256::new();
        h.update(store.read_raw(s).unwrap().as_bytes());
        hashes.insert(s.to_owned(), hex::encode(h.finalize()));
    }
    let plan = WikiConsolidationPlan {
        page_hashes: hashes,
        structural_repairs: vec![],
        merge_groups: vec![ideadig_core::WikiMergeGroup {
            group_id: "merge:concepts/k".into(),
            reason: WikiMergeReason::Semantic,
            canonical_slug: "concepts/k".into(),
            merge_slugs: vec!["concepts/d".into()],
            rationale: "r".into(),
            preview_summary: "p".into(),
        }],
        semantic_status: WikiSemanticStatus::Complete,
    };

    let (base_url, _) = spawn_mock_llm(vec![]).await;
    let llm = LlmClient::new(base_url, "k", "m").expect("llm");
    let updater = WikiUpdater::spawn(Arc::clone(&store), Arc::clone(&db), paths.clone(), llm);

    // 1. Force git commit failure via locked HEAD branch ref directory.
    let head_ref_name = repo.head().unwrap().name().unwrap().to_owned();
    let head_lock = store.repo_root().join(format!(".git/{head_ref_name}.lock"));
    fs::create_dir_all(&head_lock).unwrap();
    assert!(updater.apply_consolidation(plan.clone()).await.is_err());
    fs::remove_dir_all(&head_lock).unwrap();
    assert_eq!(head_oid(&store), head_before);
    assert_eq!(read_bytes(&store.wiki_root().join("concepts/k.md")), k_before);
    assert_eq!(read_bytes(&store.wiki_root().join("concepts/d.md")), d_before);
    assert_eq!(db.list_profile_suggestions(None).unwrap().iter().find(|s| s.id == sug_id).unwrap().source_ref, "concepts/d");
    assert!(repo.index().unwrap().get_path(Path::new("keep-staged.txt"), 0).is_some());

    // 2. Force SQLite update failure via trigger on profile_suggestions.
    let conn = rusqlite::Connection::open(paths.db_path()).unwrap();
    conn.execute_batch(
        "CREATE TRIGGER block_sug_update BEFORE UPDATE ON profile_suggestions
         BEGIN SELECT RAISE(ABORT, 'injected sqlite failure'); END;",
    ).unwrap();
    drop(conn);
    assert!(updater.apply_consolidation(plan).await.is_err());
    assert_eq!(head_oid(&store), head_before);
    assert_eq!(read_bytes(&store.wiki_root().join("concepts/k.md")), k_before);
    assert_eq!(read_bytes(&store.wiki_root().join("concepts/d.md")), d_before);
    assert_eq!(db.list_profile_suggestions(None).unwrap().iter().find(|s| s.id == sug_id).unwrap().source_ref, "concepts/d");
    assert!(repo.index().unwrap().get_path(Path::new("keep-staged.txt"), 0).is_some());
    let d_rel = store.wiki_root().join("concepts/d.md");
    let d_rel = d_rel.strip_prefix(store.repo_root()).unwrap();
    assert!(repo.index().unwrap().get_path(d_rel, 0).is_some(), "index entry for deleted page must be restored");
    updater.abort_and_shutdown().await;
}

#[tokio::test]
async fn s1_s2_s6_s7_s12_review_regressions() {
    let (_tmp, paths, db, store) = setup_env();
    // S1: unrelated page with |label in ### 关联页面 and duplicate links must stay byte-identical!
    let unrelated_raw = concat!(
        "---\n",
        "id: concepts/unrelated-label\n",
        "type: concept\n",
        "title: \"Unrelated\"\n",
        "directions:\n- dir_test\n",
        "confidence: 0.8\n",
        "updated_at: 2026-12-01T00:00:00Z\n",
        "methodologies_applied:\n- 第一性原理\n",
        "sources:\n- ref_id: S1\n  kind: rss\n  title: \"Src\"\n  locator: https://e.com/u\n  captured_at: 2026-12-01T00:00:00Z\n",
        "links:\n- target: concepts/other\n  relation: supports\n- target: concepts/other\n  relation: supports\n",
        "---\n\n",
        "## 客观事实 [FACT]\n- U [S1]\n\n",
        "## 外部观点 [EXT_VIEW]\n- E [S1]\n\n",
        "## 个人立场 [MY_STANCE]\n（尚无已确认个人立场）\n\n",
        "## AI 方法论推论 [AI_INFERENCE]\n- I\n\n",
        "## 观点演化记录\n- 2026-12-01: init\n\n",
        "### 关联页面\n- [[concepts/other|显示名称]]\n"
    );
    write_and_commit_page(&store, "concepts/unrelated-label", unrelated_raw);

    // S2 + S6: misplaced page with broken related_block + image/pdf/wiki relative links.
    let moved_raw = page_md(
        "concept/move-and-rel",
        "concept",
        "MoveAndRel",
        &src_yaml("S1", "https://e.com/mv"),
        "[]\n",
        "![架构图](./diagram.png) [报告](../docs/report.pdf) [邻居](./neighbor.md) [S1]",
        "- E [S1]",
        EMPTY_STANCE_PLACEHOLDER,
        "- I",
        "- 2026-12-01: init\n\n### 关联页面\n- [[concepts/other]]\n\n- 2026-12-02: after",
    );
    write_and_commit_page(&store, "concept/move-and-rel", &moved_raw);

    // S7 + S12 + S6 (unmoved canonical relative link stays untouched).
    let keep_raw = format!(
        "---\n\
         id: concepts/m-keep\n\
         type: concept\n\
         title: \"Keep\"\n\
         directions:\n- dir_test\n\
         confidence: 0.8\n\
         updated_at: 2026-12-01T00:00:00Z\n\
         methodologies_applied:\n- 第一性原理\n\
         sources:\n{}\
         links: []\n\
         ---\n\n\
         {SECTION_FACT}\n- Keep [S1] [同目录](./same.md)\n\n\
         {SECTION_EXT_VIEW}\n- E [S1]\n\n\
         {SECTION_MY_STANCE}\n{EMPTY_STANCE_PLACEHOLDER}\n\n\
         {SECTION_AI_INFERENCE}\n- I\n\n\
         ## 实验记录\n- 重试一次\n\n\
         {SECTION_EVOLUTION}\n- 2026-12-05: later\n```md\n\n- 2024-01-01: fenced bullet\n```\n",
        src_yaml("S1", "https://e.com/mk")
    );
    let drop_raw = format!(
        "---\n\
         id: concepts/m-drop\n\
         type: concept\n\
         title: \"Drop\"\n\
         directions:\n- dir_test\n\
         confidence: 0.8\n\
         updated_at: 2026-12-01T00:00:00Z\n\
         methodologies_applied:\n- 第一性原理\n\
         sources:\n{}\
         links: []\n\
         ---\n\n\
         {SECTION_FACT}\n- Drop [S1]\n\n\
         {SECTION_EXT_VIEW}\n- E [S1]\n\n\
         {SECTION_MY_STANCE}\n{EMPTY_STANCE_PLACEHOLDER}\n\n\
         {SECTION_AI_INFERENCE}\n- I\n\n\
         ## 实验记录\n- 重试一次\n\n\
         {SECTION_EVOLUTION}\n- 2026-12-02: middle\n",
        src_yaml("S1", "https://e.com/md")
    );
    write_and_commit_page(&store, "concepts/m-keep", &keep_raw);
    write_and_commit_page(&store, "concepts/m-drop", &drop_raw);
    store.engine().rebuild_index(store.wiki_name()).expect("rebuild");

    let hash_of = |s: &str| {
        use sha2::{Digest, Sha256};
        let mut h = Sha256::new();
        h.update(store.read_raw(s).unwrap().as_bytes());
        hex::encode(h.finalize())
    };
    let mut hashes = BTreeMap::new();
    for s in ["concept/move-and-rel", "concepts/m-keep", "concepts/m-drop"] {
        hashes.insert(s.to_owned(), hash_of(s));
    }
    let plan = WikiConsolidationPlan {
        page_hashes: hashes,
        structural_repairs: vec![
            ideadig_core::WikiStructuralRepair {
                repair_id: "move_slug:concept/move-and-rel".into(),
                kind: WikiRepairKind::MoveSlug,
                slug: "concept/move-and-rel".into(),
                target_slug: Some("concepts/move-and-rel".into()),
            },
            ideadig_core::WikiStructuralRepair {
                repair_id: "related_block:concept/move-and-rel".into(),
                kind: WikiRepairKind::RelatedBlock,
                slug: "concept/move-and-rel".into(),
                target_slug: None,
            },
            // Merged-away page repair must NOT inflate applied_repair_count.
            ideadig_core::WikiStructuralRepair {
                repair_id: "duplicate_locator:concepts/m-drop".into(),
                kind: WikiRepairKind::DuplicateLocator,
                slug: "concepts/m-drop".into(),
                target_slug: None,
            },
        ],
        merge_groups: vec![ideadig_core::WikiMergeGroup {
            group_id: "merge:concepts/m-keep".into(),
            reason: WikiMergeReason::Semantic,
            canonical_slug: "concepts/m-keep".into(),
            merge_slugs: vec!["concepts/m-drop".into()],
            rationale: "same".into(),
            preview_summary: "p".into(),
        }],
        semantic_status: WikiSemanticStatus::Complete,
    };

    let (base_url, _) = spawn_mock_llm(vec![]).await;
    let llm = LlmClient::new(base_url, "k", "m").expect("llm");
    let updater = WikiUpdater::spawn(Arc::clone(&store), Arc::clone(&db), paths, llm);
    let rep = updater.apply_consolidation(plan).await.expect("apply regressions");

    // S2: count is 1 group, 2 repairs (move + related_block on moved page; merged-away dup excluded).
    assert_eq!(rep.commit_summary, "wiki(consolidate): 合并 1 组、修复 2 处");
    // S1: unrelated page stays byte-identical (|label & duplicate links untouched).
    assert_eq!(
        fs::read_to_string(store.wiki_root().join("concepts/unrelated-label.md")).unwrap(),
        unrelated_raw
    );
    // S2 + S6: moved page got normalized related block, image/pdf untouched, wiki md link resolved.
    let moved_after = store.read_raw("concepts/move-and-rel").unwrap();
    assert!(moved_after.contains("- 2026-12-01: init\n- 2026-12-02: after"), "got: {moved_after}");
    assert!(moved_after.ends_with("### 关联页面\n- [[concepts/other]]\n"), "got: {moved_after}");
    assert!(moved_after.contains("![架构图](./diagram.png)"));
    assert!(moved_after.contains("[报告](../docs/report.pdf)"));
    assert!(moved_after.contains("[邻居](concept/neighbor.md)"));
    // S6 + S7 + S12: unmoved canonical keeps ./same.md, keeps fenced evolution block intact, keeps duplicate custom H2 bullets.
    let keep_after = store.read_raw("concepts/m-keep").unwrap();
    assert!(keep_after.contains("[同目录](./same.md)"));
    assert!(keep_after.contains("```md\n\n- 2024-01-01: fenced bullet\n```"), "got: {keep_after}");
    assert_eq!(keep_after.matches("- 重试一次").count(), 2, "custom H2 section must concatenate verbatim");
    updater.abort_and_shutdown().await;
}

#[tokio::test]
async fn s10_s11_p29_preserves_stance_and_empty_vault_reports_embedder_unavailable() {
    // S11: 0-page and 1-page vaults with None encoder must report EmbedderUnavailable.
    let (_tmp0, paths0, db0, store0) = setup_env();
    let (base_url, calls) = spawn_mock_llm(vec![Some(json!({ "groups": [] }))]).await;
    let llm = LlmClient::new(base_url, "k", "m").expect("llm");
    let no_enc0 = WikiUpdater::spawn(Arc::clone(&store0), Arc::clone(&db0), paths0, llm.clone());
    assert_eq!(
        no_enc0.scan_consolidation(&store0, &db0).await.unwrap().semantic_status,
        WikiSemanticStatus::EmbedderUnavailable
    );
    write_and_commit_page(
        &store0,
        "concepts/only-one",
        &page_md("concepts/only-one", "concept", "Only", &src_yaml("S1", "https://e.com/o"), "[]\n", "- O [S1]", "- E [S1]", EMPTY_STANCE_PLACEHOLDER, "- I", "- 2026-12-01: o"),
    );
    store0.engine().rebuild_index(store0.wiki_name()).unwrap();
    assert_eq!(
        no_enc0.scan_consolidation(&store0, &db0).await.unwrap().semantic_status,
        WikiSemanticStatus::EmbedderUnavailable
    );
    no_enc0.abort_and_shutdown().await;

    // S10: long >2000-char pages preserve middle [MY_STANCE] in P29 prompt!
    let (_tmp, paths, db, store) = setup_env();
    let filler = "背景证据说明文字".repeat(200);
    write_and_commit_page(
        &store,
        "concepts/st-a",
        &page_md(
            "concepts/st-a",
            "concept",
            "CLUSTER_A st1",
            &src_yaml("S1", "https://e.com/sa"),
            "[]\n",
            &format!("- CLUSTER_A {filler} [S1]"),
            &format!("- {filler} [S1]"),
            "- UNIQUE_STANCE_FOR_A [S1]",
            &format!("- {filler}"),
            &format!("- 2026-12-01: {filler}"),
        ),
    );
    write_and_commit_page(
        &store,
        "concepts/st-b",
        &page_md(
            "concepts/st-b",
            "concept",
            "CLUSTER_A st2",
            &src_yaml("S1", "https://e.com/sb"),
            "[]\n",
            &format!("- CLUSTER_A {filler} [S1]"),
            &format!("- {filler} [S1]"),
            "- UNIQUE_STANCE_OPPOSITE_B [S1]",
            &format!("- {filler}"),
            &format!("- 2026-12-01: {filler}"),
        ),
    );
    store.engine().rebuild_index(store.wiki_name()).unwrap();
    let enc: Arc<dyn TextEncoder> = Arc::new(GroupVecEncoder);
    let updater = WikiUpdater::spawn_with_encoder(Arc::clone(&store), Arc::clone(&db), paths, llm, Some(enc));
    let _ = updater.scan_consolidation(&store, &db).await.unwrap();
    let p29_req = calls.lock().unwrap()[0].clone();
    assert!(p29_req.contains("UNIQUE_STANCE_FOR_A"), "P29 prompt must retain middle [MY_STANCE]");
    assert!(p29_req.contains("UNIQUE_STANCE_OPPOSITE_B"), "P29 prompt must retain middle [MY_STANCE]");
    updater.abort_and_shutdown().await;
}
