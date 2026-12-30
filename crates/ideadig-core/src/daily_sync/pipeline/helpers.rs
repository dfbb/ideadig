//! Pure scoring/quota/tool-validation helpers and shared adaptive `run_llm_queue` runner.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::future::Future;

use chrono::{DateTime, Utc};
use ideadig_connectors::parse_published_timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tracing::warn;

use super::deep_analyze::{ExecutedToolSource, P06Block, P24ToolRequest, PlannedToolCall};
use super::PreparedCandidate;
use crate::content_profile::{LoadedContentProfile, ProfileToolRules, default_block_title};
use crate::db::{QuotaRow, UpsertOutcome};
use crate::error::Result;
use crate::llm::{ConcurrencyBackoff, LlmClient, LlmConcurrencyPermit};
use crate::local_ranker::EmbedCacheItem;
use crate::ranking::ExistingPoolMember;

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(super) struct TopicPenaltyRecord {
    #[serde(default)]
    pub(super) item_id: Option<String>,
    pub(super) ts: String,
}

pub(super) type TopicPenaltyMap = BTreeMap<String, Vec<TopicPenaltyRecord>>;


pub(super) fn upsert_id(outcome: &UpsertOutcome) -> String {
    match outcome {
        UpsertOutcome::Inserted(id)
        | UpsertOutcome::BookmarkMerged(id)
        | UpsertOutcome::DuplicateSkipped(id) => id.clone(),
    }
}

pub(super) fn feed_cache_entry(article_id: &str, item: &PreparedCandidate) -> (String, String, Vec<f32>) {
    let cache_item =
        EmbedCacheItem::article(article_id, &item.cand.raw.title, &item.cand.raw.content);
    let hash = crate::local_ranker::canonical_embedding_hash(
        &cache_item.tag,
        &cache_item.title,
        &cache_item.body,
    );
    (cache_item.key, hash, item.embedding.clone())
}

pub(super) fn is_source_blocked(source_id: Option<&str>, blocked: &HashSet<String>) -> bool {
    let Some(sid) = source_id.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    blocked.contains(&sid.to_ascii_lowercase())
}

pub(super) fn compute_age_hours(published_at: Option<&str>, now: DateTime<Utc>) -> f64 {
    let Some(raw) = published_at.map(str::trim).filter(|s| !s.is_empty()) else {
        return 0.0;
    };
    let Some(ts) = parse_published_timestamp(raw, now) else {
        return 0.0;
    };
    ((now - ts).num_seconds().max(0) as f64) / 3600.0
}

pub(super) fn effective_tools_for_profile(
    profile: &LoadedContentProfile,
    tools: &ProfileToolRules,
) -> Vec<(String, bool, Vec<String>)> {
    profile
        .definition
        .enrichment
        .blocks
        .iter()
        .map(|b| {
            let mut allowed = Vec::new();
            for tool in &b.tools {
                match tool.as_str() {
                    "web_search" if tools.web_search && !allowed.iter().any(|t| t == "web_search") => {
                        allowed.push("web_search".to_owned());
                    }
                    "history_search"
                        if tools.history_search && !allowed.iter().any(|t| t == "history_search") =>
                    {
                        allowed.push("history_search".to_owned());
                    }
                    _ => {}
                }
            }
            (b.id.clone(), b.optional, allowed)
        })
        .collect()
}

pub(super) fn filter_p24_tool_requests(
    raw_requests: Vec<P24ToolRequest>,
    block_tools: &[(String, bool, Vec<String>)],
    cap: usize,
) -> Vec<PlannedToolCall> {
    if cap == 0 {
        return Vec::new();
    }
    let mut history_used = false;
    let mut calls = Vec::new();
    for req in raw_requests {
        if calls.len() >= cap {
            break;
        }
        let block_id = req.block_id.trim();
        let tool = req.tool.trim();
        let Some((_, _, allowed)) = block_tools.iter().find(|(id, _, _)| id == block_id) else {
            continue;
        };
        if !allowed.iter().any(|t| t == tool) {
            continue;
        }
        if tool == "history_search" {
            if history_used {
                continue;
            }
            history_used = true;
        } else if tool != "web_search" {
            continue;
        }
        let query = req
            .arguments
            .get("query")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("")
            .to_owned();
        if query.is_empty() {
            continue;
        }
        let days = if tool == "history_search" {
            req.arguments
                .get("days")
                .and_then(Value::as_u64)
                .map(|d| d.clamp(1, 365) as u32)
                .unwrap_or(90)
        } else {
            90
        };
        calls.push(PlannedToolCall {
            request_id: format!("tool-{}", calls.len() + 1),
            block_id: block_id.to_owned(),
            tool: tool.to_owned(),
            query,
            days,
        });
    }
    calls
}

