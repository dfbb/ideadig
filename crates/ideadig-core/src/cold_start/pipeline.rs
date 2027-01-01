//! Checkpointed cold-start Map-Reduce (P01/P02), Wiki seeding, and default config bootstrap.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use chrono::Utc;
use ideadig_connectors::RawFeedItem;
use ideadig_ingest::scan_directory;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tracing::{info, warn};

use super::bookmarks::BookmarkSyncSummary;
use super::checkpoint::ColdStartCheckpoint;
use super::interest_domain::InterestDomain;
use super::merge::merge_preserved_interests;
use super::{
    BOOKMARK_WIKI_BATCH_SIZE, ColdStartOptions, ColdStartService, DOC_MAP_MAX_CHARS,
    MAX_BOOKMARKS_PER_PLATFORM_FOR_WIKI, MAX_P02_REDUCE_ROUNDS, P02_REDUCE_CHAR_BUDGET,
    emit_progress,
};
use crate::config::{
    InterestsConfig, ProfileConfig, ensure_default_configs, load_interests, load_profile,
    save_profile,
};
use crate::content_profile::ContentProfileCatalog;
use crate::daily_sync::SyncProgress;
use crate::db::{CorpusDocRow, FeedFilter};
use crate::dedupe::dedupe_and_cluster;
use crate::error::{CoreError, Result};
use crate::llm::{ConcurrencyBackoff, LlmClient, LlmConcurrencyPermit};
use crate::prompts::{
    p01_cold_start_doc_map, p02_cold_start_doc_map_merge, p02_cold_start_profile_reduce,
};
use crate::wiki::{WikiEvolveJob, WikiSourcePayload, WikiTriggerKind};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ColdStartResult {
    pub job_id: String,
    pub docs_ingested: usize,
    pub bookmarks_ingested: usize,
    pub directions_count: usize,
    pub interest_nodes_count: usize,
    pub wiki_commits: usize,
}

/// Summary returned by [`ColdStartService::classify_rss_sources`].

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct P01DocMapOutput {
    topics: Vec<Value>,
    #[serde(default)]
    stances: Vec<Value>,
    #[serde(default)]
    worldview_signals: Vec<Value>,
    #[serde(default)]
    decision_criteria: Vec<Value>,
    #[serde(default)]
    style_observations: Value,
}

#[derive(Debug, Deserialize)]
struct P02ReduceOutput {
    interests: InterestsConfig,
    profile: ProfileConfig,
}

impl ColdStartService {
    /// Runs (or resumes) the 3-step checkpointed cold-start pipeline:
    /// - Step A: scan watched dirs + bookmark clusters -> P01 Map batches -> P02 Reduce -> `interests.yaml` & `profile.yaml`
    /// - Step B: initial `wiki/` population via `WikiUpdater`
    /// - Step C: ensure default `methodology.md` & config files exist without clobbering user edits
    pub async fn run_cold_start(&self, opts: ColdStartOptions) -> Result<ColdStartResult> {
        self.run_cold_start_with_progress(opts, None).await
    }

    /// Same as [`Self::run_cold_start`], emitting structured stage progress updates on `progress`.
    pub async fn run_cold_start_with_progress(
        &self,
        opts: ColdStartOptions,
        progress: Option<mpsc::Sender<SyncProgress>>,
    ) -> Result<ColdStartResult> {
        self.run_cold_start_with_progress_and_bookmark_report(opts, progress, None)
            .await
    }

