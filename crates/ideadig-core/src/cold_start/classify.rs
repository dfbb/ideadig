//! P28 LLM auto-classification of unrouted RSS sources into Content Profiles.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::mpsc;
use tracing::{info, warn};

use super::{ColdStartService, emit_progress};
use crate::content_profile::{ContentProfileCatalog, parse_profile_route};
use crate::daily_sync::{SyncProgress, pipeline::run_llm_queue};
use crate::error::Result;
use crate::prompts::{
    P28_BATCH_SIZE, P28ProfileOption, P28RssSourceCandidate, p28_rss_source_profile_classify,
    parse_p28_response,
};

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RssClassifySummary {
    pub total_rss: usize,
    pub already_classified: usize,
    pub classified: usize,
    pub failed: usize,
}

/// Summary returned by [`ColdStartService::sync_bookmarks_for_interests`].

impl ColdStartService {
    /// `profile_route` into the currently enabled Content Profiles via batched `P28` LLM calls.
    pub async fn classify_rss_sources(
        &self,
        progress: Option<mpsc::Sender<SyncProgress>>,
    ) -> Result<RssClassifySummary> {
        let rss_sources = self.db.list_enabled_rss_sources()?;
        if rss_sources.is_empty() {
            return Ok(RssClassifySummary::default());
        }

        let catalog = match &self.profile_catalog {
            Some(cat) => Arc::clone(cat),
            None => match ContentProfileCatalog::load(self.paths.clone(), None) {
                Ok(cat) => Arc::new(cat),
                Err(err) => {
                    warn!("skip rss auto-classification: failed to load profile catalog: {err}");
                    return Ok(RssClassifySummary {
                        total_rss: rss_sources.len(),
                        ..Default::default()
                    });
                }
            },
        };

        let snap = catalog.snapshot();
        let profile_options: Vec<P28ProfileOption> = snap
            .profiles
            .iter()
            .filter(|p| snap.config.policy_for(&p.definition.id).enabled)
            .map(|p| P28ProfileOption {
                id: p.definition.id.clone(),
                name: p.definition.display_name().to_owned(),
                match_md: p.match_md.clone(),
            })
            .collect();
        if profile_options.is_empty() {
            return Ok(RssClassifySummary {
                total_rss: rss_sources.len(),
                ..Default::default()
            });
        }
        let valid_profile_ids: Vec<&str> = profile_options.iter().map(|p| p.id.as_str()).collect();

        struct PendingSource {
            id: String,
            old_route: Option<String>,
            candidate: P28RssSourceCandidate,
        }

        let rss_ids: Vec<String> = rss_sources.iter().map(|s| s.id.clone()).collect();
        let tags_by_source = self.db.list_rss_source_tags_batch(&rss_ids)?;

        let mut summary = RssClassifySummary {
            total_rss: rss_sources.len(),
            ..Default::default()
        };
        let mut pending: Vec<PendingSource> = Vec::new();
        for src in rss_sources {
            let cfg_obj = serde_json::from_str::<Value>(&src.config_json)
                .ok()
                .and_then(|v| v.as_object().cloned())
                .unwrap_or_default();
            let old_route = cfg_obj
                .get("profile_route")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let parsed_route = parse_profile_route(cfg_obj.get("profile_route"));
            if let Some(ref existing_route) = parsed_route
                && catalog.get(existing_route).is_some()
            {
                summary.already_classified += 1;
                continue;
            }
            let xml_url = cfg_obj
                .get("xml_url")
                .or_else(|| cfg_obj.get("url"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let title = cfg_obj
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| xml_url.clone());
            let html_url = cfg_obj
                .get("html_url")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let category = tags_by_source.get(&src.id).and_then(|tags| {
                let filtered: Vec<&str> = tags
                    .iter()
                    .map(String::as_str)
                    .filter(|t| !t.starts_with("来源/"))
                    .collect();
                (!filtered.is_empty()).then(|| filtered.join(", "))
            });
            pending.push(PendingSource {
                id: src.id.clone(),
                old_route,
                candidate: P28RssSourceCandidate {
                    source_id: src.id,
                    title,
                    xml_url,
                    html_url,
                    category,
                    sample_titles: Vec::new(),
                },
            });
        }

        if pending.is_empty() {
            emit_progress(
                &progress,
                "rss_classify",
                summary.total_rss,
                summary.total_rss,
                format!(
                    "所有 {} 个 RSS 订阅源均已有有效内容分类，无需重新鉴别",
                    summary.total_rss
                ),
            );
            return Ok(summary);
        }

        if !self.llm.is_usable() {
            emit_progress(
                &progress,
                "rss_classify",
                0,
                pending.len(),
                format!("未配置可用 LLM，跳过 {} 个 RSS 订阅源的自动分类鉴别", pending.len()),
            );
            return Ok(summary);
        }

        let pending_ids: Vec<String> = pending.iter().map(|p| p.id.clone()).collect();
        if let Ok(title_map) = self.db.list_recent_titles_for_sources(&pending_ids, 3) {
            for item in &mut pending {
                if let Some(titles) = title_map.get(&item.id) {
                    item.candidate.sample_titles = titles.clone();
                }
            }
        }

        let pending_total = pending.len();
        emit_progress(
            &progress,
            "rss_classify",
            0,
            pending_total,
            format!("正在自动鉴别 {pending_total} 个导入 RSS 订阅源的内容分类…"),
        );

        let batch_ranges: Vec<(usize, usize)> = (0..pending_total)
            .step_by(P28_BATCH_SIZE)
            .map(|start| (start, (start + P28_BATCH_SIZE).min(pending_total)))
            .collect();
        let total_batches = batch_ranges.len();
        let mut prompts = Vec::with_capacity(total_batches);
        for &(start, end) in &batch_ranges {
            let cands: Vec<P28RssSourceCandidate> =
                pending[start..end].iter().map(|p| p.candidate.clone()).collect();
            prompts.push(p28_rss_source_profile_classify(&profile_options, &cands)?);
        }

        let mut batch_results: Vec<(usize, Result<String>)> = Vec::new();
        let llm_ref = &self.llm;
        run_llm_queue(
            llm_ref,
            total_batches,
            |bi| {
                let llm = llm_ref.clone();
                let prompt = prompts[bi].clone();
                async move {
                    let (_val, trace) = llm
                        .chat_json_with_trace::<Value>(&prompt.system, &prompt.user)
                        .await?;
                    Ok(trace.raw_output)
                }
            },
            |bi, res| batch_results.push((bi, res)),
        )
        .await;

        batch_results.sort_by_key(|(bi, _)| *bi);
        let mut processed = 0usize;
        for (bi, res) in batch_results {
            let (start, end) = batch_ranges[bi];
            let slice = &mut pending[start..end];
            let cands: Vec<P28RssSourceCandidate> =
                slice.iter().map(|p| p.candidate.clone()).collect();
            match res {
                Ok(raw_output) => match parse_p28_response(&raw_output, &cands, &valid_profile_ids) {
                    Ok(classified_list) => {
                        let mut matched_indices = vec![false; slice.len()];
                        for entry in classified_list {
                            if let Some(target) = slice.get_mut(entry.index) {
                                matched_indices[entry.index] = true;
                                if self.db.update_rss_source_route_if_unchanged(
                                    &target.id,
                                    &entry.profile_id,
                                    target.old_route.as_deref(),
                                )? {
                                    summary.classified += 1;
                                }
                            }
                        }
                        let missed = matched_indices.iter().filter(|&&m| !m).count();
                        summary.failed += missed;
                    }
                    Err(err) => {
                        warn!(batch = bi + 1, "P28 RSS classification parse failed: {err}");
                        summary.failed += slice.len();
                    }
                },
                Err(err) => {
                    warn!(batch = bi + 1, "P28 RSS classification LLM call failed: {err}");
                    summary.failed += slice.len();
                }
            }
            processed += slice.len();
            emit_progress(
                &progress,
                "rss_classify",
                processed,
                pending_total,
                format!(
                    "RSS 订阅源分类进度（批次 {}/{total_batches}）：已归类 {}/{pending_total}",
                    bi + 1,
                    summary.classified
                ),
            );
        }

        emit_progress(
            &progress,
            "rss_classify",
            pending_total,
            pending_total,
            format!(
                "RSS 订阅源自动分类完成：已归类 {}/{pending_total} 个源（保留既有分类 {} 个）",
                summary.classified, summary.already_classified
            ),
        );
        info!(
            total = summary.total_rss,
            already_classified = summary.already_classified,
            classified = summary.classified,
            failed = summary.failed,
            "RSS source auto-classification completed"
        );
        Ok(summary)
    }
}
