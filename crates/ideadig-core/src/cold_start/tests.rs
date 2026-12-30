use super::checkpoint::ColdStartCheckpoint;
use super::merge::merge_preserved_interests;
use crate::config::{Direction, InterestsConfig};
use crate::db::CorpusDocRow;
use crate::config::InterestNode;

#[test]
fn merge_preserved_interests_keeps_discovered_user_and_accepted_nodes() {
    let mk_node = |id: &str, name: &str, source: &str| InterestNode {
        id: id.to_owned(),
        name: name.to_owned(),
        description: String::new(),
        weight: 0.8,
        source: source.to_owned(),
    };
    let existing = InterestsConfig {
        custom_keywords: Vec::new(),
        directions: vec![Direction {
            id: "dir_ai".to_owned(),
            name: "AI".to_owned(),
            description: String::new(),
            weight: 0.9,
            nodes: vec![
                mk_node("n_user", "User Node", "user"),
                mk_node("n_disc", "Discovered Node", "discovered"),
                mk_node("n_acc", "Accepted Node", "accepted_candidate"),
                mk_node("n_seed", "Old Seed Node", "seed"),
            ],
        }],
        pending_candidates: Vec::new(),
    };
    let generated = InterestsConfig {
        custom_keywords: Vec::new(),
        directions: vec![Direction {
            id: "dir_ai".to_owned(),
            name: "AI".to_owned(),
            description: String::new(),
            weight: 0.9,
            nodes: vec![mk_node("n_new", "New Seed Node", "seed")],
        }],
        pending_candidates: Vec::new(),
    };

    let merged = merge_preserved_interests(&existing, generated);
    let ids: Vec<&str> = merged.all_nodes().into_iter().map(|n| n.id.as_str()).collect();
    assert!(ids.contains(&"n_new"));
    assert!(ids.contains(&"n_user"));
    assert!(ids.contains(&"n_disc"));
    assert!(ids.contains(&"n_acc"));
    assert!(!ids.contains(&"n_seed"));
}

#[test]
fn test_merge_preserved_interests_custom_and_orphan_to_other() {
    let mk_node = |id: &str, name: &str, weight: f64, source: &str| InterestNode {
        id: id.to_owned(),
        name: name.to_owned(),
        description: String::new(),
        weight,
        source: source.to_owned(),
    };
    let existing = InterestsConfig {
        custom_keywords: vec![mk_node("kw_pinned", "端侧音频推理", 0.95, "user")],
        directions: vec![
            Direction {
                id: "dir_old_ai".to_owned(),
                name: "AI 基础设施".to_owned(),
                description: String::new(),
                weight: 0.9,
                nodes: vec![
                    mk_node("n_user_kv", "KV Cache 压缩", 0.92, "user"),
                    mk_node("n_user_only", "纯 Rust ASR", 0.88, "user"),
                    mk_node("n_old_seed", "废弃种子词", 0.7, "seed"),
                ],
            },
            Direction {
                id: "dir_vanished".to_owned(),
                name: "已消失的旧分类".to_owned(),
                description: String::new(),
                weight: 0.8,
                nodes: vec![
                    mk_node("n_orphan_user", "用户保留的孤儿词", 0.91, "user"),
                    mk_node("n_orphan_seed", "孤儿种子词", 0.6, "seed"),
                ],
            },
        ],
        pending_candidates: Vec::new(),
    };

    let generated = InterestsConfig {
        custom_keywords: Vec::new(),
        directions: vec![
            Direction {
                id: "dir_new_ai_id".to_owned(),
                name: " ai 基础设施 ".to_owned(),
                description: "new desc".to_owned(),
                weight: 0.9,
                nodes: vec![
                    mk_node("n_gen_kv", "kv cache 压缩", 0.65, "seed"),
                    mk_node("n_gen_fresh", "新生成主题", 0.8, "seed"),
                ],
            },
            Direction {
                id: "dir_colliding_seed_only".to_owned(),
                name: "临时生成分类".to_owned(),
                description: String::new(),
                weight: 0.7,
                nodes: vec![mk_node("n_dup_seed", "用户保留的孤儿词", 0.55, "seed")],
            },
        ],
        pending_candidates: Vec::new(),
    };

    let merged = merge_preserved_interests(&existing, generated);

    // 1. custom_keywords stay 100% untouched.
    assert_eq!(merged.custom_keywords.len(), 1);
    assert_eq!(merged.custom_keywords[0].id, "kw_pinned");

    // 2. Existing category matched by normalized name upgrades matching seed node in-place
    //    and appends remaining user nodes while dropping old seed nodes.
    let ai_dir = merged
        .directions
        .iter()
        .find(|d| d.id == "dir_new_ai_id")
        .expect("ai dir");
    let kv_node = ai_dir
        .nodes
        .iter()
        .find(|n| n.id == "n_user_kv")
        .expect("upgraded kv node");
    assert_eq!(kv_node.source, "user");
    assert_eq!(kv_node.name, "KV Cache 压缩");
    assert!((kv_node.weight - 0.92).abs() < 1e-6);
    assert!(ai_dir.nodes.iter().any(|n| n.id == "n_user_only"));
    assert!(ai_dir.nodes.iter().any(|n| n.id == "n_gen_fresh"));
    assert!(!ai_dir.nodes.iter().any(|n| n.id == "n_old_seed"));

    // 3. Disappeared category's user nodes move into `其他` (`dir_other`).
    let other_dir = merged
        .directions
        .iter()
        .find(|d| d.name == "其他")
        .expect("dir_other created");
    assert_eq!(other_dir.id, "dir_other");
    assert_eq!(other_dir.nodes.len(), 1);
    assert_eq!(other_dir.nodes[0].id, "n_orphan_user");
    assert_eq!(other_dir.nodes[0].source, "user");
    assert!(
        !merged
            .directions
            .iter()
            .any(|d| d.id == "dir_colliding_seed_only")
    );
    assert!(!merged.all_nodes().iter().any(|n| n.id == "n_orphan_seed"));
}

#[test]
fn corpus_fingerprint_changes_on_doc_addition_or_hash_change() {
    let mk_doc = |id: &str, sha256: &str| CorpusDocRow {
        id: id.to_owned(),
        path: format!("/tmp/{id}.md"),
        sha256: sha256.to_owned(),
        format: "markdown".to_owned(),
        origin: "watched_dir".to_owned(),
        title: id.to_owned(),
        extracted_text: String::new(),
        word_count: 1,
        ingested_at: "2026-12-20T00:00:00Z".to_owned(),
        status: "active".to_owned(),
    };

    let fp1 = ColdStartCheckpoint::fingerprint_docs(&[mk_doc("d1", "h1"), mk_doc("d2", "h2")]);
    let fp2 = ColdStartCheckpoint::fingerprint_docs(&[mk_doc("d1", "h1"), mk_doc("d2", "h2")]);
    let fp_mod =
        ColdStartCheckpoint::fingerprint_docs(&[mk_doc("d1", "h1"), mk_doc("d2", "h2_v2")]);
    let fp_add = ColdStartCheckpoint::fingerprint_docs(&[
        mk_doc("d3", "h3"),
        mk_doc("d1", "h1"),
        mk_doc("d2", "h2"),
    ]);

    assert_eq!(fp1, fp2);
    assert_ne!(fp1, fp_mod);
    assert_ne!(fp1, fp_add);
}