    /// Runs cold start / interest generation while optionally capturing the internal bookmark
    /// sync summary (Chrome bridge connectivity & unauthenticated platforms) even if a later stage fails.
    pub async fn run_cold_start_with_progress_and_bookmark_report(
        &self,
        opts: ColdStartOptions,
        progress: Option<mpsc::Sender<SyncProgress>>,
        bookmark_report_out: Option<&std::sync::Mutex<Option<BookmarkSyncSummary>>>,
    ) -> Result<ColdStartResult> {
        self.paths.ensure_dirs()?;
        let started_at = Utc::now().to_rfc3339();

        let (job_id, mut checkpoint) = self.load_or_init_checkpoint(opts.resume_job_id.as_deref())?;
        self.save_job_state(&job_id, &started_at, "running", &checkpoint, None, None)?;

        let mut docs_ingested = 0usize;
        let mut bookmarks_ingested = 0usize;

        // ---- Step A: Ingest personal corpus + bookmarks & run Map-Reduce ----
        if !checkpoint.step_a_done {
            let mut existing_hashes = self.db.corpus_hash_map()?;
            let dir_total = opts.corpus_dirs.len();
            if dir_total > 0 {
                emit_progress(
                    &progress,
                    "corpus_scan",
                    0,
                    dir_total,
                    format!("正在扫描 {dir_total} 个本地个人文档目录…"),
                );
            }
            for (dir_idx, dir) in opts.corpus_dirs.iter().enumerate() {
                if !dir.exists() {
                    warn!(dir = %dir.display(), "cold-start corpus dir does not exist; skipping");
                    emit_progress(
                        &progress,
                        "corpus_scan",
                        dir_idx + 1,
                        dir_total.max(1),
                        format!("本地文档目录不存在，已跳过：{}", dir.display()),
                    );
                    continue;
                }
                let report = scan_directory(dir, &existing_hashes)
                    .map_err(|e| CoreError::Internal(format!("scan_directory failed: {e}")))?;
                let parsed_count = report.parsed.len();
                let error_count = report.errors.len();
                for parsed in report.parsed {
                    existing_hashes.insert(parsed.path.clone(), parsed.sha256.clone());
                    let doc_id = self.upsert_parsed_doc(&parsed, "watched_dir")?;
                    docs_ingested += 1;
                    if opts.skip_wiki_seed
                        && let Some(updater) = &self.wiki_updater
                        && let Ok(Some(row)) = self.db.get_corpus_doc(&doc_id)
                    {
                        let _ = updater
                            .enqueue(WikiEvolveJob {
                                trigger_kind: WikiTriggerKind::PersonalDoc,
                                source: WikiSourcePayload {
                                    source_id: row.id.clone(),
                                    kind: "personal_doc".to_owned(),
                                    title: row.title.clone(),
                                    locator: format!("corpus://{}", row.id),
                                    author: None,
                                    content: row
                                        .extracted_text
                                        .chars()
                                        .take(DOC_MAP_MAX_CHARS)
                                        .collect(),
                                    user_note: None,
                                },
                                hint_query: Some(row.title),
                                doc_sha256: Some(row.sha256),
                            })
                            .await;
                    }
                }
                let err_suffix = if error_count > 0 {
                    format!("，解析失败 {error_count} 个")
                } else {
                    String::new()
                };
                emit_progress(
                    &progress,
                    "corpus_scan",
                    dir_idx + 1,
                    dir_total.max(1),
                    format!(
                        "扫描目录完成（{}/{}）：{}（新增解析 {} 篇{}）",
                        dir_idx + 1,
                        dir_total,
                        dir.display(),
                        parsed_count,
                        err_suffix
                    ),
                );
            }

            if checkpoint.bookmark_clusters.is_empty() {
                if !opts.bookmark_platforms.is_empty() {
                    let bm_summary = self
                        .sync_bookmarks_for_interests_with_progress(
                            &opts.bookmark_platforms,
                            opts.max_bookmarks_per_platform,
                            progress.clone(),
                        )
                        .await?;
                    bookmarks_ingested += bm_summary.fetched_count;
                    if let Some(slot) = bookmark_report_out {
                        *slot.lock().unwrap_or_else(|p| p.into_inner()) = Some(bm_summary);
                    }
                }

                // Cluster persisted bookmarks (including both newly-fetched and previously-synced items)
                // bounded per platform so follow-up interest generation always reflects all saved bookmarks.
                let stored_bookmarks = self.db.query_feed(&FeedFilter {
                    is_bookmark: Some(true),
                    exclude_blocked_sources: true,
                    limit: Some(2500),
                    ..Default::default()
                })?;
                let mut per_platform: HashMap<String, usize> = HashMap::new();
                let mut raw_bookmarks: Vec<RawFeedItem> = Vec::new();
                for row in stored_bookmarks {
                    let count = per_platform.entry(row.platform.clone()).or_insert(0);
                    if *count >= MAX_BOOKMARKS_PER_PLATFORM_FOR_WIKI {
                        continue;
                    }
                    *count += 1;
                    raw_bookmarks.push(RawFeedItem {
                        external_id: row.external_id,
                        url: row.canonical_url,
                        title: row.title,
                        author: row.author,
                        platform: row.platform,
                        published_at: row.published_at,
                        content: row.raw_text,
                        is_bookmark: true,
                        needs_full_text: !row.full_text_fetched,
                    });
                }

                let raw_bm_count = raw_bookmarks.len();
                let mut clusters = dedupe_and_cluster(&raw_bookmarks);
                clusters.sort_by_key(|a| std::cmp::Reverse(a.members.len()));
                checkpoint.bookmark_clusters = clusters
                    .into_iter()
                    .take(25)
                    .map(|c| {
                        let mut platform_counts: HashMap<String, usize> = HashMap::new();
                        for m in &c.members {
                            *platform_counts.entry(m.platform.clone()).or_insert(0) += 1;
                        }
                        let titles: Vec<String> =
                            c.members.iter().take(5).map(|m| m.title.clone()).collect();
                        json!({
                            "cluster_id": c.cluster_id,
                            "platform_counts": platform_counts,
                            "representative_titles": titles,
                            "top_entities": Vec::<String>::new(),
                            "item_count": c.members.len(),
                        })
                    })
                    .collect();
                emit_progress(
                    &progress,
                    "bookmark_cluster",
                    1,
                    1,
                    if raw_bm_count > 0 {
                        format!(
                            "社媒收藏聚类完成：已载入 {raw_bm_count} 条收藏，聚合为 {} 个主题聚类",
                            checkpoint.bookmark_clusters.len()
                        )
                    } else {
                        "未检测到社媒收藏，将仅依据本地个人文档生成关注点".to_owned()
                    },
                );
                self.save_job_state(&job_id, &started_at, "running", &checkpoint, None, None)?;
            } else {
                emit_progress(
                    &progress,
                    "bookmark_cluster",
                    1,
                    1,
                    format!(
                        "复用检查点中的 {} 个社媒收藏主题聚类",
                        checkpoint.bookmark_clusters.len()
                    ),
                );
            }

            let active_docs = self.db.list_corpus_docs(Some("active"))?;
            emit_progress(
                &progress,
                "corpus_scan",
                1,
                1,
                format!(
                    "个人语料准备就绪：本次新增 {docs_ingested} 篇，累计有效文档 {} 篇",
                    active_docs.len()
                ),
            );
            if active_docs.is_empty() && checkpoint.bookmark_clusters.is_empty() {
                let err = CoreError::InvalidInput(
                    "暂无本地个人文档或社媒收藏，无法生成关注点".to_owned(),
                );
                self.save_job_state(
                    &job_id,
                    &started_at,
                    "failed",
                    &checkpoint,
                    None,
                    Some(err.to_string()),
                )?;
                return Err(err);
            }
            let batch_size = opts.batch_size.max(1);
            let chunks: Vec<&[CorpusDocRow]> = active_docs.chunks(batch_size).collect();
            let total_batches = chunks.len();

            let current_fingerprint = ColdStartCheckpoint::fingerprint_docs(&active_docs);
            let has_invalid_maps = checkpoint
                .doc_maps
                .iter()
                .any(|m| serde_json::from_value::<P01DocMapOutput>(m.clone()).is_err());
            let batch_size_changed =
                checkpoint.completed_doc_batches > 0 && checkpoint.batch_size != batch_size;
            let corpus_changed = checkpoint.completed_doc_batches > 0
                && checkpoint.corpus_fingerprint != current_fingerprint;
            if has_invalid_maps
                || batch_size_changed
                || corpus_changed
                || checkpoint.doc_maps.len() != checkpoint.completed_doc_batches
            {
                warn!(
                    job_id = %job_id,
                    completed = checkpoint.completed_doc_batches,
                    maps = checkpoint.doc_maps.len(),
                    prev_batch_size = checkpoint.batch_size,
                    batch_size,
                    has_invalid_maps,
                    corpus_changed,
                    "resetting incompatible or corrupted P01 doc_map checkpoint"
                );
                checkpoint.completed_doc_batches = 0;
                checkpoint.doc_maps.clear();
                checkpoint.reduce_round = 0;
                checkpoint.reduce_inputs.clear();
                checkpoint.reduce_outputs.clear();
                checkpoint.reduce_completed_chunks = 0;
                emit_progress(
                    &progress,
                    "doc_map",
                    0,
                    total_batches,
                    "检测到旧检查点存在异常批次、语料变化或批大小变化，将重新执行 P01 文档提炼…",
                );
            }
            checkpoint.batch_size = batch_size;
            checkpoint.corpus_fingerprint = current_fingerprint;

            if total_batches == 0 {
                emit_progress(
                    &progress,
                    "doc_map",
                    1,
                    1,
                    format!(
                        "无本地文档，直接使用 {} 个社媒收藏聚类进入关注点归约",
                        checkpoint.bookmark_clusters.len()
                    ),
                );
            } else if checkpoint.completed_doc_batches > 0 {
                emit_progress(
                    &progress,
                    "doc_map",
                    checkpoint.completed_doc_batches.min(total_batches),
                    total_batches,
                    format!(
                        "断点续传：已复用 {}/{} 个 P01 文档提取批次",
                        checkpoint.completed_doc_batches.min(total_batches),
                        total_batches
                    ),
                );
            }

            let mut pending_batches: VecDeque<usize> =
                (checkpoint.completed_doc_batches..total_batches).collect();
            let mut buffered_maps: HashMap<usize, Value> = HashMap::new();
            let mut join_set: tokio::task::JoinSet<(
                usize,
                LlmConcurrencyPermit,
                Result<P01DocMapOutput>,
            )> = tokio::task::JoinSet::new();
            let mut last_logged_lowered: Option<(usize, usize)> = None;

            if !pending_batches.is_empty() {
                let done_before = checkpoint.completed_doc_batches + buffered_maps.len();
                let global_limit = self.llm.current_concurrency();
                let global_in_flight = self.llm.in_flight_concurrency();
                emit_progress(
                    &progress,
                    "doc_map",
                    done_before,
                    total_batches,
                    format!(
                        "P01 文档语义提取（全局并发 {global_in_flight}/{global_limit}）：排队处理剩余 {} 批（已完成 {done_before}/{total_batches}）…",
                        pending_batches.len()
                    ),
                );
            }

            while !pending_batches.is_empty() || !join_set.is_empty() {
                tokio::select! {
                    biased;

                    Some(joined) = join_set.join_next(), if !join_set.is_empty() => {
                        match joined {
                            Ok((idx, permit, Ok(map_out))) => {
                                drop(permit);
                                buffered_maps.insert(idx, serde_json::to_value(&map_out)?);

                                let mut checkpoint_advanced = false;
                                while let Some(val) =
                                    buffered_maps.remove(&checkpoint.completed_doc_batches)
                                {
                                    checkpoint.doc_maps.push(val);
                                    checkpoint.completed_doc_batches += 1;
                                    checkpoint_advanced = true;
                                }
                                if checkpoint_advanced {
                                    self.save_job_state(
                                        &job_id,
                                        &started_at,
                                        "running",
                                        &checkpoint,
                                        None,
                                        None,
                                    )?;
                                }

                                let done_now =
                                    checkpoint.completed_doc_batches + buffered_maps.len();
                                let global_limit = self.llm.current_concurrency();
                                let global_in_flight = self.llm.in_flight_concurrency();
                                emit_progress(
                                    &progress,
                                    "doc_map",
                                    done_now,
                                    total_batches,
                                    format!(
                                        "P01 文档语义提取（全局并发 {global_in_flight}/{global_limit}）：已完成 {done_now}/{total_batches} 批"
                                    ),
                                );
                            }
                            Ok((idx, permit, Err(err))) => {
                                let backoff =
                                    self.llm.backoff_concurrency_from(permit.acquired_limit());
                                drop(permit);
                                let done_now =
                                    checkpoint.completed_doc_batches + buffered_maps.len();
                                match backoff {
                                    ConcurrencyBackoff::SteppedDown { prev, next } => {
                                        last_logged_lowered = Some((prev, next));
                                        warn!(
                                            batch_idx = idx + 1,
                                            prev_concurrency = prev,
                                            next_concurrency = next,
                                            error = %err,
                                            "P01 LLM batch failed; stepping down global concurrency and retrying"
                                        );
                                        emit_progress(
                                            &progress,
                                            "doc_map",
                                            done_now,
                                            total_batches,
                                            format!(
                                                "P01 第 {} 批出错，全局 LLM 并发上限由 {prev} 降至 {next}，重新入队重试：{err}",
                                                idx + 1
                                            ),
                                        );
                                        pending_batches.push_front(idx);
                                    }
                                    ConcurrencyBackoff::AlreadyLowered { prev, current } => {
                                        warn!(
                                            batch_idx = idx + 1,
                                            observed_concurrency = prev,
                                            current_concurrency = current,
                                            error = %err,
                                            "P01 LLM batch failed after global concurrency was lowered; retrying"
                                        );
                                        if last_logged_lowered != Some((prev, current)) {
                                            last_logged_lowered = Some((prev, current));
                                            emit_progress(
                                                &progress,
                                                "doc_map",
                                                done_now,
                                                total_batches,
                                                format!(
                                                    "P01 第 {} 批出错（全局并发已由 {prev} 降至 {current}），重新入队重试：{err}",
                                                    idx + 1
                                                ),
                                            );
                                        }
                                        pending_batches.push_front(idx);
                                    }
                                    ConcurrencyBackoff::AtMinimum => {
                                        join_set.abort_all();
                                        self.save_job_state(
                                            &job_id,
                                            &started_at,
                                            "failed",
                                            &checkpoint,
                                            None,
                                            Some(err.to_string()),
                                        )?;
                                        return Err(err);
                                    }
                                }
                            }
                            Err(join_err) => {
                                join_set.abort_all();
                                let err = CoreError::Internal(format!(
                                    "P01 doc_map worker panicked: {join_err}"
                                ));
                                self.save_job_state(
                                    &job_id,
                                    &started_at,
                                    "failed",
                                    &checkpoint,
                                    None,
                                    Some(err.to_string()),
                                )?;
                                return Err(err);
                            }
                        }
                    }

                    permit = self.llm.acquire_concurrency_permit(), if !pending_batches.is_empty() => {
                        let Some(idx) = pending_batches.pop_front() else {
                            drop(permit);
                            continue;
                        };
                        let chunk = chunks[idx];
                        let docs_payload: Vec<Value> = chunk
                            .iter()
                            .map(|d| {
                                let content: String =
                                    d.extracted_text.chars().take(DOC_MAP_MAX_CHARS).collect();
                                json!({
                                    "doc_id": d.id,
                                    "path": d.path,
                                    "title": d.title,
                                    "word_count": d.word_count,
                                    "content": content,
                                })
                            })
                            .collect();
                        let prompt = p01_cold_start_doc_map(
                            idx + 1,
                            total_batches,
                            &serde_json::to_string(&docs_payload)?,
                        );
                        let llm = self.llm.clone();
                        let prio = crate::llm::current_llm_priority();
                        join_set.spawn(crate::llm::with_llm_priority(prio, async move {
                            let (permit, res) = LlmClient::run_with_permit(permit, async move {
                                llm.chat_json::<P01DocMapOutput>(&prompt.system, &prompt.user)
                                    .await
                            })
                            .await;
                            (idx, permit, res)
                        }));
                    }
                }
            }

            let mut final_doc_maps = checkpoint.doc_maps.clone();
            if compact_json_chars(&final_doc_maps) > P02_REDUCE_CHAR_BUDGET
                && final_doc_maps.len() > 1
            {
                if checkpoint.reduce_inputs.is_empty() {
                    checkpoint.reduce_round = 1;
                    checkpoint.reduce_inputs = final_doc_maps;
                    checkpoint.reduce_outputs.clear();
                    checkpoint.reduce_completed_chunks = 0;
                    self.save_job_state(&job_id, &started_at, "running", &checkpoint, None, None)?;
                }

                while compact_json_chars(&checkpoint.reduce_inputs) > P02_REDUCE_CHAR_BUDGET
                    && checkpoint.reduce_inputs.len() > 1
                    && checkpoint.reduce_round <= MAX_P02_REDUCE_ROUNDS
                {
                    let chunks = partition_doc_maps_for_budget(
                        &checkpoint.reduce_inputs,
                        P02_REDUCE_CHAR_BUDGET,
                    );
                    if chunks.len() >= checkpoint.reduce_inputs.len() {
                        break;
                    }
                    let total_chunks = chunks.len();
                    let round = checkpoint.reduce_round;
                    if checkpoint.reduce_completed_chunks > 0 {
                        emit_progress(
                            &progress,
                            "profile_reduce",
                            checkpoint.reduce_completed_chunks.min(total_chunks),
                            total_chunks,
                            format!(
                                "断点续传：P02 第 {round} 轮分层归并已复用 {}/{total_chunks} 组",
                                checkpoint.reduce_completed_chunks.min(total_chunks)
                            ),
                        );
                    }
                    let mut pending_chunks: VecDeque<usize> =
                        (checkpoint.reduce_completed_chunks..total_chunks).collect();
                    let mut buffered_merged: HashMap<usize, Value> = HashMap::new();
                    let mut join_set: tokio::task::JoinSet<(
                        usize,
                        LlmConcurrencyPermit,
                        Result<P01DocMapOutput>,
                    )> = tokio::task::JoinSet::new();
                    let mut last_logged_lowered: Option<(usize, usize)> = None;

                    if !pending_chunks.is_empty() {
                        let done_before =
                            checkpoint.reduce_completed_chunks + buffered_merged.len();
                        let global_limit = self.llm.current_concurrency();
                        let global_in_flight = self.llm.in_flight_concurrency();
                        emit_progress(
                            &progress,
                            "profile_reduce",
                            done_before,
                            total_chunks,
                            format!(
                                "P02 分层归并（第 {round} 轮，全局并发 {global_in_flight}/{global_limit}）：排队合并剩余 {} 组（已完成 {done_before}/{total_chunks}）…",
                                pending_chunks.len()
                            ),
                        );
                    }

                    while !pending_chunks.is_empty() || !join_set.is_empty() {
                        tokio::select! {
                            biased;

                            Some(joined) = join_set.join_next(), if !join_set.is_empty() => {
                                match joined {
                                    Ok((chunk_idx, permit, Ok(merged))) => {
                                        drop(permit);
                                        buffered_merged
                                            .insert(chunk_idx, serde_json::to_value(&merged)?);

                                        let mut advanced = false;
                                        while let Some(val) = buffered_merged
                                            .remove(&checkpoint.reduce_completed_chunks)
                                        {
                                            checkpoint.reduce_outputs.push(val);
                                            checkpoint.reduce_completed_chunks += 1;
                                            advanced = true;
                                        }
                                        if advanced {
                                            self.save_job_state(
                                                &job_id,
                                                &started_at,
                                                "running",
                                                &checkpoint,
                                                None,
                                                None,
                                            )?;
                                        }

                                        let done_now = checkpoint.reduce_completed_chunks
                                            + buffered_merged.len();
                                        let global_limit = self.llm.current_concurrency();
                                        let global_in_flight = self.llm.in_flight_concurrency();
                                        emit_progress(
                                            &progress,
                                            "profile_reduce",
                                            done_now,
                                            total_chunks,
                                            format!(
                                                "P02 分层归并（第 {round} 轮，全局并发 {global_in_flight}/{global_limit}）：已完成 {done_now}/{total_chunks} 组"
                                            ),
                                        );
                                    }
                                    Ok((chunk_idx, permit, Err(err))) => {
                                        let backoff = self
                                            .llm
                                            .backoff_concurrency_from(permit.acquired_limit());
                                        drop(permit);
                                        let done_now = checkpoint.reduce_completed_chunks
                                            + buffered_merged.len();
                                        match backoff {
                                            ConcurrencyBackoff::SteppedDown { prev, next } => {
                                                last_logged_lowered = Some((prev, next));
                                                warn!(
                                                    round,
                                                    chunk_idx = chunk_idx + 1,
                                                    prev_concurrency = prev,
                                                    next_concurrency = next,
                                                    error = %err,
                                                    "P02 merge chunk failed; stepping down global concurrency and retrying"
                                                );
                                                emit_progress(
                                                    &progress,
                                                    "profile_reduce",
                                                    done_now,
                                                    total_chunks,
                                                    format!(
                                                        "P02 第 {} 组归并出错，全局 LLM 并发上限由 {prev} 降至 {next}，重新入队重试：{err}",
                                                        chunk_idx + 1
                                                    ),
                                                );
                                                pending_chunks.push_front(chunk_idx);
                                            }
                                            ConcurrencyBackoff::AlreadyLowered {
                                                prev,
                                                current,
                                            } => {
                                                warn!(
                                                    round,
                                                    chunk_idx = chunk_idx + 1,
                                                    observed_concurrency = prev,
                                                    current_concurrency = current,
                                                    error = %err,
                                                    "P02 merge chunk failed after global concurrency was lowered; retrying"
                                                );
                                                if last_logged_lowered != Some((prev, current)) {
                                                    last_logged_lowered = Some((prev, current));
                                                    emit_progress(
                                                        &progress,
                                                        "profile_reduce",
                                                        done_now,
                                                        total_chunks,
                                                        format!(
                                                            "P02 第 {} 组归并出错（全局并发已由 {prev} 降至 {current}），重新入队重试：{err}",
                                                            chunk_idx + 1
                                                        ),
                                                    );
                                                }
                                                pending_chunks.push_front(chunk_idx);
                                            }
                                            ConcurrencyBackoff::AtMinimum => {
                                                join_set.abort_all();
                                                self.save_job_state(
                                                    &job_id,
                                                    &started_at,
                                                    "failed",
                                                    &checkpoint,
                                                    None,
                                                    Some(err.to_string()),
                                                )?;
                                                return Err(err);
                                            }
                                        }
                                    }
                                    Err(join_err) => {
                                        join_set.abort_all();
                                        let err = CoreError::Internal(format!(
                                            "P02 merge worker panicked: {join_err}"
                                        ));
                                        self.save_job_state(
                                            &job_id,
                                            &started_at,
                                            "failed",
                                            &checkpoint,
                                            None,
                                            Some(err.to_string()),
                                        )?;
                                        return Err(err);
                                    }
                                }
                            }

                            permit = self.llm.acquire_concurrency_permit(), if !pending_chunks.is_empty() => {
                                let Some(chunk_idx) = pending_chunks.pop_front() else {
                                    drop(permit);
                                    continue;
                                };
                                let merge_prompt = p02_cold_start_doc_map_merge(
                                    round,
                                    chunk_idx + 1,
                                    total_chunks,
                                    &serde_json::to_string(&chunks[chunk_idx])?,
                                );
                                let llm = self.llm.clone();
                                let prio = crate::llm::current_llm_priority();
                                join_set.spawn(crate::llm::with_llm_priority(prio, async move {
                                    let (permit, res) =
                                        LlmClient::run_with_permit(permit, async move {
                                            llm.chat_json::<P01DocMapOutput>(
                                                &merge_prompt.system,
                                                &merge_prompt.user,
                                            )
                                            .await
                                        })
                                        .await;
                                    (chunk_idx, permit, res)
                                }));
                            }
                        }
                    }
                    checkpoint.reduce_inputs = std::mem::take(&mut checkpoint.reduce_outputs);
                    checkpoint.reduce_completed_chunks = 0;
                    checkpoint.reduce_round += 1;
                    self.save_job_state(&job_id, &started_at, "running", &checkpoint, None, None)?;
                }

                final_doc_maps = checkpoint.reduce_inputs.clone();
            }

            let reduce_maps_json =
                serialize_doc_maps_within_budget(&final_doc_maps, P02_REDUCE_CHAR_BUDGET)?;
            let reduce_bookmarks_json = serde_json::to_string(&checkpoint.bookmark_clusters)?;
            emit_progress(
                &progress,
                "profile_reduce",
                0,
                1,
                format!(
                    "P02 认知归约：正在汇总 {} 组文档提炼结果（{} 字符）与 {} 个收藏聚类，生成分层关注点与认知画像…",
                    final_doc_maps.len(),
                    reduce_maps_json.chars().count(),
                    checkpoint.bookmark_clusters.len()
                ),
            );
            let reduce_prompt =
                p02_cold_start_profile_reduce(&reduce_maps_json, &reduce_bookmarks_json);
            let reduced: P02ReduceOutput = match self
                .llm
                .chat_json(&reduce_prompt.system, &reduce_prompt.user)
                .await
            {
                Ok(v) => v,
                Err(err) => {
                    self.save_job_state(
                        &job_id,
                        &started_at,
                        "failed",
                        &checkpoint,
                        None,
                        Some(err.to_string()),
                    )?;
                    return Err(err);
                }
            };

            let generated_interests = reduced.interests;
            let skip_wiki_seed = opts.skip_wiki_seed;
            let update_outcome =
                crate::config::update_interests(&self.paths, |existing_interests| {
                    let merged =
                        merge_preserved_interests(existing_interests, generated_interests);
                    if skip_wiki_seed
                        && existing_interests.has_interest_nodes()
                        && !merged.has_interest_nodes()
                    {
                        return (
                            false,
                            Err("P02 增量重算未返回任何有效关注点，已保留既有关注点配置"),
                        );
                    }
                    let counts = (merged.directions.len(), merged.all_nodes().len());
                    *existing_interests = merged;
                    (true, Ok(counts))
                })?;
            let (dirs_cnt, nodes_cnt) = match update_outcome {
                Ok(counts) => counts,
                Err(msg) => {
                    let err = CoreError::Llm(msg.to_owned());
                    self.save_job_state(
                        &job_id,
                        &started_at,
                        "failed",
                        &checkpoint,
                        None,
                        Some(err.to_string()),
                    )?;
                    return Err(err);
                }
            };

            let existing_profile = load_profile(&self.paths).unwrap_or_default();
            let existing_profile_empty = existing_profile.worldview.is_empty()
                && existing_profile.stances.is_empty()
                && existing_profile.criteria.is_empty()
                && existing_profile.writing_style.summary.trim().is_empty()
                && existing_profile.writing_style.tone.trim().is_empty()
                && existing_profile.writing_style.structure_rules.is_empty()
                && existing_profile.writing_style.ppt_rules.is_empty()
                && existing_profile.writing_style.samples.is_empty();
            let (worldview_cnt, stances_cnt, profile_preserved) = if existing_profile_empty {
                save_profile(&self.paths, &reduced.profile)?;
                (
                    reduced.profile.worldview.len(),
                    reduced.profile.stances.len(),
                    false,
                )
            } else {
                (
                    existing_profile.worldview.len(),
                    existing_profile.stances.len(),
                    true,
                )
            };
            checkpoint.step_a_done = true;
            self.save_job_state(&job_id, &started_at, "running", &checkpoint, None, None)?;
            emit_progress(
                &progress,
                "profile_reduce",
                1,
                1,
                if profile_preserved {
                    format!(
                        "P02 归约完成：生成 {dirs_cnt} 个关注方向 / {nodes_cnt} 个关注点，保留已有个人画像（{worldview_cnt} 条世界观 / {stances_cnt} 条个人观点）"
                    )
                } else {
                    format!(
                        "P02 归约完成：生成 {dirs_cnt} 个关注方向 / {nodes_cnt} 个关注点，{worldview_cnt} 条世界观 / {stances_cnt} 条个人观点"
                    )
                },
            );
        }

        // ---- Step B: Initial Wiki population ----
        if opts.skip_wiki_seed && !checkpoint.step_b_done {
            checkpoint.step_b_done = true;
            self.save_job_state(&job_id, &started_at, "running", &checkpoint, None, None)?;
        }
        if !checkpoint.step_b_done {
            if let Some(updater) = &self.wiki_updater {
                let seed_limit = opts.initial_wiki_seed_limit.max(1);
                let active_docs = self.db.list_corpus_docs(Some("active"))?;
                let doc_seed_total = active_docs.len().min(seed_limit);
                let bm_batches: Vec<&[Value]> = checkpoint
                    .bookmark_clusters
                    .chunks(BOOKMARK_WIKI_BATCH_SIZE)
                    .collect();
                let bm_batch_total = bm_batches.len();
                let total_wiki_steps = (doc_seed_total + bm_batch_total).max(1);
                let mut completed_wiki_steps = checkpoint
                    .processed_doc_ids
                    .len()
                    .min(doc_seed_total)
                    + checkpoint.step_b_bookmark_batches_done.min(bm_batch_total);

                if doc_seed_total + bm_batch_total > 0 {
                    emit_progress(
                        &progress,
                        "wiki_seed",
                        completed_wiki_steps,
                        total_wiki_steps,
                        format!(
                            "开始初始化 LLM Wiki：待演化 {} 篇个人文档 + {} 批收藏聚类",
                            doc_seed_total, bm_batch_total
                        ),
                    );
                }

                for doc in &active_docs {
                    if checkpoint.processed_doc_ids.len() >= seed_limit {
                        break;
                    }
                    if checkpoint.processed_doc_ids.iter().any(|id| id == &doc.id) {
                        continue;
                    }
                    emit_progress(
                        &progress,
                        "wiki_seed",
                        completed_wiki_steps,
                        total_wiki_steps,
                        format!(
                            "正在将个人文档写入 Wiki（{}/{}）：{}",
                            completed_wiki_steps + 1,
                            total_wiki_steps,
                            doc.title
                        ),
                    );
                    let job = WikiEvolveJob {
                        trigger_kind: WikiTriggerKind::PersonalDoc,
                        source: WikiSourcePayload {
                            source_id: doc.id.clone(),
                            kind: "personal_doc".to_owned(),
                            title: doc.title.clone(),
                            locator: format!("corpus://{}", doc.id),
                            author: None,
                            content: doc.extracted_text.chars().take(DOC_MAP_MAX_CHARS).collect(),
                            user_note: None,
                        },
                        hint_query: Some(doc.title.clone()),
                        doc_sha256: Some(doc.sha256.clone()),
                    };
                    let doc_report = match updater.enqueue(job).await {
                        Ok(report) => report,
                        Err(err) => {
                            warn!(doc_id = %doc.id, "cold-start wiki seed failed: {err}");
                            self.save_job_state(
                                &job_id,
                                &started_at,
                                "failed",
                                &checkpoint,
                                None,
                                Some(err.to_string()),
                            )?;
                            return Err(err);
                        }
                    };
                    checkpoint.processed_doc_ids.push(doc.id.clone());
                    if !doc_report.skipped {
                        checkpoint.wiki_seeded_count += 1;
                    }
                    completed_wiki_steps += 1;
                    self.save_job_state(
                        &job_id,
                        &started_at,
                        "running",
                        &checkpoint,
                        None,
                        None,
                    )?;
                    emit_progress(
                        &progress,
                        "wiki_seed",
                        completed_wiki_steps,
                        total_wiki_steps,
                        format!(
                            "完成文档 Wiki 演化（{}/{}）：{}",
                            completed_wiki_steps, total_wiki_steps, doc.title
                        ),
                    );
                }

                // Seed high-signal bookmark clusters across platforms in bounded batches
                // strictly as ColdStartBookmark (NO `[MY_STANCE]`).
                for (batch_idx, batch) in bm_batches.iter().enumerate() {
                    if batch_idx < checkpoint.step_b_bookmark_batches_done {
                        continue;
                    }
                    emit_progress(
                        &progress,
                        "wiki_seed",
                        completed_wiki_steps,
                        total_wiki_steps,
                        format!(
                            "正在将社媒收藏聚类写入 Wiki（批次 {}/{}，总进度 {}/{}）…",
                            batch_idx + 1,
                            bm_batch_total,
                            completed_wiki_steps + 1,
                            total_wiki_steps
                        ),
                    );
                    let job = WikiEvolveJob {
                        trigger_kind: WikiTriggerKind::ColdStartBookmark,
                        source: WikiSourcePayload {
                            source_id: format!("cold_start_bookmarks_batch_{}", batch_idx + 1),
                            kind: "bookmark".to_owned(),
                            title: format!("历史社媒收藏主题聚类（批次 {}）", batch_idx + 1),
                            locator: format!("bookmarks://cold_start/batch_{}", batch_idx + 1),
                            author: None,
                            content: serde_json::to_string(batch)?,
                            user_note: None,
                        },
                        hint_query: None,
                        doc_sha256: None,
                    };
                    let bm_report = match updater.enqueue(job).await {
                        Ok(report) => report,
                        Err(err) => {
                            warn!(
                                batch = batch_idx + 1,
                                "cold-start bookmark wiki seed failed: {err}"
                            );
                            self.save_job_state(
                                &job_id,
                                &started_at,
                                "failed",
                                &checkpoint,
                                None,
                                Some(err.to_string()),
                            )?;
                            return Err(err);
                        }
                    };
                    if !bm_report.skipped {
                        checkpoint.wiki_seeded_count += 1;
                    }
                    checkpoint.step_b_bookmark_batches_done = batch_idx + 1;
                    completed_wiki_steps += 1;
                    self.save_job_state(
                        &job_id,
                        &started_at,
                        "running",
                        &checkpoint,
                        None,
                        None,
                    )?;
                    emit_progress(
                        &progress,
                        "wiki_seed",
                        completed_wiki_steps,
                        total_wiki_steps,
                        format!(
                            "完成收藏聚类 Wiki 演化（批次 {}/{}，总进度 {}/{}）",
                            batch_idx + 1,
                            bm_batch_total,
                            completed_wiki_steps,
                            total_wiki_steps
                        ),
                    );
                }
            }
            checkpoint.step_b_done = true;
            self.save_job_state(&job_id, &started_at, "running", &checkpoint, None, None)?;
        }

        // ---- Step C: Ensure default methodology.md & config files ----
        if !checkpoint.step_c_done {
            ensure_default_configs(&self.paths)?;
            checkpoint.step_c_done = true;
        }

        // ---- Step D: Initialize Rocchio prior & v1 interest persona when wired ----
        if let Some(interest_model) = &self.interest_model {
            emit_progress(
                &progress,
                "interest_bootstrap",
                0,
                1,
                "正在初始化本地兴趣原型与首版自然语言兴趣画像…",
            );
            let catalog = match &self.profile_catalog {
                Some(cat) => Arc::clone(cat),
                None => Arc::new(ContentProfileCatalog::load(self.paths.clone(), None)?),
            };
            let domain = InterestDomain::new(
                self.paths.clone(),
                Arc::clone(&self.db),
                self.llm.clone(),
                Arc::clone(interest_model),
                catalog,
            );
            if let Err(err) = domain.bootstrap_after_cold_start().await {
                self.save_job_state(
                    &job_id,
                    &started_at,
                    "failed",
                    &checkpoint,
                    None,
                    Some(err.to_string()),
                )?;
                return Err(err);
            }
            emit_progress(
                &progress,
                "interest_bootstrap",
                1,
                1,
                "本地兴趣原型与首版兴趣画像初始化完成",
            );
        }

        // ---- Step E: Auto-classify imported RSS sources into enabled Content Profiles ----
        if let Err(err) = self.classify_rss_sources(progress.clone()).await {
            warn!("cold-start RSS source auto-classification skipped due to error: {err}");
            emit_progress(
                &progress,
                "rss_classify",
                1,
                1,
                format!("RSS 订阅源自动分类跳过：{err}"),
            );
        }

        let final_interests = load_interests(&self.paths)?;
        let result = ColdStartResult {
            job_id: job_id.clone(),
            docs_ingested,
            bookmarks_ingested,
            directions_count: final_interests.directions.len(),
            interest_nodes_count: final_interests.all_nodes().len(),
            wiki_commits: checkpoint.wiki_seeded_count,
        };

        self.save_job_state(
            &job_id,
            &started_at,
            "completed",
            &checkpoint,
            Some(serde_json::to_string(&result)?),
            None,
        )?;
        emit_progress(
            &progress,
            "finalize",
            1,
            1,
            format!(
                "关注点生成完成：{} 个方向 / {} 个关注点 / {} 次 Wiki 提交",
                result.directions_count, result.interest_nodes_count, result.wiki_commits
            ),
        );
        info!(job_id = %job_id, "cold-start completed");
        Ok(result)
    }
}

