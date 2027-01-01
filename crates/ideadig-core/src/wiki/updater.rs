//! Serialized `WikiUpdater` actor with interactive preemption, evolve planning, and reconcile.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use llm_wiki_engine::frontmatter::{self, ParsedPage};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::{mpsc, oneshot};
use tracing::{info, warn};

use super::consolidate::{
    WikiConsolidationPlan, apply_consolidation as exec_apply_consolidation,
    scan_consolidation as exec_scan_consolidation,
};
use super::diff::compute_profile_diff;
use super::patch::{
    is_append_op, load_target_existing_pages, materialize_append_operations, validate_patch_plan,
    write_and_commit_operations,
};
use super::schema::{
    count_stance_headings, extract_section_body, has_section_heading,
    is_empty_or_placeholder_stance, json_frontmatter_to_yaml_map, normalize_section_text,
    schema_summary_json,
};
use super::store::WikiStore;
use super::{
    REQUIRED_SECTIONS, SECTION_EXT_VIEW, SECTION_FACT, SECTION_MY_STANCE, WIKI_PAGE_TYPES,
    slug_matches_type, type_dir,
};
use crate::config::{ProfileConfig, load_methodology, load_profile};
use crate::db::{Database, NewProfileSuggestion, WikiIngestBackfillEntry, WikiIngestLedgerRow};
use crate::dedupe::canonicalize_url;
use crate::error::{CoreError, Result};
use crate::llm::LlmClient;
use crate::local_ranker::{
    EmbedCacheItem, TextEncoder, embed_title_body_cached, encode_title_body_pairs,
    tokenize_bilingual,
};
use crate::paths::AppPaths;
use crate::prompts::{
    p07_wiki_incremental_evolve, p08_wiki_schema_retry_repair, p09_wiki_profile_reconcile,
};
use crate::ranking::cosine_similarity;

// ---------------------------------------------------------------------------
// WikiUpdater (serialized writer queue)
// ---------------------------------------------------------------------------

/// Trigger kind controlling the `[MY_STANCE]` write permission matrix.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WikiTriggerKind {
    PersonalDoc,
    UserUpload,
    FeedbackAgree,
    FeedbackDisagree,
    PiChatConfirmed,
    ExternalBookmark,
    ColdStartBookmark,
    DailyHighGainRead,
}

