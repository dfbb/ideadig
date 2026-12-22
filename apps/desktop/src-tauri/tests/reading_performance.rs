//! 在独立临时库测量阅读链路，避免机器速度影响常规测试的通过条件。
use std::{sync::Arc, time::Instant};

use ideadig_core::{AppPaths, NewFeedItem, SecretStore, StudioProjectRow};
use ideadig_desktop_lib::{
    commands::{
        FeedFilterRequest, GetFeedItemDetailRequest, WikiListRequest, build_app_status,
        get_feed_item_detail_for_state, list_feed_for_state, pi_list_sessions_for_state, studio_projects_for_state, wiki_list_for_state,
    },
    state::{AppState, PiSessionRecord},
};

#[tokio::test]
#[ignore = "手动运行阅读性能基准"]
async fn reading_performance() {
    let dir = tempfile::tempdir().unwrap();
    let state = Arc::new(
        AppState::bootstrap(
            AppPaths::new(dir.path()),
            SecretStore::in_memory(),
            tokio::runtime::Handle::current(),
        )
        .unwrap(),
    );
    let db = state.db();
    for i in 0..5000 {
        db.upsert_feed_item(&NewFeedItem {
            external_id: i.to_string(),
            canonical_url: format!("https://example.org/{i}"),
            title: format!("阅读测试 {i}"),
            platform: "rss".into(),
            raw_text: "正文".repeat(2730),
            is_bookmark: i >= 3000,
            rank_score: f64::from(i) / 5000.0,
            feed_date: Some("2026-12-21".into()),
            ..Default::default()
        })
        .unwrap();
    }
    let filter: FeedFilterRequest = serde_json::from_value(serde_json::json!({
        "tab": "recommended", "date": "2026-12-21", "limit": 100, "preview_only": true
    }))
    .unwrap();
    let mut samples = [Vec::new(), Vec::new(), Vec::new(), Vec::new()];
    for _ in 0..12 {
        let start = Instant::now();
        let status = build_app_status(&state).await.unwrap();
        samples[0].push(start.elapsed());
        assert_eq!(status.unread_feed_count, 3000);

        let start = Instant::now();
        let bookmarks = db.list_bookmark_tree(None).unwrap();
        samples[1].push(start.elapsed());
        assert_eq!(bookmarks.len(), 2000);

        let start = Instant::now();
        let rows = list_feed_for_state(&state, filter.clone()).await.unwrap();
        let bytes = serde_json::to_vec(&rows).unwrap();
        samples[2].push(start.elapsed());
        assert_eq!(rows.len(), 100);
        let detail = get_feed_item_detail_for_state(
            &state,
            GetFeedItemDetailRequest { item_id: rows[0].id.clone() },
        )
        .await
        .unwrap();
        let detail_bytes = serde_json::to_vec(&detail).unwrap();
        samples[3].push(start.elapsed());
        assert_eq!(detail.raw_text.len(), 16380);
        assert_eq!(detail.id, rows[0].id);
        if samples[2].len() == 1 {
            println!("列表载荷 {} 字节，首条详情 {} 字节", bytes.len(), detail_bytes.len());
        }
    }
    for (label, times) in ["应用状态", "收藏目录", "推荐列表含序列化", "列表和首条详情含序列化"]
        .iter()
        .zip(&mut samples)
    {
        times[1..].sort();
        println!("{label} 预热后中位数 {:?}", times[6]);
    }
}

#[tokio::test]
#[ignore = "手动运行知识库目录性能基准"]
async fn wiki_directory_performance() {
    let dir = tempfile::tempdir().unwrap();
    let state = Arc::new(
        AppState::bootstrap(
            AppPaths::new(dir.path()),
            SecretStore::in_memory(),
            tokio::runtime::Handle::current(),
        )
        .unwrap(),
    );
    let store = state.wiki_store();
    let pages = store.wiki_root().join("concepts");
    std::fs::create_dir_all(&pages).unwrap();
    for i in 0..500 {
        let content = format!(
            "---\ntitle: 知识页 {i}\ntype: concept\nstatus: active\nconfidence: 0.8\nupdated_at: \"2026-01-01T00:00:00Z\"\ndirections: [engineering]\nsources: []\nlinks: []\n---\n\n{}",
            "正文".repeat(2730)
        );
        std::fs::write(pages.join(format!("page-{i}.md")), content).unwrap();
    }
    store.engine().rebuild_index(store.wiki_name()).unwrap();
    assert_eq!(store.page_count().unwrap(), 500);
    for preview_only in [false, true] {
        let mut samples = Vec::new();
        for _ in 0..12 {
            let start = Instant::now();
            let pages = wiki_list_for_state(&state, WikiListRequest {
                preview_only, ..Default::default()
            }).await.unwrap();
            let _bytes = serde_json::to_vec(&pages).unwrap();
            samples.push(start.elapsed());
            assert_eq!(pages.len(), 500);
            assert_eq!(pages[0].title, "知识页 0");
            assert_eq!(pages[0].directions.is_empty(), preview_only);
        }
        samples[1..].sort();
        println!("知识库目录 preview_only={preview_only} 含序列化预热后中位数 {:?}", samples[6]);
    }
}