fn compact_json_chars(items: &[Value]) -> usize {
    serde_json::to_string(items)
        .map(|s| s.chars().count())
        .unwrap_or(usize::MAX)
}

fn trim_single_doc_map_to_budget(map: &Value, max_chars: usize) -> Value {
    let Ok(mut parsed) = serde_json::from_value::<P01DocMapOutput>(map.clone()) else {
        return map.clone();
    };
    let limits = [
        (12usize, 14usize, 10usize, 10usize),
        (8, 10, 6, 6),
        (6, 6, 4, 4),
        (4, 4, 3, 3),
    ];
    for (t_cap, s_cap, w_cap, d_cap) in limits {
        if serde_json::to_string(&parsed)
            .map(|s| s.chars().count())
            .unwrap_or(usize::MAX)
            <= max_chars
        {
            break;
        }
        parsed.topics.truncate(t_cap);
        parsed.stances.truncate(s_cap);
        parsed.worldview_signals.truncate(w_cap);
        parsed.decision_criteria.truncate(d_cap);
        if let Some(excerpts) = parsed
            .style_observations
            .get_mut("verbatim_excerpts")
            .and_then(Value::as_array_mut)
        {
            excerpts.truncate(1);
        }
    }
    serde_json::to_value(parsed).unwrap_or_else(|_| map.clone())
}

