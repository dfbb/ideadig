//! Pool-only hydration, P24 enrichment tool planning/execution, and P06 deep analysis.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use ideadig_connectors::{derive_non_url_title_from_markdown, is_bare_url_title};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use tracing::warn;
use uuid::Uuid;

use super::helpers::{
    effective_tools_for_profile, filter_p24_tool_requests, format_tool_results_for_p06,
    run_llm_queue, validate_p06_blocks,
};
use super::{
    ENRICHMENT_WEB_TIMEOUT_SECS, HYDRATE_CONCURRENCY, MAX_TOOL_REQUESTS_CAP,
    NOVEL_INFO_GAIN_THRESHOLD, PipelineStats, PreparedCandidate, RecommenderPipeline,
    UnderstoodItem,
};
use crate::config::{PendingInterestCandidate, load_interests, load_methodology, update_interests};
use crate::content_profile::{
    ContentProfileCatalogSnapshot, ContentSampling, LoadedContentProfile, select_content,
};
use crate::content_tools::{ToolHit, history_search, web_search};
use crate::db::ArticleDeepAnalysisUpdate;
use crate::error::Result;
use crate::filter_log::{FilterLogSession, FilterScoreEntry, FilterStage};
use crate::local_ranker::EmbedCacheItem;
use crate::prompts::{p06_daily_item_summarize_analyze, p24_content_enrichment_tool_plan};