pub(super) fn format_tool_results_for_p06(sources: &[ExecutedToolSource]) -> String {
    if sources.is_empty() {
        return "No tool results are available.".to_owned();
    }
    let mut order: Vec<(String, String)> = Vec::new();
    let mut grouped: HashMap<(String, String), Vec<&ExecutedToolSource>> = HashMap::new();
    for src in sources {
        let key = (src.tool.clone(), src.block_id.clone());
        if !grouped.contains_key(&key) {
            order.push(key.clone());
        }
        grouped.entry(key).or_default().push(src);
    }
    order
        .into_iter()
        .map(|key| {
            let lines = grouped[&key]
                .iter()
                .map(|s| format!("- `{}` [{}]({}): {}", s.id, s.title, s.url, s.text))
                .collect::<Vec<_>>()
                .join("\n");
            format!("## {} for block `{}` only\n{lines}", key.0, key.1)
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

pub(super) fn validate_p06_blocks(
    profile: &LoadedContentProfile,
    raw_blocks: Vec<P06Block>,
    executed_sources: &[ExecutedToolSource],
    raw_one_liner: &str,
) -> (Vec<P06Block>, Vec<ExecutedToolSource>, String, String) {
    let declared = &profile.definition.enrichment.blocks;
    let mut allowed_refs_by_block: HashMap<&str, HashSet<&str>> = HashMap::new();
    for src in executed_sources {
        allowed_refs_by_block
            .entry(src.block_id.as_str())
            .or_default()
            .insert(src.id.as_str());
    }
    let mut first_by_id: HashMap<String, P06Block> = HashMap::new();
    for block in raw_blocks {
        let id = block.id.trim().to_owned();
        if id.is_empty() || block.content.trim().is_empty() || !declared.iter().any(|b| b.id == id) {
            continue;
        }
        first_by_id.entry(id).or_insert(block);
    }
    let mut blocks = Vec::new();
    let mut referenced_ids: HashSet<String> = HashSet::new();
    for decl in declared {
        let Some(mut block) = first_by_id.remove(&decl.id) else {
            continue;
        };
        block.id = decl.id.clone();
        let trimmed_title = block.title.trim();
        block.title = if trimmed_title.is_empty() {
            default_block_title(&decl.id).to_owned()
        } else {
            trimmed_title.to_owned()
        };
        block.content = block.content.trim().to_owned();
        let allowed = allowed_refs_by_block.get(decl.id.as_str());
        let mut seen_refs = HashSet::new();
        block.source_refs = block
            .source_refs
            .into_iter()
            .filter_map(|r| {
                let id = r.trim().to_owned();
                if let Some(set) = allowed
                    && set.contains(id.as_str())
                    && seen_refs.insert(id.clone())
                {
                    referenced_ids.insert(id.clone());
                    Some(id)
                } else {
                    None
                }
            })
            .collect();
        blocks.push(block);
    }
    let cited_sources: Vec<ExecutedToolSource> = executed_sources
        .iter()
        .filter(|src| referenced_ids.contains(&src.id))
        .cloned()
        .collect();
    let trimmed_one_liner = raw_one_liner.trim();
    let summary_one_liner = if !trimmed_one_liner.is_empty() {
        trimmed_one_liner.to_owned()
    } else {
        let primary_id = declared.iter().find(|b| b.primary).map(|b| b.id.as_str());
        primary_id
            .and_then(|pid| blocks.iter().find(|b| b.id == pid))
            .or_else(|| blocks.first())
            .map(|b| b.content.trim().chars().take(80).collect())
            .unwrap_or_default()
    };
    let summary_md = if blocks.is_empty() {
        summary_one_liner.clone()
    } else {
        blocks
            .iter()
            .map(|b| format!("### {}\n\n{}", b.title, b.content))
            .collect::<Vec<_>>()
            .join("\n\n")
    };
    (blocks, cited_sources, summary_md, summary_one_liner)
}

pub(super) fn first_blocked_topic(topics: &[String], blocked: &HashSet<String>) -> Option<String> {
    if blocked.is_empty() {
        return None;
    }
    topics.iter().find_map(|t| {
        let norm = t.trim().to_ascii_lowercase();
        (!norm.is_empty() && blocked.contains(&norm)).then_some(norm)
    })
}

pub(super) fn quota_source_key(source_id: Option<&str>, platform: &str) -> String {
    if let Some(sid) = source_id.map(str::trim).filter(|s| !s.is_empty()) {
        return sid.to_owned();
    }
    let plat = platform.trim().to_ascii_lowercase();
    if plat.is_empty() {
        "unknown".to_owned()
    } else {
        plat
    }
}

pub(super) fn quota_rows_to_existing_members(rows: &[QuotaRow]) -> Vec<ExistingPoolMember> {
    rows.iter()
        .map(|row| {
            let topics = row
                .tags_json
                .as_deref()
                .and_then(|s| serde_json::from_str::<Vec<String>>(s).ok())
                .unwrap_or_default();
            ExistingPoolMember {
                profile_id: row.profile_id.clone().unwrap_or_default(),
                source_key: quota_source_key(row.source_id.as_deref(), &row.platform),
                topics,
            }
        })
        .collect()
}

pub(crate) async fn run_llm_queue<T, Mk, Fut, OnDone>(
    llm: &LlmClient,
    n: usize,
    mut make: Mk,
    mut on_done: OnDone,
) where
    Mk: FnMut(usize) -> Fut,
    Fut: Future<Output = Result<T>> + Send + 'static,
    T: Send + 'static,
    OnDone: FnMut(usize, Result<T>),
{
    if n == 0 {
        return;
    }
    let mut pending: VecDeque<usize> = (0..n).collect();
    let mut set: tokio::task::JoinSet<(usize, LlmConcurrencyPermit, Result<T>)> =
        tokio::task::JoinSet::new();

    while !pending.is_empty() || !set.is_empty() {
        tokio::select! {
            biased;

            Some(joined) = set.join_next(), if !set.is_empty() => {
                let Ok((idx, permit, res)) = joined else {
                    continue;
                };
                match res {
                    Ok(val) => {
                        drop(permit);
                        on_done(idx, Ok(val));
                    }
                    Err(err) => {
                        let backoff = llm.backoff_concurrency_from(permit.acquired_limit());
                        drop(permit);
                        match backoff {
                            ConcurrencyBackoff::SteppedDown { prev, next } => {
                                warn!(
                                    idx,
                                    prev_concurrency = prev,
                                    next_concurrency = next,
                                    error = %err,
                                    "LLM queue task failed; stepping down global concurrency and retrying"
                                );
                                pending.push_front(idx);
                            }
                            ConcurrencyBackoff::AlreadyLowered { prev, current } => {
                                warn!(
                                    idx,
                                    observed_concurrency = prev,
                                    current_concurrency = current,
                                    error = %err,
                                    "LLM queue task failed after global concurrency was lowered; retrying"
                                );
                                pending.push_front(idx);
                            }
                            ConcurrencyBackoff::AtMinimum => {
                                on_done(idx, Err(err));
                            }
                        }
                    }
                }
            }

            permit = llm.acquire_concurrency_permit(), if !pending.is_empty() => {
                let Some(idx) = pending.pop_front() else {
                    drop(permit);
                    continue;
                };
                let fut = make(idx);
                let prio = crate::llm::current_llm_priority();
                set.spawn(crate::llm::with_llm_priority(prio, async move {
                    let (permit, res) = LlmClient::run_with_permit(permit, fut).await;
                    (idx, permit, res)
                }));
            }
        }
    }
}