fn partition_doc_maps_for_budget(maps: &[Value], max_chars: usize) -> Vec<Vec<Value>> {
    let mut chunks: Vec<Vec<Value>> = Vec::new();
    let mut current: Vec<Value> = Vec::new();
    let mut current_chars = 2usize; // "[]"

    for item in maps {
        let mut candidate = item.clone();
        let mut item_chars = serde_json::to_string(&candidate)
            .map(|s| s.chars().count())
            .unwrap_or(max_chars);
        if item_chars + 2 > max_chars {
            candidate = trim_single_doc_map_to_budget(&candidate, max_chars.saturating_sub(2));
            item_chars = serde_json::to_string(&candidate)
                .map(|s| s.chars().count())
                .unwrap_or(max_chars);
        }
        let added = item_chars + usize::from(!current.is_empty());
        if !current.is_empty() && current_chars + added > max_chars {
            chunks.push(std::mem::take(&mut current));
            current_chars = 2;
        }
        current_chars += item_chars + usize::from(!current.is_empty());
        current.push(candidate);
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

fn serialize_doc_maps_within_budget(maps: &[Value], max_chars: usize) -> Result<String> {
    let raw = serde_json::to_string(maps)?;
    if raw.chars().count() <= max_chars || maps.is_empty() {
        return Ok(raw);
    }
    let per_item_budget = (max_chars / maps.len()).max(1500);
    let trimmed: Vec<Value> = maps
        .iter()
        .map(|m| trim_single_doc_map_to_budget(m, per_item_budget))
        .collect();
    Ok(serde_json::to_string(&trimmed)?)
}