#[derive(Debug, Deserialize)]
struct P24ToolPlanOutput {
    #[serde(default)]
    tool_requests: Vec<P24ToolRequest>,
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct P24ToolRequest {
    #[serde(default)]
    pub(super) block_id: String,
    #[serde(default)]
    pub(super) tool: String,
    #[serde(default)]
    pub(super) arguments: Value,
}

#[derive(Debug, Clone)]
pub(super) struct PlannedToolCall {
    pub(super) request_id: String,
    pub(super) block_id: String,
    pub(super) tool: String,
    pub(super) query: String,
    pub(super) days: u32,
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct ExecutedToolSource {
    pub(super) id: String,
    pub(super) tool: String,
    pub(super) block_id: String,
    pub(super) title: String,
    pub(super) url: String,
    pub(super) text: String,
}

#[derive(Debug, Deserialize)]
struct P06Output {
    #[serde(default)]
    summary_one_liner: String,
    #[serde(default)]
    blocks: Vec<P06Block>,
    #[serde(default)]
    methodology_notes: Vec<Value>,
    #[serde(default)]
    novel_interest_candidate: Option<P06NovelCandidate>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub(super) struct P06Block {
    pub(super) id: String,
    #[serde(default)]
    pub(super) title: String,
    pub(super) content: String,
    #[serde(default)]
    pub(super) source_refs: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct P06NovelCandidate {
    #[serde(default)]
    suggested_direction_id: Option<String>,
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    reason: String,
}

/// Single non-bookmark raw candidate handed from collection scheduling to [`RecommenderPipeline`].

impl RecommenderPipeline {
    pub(super) async fn hydrate_selected_items(
        &self,
        selected_indices: &[usize],
        coarse_kept: &[UnderstoodItem],
        prep_by_key: &mut HashMap<String, PreparedCandidate>,
        stats: &mut PipelineStats,
    ) {
        let Some(social) = &self.social else {
            return;
        };
        let sem = Arc::new(Semaphore::new(HYDRATE_CONCURRENCY));
        let mut set = tokio::task::JoinSet::new();
        for &idx in selected_indices {
            let u = &coarse_kept[idx];
            let Some(item) = prep_by_key.get(&u.key) else {
                continue;
            };
            if !item.cand.raw.needs_full_text {
                continue;
            }
            let sem = Arc::clone(&sem);
            let social = social.clone();
            let key = u.key.clone();
            let aid = u.article_id.clone();
            let url = item.canonical_url.clone();
            let platform = item.cand.raw.platform.clone();
            let prio = crate::llm::current_llm_priority();
            set.spawn(crate::llm::with_llm_priority(prio, async move {
                let _permit = sem.acquire_owned().await.ok();
                let res = social.hydrate_full_text(&url, &platform).await;
                (key, aid, res)
            }));
        }
        while let Some(joined) = set.join_next().await {
            if let Ok((key, aid, Ok(full_text))) = joined
                && !full_text.trim().is_empty()
                && let Some(item) = prep_by_key.get_mut(&key)
            {
                item.cand.raw.content = full_text.clone();
                item.cand.raw.needs_full_text = false;
                if is_bare_url_title(&item.cand.raw.title)
                    && let Some(resolved_title) = derive_non_url_title_from_markdown(&full_text)
                {
                    item.cand.raw.title = resolved_title.clone();
                    let _ =
                        self.db
                            .update_feed_item_title_and_full_text(&aid, &resolved_title, &full_text);
                } else {
                    let _ = self.db.update_feed_item_full_text(&aid, &full_text);
                }
                let cache_item =
                    EmbedCacheItem::article(&aid, &item.cand.raw.title, &item.cand.raw.content);
                if let Ok(mut vecs) = self
                    .local_model
                    .embed_title_body_cached(&self.db, &[cache_item])
                    && let Some(vec) = vecs.pop()
                {
                    item.embedding = vec;
                }
                stats.hydrated_count += 1;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn deep_analyze_selected_items(
        &self,
        selected_indices: &[usize],
        coarse_kept: &[UnderstoodItem],
        prep_by_key: &HashMap<String, PreparedCandidate>,
        catalog_snap: &ContentProfileCatalogSnapshot,
        feed_date: &str,
        stats: &mut PipelineStats,
        filter_log: &mut FilterLogSession,
    ) -> Result<()> {
        if selected_indices.is_empty() || !self.llm.is_usable() {
            return Ok(());
        }
        let profile_by_id: HashMap<&str, &LoadedContentProfile> = catalog_snap
            .profiles
            .iter()
            .map(|p| (p.definition.id.as_str(), p))
            .collect();
        let default_cp = profile_by_id
            .get(catalog_snap.config.default_profile.as_str())
            .copied();
        let methodology_md = load_methodology(&self.paths).unwrap_or_default();

        // (1) P24 tool planning (web_search + history_search only — zero community/comment tools).
        let mut plan_jobs = Vec::new();
        for &idx in selected_indices {
            let u = &coarse_kept[idx];
            let Some(cp) = profile_by_id
                .get(u.p25.profile_id.as_str())
                .copied()
                .or(default_cp)
            else {
                continue;
            };
            let policy = catalog_snap.config.policy_for(&cp.definition.id);
            let cap = usize::from(policy.tools.max_requests).min(MAX_TOOL_REQUESTS_CAP);
            if cap == 0 {
                continue;
            }
            let block_tools = effective_tools_for_profile(cp, &policy.tools);
            if !block_tools.iter().any(|(_, _, tools)| !tools.is_empty()) {
                continue;
            }
            let blocks_ref: Vec<(&str, bool, Vec<&str>)> = block_tools
                .iter()
                .map(|(id, opt, tools)| {
                    (
                        id.as_str(),
                        *opt,
                        tools.iter().map(String::as_str).collect::<Vec<_>>(),
                    )
                })
                .collect();
            let item = &prep_by_key[&u.key];
            let item_ctx = json!({
                "title": item.cand.raw.title,
                "url": item.canonical_url,
                "platform": item.cand.raw.platform,
                "published_at": item.cand.raw.published_at,
                "author": item.cand.raw.author,
                "topics": u.p25.topics,
                "content": select_content(
                    &item.cand.raw.content,
                    cp.definition.content.enrichment_max_chars,
                    cp.definition.content.sampling,
                ),
            })
            .to_string();
            let prompt = p24_content_enrichment_tool_plan(&blocks_ref, cap, &item_ctx);
            plan_jobs.push((idx, block_tools, cap, prompt));
        }

        let mut planned_by_idx: HashMap<usize, Vec<PlannedToolCall>> = HashMap::new();
        if !plan_jobs.is_empty() {
            let mut plan_results = Vec::new();
            let llm_ref = &self.llm;
            run_llm_queue(
                llm_ref,
                plan_jobs.len(),
                |ji| {
                    let llm = llm_ref.clone();
                    let prompt = plan_jobs[ji].3.clone();
                    async move {
                        llm.chat_json_with_trace::<P24ToolPlanOutput>(
                            &prompt.system,
                            &prompt.user,
                        )
                        .await
                    }
                },
                |ji, res| plan_results.push((ji, res)),
            )
            .await;

            for (ji, res) in plan_results {
                let (idx, ref block_tools, cap, _) = plan_jobs[ji];
                match res {
                    Ok((out, _)) => {
                        let filtered = filter_p24_tool_requests(out.tool_requests, block_tools, cap);
                        if !filtered.is_empty() {
                            planned_by_idx.insert(idx, filtered);
                        }
                    }
                    Err(err) => {
                        warn!(item_id = %coarse_kept[idx].article_id, error = %err, "P24 tool plan failed");
                    }
                }
            }
        }

        // (2) Execute planned tools.
        let mut sources_by_idx: HashMap<usize, Vec<ExecutedToolSource>> = HashMap::new();
        if !planned_by_idx.is_empty() {
            let has_web = planned_by_idx
                .values()
                .any(|calls| calls.iter().any(|c| c.tool == "web_search"));
            let http_client = has_web.then(|| {
                reqwest::Client::builder()
                    .timeout(Duration::from_secs(ENRICHMENT_WEB_TIMEOUT_SECS))
                    .build()
                    .ok()
            }).flatten();
            for (idx, calls) in planned_by_idx {
                let item_url = prep_by_key[&coarse_kept[idx].key].canonical_url.clone();
                let mut executed = Vec::new();
                for call in calls {
                    let hits: Vec<ToolHit> = match call.tool.as_str() {
                        "web_search" => match &http_client {
                            Some(client) => web_search(client, &call.query).await,
                            None => Vec::new(),
                        },
                        "history_search" => {
                            let db_c = Arc::clone(&self.db);
                            let wiki_c = self.wiki_store.clone();
                            let q = call.query.clone();
                            let days = call.days;
                            let date_c = feed_date.to_owned();
                            let url_c = item_url.clone();
                            tokio::task::spawn_blocking(move || {
                                history_search(&db_c, wiki_c.as_deref(), &q, days, &date_c, &url_c)
                            })
                            .await
                            .unwrap_or_default()
                        }
                        _ => Vec::new(),
                    };
                    for (m_idx, hit) in hits.into_iter().enumerate() {
                        executed.push(ExecutedToolSource {
                            id: format!("{}-{}", call.request_id, m_idx + 1),
                            tool: call.tool.clone(),
                            block_id: call.block_id.clone(),
                            title: hit.title,
                            url: hit.url,
                            text: hit.text,
                        });
                    }
                }
                if !executed.is_empty() {
                    sources_by_idx.insert(idx, executed);
                }
            }
        }

        // (3) Slimmed P06 generation: ZERO ProfileConfig criteria, preserves P26 recommend_reason.
        let p06_prompts: Vec<_> = selected_indices
            .iter()
            .map(|&idx| {
                let u = &coarse_kept[idx];
                let item = &prep_by_key[&u.key];
                let cp = profile_by_id
                    .get(u.p25.profile_id.as_str())
                    .copied()
                    .or(default_cp);
                let (enrichment_md, block_contract, max_chars, sampling) = match cp {
                    Some(p) => {
                        let contract = p
                            .definition
                            .enrichment
                            .blocks
                            .iter()
                            .map(|b| {
                                let req_label = if b.optional { "optional" } else { "required" };
                                format!("- `{}` {req_label}", b.id)
                            })
                            .collect::<Vec<_>>()
                            .join("\n");
                        (
                            p.enrichment_md.as_str(),
                            contract,
                            p.definition.content.enrichment_max_chars,
                            p.definition.content.sampling,
                        )
                    }
                    None => ("", "- `summary` required".to_owned(), 8000, ContentSampling::Prefix),
                };
                let ctx_json = json!({
                    "profile": u.p25.profile_id,
                    "quality_10": u.quality_10,
                    "topics": u.p25.topics,
                    "keywords": u.p25.keywords,
                    "claims": u.p25.claims,
                    "innovation": u.p25.innovation,
                    "novel_topic_signal": u.info_gain,
                })
                .to_string();
                let tool_results_text = sources_by_idx
                    .get(&idx)
                    .map(|s| format_tool_results_for_p06(s))
                    .unwrap_or_else(|| "No tool results are available.".to_owned());
                let item_payload = json!({
                    "item_id": u.article_id,
                    "platform": item.cand.raw.platform,
                    "title": item.cand.raw.title,
                    "author": item.cand.raw.author,
                    "url": item.canonical_url,
                    "published_at": item.cand.raw.published_at,
                    "content": select_content(&item.cand.raw.content, max_chars, sampling),
                    "is_bookmark": false,
                });
                p06_daily_item_summarize_analyze(
                    enrichment_md,
                    &block_contract,
                    "{}",
                    &ctx_json,
                    "[]",
                    &methodology_md,
                    &tool_results_text,
                    &item_payload.to_string(),
                )
            })
            .collect();

        let mut p06_results = Vec::new();
        let llm_ref = &self.llm;
        run_llm_queue(
            llm_ref,
            p06_prompts.len(),
            |ei| {
                let llm = llm_ref.clone();
                let prompt = p06_prompts[ei].clone();
                async move {
                    llm.chat_json_with_trace::<P06Output>(&prompt.system, &prompt.user)
                        .await
                }
            },
            |ei, res| p06_results.push((ei, res)),
        )
        .await;

        let mut existing_names: HashSet<String> = load_interests(&self.paths)
            .map(|cfg| {
                cfg.all_nodes()
                    .into_iter()
                    .map(|n| n.name.trim().to_lowercase())
                    .chain(
                        cfg.pending_candidates
                            .iter()
                            .map(|c| c.name.trim().to_lowercase()),
                    )
                    .collect()
            })
            .unwrap_or_default();
        let mut new_candidates = Vec::new();

        for (ei, res) in p06_results {
            let idx = selected_indices[ei];
            let u = &coarse_kept[idx];
            let item = &prep_by_key[&u.key];
            let executed_sources = sources_by_idx
                .get(&idx)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            match res {
                Ok((out, trace)) => {
                    let Some(cp) = profile_by_id
                        .get(u.p25.profile_id.as_str())
                        .copied()
                        .or(default_cp)
                    else {
                        continue;
                    };
                    let (blocks, cited_sources, summary_md, summary_one_liner) =
                        validate_p06_blocks(cp, out.blocks, executed_sources, &out.summary_one_liner);
                    let enrichment_blocks_json = json!({
                        "profile_id": cp.definition.id,
                        "blocks": blocks,
                        "sources": cited_sources,
                    })
                    .to_string();
                    let notes_json = serde_json::to_string(&out.methodology_notes)
                        .unwrap_or_else(|_| "[]".to_owned());
                    self.db.update_article_deep_analysis(
                        &u.article_id,
                        &ArticleDeepAnalysisUpdate {
                            summary_md: Some(summary_md),
                            summary_one_liner: (!summary_one_liner.is_empty())
                                .then_some(summary_one_liner),
                            enrichment_blocks_json: Some(enrichment_blocks_json),
                            methodology_notes_json: Some(notes_json),
                            profile_score: Some(u.quality_10),
                            profile_reason: u.recommend_reason.clone(),
                        },
                    )?;
                    stats.deep_analyzed_count += 1;

                    if u.info_gain >= NOVEL_INFO_GAIN_THRESHOLD
                        && let Some(cand) = out.novel_interest_candidate
                        && !cand.name.trim().is_empty()
                        && existing_names.insert(cand.name.trim().to_lowercase())
                    {
                        new_candidates.push(PendingInterestCandidate {
                            id: format!("cand_{}", Uuid::new_v4().simple()),
                            suggested_direction_id: cand.suggested_direction_id,
                            name: cand.name,
                            description: cand.description,
                            reason: cand.reason,
                            source_item_id: Some(u.article_id.clone()),
                            created_at: Utc::now().to_rfc3339(),
                        });
                    }
                    filter_log.record_stage_step(
                        &item.canonical_url,
                        FilterStage::DeepAnalysis,
                        "passed",
                        "P24 + slimmed P06",
                        Some(trace.model),
                        vec![
                            FilterScoreEntry::new("tool_hits", "背景资料数", executed_sources.len().to_string()),
                            FilterScoreEntry::new("blocks", "分析块数", blocks.len().to_string()),
                        ],
                        format!("完成 {} 个分析块（引用 {} 条背景资料）", blocks.len(), cited_sources.len()),
                        None,
                        None,
                    );
                }
                Err(err) => {
                    let msg = format!("P06 deep analysis item {}: {err}", u.article_id);
                    warn!("{msg}");
                    stats.errors.push(msg);
                    filter_log.record_stage_step(
                        &item.canonical_url,
                        FilterStage::DeepAnalysis,
                        "degraded",
                        "P24 + slimmed P06",
                        None,
                        Vec::new(),
                        format!("深度分析失败：{err}"),
                        None,
                        None,
                    );
                }
            }
        }

        if !new_candidates.is_empty() {
            let added = update_interests(&self.paths, |latest| {
                let mut seen: HashSet<String> = latest
                    .all_nodes()
                    .into_iter()
                    .map(|n| n.name.trim().to_lowercase())
                    .chain(
                        latest
                            .pending_candidates
                            .iter()
                            .map(|c| c.name.trim().to_lowercase()),
                    )
                    .collect();
                let mut count = 0usize;
                for cand in new_candidates {
                    if seen.insert(cand.name.trim().to_lowercase()) {
                        latest.pending_candidates.push(cand);
                        count += 1;
                    }
                }
                (count > 0, count)
            })?;
            stats.novel_candidates_added += added;
        }
        Ok(())
    }
}
