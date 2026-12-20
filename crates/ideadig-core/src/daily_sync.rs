//! Daily collection, deduplication/clustering, JEV filtering, rate-limited Stage 2 hydration,
//! LLM summarization (`P06`), ranking, and bookmark-only Wiki dispatch.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use chrono::{DateTime, Utc};
use ideadig_connectors::{RawFeedItem, RssConnector, SocialConnector};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{Semaphore, mpsc};
use tracing::{info, warn};
use uuid::Uuid;

use crate::config::{
    MAX_BOOKMARKS_HARD_CAP, PendingInterestCandidate, load_interests, load_methodology,
    load_profile, load_settings, save_interests,
};
use crate::db::{Database, FeedEnrichmentUpdate, JobRunRow, NewFeedItem, UpsertOutcome};
use crate::dedupe::{canonicalize_url, dedupe_and_cluster};
use crate::error::Result;
use crate::feedback::{FeedbackAction, FeedbackService};
use crate::jev::{JevClient, JevInput, JevNodeSpec, passes_jev_gate};
use crate::llm::LlmClient;
use crate::paths::AppPaths;
use crate::prompts::{p03_active_search_query_planner, p06_daily_item_summarize_analyze};
use crate::ranking::{
    DEFAULT_MMR_LAMBDA, RankInput, RankedFeedItem, compute_history_score, compute_rank_score,
    mmr_rerank,
};
use crate::wiki::WikiStore;

const RSS_CONCURRENCY: usize = 6;
const HYDRATE_CONCURRENCY: usize = 2;
const P06_CONTENT_MAX_CHARS: usize = 6000;
const LONG_FORM_CHAR_THRESHOLD: usize = 4000;

/// Trigger origin for a daily sync execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncTrigger {
    Manual,
    Scheduled,
    CatchUp,
}

/// Optional execution controls for [`DailySyncService::run_daily_sync_with_options`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SyncOptions {
    pub force: bool,
    pub platforms: Option<Vec<String>>,
}

impl SyncTrigger {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Scheduled => "scheduled",
            Self::CatchUp => "catch_up",
        }
    }
}

/// Incremental progress update emitted over the sync progress channel.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncProgress {
    pub stage: String,
    pub current: usize,
    pub total: usize,
    pub message: String,
}

/// Final summary statistics of a daily sync run.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DailySyncStats {
    pub job_id: String,
    pub trigger: String,
    pub rss_fetched: usize,
    pub search_fetched: usize,
    pub bookmarks_fetched: usize,
    pub clusters_total: usize,
    pub jev_passed: usize,
    pub jev_degraded: bool,
    pub hydrated: usize,
    pub summarized: usize,
    pub novel_candidates_added: usize,
    pub bookmark_wiki_commits: usize,
    pub errors: Vec<String>,
}

/// Checkpoint state persisted to `job_runs.checkpoint_json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DailySyncCheckpoint {
    pub collected: bool,
    pub jev_done: bool,
    pub enriched_ids: Vec<String>,
    pub ranked: bool,
}

#[derive(Debug, Deserialize)]
struct P03QueryPlan {
    #[serde(default)]
    queries: Vec<P03PlannedQuery>,
}

#[derive(Debug, Deserialize)]
struct P03PlannedQuery {
    platform: String,
    #[serde(default)]
    query: String,
}

#[derive(Debug, Deserialize)]
struct P06SummaryOutput {
    #[serde(default)]
    summary_one_liner: String,
    #[serde(default)]
    summary_md: String,
    #[serde(default)]
    recommend_reason: String,
    #[serde(default)]
    methodology_notes: Vec<Value>,
    #[serde(default)]
    novel_interest_candidate: Option<P06NovelCandidate>,
}

#[derive(Debug, Deserialize)]
struct P06NovelCandidate {
    #[serde(default)]
    suggested_direction_id: Option<String>,
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    keywords_zh: Vec<String>,
    #[serde(default)]
    keywords_en: Vec<String>,
    #[serde(default)]
    reason: String,
}