impl WikiTriggerKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PersonalDoc => "personal_doc",
            Self::UserUpload => "user_upload",
            Self::FeedbackAgree => "feedback_agree",
            Self::FeedbackDisagree => "feedback_disagree",
            Self::PiChatConfirmed => "pi_chat_confirmed",
            Self::ExternalBookmark => "external_bookmark",
            Self::ColdStartBookmark => "cold_start_bookmark",
            Self::DailyHighGainRead => "daily_high_gain_read",
        }
    }

    /// Strict spec §5.5.3 permission matrix: external bookmarks and passive high-gain reads
    /// may NEVER write or modify `[MY_STANCE]`.
    pub fn allows_my_stance_edit(self) -> bool {
        !matches!(
            self,
            Self::ExternalBookmark | Self::ColdStartBookmark | Self::DailyHighGainRead
        )
    }

    /// Maximum distinct new wiki pages allowed in a single evolution batch.
    pub fn max_new_pages(self) -> usize {
        match self {
            Self::ColdStartBookmark | Self::PersonalDoc | Self::UserUpload => 2,
            Self::ExternalBookmark
            | Self::DailyHighGainRead
            | Self::FeedbackAgree
            | Self::FeedbackDisagree
            | Self::PiChatConfirmed => 1,
        }
    }

    /// Permission tier persisted in `wiki_ingest_ledger` (`1` = read-only, `2` = stance-writable).
    pub fn permission_tier(self) -> i32 {
        if self.allows_my_stance_edit() { 2 } else { 1 }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WikiSourcePayload {
    pub source_id: String,
    pub kind: String,
    pub title: String,
    pub locator: String,
    pub author: Option<String>,
    pub content: String,
    pub user_note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WikiEvolveJob {
    pub trigger_kind: WikiTriggerKind,
    pub source: WikiSourcePayload,
    pub hint_query: Option<String>,
    #[serde(default)]
    pub doc_sha256: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WikiCommitReport {
    pub commit_hash: String,
    pub commit_summary: String,
    pub touched_slugs: Vec<String>,
    pub methodologies_used: Vec<String>,
    pub profile_suggestions_added: usize,
    pub repaired_via_p08: bool,
    #[serde(default)]
    pub skipped: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WikiPatchPlan {
    pub commit_summary: String,
    #[serde(default)]
    pub methodologies_used: Vec<String>,
    #[serde(default)]
    pub operations: Vec<WikiPatchOperation>,
    #[serde(default)]
    pub profile_suggestions: Vec<WikiProfileSuggestion>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WikiAppendSections {
    #[serde(default)]
    pub fact: Vec<String>,
    #[serde(default)]
    pub ext_view: Vec<String>,
    #[serde(default)]
    pub my_stance: Vec<String>,
    #[serde(default)]
    pub ai_inference: Vec<String>,
    #[serde(default)]
    pub evolution_log: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WikiPatchOperation {
    #[serde(default = "default_upsert_action")]
    pub action: String,
    pub slug: String,
    #[serde(default)]
    pub frontmatter: Value,
    #[serde(default)]
    pub body_md: String,
    #[serde(default)]
    pub confidence: Option<f64>,
    #[serde(default)]
    pub add_directions: Vec<String>,
    #[serde(default)]
    pub add_methodologies: Vec<String>,
    #[serde(default)]
    pub add_sources: Vec<Value>,
    #[serde(default)]
    pub add_links: Vec<Value>,
    #[serde(default)]
    pub append_sections: Option<WikiAppendSections>,
}

fn default_upsert_action() -> String {
    "upsert".to_owned()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WikiProfileSuggestion {
    pub kind: String,
    pub payload: Value,
    pub source_ref: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ReconcilePlan {
    commit_summary: String,
    #[serde(default)]
    operations: Vec<WikiPatchOperation>,
}

enum WriterCommand {
    Evolve {
        job: WikiEvolveJob,
        reply: oneshot::Sender<Result<WikiCommitReport>>,
    },
    Reconcile {
        before: Box<ProfileConfig>,
        after: Box<ProfileConfig>,
        reply: oneshot::Sender<Result<Option<WikiCommitReport>>>,
    },
    Consolidate {
        plan: WikiConsolidationPlan,
        reply: oneshot::Sender<Result<WikiCommitReport>>,
    },
    Shutdown {
        reply: oneshot::Sender<()>,
    },
}

/// Single serialized asynchronous writer for `wiki/`. All Wiki mutations flow through
/// priority-ordered channels (`interactive_tx` preempting background LLM planning on `bg_tx`)
/// so user-confirmed Pi evolutions never stall behind background jobs and `git2` commits /
/// Tantivy refreshes never race.
#[derive(Clone)]
pub struct WikiUpdater {
    interactive_tx: mpsc::Sender<WriterCommand>,
    bg_tx: mpsc::Sender<WriterCommand>,
    llm: Arc<std::sync::RwLock<LlmClient>>,
    encoder: Option<Arc<dyn TextEncoder>>,
    abort_guard: Arc<WikiUpdaterAbortGuard>,
    done_rx: tokio::sync::watch::Receiver<bool>,
}

struct WikiUpdaterAbortGuard(tokio::sync::watch::Sender<bool>);

impl Drop for WikiUpdaterAbortGuard {
    fn drop(&mut self) {
        let _ = self.0.send(true);
    }
}

struct WikiWorkerDoneGuard(tokio::sync::watch::Sender<bool>);

impl Drop for WikiWorkerDoneGuard {
    fn drop(&mut self) {
        let _ = self.0.send(true);
    }
}

async fn wait_wiki_aborted(rx: &mut tokio::sync::watch::Receiver<bool>) {
    if *rx.borrow() {
        return;
    }
    let _ = rx.changed().await;
}

fn is_interactive_trigger(kind: WikiTriggerKind) -> bool {
    matches!(kind, WikiTriggerKind::PiChatConfirmed)
}

impl WikiUpdater {
    /// Spawns the single serialized Wiki writer task on the current Tokio runtime without a
    /// semantic encoder (falls back to BM25 + lexical catalog).
    pub fn spawn(
        store: Arc<WikiStore>,
        db: Arc<Database>,
        paths: AppPaths,
        llm: LlmClient,
    ) -> Self {
        Self::spawn_with_encoder(store, db, paths, llm, None)
    }

    /// Spawns the single serialized Wiki writer task sharing an optional `TextEncoder` for
    /// hybrid recall and semantic consolidation scans. Handle never retains `Arc<WikiStore>`.
    pub fn spawn_with_encoder(
        store: Arc<WikiStore>,
        db: Arc<Database>,
        paths: AppPaths,
        llm: LlmClient,
        encoder: Option<Arc<dyn TextEncoder>>,
    ) -> Self {
        let (interactive_tx, mut interactive_rx) = mpsc::channel::<WriterCommand>(16);
        let (bg_tx, mut bg_rx) = mpsc::channel::<WriterCommand>(64);
        let llm_slot = Arc::new(std::sync::RwLock::new(llm));
        let worker_llm = Arc::clone(&llm_slot);
        let worker_encoder = encoder.clone();
        let (abort_tx, mut abort_rx) = tokio::sync::watch::channel(false);
        let abort_guard = Arc::new(WikiUpdaterAbortGuard(abort_tx));
        let (done_tx, done_rx) = tokio::sync::watch::channel(false);
        tokio::spawn(async move {
            let _done_guard = WikiWorkerDoneGuard(done_tx);
            maybe_run_ingest_backfill(&store, &db);
            let mut deferred_bg: VecDeque<WriterCommand> = VecDeque::new();
            let mut pending_interactive: VecDeque<WriterCommand> = VecDeque::new();

            loop {
                // 1. Always drain interactive commands first (preempted or queued).
                let next_interactive = pending_interactive
                    .pop_front()
                    .or_else(|| interactive_rx.try_recv().ok());
                let (cmd, is_interactive) = if let Some(c) = next_interactive {
                    (c, true)
                } else if let Some(c) = deferred_bg.pop_front() {
                    (c, false)
                } else {
                    let received = tokio::select! {
                        biased;
                        _ = wait_wiki_aborted(&mut abort_rx) => break,
                        maybe_cmd = interactive_rx.recv() => maybe_cmd.map(|c| (c, true)),
                        maybe_cmd = bg_rx.recv() => maybe_cmd.map(|c| (c, false)),
                    };
                    match received {
                        Some(pair) => pair,
                        None => break,
                    }
                };

                match cmd {
                    WriterCommand::Evolve { job, mut reply } => {
                        if reply.is_closed() {
                            continue;
                        }
                        match check_ledger_skip(&store, &db, &job) {
                            Ok(Some(report)) => {
                                let _ = reply.send(Ok(report));
                                continue;
                            }
                            Err(err) => {
                                let _ = reply.send(Err(err));
                                continue;
                            }
                            Ok(None) => {}
                        }
                        let llm_priority = if is_interactive || is_interactive_trigger(job.trigger_kind) {
                            crate::llm::LlmPriority::Foreground
                        } else {
                            crate::llm::LlmPriority::WikiUpdater
                        };
                        let current_llm = worker_llm
                            .read()
                            .unwrap_or_else(|p| p.into_inner())
                            .clone();

                        if is_interactive {
                            let planned = tokio::select! {
                                biased;
                                _ = wait_wiki_aborted(&mut abort_rx) => break,
                                _ = reply.closed() => continue,
                                res = crate::llm::with_llm_priority(
                                    llm_priority,
                                    plan_evolve(
                                        &store,
                                        &db,
                                        &paths,
                                        &current_llm,
                                        worker_encoder.as_deref(),
                                        &job,
                                    ),
                                ) => res,
                            };
                            let final_res = match planned {
                                Ok(p) => commit_evolve_plan(&store, &db, &job, p),
                                Err(err) => Err(err),
                            };
                            let _ = reply.send(final_res);
                        } else {
                            // Phase A (read + LLM) is cancel-safe: if an interactive command
                            // arrives while a background job is waiting on the LLM, preempt the
                            // background LLM call cleanly, re-queue it at the front of
                            // `deferred_bg`, and service the interactive request immediately.
                            enum BgPlanOutcome {
                                Done(Result<PlannedEvolve>),
                                Preempted(WriterCommand),
                                Aborted,
                                CallerDropped,
                            }
                            let outcome = tokio::select! {
                                biased;
                                _ = wait_wiki_aborted(&mut abort_rx) => BgPlanOutcome::Aborted,
                                _ = reply.closed() => BgPlanOutcome::CallerDropped,
                                Some(urgent) = interactive_rx.recv() => BgPlanOutcome::Preempted(urgent),
                                res = crate::llm::with_llm_priority(
                                    llm_priority,
                                    plan_evolve(
                                        &store,
                                        &db,
                                        &paths,
                                        &current_llm,
                                        worker_encoder.as_deref(),
                                        &job,
                                    ),
                                ) => BgPlanOutcome::Done(res),
                            };
                            match outcome {
                                BgPlanOutcome::Aborted => break,
                                BgPlanOutcome::CallerDropped => continue,
                                BgPlanOutcome::Preempted(urgent) => {
                                    pending_interactive.push_back(urgent);
                                    if !reply.is_closed() {
                                        deferred_bg.push_front(WriterCommand::Evolve { job, reply });
                                    }
                                    continue;
                                }
                                BgPlanOutcome::Done(planned) => {
                                    let final_res = match planned {
                                        Ok(p) => commit_evolve_plan(&store, &db, &job, p),
                                        Err(err) => Err(err),
                                    };
                                    let _ = reply.send(final_res);
                                }
                            }
                        }
                    }
                    WriterCommand::Reconcile {
                        before,
                        after,
                        mut reply,
                    } => {
                        if reply.is_closed() {
                            continue;
                        }
                        let current_llm = worker_llm
                            .read()
                            .unwrap_or_else(|p| p.into_inner())
                            .clone();
                        let res = tokio::select! {
                            biased;
                            _ = wait_wiki_aborted(&mut abort_rx) => break,
                            _ = reply.closed() => continue,
                            res = crate::llm::with_llm_priority(
                                crate::llm::LlmPriority::WikiUpdater,
                                process_reconcile(&store, &current_llm, &before, &after),
                            ) => res,
                        };
                        let _ = reply.send(res);
                    }
                    WriterCommand::Consolidate { plan, reply } => {
                        if reply.is_closed() {
                            continue;
                        }
                        let res = exec_apply_consolidation(
                            &store,
                            &db,
                            worker_encoder.as_deref(),
                            plan,
                        );
                        let _ = reply.send(res);
                    }
                    WriterCommand::Shutdown { reply } => {
                        let _ = reply.send(());
                        break;
                    }
                }
            }
            drop(deferred_bg);
            drop(pending_interactive);
            drop(interactive_rx);
            drop(bg_rx);
            drop(store);
        });
        Self {
            interactive_tx,
            bg_tx,
            llm: llm_slot,
            encoder,
            abort_guard,
            done_rx,
        }
    }

    /// Hot-swaps the `LlmClient` used for subsequent evolve/reconcile jobs without
    /// spawning a second writer task or aborting any in-flight commit.
    pub fn set_llm(&self, llm: LlmClient) {
        *self.llm.write().unwrap_or_else(|p| p.into_inner()) = llm;
    }

    /// Drains queued commands and exits the background worker task so its `Arc<WikiStore>` drops.
    pub async fn shutdown(&self) {
        let (reply_tx, reply_rx) = oneshot::channel();
        if self
            .bg_tx
            .send(WriterCommand::Shutdown { reply: reply_tx })
            .await
            .is_ok()
        {
            let _ = reply_rx.await;
        }
    }

    /// Immediately cancels any in-flight LLM evolution/reconcile call, drops all queued
    /// commands without draining them, and waits for the worker task to release `Arc<WikiStore>`.
    pub async fn abort_and_shutdown(&self) {
        let _ = self.abort_guard.0.send(true);
        let mut done_rx = self.done_rx.clone();
        while !*done_rx.borrow_and_update() {
            if done_rx.changed().await.is_err() {
                break;
            }
        }
    }

    /// Enqueues an incremental Wiki evolution job and awaits its atomic commit report.
    /// Interactive triggers (`PiChatConfirmed`) automatically route through the high-priority
    /// lane and preempt any in-flight background LLM call.
    pub async fn enqueue(&self, job: WikiEvolveJob) -> Result<WikiCommitReport> {
        let tx = if is_interactive_trigger(job.trigger_kind) {
            &self.interactive_tx
        } else {
            &self.bg_tx
        };
        let (reply_tx, reply_rx) = oneshot::channel();
        tx.send(WriterCommand::Evolve {
            job,
            reply: reply_tx,
        })
        .await
        .map_err(|_| CoreError::Wiki("WikiUpdater worker queue closed".to_owned()))?;
        reply_rx
            .await
            .map_err(|_| CoreError::Wiki("WikiUpdater worker dropped response".to_owned()))?
    }

    /// Enqueues a Wiki evolution job with a hard deadline. On timeout, drops the reply channel
    /// so the worker immediately cancels any in-flight LLM request and returns a clear error.
    pub async fn enqueue_with_timeout(
        &self,
        job: WikiEvolveJob,
        timeout: Duration,
    ) -> Result<WikiCommitReport> {
        match tokio::time::timeout(timeout, self.enqueue(job)).await {
            Ok(res) => res,
            Err(_) => Err(CoreError::Wiki(format!(
                "沉淀到知识库超时（超过 {} 秒），模型响应过慢或被阻塞，请稍后重试",
                timeout.as_secs()
            ))),
        }
    }

    /// Reconciles manual `profile.yaml` edits back into impacted `claims/` & `contradictions/`
    /// pages via `P09`, committing `wiki(reconcile): ...` while preserving `[FACT]`/`[EXT_VIEW]`.
    pub async fn reconcile_profile(
        &self,
        before: &ProfileConfig,
        after: &ProfileConfig,
    ) -> Result<Option<WikiCommitReport>> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.bg_tx
            .send(WriterCommand::Reconcile {
                before: Box::new(before.clone()),
                after: Box::new(after.clone()),
                reply: reply_tx,
            })
            .await
            .map_err(|_| CoreError::Wiki("WikiUpdater worker queue closed".to_owned()))?;
        reply_rx
            .await
            .map_err(|_| CoreError::Wiki("WikiUpdater worker dropped response".to_owned()))?
    }

    /// Runs a read-only consolidation scan (structural repairs + semantic duplicate groups via P29).
    pub async fn scan_consolidation(
        &self,
        store: &WikiStore,
        db: &Database,
    ) -> Result<WikiConsolidationPlan> {
        let current_llm = self.llm.read().unwrap_or_else(|p| p.into_inner()).clone();
        exec_scan_consolidation(store, db, &current_llm, self.encoder.as_deref()).await
    }

    /// Applies a confirmed consolidation plan over the high-priority interactive writer lane.
    pub async fn apply_consolidation(
        &self,
        plan: WikiConsolidationPlan,
    ) -> Result<WikiCommitReport> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.interactive_tx
            .send(WriterCommand::Consolidate {
                plan,
                reply: reply_tx,
            })
            .await
            .map_err(|_| CoreError::Wiki("WikiUpdater worker queue closed".to_owned()))?;
        reply_rx
            .await
            .map_err(|_| CoreError::Wiki("WikiUpdater worker dropped response".to_owned()))?
    }
}

// ---------------------------------------------------------------------------
// Core evolve & reconcile execution
// ---------------------------------------------------------------------------

struct PlannedEvolve {
    timestamp: String,
    plan: WikiPatchPlan,
    repaired_via_p08: bool,
}

const HYBRID_RECALL_LIMIT: usize = 8;
const CATALOG_FULL_LIMIT: usize = 400;
const CATALOG_TRUNCATED_LIMIT: usize = 300;

fn clean_catalog_title(title: &str) -> String {
    title
        .chars()
        .map(|c| if matches!(c, '\r' | '\n' | '|') { ' ' } else { c })
        .collect()
}

pub(super) fn truncate_wiki_body_for_prompt(body: &str, max_chars: usize) -> String {
    let total = body.chars().count();
    if total <= max_chars {
        return body.to_owned();
    }
    let head_budget = (max_chars * 2) / 3;
    let tail_budget = max_chars.saturating_sub(head_budget);
    let head: String = body.chars().take(head_budget).collect();
    let tail_skip = total.saturating_sub(tail_budget);
    let tail: String = body.chars().skip(tail_skip).collect();
    format!("{head}\n\n...（中间内容已省略，更新该页时请使用 action: \"append\" 仅输出新增增量）...\n\n{tail}")
}

async fn plan_evolve(
    store: &WikiStore,
    db: &Database,
    paths: &AppPaths,
    llm: &LlmClient,
    encoder: Option<&dyn TextEncoder>,
    job: &WikiEvolveJob,
) -> Result<PlannedEvolve> {
    let timestamp = Utc::now().to_rfc3339();
    let methodology_md = load_methodology(paths)?;
    let profile = load_profile(paths)?;

    let query = job
        .hint_query
        .as_deref()
        .filter(|q| !q.trim().is_empty())
        .unwrap_or(&job.source.title);

    let page_total = store.page_count()?;
    let all_summaries = if page_total == 0 {
        Vec::new()
    } else {
        store.list(None, 1, page_total as usize)?
    };

    // Load bodies once when semantic scoring is enabled so cache items match `data_loaders.rs`.
    let mut parsed_cache: HashMap<String, ParsedPage> = HashMap::new();
    let vec_scores: Option<Vec<(String, f64)>> = if let Some(enc) = encoder
        && !all_summaries.is_empty()
    {
        let mut wiki_items = Vec::with_capacity(all_summaries.len());
        let mut item_slugs = Vec::with_capacity(all_summaries.len());
        for summary in &all_summaries {
            if let Ok(raw) = store.read_raw(&summary.slug) {
                let parsed = frontmatter::parse(&raw, None);
                wiki_items.push(EmbedCacheItem::wiki_page(
                    &summary.slug,
                    &summary.title,
                    &parsed.body,
                ));
                item_slugs.push(summary.slug.clone());
                parsed_cache.insert(summary.slug.clone(), parsed);
            }
        }
        if wiki_items.is_empty() {
            None
        } else {
            let query_body: String = job.source.content.chars().take(1200).collect();
            let query_vec = encode_title_body_pairs(enc, &[(&job.source.title, &query_body)])
                .into_iter()
                .next()
                .unwrap_or_default();
            match embed_title_body_cached(enc, db, &wiki_items) {
                Ok(page_vecs) => {
                    let mut scored: Vec<(String, f64)> = item_slugs
                        .into_iter()
                        .zip(page_vecs)
                        .map(|(slug, vec)| {
                            let sim = cosine_similarity(&query_vec, &vec);
                            let safe = if sim.is_nan() { 0.0 } else { sim };
                            (slug, safe)
                        })
                        .collect();
                    scored.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
                    Some(scored)
                }
                Err(err) => {
                    warn!("wiki hybrid recall embedding cache failed; falling back to BM25: {err}");
                    None
                }
            }
        }
    } else {
        None
    };

    let vec_top: Vec<String> = vec_scores
        .as_ref()
        .map(|s| {
            s.iter()
                .take(HYBRID_RECALL_LIMIT)
                .map(|(slug, _)| slug.clone())
                .collect()
        })
        .unwrap_or_default();
    let bm25_top: Vec<String> = store
        .search(query, None, HYBRID_RECALL_LIMIT)
        .unwrap_or_default()
        .into_iter()
        .map(|hit| hit.slug)
        .collect();

    // Interleave v1, b1, v2, b2, ... deduplicated to at most 8 pages.
    let mut selected_slugs: Vec<String> = Vec::with_capacity(HYBRID_RECALL_LIMIT);
    let mut seen_slugs: HashSet<String> = HashSet::new();
    let max_len = vec_top.len().max(bm25_top.len());
    for i in 0..max_len {
        if let Some(slug) = vec_top.get(i)
            && seen_slugs.insert(slug.clone())
        {
            selected_slugs.push(slug.clone());
            if selected_slugs.len() >= HYBRID_RECALL_LIMIT {
                break;
            }
        }
        if let Some(slug) = bm25_top.get(i)
            && seen_slugs.insert(slug.clone())
        {
            selected_slugs.push(slug.clone());
            if selected_slugs.len() >= HYBRID_RECALL_LIMIT {
                break;
            }
        }
    }

    let mut existing_pages: HashMap<String, ParsedPage> = HashMap::new();
    let mut recalled_body_slugs: HashSet<String> = HashSet::new();
    let mut related_json_entries: Vec<Value> = Vec::new();
    for (idx, slug) in selected_slugs.into_iter().enumerate() {
        let parsed = match parsed_cache.remove(&slug) {
            Some(p) => Some(p),
            None => store
                .read_raw(&slug)
                .ok()
                .map(|raw| frontmatter::parse(&raw, None)),
        };
        if let Some(parsed) = parsed {
            let fm_json = serde_json::to_value(&parsed.frontmatter).unwrap_or_else(|_| json!({}));
            let page_type = parsed.page_type().unwrap_or("digest").to_owned();
            let body_budget = if idx < 2 { 3_500 } else { 1_500 };
            related_json_entries.push(json!({
                "slug": slug,
                "type": page_type,
                "frontmatter": fm_json,
                "body_md": truncate_wiki_body_for_prompt(&parsed.body, body_budget),
            }));
            recalled_body_slugs.insert(slug.clone());
            existing_pages.insert(slug, parsed);
        }
    }

    // Build lightweight catalog: <= 400 full, > 400 top-300 by vector or lexical overlap, sorted by slug asc.
    let mut catalog_entries: Vec<_> = if all_summaries.len() <= CATALOG_FULL_LIMIT {
        all_summaries
    } else if let Some(ref scores) = vec_scores {
        let keep: HashSet<&str> = scores
            .iter()
            .take(CATALOG_TRUNCATED_LIMIT)
            .map(|(slug, _)| slug.as_str())
            .collect();
        all_summaries
            .into_iter()
            .filter(|s| keep.contains(s.slug.as_str()))
            .collect()
    } else {
        let query_tokens: HashSet<String> = tokenize_bilingual(&job.source.title)
            .into_iter()
            .collect();
        let mut ranked: Vec<(usize, crate::wiki::WikiPageSummary)> = all_summaries
            .into_iter()
            .map(|s| {
                let text = format!("{} {}", s.slug, s.title);
                let page_tokens: HashSet<String> = tokenize_bilingual(&text).into_iter().collect();
                let overlap = query_tokens.intersection(&page_tokens).count();
                (overlap, s)
            })
            .collect();
        ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.slug.cmp(&b.1.slug)));
        ranked
            .into_iter()
            .take(CATALOG_TRUNCATED_LIMIT)
            .map(|(_, s)| s)
            .collect()
    };
    catalog_entries.sort_by(|a, b| a.slug.cmp(&b.slug));
    let page_catalog = catalog_entries
        .iter()
        .map(|s| format!("{} | {} | {}", s.slug, s.page_type, clean_catalog_title(&s.title)))
        .collect::<Vec<_>>()
        .join("\n");

    let profile_summary = json!({
        "worldview": profile.worldview,
        "stances": profile.stances,
        "criteria": profile.criteria,
    });
    let prompt = p07_wiki_incremental_evolve(
        job.trigger_kind.as_str(),
        &timestamp,
        &WIKI_PAGE_TYPES,
        job.trigger_kind.max_new_pages(),
        &serde_json::to_string_pretty(&profile_summary)?,
        &methodology_md,
        &page_catalog,
        &serde_json::to_string_pretty(&related_json_entries)?,
        &serde_json::to_string_pretty(&job.source)?,
    );

    let mut plan: WikiPatchPlan = llm.chat_json(&prompt.system, &prompt.user).await?;

    let catalog_only_upsert_errors = |ops: &[WikiPatchOperation],
                                      existing: &HashMap<String, ParsedPage>|
     -> Vec<String> {
        let mut errs = Vec::new();
        for op in ops {
            if !is_append_op(op)
                && existing.contains_key(&op.slug)
                && !recalled_body_slugs.contains(&op.slug)
            {
                errs.push(format!(
                    "slug `{}` already exists in `<wiki_page_catalog>` without full body in `<related_wiki_pages>`; must use `action: \"append\"` instead of `upsert`",
                    op.slug
                ));
            }
        }
        errs
    };

    // Also load any target slugs not already in `existing_pages` so append merging,
    // catalog-only upsert checks, and stance-isolation checks use the real full on-disk page.
    load_target_existing_pages(store, &plan.operations, &mut existing_pages);
    let initial_raw_json = serde_json::to_string_pretty(&plan)?;
    let mut errors = catalog_only_upsert_errors(&plan.operations, &existing_pages);
    if errors.is_empty() {
        materialize_append_operations(&mut plan, &existing_pages, &timestamp);
        errors = validate_patch_plan(store, &plan, job.trigger_kind, &existing_pages);
    } else {
        errors.extend(validate_patch_plan(store, &plan, job.trigger_kind, &existing_pages));
    }

    let mut repaired_via_p08 = false;
    if !errors.is_empty() {
        warn!(
            trigger = job.trigger_kind.as_str(),
            error_count = errors.len(),
            "WikiPatchPlan validation failed; retrying once via P08"
        );
        let repair_prompt = p08_wiki_schema_retry_repair(
            job.trigger_kind.as_str(),
            &schema_summary_json(),
            &serde_json::to_string_pretty(&errors)?,
            &initial_raw_json,
        );
        plan = llm
            .chat_json(&repair_prompt.system, &repair_prompt.user)
            .await?;
        load_target_existing_pages(store, &plan.operations, &mut existing_pages);
        let mut retry_errors = catalog_only_upsert_errors(&plan.operations, &existing_pages);
        if retry_errors.is_empty() {
            materialize_append_operations(&mut plan, &existing_pages, &timestamp);
            retry_errors = validate_patch_plan(store, &plan, job.trigger_kind, &existing_pages);
        }
        if !retry_errors.is_empty() {
            return Err(CoreError::Wiki(format!(
                "WikiPatchPlan rejected after P08 repair: {}",
                retry_errors.join("; ")
            )));
        }
        repaired_via_p08 = true;
    }

    Ok(PlannedEvolve {
        timestamp,
        plan,
        repaired_via_p08,
    })
}

fn commit_evolve_plan(
    store: &WikiStore,
    db: &Database,
    job: &WikiEvolveJob,
    planned: PlannedEvolve,
) -> Result<WikiCommitReport> {
    let PlannedEvolve {
        timestamp,
        plan,
        repaired_via_p08,
    } = planned;
    let commit_summary = if plan.commit_summary.trim().is_empty() {
        format!("wiki({}): update {}", job.trigger_kind.as_str(), job.source.title)
    } else {
        plan.commit_summary.trim().to_owned()
    };

    // CRITICAL: commit to git2 BEFORE calling `engine.refresh_index`, rolling back on any write/commit failure.
    let (touched_slugs, commit_hash) =
        write_and_commit_operations(store, &plan.operations, &commit_summary)?;

    // Record idempotency ledger after commit succeeds and before writing `profile_suggestions`.
    let (locator_norm, content_sha256, feedback_content_sha) = ledger_keys(job);
    if let Err(err) = db.record_wiki_ingest(
        &locator_norm,
        &content_sha256,
        feedback_content_sha.as_deref(),
        job.trigger_kind.permission_tier(),
        &commit_hash,
        &touched_slugs,
        &timestamp,
    ) {
        warn!(locator = %locator_norm, "failed to record wiki_ingest_ledger row after commit: {err}");
    }

    let mut suggestions_added = 0usize;
    for suggestion in &plan.profile_suggestions {
        if !job.trigger_kind.allows_my_stance_edit()
            && matches!(suggestion.kind.as_str(), "stance_add" | "stance_update")
        {
            continue;
        }
        db.insert_profile_suggestion(&NewProfileSuggestion {
            id: None,
            kind: suggestion.kind.clone(),
            payload_json: serde_json::to_string(&suggestion.payload)?,
            source_ref: suggestion.source_ref.clone(),
            created_at: Some(timestamp.clone()),
        })?;
        suggestions_added += 1;
    }

    info!(
        commit = %commit_hash,
        slugs = ?touched_slugs,
        repaired = repaired_via_p08,
        "Wiki evolution committed"
    );

    Ok(WikiCommitReport {
        commit_hash,
        commit_summary,
        touched_slugs,
        methodologies_used: plan.methodologies_used,
        profile_suggestions_added: suggestions_added,
        repaired_via_p08,
        skipped: false,
    })
}

fn sha256_hex(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    hex::encode(hasher.finalize())
}

fn is_http_url(trimmed: &str) -> bool {
    let lower = trimmed.to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

/// Computes `(locator_norm, content_sha256, feedback_content_sha)` per spec §5.2.
fn ledger_keys(job: &WikiEvolveJob) -> (String, String, Option<String>) {
    let content_sha = sha256_hex(&job.source.content);
    let (content_sha256, feedback_content_sha) = if matches!(
        job.trigger_kind,
        WikiTriggerKind::FeedbackAgree | WikiTriggerKind::FeedbackDisagree
    ) {
        let note = job.source.user_note.as_deref().unwrap_or("");
        let stance_sha = sha256_hex(&format!("{}\0{note}", job.trigger_kind.as_str()));
        (format!("{content_sha}:{stance_sha}"), Some(content_sha))
    } else {
        (content_sha, None)
    };

    if job.trigger_kind == WikiTriggerKind::PiChatConfirmed {
        return (
            job.source.source_id.trim().to_owned(),
            content_sha256,
            feedback_content_sha,
        );
    }

    if let Some(doc_sha) = job
        .doc_sha256
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return (
            format!("corpus://{doc_sha}"),
            doc_sha.to_owned(),
            feedback_content_sha,
        );
    }

    let trimmed = job.source.locator.trim();
    let locator_norm = if is_http_url(trimmed) {
        canonicalize_url(trimmed)
    } else {
        trimmed.to_owned()
    };
    (locator_norm, content_sha256, feedback_content_sha)
}

fn build_skipped_report(store: &WikiStore, row: WikiIngestLedgerRow) -> WikiCommitReport {
    let touched_slugs = row
        .touched_slugs
        .into_iter()
        .filter(|slug| store.read_raw(slug).is_ok())
        .collect();
    WikiCommitReport {
        commit_hash: row.last_commit_hash,
        commit_summary: String::new(),
        touched_slugs,
        methodologies_used: Vec::new(),
        profile_suggestions_added: 0,
        repaired_via_p08: false,
        skipped: true,
    }
}

fn check_ledger_skip(
    store: &WikiStore,
    db: &Database,
    job: &WikiEvolveJob,
) -> Result<Option<WikiCommitReport>> {
    let (locator_norm, content_sha256, feedback_content_sha) = ledger_keys(job);
    let required_tier = job.trigger_kind.permission_tier();

    if let Some(row) = db.get_wiki_ingest_ledger(&locator_norm, &content_sha256)?
        && row.max_permission_tier >= required_tier
    {
        return Ok(Some(build_skipped_report(store, row)));
    }

    if feedback_content_sha.is_none()
        && let Some(row) = db.get_wiki_ingest_ledger(&locator_norm, "")?
        && row.max_permission_tier >= required_tier
    {
        db.upgrade_wiki_ingest_wildcard_hash(&locator_norm, &content_sha256)?;
        return Ok(Some(build_skipped_report(store, row)));
    }

    Ok(None)
}

fn maybe_run_ingest_backfill(store: &WikiStore, db: &Database) {
    let count = match store.page_count() {
        Ok(c) => c,
        Err(err) => {
            warn!("wiki_ingest_ledger backfill skipped: page_count failed: {err}");
            return;
        }
    };

    if count == 0 {
        if let Err(err) = db.apply_wiki_ingest_backfill(&[], true) {
            warn!("wiki_ingest_ledger empty-wiki clear failed: {err}");
        }
        return;
    }

    match db.wiki_ingest_backfill_done() {
        Ok(true) => return,
        Ok(false) => {}
        Err(err) => {
            warn!("wiki_ingest_ledger backfill marker read failed: {err}");
            return;
        }
    }

    let pages = match store.list(None, 1, count as usize) {
        Ok(p) => p,
        Err(err) => {
            warn!("wiki_ingest_ledger backfill list failed: {err}");
            return;
        }
    };

    let mut aggregated: BTreeMap<(String, String), (i32, BTreeSet<String>)> = BTreeMap::new();
    for summary in pages {
        let raw = match store.read_raw(&summary.slug) {
            Ok(r) => r,
            Err(err) => {
                warn!(slug = %summary.slug, "wiki_ingest_ledger backfill read failed: {err}");
                return;
            }
        };
        let parsed = frontmatter::parse(&raw, None);
        let has_stance = !is_empty_or_placeholder_stance(&normalize_section_text(
            extract_section_body(&parsed.body, SECTION_MY_STANCE),
        ));
        let fm = serde_json::to_value(&parsed.frontmatter).unwrap_or_else(|_| json!({}));
        let Some(sources) = fm.get("sources").and_then(Value::as_array) else {
            continue;
        };
        for src in sources {
            let Some(loc) = src.get("locator").and_then(Value::as_str) else {
                continue;
            };
            let trimmed = loc.trim();
            if let Some(doc_id) = trimmed.strip_prefix("corpus://") {
                match db.get_corpus_doc(doc_id.trim()) {
                    Ok(Some(doc)) => {
                        let entry = aggregated
                            .entry((format!("corpus://{}", doc.sha256), doc.sha256))
                            .or_insert_with(|| (2, BTreeSet::new()));
                        entry.0 = entry.0.max(2);
                        entry.1.insert(summary.slug.clone());
                    }
                    Ok(None) => {}
                    Err(err) => {
                        warn!(doc_id = %doc_id, "wiki_ingest_ledger backfill corpus lookup failed: {err}");
                        return;
                    }
                }
            } else if is_http_url(trimmed) {
                let tier = if has_stance { 2 } else { 1 };
                let entry = aggregated
                    .entry((canonicalize_url(trimmed), String::new()))
                    .or_insert_with(|| (tier, BTreeSet::new()));
                entry.0 = entry.0.max(tier);
                entry.1.insert(summary.slug.clone());
            }
        }
    }

    let entries: Vec<WikiIngestBackfillEntry> = aggregated
        .into_iter()
        .map(|((locator_norm, content_sha256), (tier, slugs))| WikiIngestBackfillEntry {
            locator_norm,
            content_sha256,
            max_permission_tier: tier,
            touched_slugs: slugs.into_iter().collect(),
        })
        .collect();

    if let Err(err) = db.apply_wiki_ingest_backfill(&entries, false) {
        warn!("wiki_ingest_ledger backfill commit failed: {err}");
    }
}

async fn process_reconcile(
    store: &WikiStore,
    llm: &LlmClient,
    before: &ProfileConfig,
    after: &ProfileConfig,
) -> Result<Option<WikiCommitReport>> {
    let diff = compute_profile_diff(before, after);
    if diff.is_empty() {
        return Ok(None);
    }

    let mut candidate_summaries = store.list(Some("claim"), 1, 200)?;
    candidate_summaries.extend(store.list(Some("contradiction"), 1, 200)?);
    if candidate_summaries.is_empty() {
        return Ok(None);
    }

    let keywords = diff.impact_keywords();
    let mut existing_pages: HashMap<String, ParsedPage> = HashMap::new();
    let mut impacted_json: Vec<Value> = Vec::new();

    for summary in &candidate_summaries {
        let Ok(raw) = store.read_raw(&summary.slug) else {
            continue;
        };
        let parsed = frontmatter::parse(&raw, None);
        let haystack = format!("{} {} {}", summary.slug, summary.title, parsed.body).to_lowercase();
        let matches = keywords.is_empty()
            || keywords
                .iter()
                .any(|kw| !kw.is_empty() && haystack.contains(&kw.to_lowercase()));
        if matches {
            impacted_json.push(json!({
                "slug": summary.slug,
                "frontmatter": serde_json::to_value(&parsed.frontmatter).unwrap_or_else(|_| json!({})),
                "body_md": parsed.body,
            }));
            existing_pages.insert(summary.slug.clone(), parsed);
        }
    }

    // Fallback to up to 8 claim/contradiction pages if keyword overlap found nothing
    // so P09 can still evaluate semantic overlap.
    if impacted_json.is_empty() {
        for summary in candidate_summaries.iter().take(8) {
            if let Ok(raw) = store.read_raw(&summary.slug) {
                let parsed = frontmatter::parse(&raw, None);
                impacted_json.push(json!({
                    "slug": summary.slug,
                    "frontmatter": serde_json::to_value(&parsed.frontmatter).unwrap_or_else(|_| json!({})),
                    "body_md": parsed.body,
                }));
                existing_pages.insert(summary.slug.clone(), parsed);
            }
        }
    }

    if impacted_json.is_empty() {
        return Ok(None);
    }

    let timestamp = Utc::now().to_rfc3339();
    let prompt = p09_wiki_profile_reconcile(
        &timestamp,
        &serde_json::to_string_pretty(&diff)?,
        &serde_json::to_string_pretty(&impacted_json)?,
    );
    let plan: ReconcilePlan = llm.chat_json(&prompt.system, &prompt.user).await?;

    if plan.operations.is_empty() {
        return Ok(None);
    }

    load_target_existing_pages(store, &plan.operations, &mut existing_pages);

    // Enforce reconcile invariants: only claim/contradiction pages, valid strict schema,
    // all 5 sections present, and `[FACT]`/`[EXT_VIEW]` preserved verbatim on existing pages.
    let mut errors = Vec::new();
    for op in &plan.operations {
        let page_type = op
            .frontmatter
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("");
        if !matches!(page_type, "claim" | "contradiction") {
            errors.push(format!(
                "slug `{}` has disallowed type `{page_type}` for reconcile (only claim|contradiction allowed)",
                op.slug
            ));
        } else if let Some(prev) = existing_pages.get(&op.slug)
            && let Some(disk_type) = prev.page_type()
            && !slug_matches_type(&op.slug, disk_type)
        {
            let expected = type_dir(disk_type).unwrap_or("<type_dir>");
            errors.push(format!(
                "slug `{}` does not match existing page type `{disk_type}` directory prefix `{expected}/`；已有页面要先通过「整理重复」移动到正确目录",
                op.slug
            ));
        } else if !slug_matches_type(&op.slug, page_type) {
            let expected = type_dir(page_type).unwrap_or("<type_dir>");
            let hint = if existing_pages.contains_key(&op.slug) {
                "；已有页面要先通过「整理重复」移动到正确目录"
            } else {
                ""
            };
            errors.push(format!(
                "slug `{}` does not match type `{page_type}` directory prefix `{expected}/`{hint}",
                op.slug
            ));
        }

        match json_frontmatter_to_yaml_map(&op.frontmatter) {
            Ok(fm_map) => {
                if let Err(e) = store.validate_frontmatter_strict(&fm_map) {
                    errors.push(format!("slug `{}` schema error: {e}", op.slug));
                }
            }
            Err(e) => errors.push(format!("slug `{}` invalid frontmatter: {e}", op.slug)),
        }

        for header in REQUIRED_SECTIONS {
            if !has_section_heading(&op.body_md, header) {
                errors.push(format!("slug `{}` missing required section `{header}`", op.slug));
            }
        }

        let stance_count = count_stance_headings(&op.body_md);
        if stance_count > 1 {
            errors.push(format!(
                "slug `{}` contains {stance_count} duplicate `{SECTION_MY_STANCE}` headings (at most 1 allowed)",
                op.slug
            ));
        }

        if let Some(prev) = existing_pages.get(&op.slug) {
            let prev_fact = extract_section_body(&prev.body, SECTION_FACT);
            let next_fact = extract_section_body(&op.body_md, SECTION_FACT);
            if normalize_section_text(prev_fact) != normalize_section_text(next_fact) {
                errors.push(format!(
                    "slug `{}` reconcile attempted to alter `[FACT]` section",
                    op.slug
                ));
            }
            let prev_ext = extract_section_body(&prev.body, SECTION_EXT_VIEW);
            let next_ext = extract_section_body(&op.body_md, SECTION_EXT_VIEW);
            if normalize_section_text(prev_ext) != normalize_section_text(next_ext) {
                errors.push(format!(
                    "slug `{}` reconcile attempted to alter `[EXT_VIEW]` section",
                    op.slug
                ));
            }
        }
    }

    if !errors.is_empty() {
        return Err(CoreError::Wiki(format!(
            "ProfileReconcile plan rejected: {}",
            errors.join("; ")
        )));
    }

    let commit_summary = if plan.commit_summary.trim().starts_with("wiki(reconcile):") {
        plan.commit_summary.trim().to_owned()
    } else {
        format!("wiki(reconcile): {}", plan.commit_summary.trim())
    };

    let (touched_slugs, commit_hash) =
        write_and_commit_operations(store, &plan.operations, &commit_summary)?;

    Ok(Some(WikiCommitReport {
        commit_hash,
        commit_summary,
        touched_slugs,
        methodologies_used: Vec::new(),
        profile_suggestions_added: 0,
        repaired_via_p08: false,
        skipped: false,
    }))
}