#[tokio::test]
#[ignore = "手动运行会话目录性能基准"]
async fn chat_history_performance() {
    let dir = tempfile::tempdir().unwrap();
    let state = Arc::new(
        AppState::bootstrap(
            AppPaths::new(dir.path()),
            SecretStore::in_memory(),
            tokio::runtime::Handle::current(),
        )
        .unwrap(),
    );
    let sessions_dir = state.paths().sessions_dir();
    for i in 0..250 {
        let id = format!("sess_{i}");
        let at = "2026-12-21T00:00:00Z";
        let header = serde_json::json!({"type":"session","version":3,"id":id,"timestamp":at,"cwd":"/"});
        let entry = serde_json::json!({
            "type":"message", "id":"entry", "parentId":null, "timestamp":at,
            "message":{"role":"user","content":format!("问题 {i} {}", "正文".repeat(2730))}
        });
        std::fs::write(sessions_dir.join(format!("{id}.jsonl")), format!("{header}\n{entry}\n")).unwrap();
        state.pi_sessions.lock().unwrap().insert(id.clone(), PiSessionRecord {
            session_id: id, title: format!("会话 {i}"), mode: "wiki_chat".into(),
            updated_at: at.into(), message_count: 1, active_skill: None,
        });
    }
    for preview_only in [false, true] {
        let mut samples = Vec::new();
        for _ in 0..12 {
            let start = Instant::now();
            let rows = pi_list_sessions_for_state(&state, preview_only, None).await.unwrap();
            let mut bytes = serde_json::to_vec(&rows).unwrap().len();
            let selected = if preview_only {
                let selection = pi_list_sessions_for_state(&state, false, Some("sess_5")).await.unwrap();
                bytes += serde_json::to_vec(&selection).unwrap().len();
                selection.into_iter().next().unwrap()
            } else {
                rows.iter().find(|s| s.session_id == "sess_5").unwrap().clone()
            };
            samples.push(start.elapsed());
            assert_eq!(rows.len(), 250);
            assert!(rows.iter().all(|s| s.messages.is_none() == preview_only));
            assert!(selected.messages.unwrap()[0].content.starts_with("问题 5 "));
            if samples.len() == 1 { println!("会话载荷 {bytes} 字节"); }
        }
        samples[1..].sort();
        println!("会话目录与选中记录 preview_only={preview_only} 含序列化预热后中位数 {:?}", samples[6]);
    }
}

#[tokio::test]
#[ignore = "手动运行创作台性能基准"]
async fn studio_list_performance() {
    let dir = tempfile::tempdir().unwrap();
    let state = Arc::new(AppState::bootstrap(
        AppPaths::new(dir.path()), SecretStore::in_memory(), tokio::runtime::Handle::current(),
    ).unwrap());
    let db = state.db();
    for i in 0..250 {
        db.upsert_studio_project(&StudioProjectRow {
            id: format!("doc_{i}"), topic: format!("选题 {i}"), output_kind: "article".into(),
            pi_session_id: None, blueprint_json: Some(r#"{"core_thesis":"论点"}"#.into()),
            draft_md: Some(format!("文稿 {i} {}", "正文".repeat(2730))),
            last_export_path: None, updated_at: "2026-12-21T00:00:00Z".into()
        }).unwrap();
    }
    for preview_only in [false, true] {
        let mut samples = Vec::new();
        for _ in 0..12 {
            let start = Instant::now();
            let projects = studio_projects_for_state(&state, preview_only.then(Vec::new)).await.unwrap();
            let bytes = serde_json::to_vec(&projects).unwrap();
            samples.push(start.elapsed());
            assert_eq!(projects.len(), 250);
            assert!(projects[0].draft_md.starts_with("文稿 0 "));
            assert_eq!(projects[1].draft_md.is_empty(), preview_only);
            if samples.len() == 1 { println!("项目载荷 {} 字节", bytes.len()); }
        }
        samples[1..].sort();
        println!("创作台目录与最新项目 preview_only={preview_only} 含序列化预热后中位数 {:?}", samples[6]);
    }
    let list = studio_projects_for_state(&state, Some(vec!["doc_5".into()])).await.unwrap();
    assert!(list[0].draft_md.is_empty());
    assert!(list.iter().find(|p| p.id == "doc_5").unwrap().draft_md.starts_with("文稿 5 "));
}
