//! Serialized `WikiUpdater` actor with interactive preemption, evolve planning, and reconcile.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use llm_wiki_engine::frontmatter::{self, ParsedPage};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use tracing::{info, warn};

use super::diff::compute_profile_diff;
use super::patch::{
    load_target_existing_pages, materialize_append_operations, validate_patch_plan,
    write_and_commit_operations,
};
use super::schema::{
    count_stance_headings, extract_section_body, has_section_heading,
    json_frontmatter_to_yaml_map, normalize_section_text, schema_summary_json,
};
use super::store::WikiStore;
use super::{
    REQUIRED_SECTIONS, SECTION_EXT_VIEW, SECTION_FACT, SECTION_MY_STANCE, WIKI_PAGE_TYPES,
};
use crate::config::{ProfileConfig, load_methodology, load_profile};
use crate::db::{Database, NewProfileSuggestion};
use crate::error::{CoreError, Result};
use crate::llm::LlmClient;
use crate::paths::AppPaths;
use crate::prompts::{
    p07_wiki_incremental_evolve, p08_wiki_schema_retry_repair, p09_wiki_profile_reconcile,
};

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
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WikiCommitReport {
    pub commit_hash: String,
    pub commit_summary: String,
    pub touched_slugs: Vec<String>,
    pub methodologies_used: Vec<String>,
    pub profile_suggestions_added: usize,
    pub repaired_via_p08: bool,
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
    /// Spawns the single serialized Wiki writer task on the current Tokio runtime.
    pub fn spawn(
        store: Arc<WikiStore>,
        db: Arc<Database>,
        paths: AppPaths,
        llm: LlmClient,
    ) -> Self {
        let (interactive_tx, mut interactive_rx) = mpsc::channel::<WriterCommand>(16);
        let (bg_tx, mut bg_rx) = mpsc::channel::<WriterCommand>(64);
        let llm_slot = Arc::new(std::sync::RwLock::new(llm));
        let worker_llm = Arc::clone(&llm_slot);
        let (abort_tx, mut abort_rx) = tokio::sync::watch::channel(false);
        let abort_guard = Arc::new(WikiUpdaterAbortGuard(abort_tx));
        let (done_tx, done_rx) = tokio::sync::watch::channel(false);
        tokio::spawn(async move {
            let _done_guard = WikiWorkerDoneGuard(done_tx);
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
                                    plan_evolve(&store, &paths, &current_llm, &job),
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
                                    plan_evolve(&store, &paths, &current_llm, &job),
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
}

// ---------------------------------------------------------------------------
// Core evolve & reconcile execution
// ---------------------------------------------------------------------------

struct PlannedEvolve {
    timestamp: String,
    plan: WikiPatchPlan,
    repaired_via_p08: bool,
}

fn truncate_wiki_body_for_prompt(body: &str, max_chars: usize) -> String {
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
    paths: &AppPaths,
    llm: &LlmClient,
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

    let related_hits = store.search(query, None, 5).unwrap_or_default();
    let mut existing_pages: HashMap<String, ParsedPage> = HashMap::new();
    let mut related_json_entries: Vec<Value> = Vec::new();

    for (idx, hit) in related_hits.into_iter().enumerate() {
        if let Ok(raw) = store.read_raw(&hit.slug) {
            let parsed = frontmatter::parse(&raw, None);
            let fm_json = serde_json::to_value(&parsed.frontmatter).unwrap_or_else(|_| json!({}));
            let page_type = parsed.page_type().unwrap_or("digest").to_owned();
            let body_budget = if idx < 2 { 3_500 } else { 1_500 };
            related_json_entries.push(json!({
                "slug": hit.slug,
                "type": page_type,
                "frontmatter": fm_json,
                "body_md": truncate_wiki_body_for_prompt(&parsed.body, body_budget),
            }));
            existing_pages.insert(hit.slug, parsed);
        }
    }

    let profile_summary = json!({
        "worldview": profile.worldview,
        "stances": profile.stances,
        "criteria": profile.criteria,
    });
    let prompt = p07_wiki_incremental_evolve(
        job.trigger_kind.as_str(),
        &timestamp,
        &WIKI_PAGE_TYPES,
        &serde_json::to_string_pretty(&profile_summary)?,
        &methodology_md,
        &serde_json::to_string_pretty(&related_json_entries)?,
        &serde_json::to_string_pretty(&job.source)?,
    );

    let mut plan: WikiPatchPlan = llm.chat_json(&prompt.system, &prompt.user).await?;

    // Also load any target slugs not already in `existing_pages` so append merging and
    // stance-isolation checks always operate against the real full on-disk page.
    load_target_existing_pages(store, &plan.operations, &mut existing_pages);
    materialize_append_operations(&mut plan, &existing_pages, &timestamp);

    let mut repaired_via_p08 = false;
    let errors = validate_patch_plan(store, &plan, job.trigger_kind, &existing_pages);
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
            &serde_json::to_string_pretty(&plan)?,
        );
        plan = llm
            .chat_json(&repair_prompt.system, &repair_prompt.user)
            .await?;
        load_target_existing_pages(store, &plan.operations, &mut existing_pages);
        materialize_append_operations(&mut plan, &existing_pages, &timestamp);
        let retry_errors = validate_patch_plan(store, &plan, job.trigger_kind, &existing_pages);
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
    })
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
    }))
}