/// End-to-end daily information ingestion, JEV filtering, summarization, and ranking service.
#[derive(Clone)]
pub struct DailySyncService {
    paths: AppPaths,
    db: Arc<Database>,
    llm: LlmClient,
    jev: JevClient,
    rss: RssConnector,
    social: Option<SocialConnector>,
    wiki_store: Option<Arc<WikiStore>>,
    feedback: Option<FeedbackService>,
}

impl DailySyncService {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        paths: AppPaths,
        db: Arc<Database>,
        llm: LlmClient,
        jev: JevClient,
        rss: RssConnector,
        social: Option<SocialConnector>,
        wiki_store: Option<Arc<WikiStore>>,
        feedback: Option<FeedbackService>,
    ) -> Self {
        Self {
            paths,
            db,
            llm,
            jev,
            rss,
            social,
            wiki_store,
            feedback,
        }
    }

    /// Executes one full daily sync pass:
    /// 1. RSS + 6-platform active search (`P03`) + 4-platform bookmarks (`<= 500`/platform)
    /// 2. Dedupe & story clustering (`last30days-core`)
    /// 3. JEV (`cloudflare/clef-flash`) evaluation with automatic `P05` LLM fallback
    /// 4. Stage 2 rate-limited full-text hydration
    /// 5. `P06` summarize + methodology notes + novel interest candidates (`interests.yaml`)
    /// 6. Multi-factor ranking + MMR diversity rerank
    /// 7. Auto-dispatch **ONLY new/merged bookmarks** into `WikiUpdater` via `FeedbackService`
    pub async fn run_daily_sync(
        &self,
        trigger: SyncTrigger,
        progress_tx: Option<mpsc::Sender<SyncProgress>>,
    ) -> Result<DailySyncStats> {
        self.run_daily_sync_with_options(trigger, SyncOptions::default(), progress_tx)
            .await
    }

    pub async fn run_daily_sync_with_options(
        &self,
        trigger: SyncTrigger,
        options: SyncOptions,
        progress_tx: Option<mpsc::Sender<SyncProgress>>,
    ) -> Result<DailySyncStats> {
        let job_id = format!("daily_sync_{}", Uuid::new_v4().simple());
        let started_at = Utc::now().to_rfc3339();
        let mut checkpoint = DailySyncCheckpoint::default();
        let mut stats = DailySyncStats {
            job_id: job_id.clone(),
            trigger: trigger.as_str().to_owned(),
            ..Default::default()
        };

        self.save_job_state(&job_id, &started_at, "running", &checkpoint, None, None)?;

        let settings = load_settings(&self.paths)?;
        let mut interests = load_interests(&self.paths)?;
        let profile = load_profile(&self.paths)?;
        let methodology_md = load_methodology(&self.paths)?;

        let platform_filter: Option<HashSet<String>> = options
            .platforms
            .as_ref()
            .filter(|list| !list.is_empty())
            .map(|list| list.iter().map(|p| p.trim().to_ascii_lowercase()).collect());
        let platform_allowed = |name: &str| -> bool {
            platform_filter
                .as_ref()
                .is_none_or(|allowed| allowed.contains(&name.to_ascii_lowercase()))
        };

        // ---- Stage 1a: RSS feeds ----
        let mut collected: Vec<(Option<String>, RawFeedItem)> = Vec::new();
        if platform_allowed("rss") {
            emit_progress(&progress_tx, "rss", 0, 1, "Fetching RSS feeds").await;
            let rss_sources = self.db.list_sources(Some("rss"))?;
            let enabled_rss: Vec<_> = rss_sources.into_iter().filter(|s| s.enabled).collect();
            let rss_sem = Arc::new(Semaphore::new(RSS_CONCURRENCY));
            let mut rss_handles = Vec::new();
            let force_rss = options.force;

            for src in enabled_rss {
                let xml_url = serde_json::from_str::<Value>(&src.config_json)
                    .ok()
                    .and_then(|v| {
                        v.get("xml_url")
                            .or_else(|| v.get("url"))
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                    });
                let Some(url) = xml_url.filter(|u| !u.trim().is_empty()) else {
                    continue;
                };
                let sem = Arc::clone(&rss_sem);
                let rss = self.rss.clone();
                let etag = (!force_rss).then_some(src.etag).flatten();
                let last_modified = (!force_rss).then_some(src.last_modified).flatten();
                rss_handles.push(tokio::spawn(async move {
                    let _permit = sem.acquire_owned().await.ok();
                    let res = rss
                        .fetch_feed(&url, etag.as_deref(), last_modified.as_deref())
                        .await;
                    (src.id, res)
                }));
            }

            let sync_now = Utc::now().to_rfc3339();
            for handle in rss_handles {
                if let Ok((source_id, res)) = handle.await {
                    match res {
                        Ok(fetched) => {
                            let _ = self.db.update_source_sync_state(
                                &source_id,
                                None,
                                fetched.etag.as_deref(),
                                fetched.last_modified.as_deref(),
                                &sync_now,
                                None,
                            );
                            if !fetched.not_modified {
                                stats.rss_fetched += fetched.items.len();
                                for item in fetched.items {
                                    collected.push((Some(source_id.clone()), item));
                                }
                            }
                        }
                        Err(err) => {
                            let msg = format!("rss source {source_id}: {err}");
                            warn!("{msg}");
                            let _ = self.db.update_source_sync_state(
                                &source_id,
                                None,
                                None,
                                None,
                                &sync_now,
                                Some(&msg),
                            );
                            stats.errors.push(msg);
                        }
                    }
                }
            }
        }

        // ---- Stage 1b: 6-platform active search via P03 ----
        let search_platforms: Vec<String> = settings
            .enabled_search_platforms
            .iter()
            .filter(|p| platform_allowed(p))
            .cloned()
            .collect();
        if let Some(social) = &self.social
            && !search_platforms.is_empty()
            && !interests.all_nodes().is_empty()
        {
            emit_progress(
                &progress_tx,
                "active_search",
                0,
                search_platforms.len(),
                "Planning active search queries",
            )
            .await;

            let top_nodes: Vec<Value> = interests
                .top_nodes(15)
                .into_iter()
                .map(|n| {
                    json!({
                        "id": n.id,
                        "name": n.name,
                        "weight": n.weight,
                        "keywords_zh": n.keywords_zh,
                        "keywords_en": n.keywords_en,
                    })
                })
                .collect();
            let date_str = Utc::now().format("%Y-%m-%d").to_string();
            let p03 = p03_active_search_query_planner(
                &date_str,
                48,
                &search_platforms,
                3,
                &serde_json::to_string_pretty(&top_nodes)?,
                &[],
            );

            match self.llm.chat_json::<P03QueryPlan>(&p03.system, &p03.user).await {
                Ok(plan) => {
                    for planned in plan.queries {
                        if planned.query.trim().is_empty() || !platform_allowed(&planned.platform) {
                            continue;
                        }
                        match social
                            .search_platform(&planned.platform, &planned.query, 15)
                            .await
                        {
                            Ok(items) => {
                                stats.search_fetched += items.len();
                                for item in items {
                                    collected.push((None, item));
                                }
                            }
                            Err(err) => {
                                let msg = format!(
                                    "search {} (`{}`): {err}",
                                    planned.platform, planned.query
                                );
                                warn!("{msg}");
                                stats.errors.push(msg);
                            }
                        }
                    }
                }
                Err(err) => {
                    let msg = format!("P03 query planner failed: {err}");
                    warn!("{msg}");
                    stats.errors.push(msg);
                }
            }
        }

        // ---- Stage 1c: 4-platform bookmark sync (hard cap <= 500) ----
        let bookmark_platforms: Vec<String> = settings
            .enabled_bookmark_platforms
            .iter()
            .filter(|p| platform_allowed(p))
            .cloned()
            .collect();
        if let Some(social) = &self.social {
            let cap = settings
                .max_bookmarks_per_platform
                .clamp(1, MAX_BOOKMARKS_HARD_CAP);
            for (idx, platform) in bookmark_platforms.iter().enumerate() {
                emit_progress(
                    &progress_tx,
                    "bookmarks",
                    idx + 1,
                    bookmark_platforms.len(),
                    &format!("Syncing {platform} bookmarks"),
                )
                .await;
                let seen_ids = self.db.get_seen_external_ids(platform, true)?;
                match social.sync_bookmarks(platform, cap, &seen_ids).await {
                    Ok(report) => {
                        stats.bookmarks_fetched += report.items.len();
                        for mut item in report.items {
                            item.is_bookmark = true;
                            collected.push((None, item));
                        }
                    }
                    Err(err) => {
                        let msg = format!("bookmark sync {platform}: {err}");
                        warn!("{msg}");
                        stats.errors.push(msg);
                    }
                }
            }
        }

        checkpoint.collected = true;
        self.save_job_state(&job_id, &started_at, "running", &checkpoint, None, None)?;

        // Map canonical URL -> source_id before clustering so RSS source attribution survives.
        let mut source_by_url: HashMap<String, String> = HashMap::new();
        let mut raw_items: Vec<RawFeedItem> = Vec::with_capacity(collected.len());
        for (source_id, item) in collected {
            if let Some(sid) = source_id {
                source_by_url.insert(canonicalize_url(&item.url), sid);
            }
            raw_items.push(item);
        }

        // ---- Stage 2a: Dedupe & Cluster + DB Duplicate Short-Circuit ----
        let clusters = dedupe_and_cluster(&raw_items);
        stats.clusters_total = clusters.len();

        let mut clusters_to_eval = Vec::with_capacity(clusters.len());
        for mut cluster in clusters {
            let is_bm = cluster.primary.is_bookmark || cluster.members.iter().any(|m| m.is_bookmark);
            cluster.primary.is_bookmark = is_bm;

            if let Some((existing_id, already_bookmark)) = self
                .db
                .get_feed_item_bookmark_state(&cluster.primary_canonical_url)?
                && (!is_bm || already_bookmark)
            {
                for member in &cluster.members {
                    let _ = self.db.record_feed_item_source(
                        &member.platform,
                        &member.external_id,
                        &existing_id,
                        member.is_bookmark,
                    );
                }
                continue;
            }
            clusters_to_eval.push(cluster);
        }

        emit_progress(
            &progress_tx,
            "jev",
            0,
            clusters_to_eval.len(),
            "Evaluating items with JEV",
        )
        .await;

        let user_criteria: Vec<String> = profile
            .criteria
            .iter()
            .map(|c| format!("{}: {}", c.name, c.description))
            .collect();
        let jev_nodes: Vec<JevNodeSpec> = interests
            .all_nodes()
            .into_iter()
            .map(|n| JevNodeSpec {
                id: n.id.clone(),
                name: n.name.clone(),
                description: n.description.clone(),
            })
            .collect();

        // Build JEV inputs keyed by cluster_id (only for genuinely new or bookmark-merge items).
        let mut jev_inputs: Vec<JevInput> = Vec::with_capacity(clusters_to_eval.len());
        for cluster in &clusters_to_eval {
            jev_inputs.push(JevInput {
                item_id: cluster.cluster_id.clone(),
                platform: cluster.primary.platform.clone(),
                author: cluster.primary.author.clone(),
                title: cluster.primary.title.clone(),
                content: cluster.primary.content.clone(),
                user_criteria: user_criteria.clone(),
                nodes: jev_nodes.clone(),
            });
        }

        // ---- Stage 2b: JEV Gate + SQLite Upsert ----
        let eval_pairs = if jev_inputs.is_empty() {
            Vec::new()
        } else {
            self.jev
                .evaluate_batch(&jev_inputs, Some(&self.llm))
                .await?
        };
        let mut eval_map: HashMap<String, crate::jev::JevEvaluation> = HashMap::new();
        for (cid, ev) in eval_pairs {
            if ev.degraded {
                stats.jev_degraded = true;
            }
            eval_map.insert(cid, ev);
        }

        struct PassedItem {
            id: String,
            cluster_id: String,
            primary: RawFeedItem,
            canonical_url: String,
            source_id: Option<String>,
            eval: crate::jev::JevEvaluation,
        }

        let mut passed: Vec<PassedItem> = Vec::new();
        let mut new_bookmark_ids: Vec<String> = Vec::new();

        for cluster in clusters_to_eval {
            let Some(eval) = eval_map.remove(&cluster.cluster_id) else {
                continue;
            };
            let is_bm = cluster.primary.is_bookmark;
            if !passes_jev_gate(&eval, is_bm) {
                continue;
            }

            let source_id = source_by_url.get(&cluster.primary_canonical_url).cloned();
            let outcome = self.db.upsert_feed_item(&NewFeedItem {
                source_id: source_id.clone(),
                external_id: cluster.primary.external_id.clone(),
                canonical_url: cluster.primary_canonical_url.clone(),
                cluster_id: Some(cluster.cluster_id.clone()),
                title: cluster.primary.title.clone(),
                author: cluster.primary.author.clone(),
                platform: cluster.primary.platform.clone(),
                published_at: cluster.primary.published_at.clone(),
                raw_text: cluster.primary.content.clone(),
                full_text_fetched: !cluster.primary.needs_full_text,
                jev_relevant: Some(eval.is_relevant),
                jev_info_gain: Some(eval.info_gain),
                jev_matched_node: Some(eval.matched_node.clone()),
                jev_novel_signal: Some(eval.novel_topic_signal),
                jev_degraded: eval.degraded,
                is_bookmark: is_bm,
                ..Default::default()
            })?;

            let item_id = outcome.item_id().to_owned();
            for member in &cluster.members {
                self.db.record_feed_item_source(
                    &member.platform,
                    &member.external_id,
                    &item_id,
                    member.is_bookmark,
                )?;
            }

            if matches!(outcome, UpsertOutcome::DuplicateSkipped(_)) {
                continue;
            }

            if is_bm
                && matches!(
                    outcome,
                    UpsertOutcome::Inserted(_) | UpsertOutcome::BookmarkMerged(_)
                )
            {
                new_bookmark_ids.push(item_id.clone());
            }

            // Ensure JEV fields are updated even on BookmarkMerged rows.
            self.db.update_feed_item_enrichment(
                &item_id,
                &FeedEnrichmentUpdate {
                    jev_relevant: Some(eval.is_relevant),
                    jev_info_gain: Some(eval.info_gain),
                    jev_matched_node: Some(eval.matched_node.clone()),
                    jev_novel_signal: Some(eval.novel_topic_signal),
                    jev_degraded: Some(eval.degraded),
                    ..Default::default()
                },
            )?;

            passed.push(PassedItem {
                id: item_id,
                cluster_id: cluster.cluster_id,
                primary: cluster.primary,
                canonical_url: cluster.primary_canonical_url,
                source_id,
                eval,
            });
        }

        stats.jev_passed = passed.len();
        checkpoint.jev_done = true;
        self.save_job_state(&job_id, &started_at, "running", &checkpoint, None, None)?;

        // ---- Stage 2c: Rate-limited full-text hydration ----
        if let Some(social) = &self.social {
            let sem = Arc::new(Semaphore::new(HYDRATE_CONCURRENCY));
            let mut hydrate_handles = Vec::new();
            for (idx, item) in passed.iter().enumerate() {
                if !item.primary.needs_full_text
                    || item.primary.platform.eq_ignore_ascii_case("arxiv")
                {
                    continue;
                }
                let sem = Arc::clone(&sem);
                let social = social.clone();
                let url = item.canonical_url.clone();
                let platform = item.primary.platform.clone();
                hydrate_handles.push(tokio::spawn(async move {
                    let _permit = sem.acquire_owned().await.ok();
                    let res = social.hydrate_full_text(&url, &platform).await;
                    (idx, res)
                }));
            }

            for handle in hydrate_handles {
                if let Ok((idx, res)) = handle.await {
                    match res {
                        Ok(full_text) if !full_text.trim().is_empty() => {
                            let item = &mut passed[idx];
                            item.primary.content = full_text.clone();
                            item.primary.needs_full_text = false;
                            let _ = self.db.update_feed_item_full_text(&item.id, &full_text);
                            stats.hydrated += 1;
                        }
                        Ok(_) => {}
                        Err(err) => {
                            warn!(url = %passed[idx].canonical_url, "Stage 2 hydrate skipped: {err}");
                        }
                    }
                }
            }
        }

        // ---- Stage 2d: P06 Summarize, methodology notes & novel interest candidates ----
        let mut interests_dirty = false;
        let existing_candidate_names: HashSet<String> = interests
            .pending_candidates
            .iter()
            .map(|c| c.name.to_lowercase())
            .collect();
        let mut seen_candidate_names = existing_candidate_names;

        for (idx, item) in passed.iter().enumerate() {
            emit_progress(
                &progress_tx,
                "summarize",
                idx + 1,
                passed.len(),
                &format!("Summarizing {}", item.primary.title),
            )
            .await;

            let matched_node_json = interests
                .find_node(&item.eval.matched_node)
                .map(|n| json!({ "id": n.id, "name": n.name }))
                .unwrap_or_else(|| json!({ "id": "none", "name": "none" }));

            let item_payload = json!({
                "item_id": item.id,
                "platform": item.primary.platform,
                "title": item.primary.title,
                "author": item.primary.author,
                "url": item.canonical_url,
                "published_at": item.primary.published_at,
                "content": item.primary.content.chars().take(P06_CONTENT_MAX_CHARS).collect::<String>(),
                "is_bookmark": item.primary.is_bookmark,
            });

            let p06 = p06_daily_item_summarize_analyze(
                &matched_node_json.to_string(),
                &serde_json::to_string(&item.eval)?,
                &serde_json::to_string(&user_criteria)?,
                &methodology_md,
                &serde_json::to_string_pretty(&item_payload)?,
            );

            match self.llm.chat_json::<P06SummaryOutput>(&p06.system, &p06.user).await {
                Ok(out) => {
                    let summary_md = if out.summary_md.trim().is_empty() {
                        out.summary_one_liner
                    } else {
                        out.summary_md
                    };
                    let notes_json = serde_json::to_string(&out.methodology_notes)?;
                    self.db.update_feed_item_enrichment(
                        &item.id,
                        &FeedEnrichmentUpdate {
                            summary_md: Some(summary_md),
                            recommend_reason: Some(out.recommend_reason),
                            methodology_notes_json: Some(notes_json),
                            ..Default::default()
                        },
                    )?;
                    stats.summarized += 1;
                    checkpoint.enriched_ids.push(item.id.clone());

                    if item.eval.novel_topic_signal >= 0.75
                        && let Some(cand) = out.novel_interest_candidate
                        && !cand.name.trim().is_empty()
                        && seen_candidate_names.insert(cand.name.to_lowercase())
                    {
                        interests.pending_candidates.push(PendingInterestCandidate {
                            id: format!("cand_{}", Uuid::new_v4().simple()),
                            suggested_direction_id: cand.suggested_direction_id,
                            name: cand.name,
                            description: cand.description,
                            keywords_zh: cand.keywords_zh,
                            keywords_en: cand.keywords_en,
                            reason: cand.reason,
                            source_item_id: Some(item.id.clone()),
                            created_at: Utc::now().to_rfc3339(),
                        });
                        stats.novel_candidates_added += 1;
                        interests_dirty = true;
                    }
                }
                Err(err) => {
                    let msg = format!("P06 summarize item {}: {err}", item.id);
                    warn!("{msg}");
                    stats.errors.push(msg);
                }
            }
        }

        if interests_dirty {
            save_interests(&self.paths, &interests)?;
        }

        // ---- Stage 2e: Multi-factor rank & MMR diversity rerank ----
        let entity_weights = self.db.get_entity_weight_map()?;
        let now = Utc::now();
        let mut ranked_items: Vec<RankedFeedItem> = Vec::with_capacity(passed.len());

        for item in &passed {
            let node_weight = interests
                .find_node(&item.eval.matched_node)
                .map(|n| n.weight)
                .unwrap_or(0.5);
            let age_hours = compute_age_hours(item.primary.published_at.as_deref(), now);
            let is_long_form = item.primary.content.chars().count() >= LONG_FORM_CHAR_THRESHOLD;
            let wiki_sim = self
                .wiki_store
                .as_deref()
                .map(|w| w.max_bm25_similarity(&item.primary.title))
                .unwrap_or(0.0);

            let mut relevant_weights = Vec::new();
            if let Some(sid) = &item.source_id
                && let Some(row) = entity_weights.get(&format!("source:{sid}"))
            {
                relevant_weights.push(row);
            }
            if let Some(author) = &item.primary.author
                && let Some(row) =
                    entity_weights.get(&format!("author:{}:{}", item.primary.platform, author))
            {
                relevant_weights.push(row);
            }
            if let Some(row) = entity_weights.get(&format!("node:{}", item.eval.matched_node)) {
                relevant_weights.push(row);
            }

            let score = compute_rank_score(&RankInput {
                jev_relevant: item.eval.is_relevant,
                node_weight,
                age_hours,
                platform: item.primary.platform.clone(),
                is_long_form,
                jev_info_gain: item.eval.info_gain,
                wiki_max_similarity: wiki_sim,
                history_score: compute_history_score(&relevant_weights),
            });

            ranked_items.push(RankedFeedItem {
                id: item.id.clone(),
                title: item.primary.title.clone(),
                snippet: item.primary.content.chars().take(300).collect(),
                cluster_id: Some(item.cluster_id.clone()),
                matched_node: Some(item.eval.matched_node.clone()),
                score,
            });
        }

        let reranked = mmr_rerank(ranked_items, DEFAULT_MMR_LAMBDA);
        let total_ranked = reranked.len().max(1);
        for (pos, item) in reranked.iter().enumerate() {
            // Apply a tiny monotonic tie-breaker preserving MMR order when queried by rank_score DESC.
            let tie_breaker = ((total_ranked - pos) as f64) * 1e-6;
            self.db
                .update_feed_item_rank(&item.id, (item.score + tie_breaker).clamp(0.0, 1.0))?;
        }
        checkpoint.ranked = true;

        // ---- Stage 2f: Auto-enqueue ONLY new/merged bookmarks into WikiUpdater ----
        if let Some(feedback) = &self.feedback {
            for bm_id in &new_bookmark_ids {
                match feedback
                    .apply_feedback(bm_id, FeedbackAction::ExternalBookmark)
                    .await
                {
                    Ok(res) => {
                        if res.wiki_report.is_some() {
                            stats.bookmark_wiki_commits += 1;
                        }
                    }
                    Err(err) => {
                        let msg = format!("bookmark wiki dispatch {bm_id}: {err}");
                        warn!("{msg}");
                        stats.errors.push(msg);
                    }
                }
            }
        }

        self.save_job_state(
            &job_id,
            &started_at,
            "completed",
            &checkpoint,
            Some(serde_json::to_string(&stats)?),
            if stats.errors.is_empty() {
                None
            } else {
                Some(stats.errors.join("; "))
            },
        )?;
        emit_progress(&progress_tx, "completed", 1, 1, "Daily sync completed").await;
        info!(job_id = %job_id, passed = stats.jev_passed, "daily sync completed");
        Ok(stats)
    }

    fn save_job_state(
        &self,
        job_id: &str,
        started_at: &str,
        status: &str,
        checkpoint: &DailySyncCheckpoint,
        stats_json: Option<String>,
        error_summary: Option<String>,
    ) -> Result<()> {
        let finished_at = if matches!(status, "completed" | "failed") {
            Some(Utc::now().to_rfc3339())
        } else {
            None
        };
        self.db.upsert_job_run(&JobRunRow {
            id: job_id.to_owned(),
            job_kind: "daily_sync".to_owned(),
            checkpoint_json: Some(serde_json::to_string(checkpoint)?),
            started_at: started_at.to_owned(),
            finished_at,
            status: status.to_owned(),
            stats_json,
            error_summary,
        })
    }
}

async fn emit_progress(
    tx: &Option<mpsc::Sender<SyncProgress>>,
    stage: &str,
    current: usize,
    total: usize,
    message: &str,
) {
    if let Some(sender) = tx {
        let _ = sender
            .send(SyncProgress {
                stage: stage.to_owned(),
                current,
                total,
                message: message.to_owned(),
            })
            .await;
    }
}

fn compute_age_hours(published_at: Option<&str>, now: DateTime<Utc>) -> f64 {
    let Some(raw) = published_at.map(str::trim).filter(|s| !s.is_empty()) else {
        return 0.0;
    };
    if let Ok(dt) = DateTime::parse_from_rfc3339(raw) {
        let secs = (now - dt.with_timezone(&Utc)).num_seconds().max(0);
        return secs as f64 / 3600.0;
    }
    if let Ok(epoch) = raw.parse::<i64>()
        && let Some(dt) = DateTime::from_timestamp(epoch, 0)
    {
        let secs = (now - dt).num_seconds().max(0);
        return secs as f64 / 3600.0;
    }
    0.0
}
