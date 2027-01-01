//! Wiki pages, graph, history, corpus search, and personal document upload commands.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;
use tauri::State;
use uuid::Uuid;

use super::dto::{
    CorpusHitDto, CorpusOrigin, CorpusSearchRequest, CorpusStatus, UploadPersonalDocRequest,
    UploadPersonalDocResult, WikiCommitEntry, WikiConsolidationPlanDto, WikiEdgeRelation,
    WikiGraph, WikiGraphEdge, WikiGraphNode, WikiGraphRequest, WikiHistoryRequest, WikiLinkRef,
    WikiListRequest, WikiPageDetail, WikiPageSummaryDto, WikiPageType, WikiSearchHitDto,
    WikiSearchRequest, WikiSourceRef,
};
use crate::host_event::HostEventMessage;
use crate::state::AppState;

// 8. wiki_list
#[tauri::command(rename_all = "snake_case")]
pub async fn wiki_list(
    req: WikiListRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<Vec<WikiPageSummaryDto>, String> {
    list_wiki_pages(state.inner(), req).await
}

pub async fn list_wiki_pages(
    state: &Arc<AppState>,
    req: WikiListRequest,
) -> Result<Vec<WikiPageSummaryDto>, String> {
    let state = Arc::clone(state);
    tokio::task::spawn_blocking(move || {
        let wiki_store = state.wiki_store();
        let type_str = req.page_type.map(wiki_page_type_str);
        let limit = req.limit.unwrap_or(500).min(wiki_store.page_count().map_err(|e| e.to_string())?);
        if limit == 0 {
            return Ok(Vec::new());
        }
        let listed = wiki_store
            .list(type_str, 1, limit as usize)
            .map_err(|e| e.to_string())?;

        let dir_filter = req
            .direction
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let mut out = Vec::with_capacity(listed.len());
        for summary in listed {
            // 目录只用索引字段。按方向筛选或读取完整元数据时才打开 Markdown。
            let detail = if req.preview_only && dir_filter.is_none() {
                None
            } else {
                wiki_store.read(&summary.slug).ok()
            };
            let (directions, updated_at, source_count) = if let Some(ref page) = detail {
                (
                    extract_string_list(&page.frontmatter, "directions"),
                    extract_string(&page.frontmatter, "updated_at").unwrap_or_default(),
                    extract_sources(&page.frontmatter).len() as u32,
                )
            } else {
                (Vec::new(), String::new(), 0)
            };

            if let Some(dir) = dir_filter
                && !directions.iter().any(|d| d.eq_ignore_ascii_case(dir) || d.contains(dir))
            {
                continue;
            }

            out.push(WikiPageSummaryDto {
                id: summary.slug.clone(),
                path: format!("{}.md", summary.slug),
                page_type: parse_wiki_page_type(&summary.page_type),
                title: summary.title,
                directions,
                confidence: f64::from(summary.confidence),
                updated_at,
                source_count,
            });
        }

        Ok(out)
    })
    .await
    .map_err(|e| e.to_string())?
}

// 9. wiki_read
#[tauri::command(rename_all = "snake_case")]
pub async fn wiki_read(
    page_id: String,
    state: State<'_, Arc<AppState>>,
) -> Result<WikiPageDetail, String> {
    let state = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || {
        let page = state
            .wiki_store()
            .read(&page_id)
            .map_err(|e| e.to_string())?;
        let fm = &page.frontmatter;
        let confidence = fm
            .get("confidence")
            .and_then(Value::as_f64)
            .unwrap_or(0.75);

        Ok(WikiPageDetail {
            id: page.slug.clone(),
            path: format!("{}.md", page.slug),
            page_type: parse_wiki_page_type(&page.page_type),
            title: page.title,
            directions: extract_string_list(fm, "directions"),
            confidence,
            updated_at: extract_string(fm, "updated_at").unwrap_or_default(),
            methodologies_applied: extract_string_list(fm, "methodologies_applied"),
            sources: extract_sources(fm),
            links: extract_links(fm),
            markdown: page.body_md,
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

// 10. wiki_search
#[tauri::command(rename_all = "snake_case")]
pub async fn wiki_search(
    req: WikiSearchRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<Vec<WikiSearchHitDto>, String> {
    let state = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || {
        let wiki_store = state.wiki_store();
        let limit = req.limit.unwrap_or(12).clamp(1, 50) as usize;
        let hits = wiki_store
            .search(&req.query, None, limit)
            .map_err(|e| e.to_string())?;

        Ok(hits
            .into_iter()
            .map(|h| {
                let page_type = wiki_store
                    .read(&h.slug)
                    .map(|p| parse_wiki_page_type(&p.page_type))
                    .unwrap_or(WikiPageType::Digest);
                WikiSearchHitDto {
                    id: h.slug.clone(),
                    path: format!("{}.md", h.slug),
                    page_type,
                    title: h.title,
                    snippet: h.excerpt.unwrap_or_default(),
                    score: f64::from(h.score),
                }
            })
            .collect())
    })
    .await
    .map_err(|e| e.to_string())?
}

// 11. wiki_graph
#[tauri::command(rename_all = "snake_case")]
pub async fn wiki_graph(
    req: WikiGraphRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<WikiGraph, String> {
    let state = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || {
        let wiki_store = state.wiki_store();
        let root = req
            .center_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let depth = req.depth.map(|d| (d as usize).clamp(1, 3));
        let snap = wiki_store
            .graph(root, depth)
            .map_err(|e| e.to_string())?;

        let mut nodes: Vec<WikiGraphNode> = Vec::new();
        let mut edges: Vec<WikiGraphEdge> = Vec::new();

        if let Some(arr) = snap.graph.get("nodes").and_then(Value::as_array) {
            for n in arr {
                let id = n
                    .get("slug")
                    .or_else(|| n.get("id"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                if id.is_empty() {
                    continue;
                }
                let title = n
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or(&id)
                    .to_owned();
                let page_type = n
                    .get("type")
                    .or_else(|| n.get("page_type"))
                    .and_then(Value::as_str)
                    .map(parse_wiki_page_type)
                    .unwrap_or(WikiPageType::Concept);
                let confidence = n.get("confidence").and_then(Value::as_f64);
                nodes.push(WikiGraphNode {
                    id,
                    title,
                    page_type,
                    confidence,
                });
            }
        }

        if let Some(arr) = snap.graph.get("edges").and_then(Value::as_array) {
            for e in arr {
                let source = e
                    .get("source")
                    .or_else(|| e.get("from"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let target = e
                    .get("target")
                    .or_else(|| e.get("to"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                if source.is_empty() || target.is_empty() {
                    continue;
                }
                let relation = e
                    .get("relation")
                    .or_else(|| e.get("label"))
                    .and_then(Value::as_str)
                    .map(parse_wiki_edge_relation)
                    .unwrap_or(WikiEdgeRelation::Related);
                edges.push(WikiGraphEdge {
                    source,
                    target,
                    relation,
                });
            }
        }

        // Fallback: if graph JSON used a different schema or was empty, synthesize from wiki pages.
        if nodes.is_empty() && root.is_none()
            && let Ok(pages) = wiki_store.list(None, 1, 200)
        {
            for p in pages {
                nodes.push(WikiGraphNode {
                    id: p.slug.clone(),
                    title: p.title,
                    page_type: parse_wiki_page_type(&p.page_type),
                    confidence: Some(f64::from(p.confidence)),
                });
                if let Ok(detail) = wiki_store.read(&p.slug) {
                    for link in extract_links(&detail.frontmatter) {
                        edges.push(WikiGraphEdge {
                            source: p.slug.clone(),
                            target: link.target,
                            relation: link.relation,
                        });
                    }
                }
            }
        }

        Ok(WikiGraph { nodes, edges })
    })
    .await
    .map_err(|e| e.to_string())?
}

// 12. wiki_history
#[tauri::command(rename_all = "snake_case")]
pub async fn wiki_history(
    req: WikiHistoryRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<Vec<WikiCommitEntry>, String> {
    let state = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || {
        let wiki_store = state.wiki_store();
        let limit = req.limit.unwrap_or(20).clamp(1, 100) as usize;
        if let Some(page_id) = req
            .page_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let commits = wiki_store
                .history(page_id, limit)
                .map_err(|e| e.to_string())?;
            return Ok(commits
                .into_iter()
                .map(|c| {
                    let short_oid: String = c.hash.chars().take(7).collect();
                    WikiCommitEntry {
                        oid: c.hash,
                        short_oid,
                        summary: c.message,
                        timestamp: c.date,
                        author: c.author,
                        files_changed: vec![format!("{page_id}.md")],
                        diff: c.diff,
                    }
                })
                .collect());
        }

        // Aggregate recent history across indexed pages when no specific page_id is selected.
        let pages = wiki_store
            .list(None, 1, 50)
            .map_err(|e| e.to_string())?;
        let mut by_oid: HashMap<String, WikiCommitEntry> = HashMap::new();
        for p in pages {
            if let Ok(commits) = wiki_store.history(&p.slug, 5) {
                for c in commits {
                    let file_name = format!("{}.md", p.slug);
                    by_oid
                        .entry(c.hash.clone())
                        .and_modify(|existing| {
                            if !existing.files_changed.contains(&file_name) {
                                existing.files_changed.push(file_name.clone());
                            }
                        })
                        .or_insert_with(|| {
                            let short_oid: String = c.hash.chars().take(7).collect();
                            WikiCommitEntry {
                                oid: c.hash,
                                short_oid,
                                summary: c.message,
                                timestamp: c.date,
                                author: c.author,
                                files_changed: vec![file_name],
                                diff: c.diff,
                            }
                        });
                }
            }
        }

        let mut entries: Vec<WikiCommitEntry> = by_oid.into_values().collect();
        entries.sort_by(|a, b| b.timestamp.cmp(&a.timestamp));
        entries.truncate(limit);
        Ok(entries)
    })
    .await
    .map_err(|e| e.to_string())?
}

// 13. corpus_search
#[tauri::command(rename_all = "snake_case")]
pub async fn corpus_search(
    req: CorpusSearchRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<Vec<CorpusHitDto>, String> {
    let state = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || {
        let db = state.db();
        let limit = req.limit.unwrap_or(20).clamp(1, 100) as usize;
        let hits = db
            .search_corpus(&req.query, limit)
            .map_err(|e| e.to_string())?;

        let mut out = Vec::with_capacity(hits.len());
        for hit in hits {
            let doc = db.get_corpus_doc(&hit.doc_id).ok().flatten();
            let (format, origin, word_count) = if let Some(d) = doc {
                (
                    d.format,
                    if d.origin == "uploaded" {
                        CorpusOrigin::Uploaded
                    } else {
                        CorpusOrigin::WatchedDir
                    },
                    d.word_count as u32,
                )
            } else {
                ("md".to_owned(), CorpusOrigin::WatchedDir, 0)
            };
            out.push(CorpusHitDto {
                id: hit.doc_id,
                path: hit.path,
                title: hit.title,
                format,
                origin,
                snippet: hit.snippet,
                word_count,
                status: if hit.status == "source_missing" {
                    CorpusStatus::SourceMissing
                } else {
                    CorpusStatus::Active
                },
            });
        }
        Ok(out)
    })
    .await
    .map_err(|e| e.to_string())?
}

// 14. upload_personal_doc
#[tauri::command(rename_all = "snake_case")]
pub async fn upload_personal_doc(
    req: UploadPersonalDocRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<UploadPersonalDocResult, String> {
    ingest_uploaded_personal_doc(state.inner(), req).await
}

pub async fn ingest_uploaded_personal_doc(
    state: &Arc<AppState>,
    req: UploadPersonalDocRequest,
) -> Result<UploadPersonalDocResult, String> {
    let paths = state.paths();
    paths.ensure_dirs().map_err(|e| e.to_string())?;
    let safe_name = Path::new(&req.file_name)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("upload.md");

    let target_path = if let Some(ref src) = req.source_path {
        PathBuf::from(src)
    } else if let Some(ref text) = req.content_text {
        let dest = paths
            .uploads_dir()
            .join(format!("{}-{safe_name}", Uuid::new_v4().simple()));
        fs::write(&dest, text).map_err(|e| e.to_string())?;
        dest
    } else {
        return Err("Either source_path or content_text must be provided".to_owned());
    };

    let svc = state.task_coordinator().cold_start_service();
    let (row, report) = svc
        .ingest_uploaded_doc(&target_path)
        .await
        .map_err(|e| e.to_string())?;

    if let Some(report) = report.filter(|r| !r.skipped) {
        state.host_event().emit(HostEventMessage::WikiEvolved {
            commit_oid: report.commit_hash,
            summary: report.commit_summary,
            touched_pages: report.touched_slugs,
            trigger_kind: "user_upload".to_owned(),
        });
    }

    let _ = state.db().set_interest_inputs_dirty(true);
    if !state.task_coordinator().has_interests_ready() {
        state
            .task_coordinator()
            .try_trigger_immediate_icebreaker_if_needed(&format!("上传个人文档《{}》", row.title))
            .await;
    }

    Ok(UploadPersonalDocResult {
        doc_id: row.id,
        stored_path: row.path,
        title: row.title,
        word_count: row.word_count as u32,
        wiki_enqueued: true,
    })
}

#[tauri::command(rename_all = "snake_case")]
pub async fn wiki_scan_consolidation(
    state: State<'_, Arc<AppState>>,
) -> Result<WikiConsolidationPlanDto, String> {
    scan_wiki_consolidation(state.inner()).await
}

pub async fn scan_wiki_consolidation(
    state: &Arc<AppState>,
) -> Result<WikiConsolidationPlanDto, String> {
    let store = state.wiki_store();
    let db = state.db();
    let plan = state
        .wiki_updater()
        .scan_consolidation(&store, &db)
        .await
        .map_err(|e| e.to_string())?;
    Ok(plan.into())
}

#[tauri::command(rename_all = "snake_case")]
pub async fn wiki_apply_consolidation(
    plan: WikiConsolidationPlanDto,
    state: State<'_, Arc<AppState>>,
) -> Result<(), String> {
    apply_wiki_consolidation(state.inner(), plan).await
}

pub async fn apply_wiki_consolidation(
    state: &Arc<AppState>,
    plan: WikiConsolidationPlanDto,
) -> Result<(), String> {
    let report = state
        .wiki_updater()
        .apply_consolidation(plan.into())
        .await
        .map_err(|e| e.to_string())?;
    state.host_event().emit(HostEventMessage::WikiEvolved {
        commit_oid: report.commit_hash,
        summary: report.commit_summary,
        touched_pages: report.touched_slugs,
        trigger_kind: "consolidate".to_owned(),
    });
    Ok(())
}

fn parse_wiki_page_type(raw: &str) -> WikiPageType {
    match raw {
        "direction" => WikiPageType::Direction,
        "concept" => WikiPageType::Concept,
        "claim" => WikiPageType::Claim,
        "contradiction" => WikiPageType::Contradiction,
        "opportunity" => WikiPageType::Opportunity,
        _ => WikiPageType::Digest,
    }
}

fn wiki_page_type_str(t: WikiPageType) -> &'static str {
    match t {
        WikiPageType::Direction => "direction",
        WikiPageType::Concept => "concept",
        WikiPageType::Claim => "claim",
        WikiPageType::Digest => "digest",
        WikiPageType::Contradiction => "contradiction",
        WikiPageType::Opportunity => "opportunity",
    }
}

fn parse_wiki_edge_relation(raw: &str) -> WikiEdgeRelation {
    match raw {
        "builds_on" => WikiEdgeRelation::BuildsOn,
        "contradicts" => WikiEdgeRelation::Contradicts,
        "inspires" => WikiEdgeRelation::Inspires,
        "supports" => WikiEdgeRelation::Supports,
        _ => WikiEdgeRelation::Related,
    }
}

fn extract_string(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_owned)
}

pub(super) fn extract_string_list(v: &Value, key: &str) -> Vec<String> {
    v.get(key)
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn extract_sources(fm: &Value) -> Vec<WikiSourceRef> {
    fm.get("sources")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .enumerate()
                .map(|(i, item)| {
                    if let Some(s) = item.as_str() {
                        WikiSourceRef {
                            id: format!("S{}", i + 1),
                            kind: "source".to_owned(),
                            title: s.to_owned(),
                            locator: s.to_owned(),
                            captured_at: String::new(),
                        }
                    } else {
                        WikiSourceRef {
                            id: item
                                .get("ref_id")
                                .or_else(|| item.get("id"))
                                .and_then(Value::as_str)
                                .map(str::to_owned)
                                .unwrap_or_else(|| format!("S{}", i + 1)),
                            kind: item
                                .get("kind")
                                .and_then(Value::as_str)
                                .unwrap_or("source")
                                .to_owned(),
                            title: item
                                .get("title")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_owned(),
                            locator: item
                                .get("locator")
                                .or_else(|| item.get("url"))
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_owned(),
                            captured_at: item
                                .get("captured_at")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_owned(),
                        }
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

fn extract_links(fm: &Value) -> Vec<WikiLinkRef> {
    fm.get("links")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let target = item.get("target").and_then(Value::as_str)?.to_owned();
                    let relation = item
                        .get("relation")
                        .and_then(Value::as_str)
                        .map(parse_wiki_edge_relation)
                        .unwrap_or(WikiEdgeRelation::Related);
                    Some(WikiLinkRef { target, relation })
                })
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) fn extract_methodology_names(md: &str) -> Vec<String> {
    md.lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            let heading = trimmed.strip_prefix("## ")?;
            let clean = heading
                .trim_start_matches(|c: char| c.is_ascii_digit() || c == '.' || c == ' ')
                .trim();
            (!clean.is_empty()).then(|| clean.to_owned())
        })
        .collect()
}
