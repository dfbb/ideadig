//! AI-only LLM Wiki engine wrapping `llm-wiki-engine` + embedded `git2` and a serialized `WikiUpdater`.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use git2::{DiffFormat, DiffOptions, Repository, Sort, Tree};
use llm_wiki_engine::WikiEngine;
use llm_wiki_engine::config::{Tokenizer, TypeStrictness, load_global, save_global};
use llm_wiki_engine::frontmatter::{self, ParsedPage};
use llm_wiki_engine::git as wiki_git;
use llm_wiki_engine::ops::{
    ContentReadResult, GraphParams, GraphRenderFormat, ListParams, SearchParams, content_commit,
    content_read, graph_build, list as wiki_list, search as wiki_search, spaces_create,
};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use tracing::{info, warn};

use crate::config::{
    ProfileConfig, load_methodology, load_profile, write_file_atomic,
};
use crate::db::{Database, NewProfileSuggestion};
use crate::error::{CoreError, Result};
use crate::llm::LlmClient;
use crate::paths::AppPaths;
use crate::prompts::{
    p07_wiki_incremental_evolve, p08_wiki_schema_retry_repair, p09_wiki_profile_reconcile,
};

pub const DEFAULT_WIKI_NAME: &str = "ideadig";
pub const WIKI_PAGES_SUBDIR: &str = "pages";
pub const WIKI_PAGE_TYPES: [&str; 6] = [
    "direction",
    "concept",
    "claim",
    "digest",
    "contradiction",
    "opportunity",
];

pub const SECTION_FACT: &str = "## 客观事实 [FACT]";
pub const SECTION_EXT_VIEW: &str = "## 外部观点 [EXT_VIEW]";
pub const SECTION_MY_STANCE: &str = "## 个人立场 [MY_STANCE]";
pub const SECTION_AI_INFERENCE: &str = "## AI 方法论推论 [AI_INFERENCE]";
pub const SECTION_EVOLUTION: &str = "## 观点演化记录";
pub const EMPTY_STANCE_PLACEHOLDER: &str = "（尚无已确认个人立场）";

const REQUIRED_SECTIONS: [&str; 5] = [
    SECTION_FACT,
    SECTION_EXT_VIEW,
    SECTION_MY_STANCE,
    SECTION_AI_INFERENCE,
    SECTION_EVOLUTION,
];

const SCHEMA_DESCRIPTIONS: [(&str, &str); 6] = [
    ("direction", "Macro focus direction overview page"),
    ("concept", "Synthesized domain concept or mental model"),
    ("claim", "User-anchored thesis or claim with Bayesian confidence"),
    ("digest", "Objective digest of high-signal source or personal document"),
    ("contradiction", "Explicit cognitive tension or falsification audit page"),
    ("opportunity", "Cross-domain combinatorial innovation or topic opportunity"),
];

// ---------------------------------------------------------------------------
// Public read/query DTOs
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WikiSearchHit {
    pub slug: String,
    pub uri: String,
    pub title: String,
    pub score: f32,
    pub confidence: f32,
    pub excerpt: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WikiPageSummary {
    pub slug: String,
    pub uri: String,
    pub title: String,
    pub page_type: String,
    pub status: String,
    pub confidence: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WikiPage {
    pub slug: String,
    pub title: String,
    pub page_type: String,
    pub frontmatter: Value,
    pub body_md: String,
    pub raw_markdown: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WikiGraphSnapshot {
    pub node_count: usize,
    pub edge_count: usize,
    pub rendered_json: String,
    pub graph: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WikiHistoryCommit {
    pub hash: String,
    pub date: String,
    pub message: String,
    pub author: String,
    pub diff: String,
}

// ---------------------------------------------------------------------------
// WikiStore (read/query + embedded llm-wiki-engine & git2)
// ---------------------------------------------------------------------------

/// Read/query facade over an in-process `llm_wiki_engine::WikiEngine` and embedded `git2`.
pub struct WikiStore {
    engine: Arc<WikiEngine>,
    repo_root: PathBuf,
    wiki_root: PathBuf,
    config_path: PathBuf,
    wiki_name: String,
}

impl WikiStore {
    /// Initializes (or opens) the IdeaDig LLM Wiki space under `<data_dir>/wiki`,
    /// writing `<data_dir>/cache/llm-wiki/config.toml` with `[index]\ntokenizer = "jieba"`,
    /// installing the 6 typed JSON schemas, and mounting the Tantivy index.
    pub fn open(paths: &AppPaths) -> Result<Self> {
        paths.ensure_dirs()?;
        let config_path = paths.wiki_config_path();
        let raw_repo_root = paths.wiki_dir();

        let rebound = ensure_jieba_global_config(&config_path, &raw_repo_root)?;

        spaces_create(
            &raw_repo_root,
            DEFAULT_WIKI_NAME,
            Some("IdeaDig Personal LLM Wiki"),
            false,
            true,
            &config_path,
            None,
            Some(WIKI_PAGES_SUBDIR),
        )
        .map_err(|e| CoreError::Wiki(format!("spaces_create failed: {e}")))?;

        let schemas_written = ensure_ideadig_schemas(&raw_repo_root)?;
        if schemas_written {
            let _ = wiki_git::commit(&raw_repo_root, "chore(wiki): initialize IdeaDig schemas");
        }

        let engine = WikiEngine::build(&config_path)
            .map_err(|e| CoreError::Wiki(format!("WikiEngine::build failed: {e}")))?;

        // Ensure index exists and matches the custom IdeaDig schemas + jieba tokenizer.
        if schemas_written || rebound {
            engine
                .rebuild_index(DEFAULT_WIKI_NAME)
                .map_err(|e| CoreError::Wiki(format!("rebuild_index failed: {e}")))?;
        } else if let Err(err) = engine.schema_rebuild(DEFAULT_WIKI_NAME) {
            warn!("schema_rebuild fell back to full rebuild_index: {err}");
            engine
                .rebuild_index(DEFAULT_WIKI_NAME)
                .map_err(|e| CoreError::Wiki(format!("rebuild_index failed: {e}")))?;
        }

        let (repo_root, wiki_root) = engine
            .with_state(|state| {
                let space = state.space(DEFAULT_WIKI_NAME)?;
                Ok((space.repo_root.clone(), space.wiki_root.clone()))
            })
            .map_err(|e| CoreError::Wiki(format!("failed to inspect mounted wiki space: {e}")))?;

        Ok(Self {
            engine: Arc::new(engine),
            repo_root,
            wiki_root,
            config_path,
            wiki_name: DEFAULT_WIKI_NAME.to_owned(),
        })
    }

    pub fn engine(&self) -> &Arc<WikiEngine> {
        &self.engine
    }

    pub fn repo_root(&self) -> &Path {
        &self.repo_root
    }

    pub fn wiki_root(&self) -> &Path {
        &self.wiki_root
    }

    pub fn config_path(&self) -> &Path {
        &self.config_path
    }

    pub fn wiki_name(&self) -> &str {
        &self.wiki_name
    }

    /// Executes BM25 full-text search via `llm-wiki-engine` (with `jieba` tokenizer).
    pub fn search(
        &self,
        query: &str,
        type_filter: Option<&str>,
        top_k: usize,
    ) -> Result<Vec<WikiSearchHit>> {
        let trimmed = query.trim();
        if trimmed.is_empty() || top_k == 0 {
            return Ok(Vec::new());
        }
        let wiki_name = self.wiki_name.clone();
        let params = SearchParams {
            query: trimmed,
            type_filter,
            no_excerpt: false,
            top_k: Some(top_k),
            include_sections: false,
            cross_wiki: false,
            status: None,
            tags: Vec::new(),
            tags_mode: None,
            min_confidence: None,
        };

        let result = self
            .engine
            .with_state(|state| wiki_search(state, &wiki_name, &params))
            .map_err(|e| CoreError::Wiki(format!("wiki search failed: {e}")))?;

        Ok(result
            .results
            .into_iter()
            .map(|r| WikiSearchHit {
                slug: r.slug.to_string(),
                uri: r.uri,
                title: r.title,
                score: r.score,
                confidence: r.confidence,
                excerpt: r.excerpt,
            })
            .collect())
    }

    /// Reads the raw Markdown file (including YAML frontmatter) for a page slug.
    pub fn read_raw(&self, slug: &str) -> Result<String> {
        let wiki_name = self.wiki_name.clone();
        let res = self
            .engine
            .with_state(|state| content_read(state, slug, Some(&wiki_name), false, false))
            .map_err(|e| CoreError::NotFound(format!("wiki page `{slug}`: {e}")))?;

        match res {
            ContentReadResult::Page(raw) => Ok(raw),
            ContentReadResult::Assets(_) | ContentReadResult::Binary => {
                Err(CoreError::Wiki(format!("wiki slug `{slug}` is not a Markdown page")))
            }
        }
    }

    /// Reads and parses a Wiki page into structured frontmatter + Markdown body.
    pub fn read(&self, slug: &str) -> Result<WikiPage> {
        let raw = self.read_raw(slug)?;
        let parsed = frontmatter::parse(&raw, None);
        let title = parsed.title().unwrap_or(slug).to_owned();
        let page_type = parsed.page_type().unwrap_or("digest").to_owned();
        let fm_json = serde_json::to_value(&parsed.frontmatter)?;

        Ok(WikiPage {
            slug: slug.to_owned(),
            title,
            page_type,
            frontmatter: fm_json,
            body_md: parsed.body,
            raw_markdown: raw,
        })
    }

    pub fn page_count(&self) -> Result<u32> {
        self.engine
            .with_state(|state| {
                let space = state.space(&self.wiki_name)?;
                Ok(space.index_manager.searcher()?.num_docs() as u32)
            })
            .map_err(|e| CoreError::Wiki(format!("wiki count failed: {e}")))
    }

    /// Lists indexed Wiki pages, optionally filtered by page type.
    pub fn list(
        &self,
        type_filter: Option<&str>,
        page: usize,
        page_size: usize,
    ) -> Result<Vec<WikiPageSummary>> {
        let wiki_name = self.wiki_name.clone();
        let params = ListParams {
            type_filter,
            status: None,
            tags: Vec::new(),
            tags_mode: None,
            min_confidence: None,
            sort: Some("slug"),
            order: Some("asc"),
            page: page.max(1),
            page_size: Some(page_size.max(1)),
        };

        let listed = self
            .engine
            .with_state(|state| wiki_list(state, &wiki_name, &params))
            .map_err(|e| CoreError::Wiki(format!("wiki list failed: {e}")))?;

        Ok(listed
            .pages
            .into_iter()
            .map(|p| WikiPageSummary {
                slug: p.slug.to_string(),
                uri: p.uri,
                title: p.title,
                page_type: p.r#type,
                status: p.status,
                confidence: p.confidence,
            })
            .collect())
    }

    /// Builds the concept graph (or subgraph around `root`) in structured JSON format.
    pub fn graph(&self, root: Option<&str>, depth: Option<usize>) -> Result<WikiGraphSnapshot> {
        let wiki_name = self.wiki_name.clone();
        let params = GraphParams {
            format: Some(GraphRenderFormat::Json),
            root: root.map(str::to_owned),
            depth,
            type_filter: None,
            relation: None,
            output: None,
            cross_wiki: false,
            limit: None,
        };

        let res = self
            .engine
            .with_state(|state| graph_build(state, &wiki_name, &params))
            .map_err(|e| CoreError::Wiki(format!("wiki graph failed: {e}")))?;

        let graph_val = serde_json::from_str(&res.rendered).unwrap_or_else(|_| json!({}));
        Ok(WikiGraphSnapshot {
            node_count: res.report.nodes,
            edge_count: res.report.edges,
            rendered_json: res.rendered,
            graph: graph_val,
        })
    }

    /// Returns embedded `git2` commit history AND unified per-commit diffs for a page slug
    /// (zero external `git` CLI invocation).
    pub fn history(&self, slug: &str, limit: usize) -> Result<Vec<WikiHistoryCommit>> {
        let rel_path = format!("{WIKI_PAGES_SUBDIR}/{slug}.md");
        let repo = Repository::open(&self.repo_root)
            .map_err(|e| CoreError::Wiki(format!("git2 open failed: {e}")))?;

        let mut revwalk = repo
            .revwalk()
            .map_err(|e| CoreError::Wiki(format!("git2 revwalk failed: {e}")))?;
        if revwalk.push_head().is_err() {
            return Ok(Vec::new());
        }
        let _ = revwalk.set_sorting(Sort::TOPOLOGICAL | Sort::TIME);

        let max_entries = limit.max(1);
        let mut commits = Vec::new();

        for oid_res in revwalk {
            let oid =
                oid_res.map_err(|e| CoreError::Wiki(format!("git2 revwalk entry failed: {e}")))?;
            let commit = repo
                .find_commit(oid)
                .map_err(|e| CoreError::Wiki(format!("git2 find_commit failed: {e}")))?;
            let tree = commit
                .tree()
                .map_err(|e| CoreError::Wiki(format!("git2 commit tree failed: {e}")))?;
            let parent_tree = if commit.parent_count() > 0 {
                Some(
                    commit
                        .parent(0)
                        .and_then(|p| p.tree())
                        .map_err(|e| CoreError::Wiki(format!("git2 parent tree failed: {e}")))?,
                )
            } else {
                None
            };

            let curr_blob = tree.get_path(Path::new(&rel_path)).ok().map(|e| e.id());
            let prev_blob = parent_tree
                .as_ref()
                .and_then(|pt| pt.get_path(Path::new(&rel_path)).ok())
                .map(|e| e.id());

            // Skip commits that did not add, modify, or delete this exact page path.
            if curr_blob == prev_blob {
                continue;
            }

            let diff = compute_tree_diff_for_path(&repo, parent_tree.as_ref(), &tree, &rel_path)?;
            let sig = commit.author();
            let author = sig.name().unwrap_or("llm-wiki").to_owned();
            let date = chrono::DateTime::from_timestamp(sig.when().seconds(), 0)
                .map(|dt| dt.to_rfc3339())
                .unwrap_or_default();
            let message = commit.summary().ok().flatten().unwrap_or("").to_owned();

            commits.push(WikiHistoryCommit {
                hash: oid.to_string(),
                date,
                message,
                author,
                diff,
            });

            if commits.len() >= max_entries {
                break;
            }
        }

        Ok(commits)
    }

    /// Estimates normalized `[0.0, 1.0]` similarity against existing Wiki pages using top-1 BM25 score.
    pub fn max_bm25_similarity(&self, query_text: &str) -> f64 {
        let query: String = query_text
            .split_whitespace()
            .take(24)
            .collect::<Vec<_>>()
            .join(" ");
        if query.trim().is_empty() {
            return 0.0;
        }
        match self.search(&query, None, 1) {
            Ok(hits) => hits
                .first()
                .map(|hit| {
                    let s = f64::from(hit.score).max(0.0);
                    (s / (s + 5.0)).clamp(0.0, 1.0)
                })
                .unwrap_or(0.0),
            Err(_) => 0.0,
        }
    }

    fn validate_frontmatter_strict(&self, fm: &BTreeMap<String, serde_yaml::Value>) -> Result<()> {
        let wiki_name = self.wiki_name.clone();
        self.engine
            .with_state(|state| {
                let space = state.space(&wiki_name)?;
                let _warnings = space.type_registry.validate(fm, TypeStrictness::Strict)?;
                Ok(())
            })
            .map_err(|e| CoreError::Wiki(e.to_string()))
    }
}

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
    abort_tx: tokio::sync::watch::Sender<bool>,
    done_rx: tokio::sync::watch::Receiver<bool>,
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
        let (abort_tx, mut abort_rx) = tokio::sync::watch::channel(false);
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

                        if is_interactive {
                            let planned = tokio::select! {
                                biased;
                                _ = wait_wiki_aborted(&mut abort_rx) => break,
                                _ = reply.closed() => continue,
                                res = crate::llm::with_llm_priority(
                                    llm_priority,
                                    plan_evolve(&store, &paths, &llm, &job),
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
                                    plan_evolve(&store, &paths, &llm, &job),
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
                        let res = tokio::select! {
                            biased;
                            _ = wait_wiki_aborted(&mut abort_rx) => break,
                            _ = reply.closed() => continue,
                            res = crate::llm::with_llm_priority(
                                crate::llm::LlmPriority::WikiUpdater,
                                process_reconcile(&store, &llm, &before, &after),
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
            abort_tx,
            done_rx,
        }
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
        let _ = self.abort_tx.send(true);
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

// ---------------------------------------------------------------------------
// Validation, wikilink projection, atomic write, commit + refresh
// ---------------------------------------------------------------------------

fn load_target_existing_pages(
    store: &WikiStore,
    ops: &[WikiPatchOperation],
    existing: &mut HashMap<String, ParsedPage>,
) {
    for op in ops {
        if !existing.contains_key(&op.slug)
            && let Ok(raw) = store.read_raw(&op.slug)
        {
            existing.insert(op.slug.clone(), frontmatter::parse(&raw, None));
        }
    }
}

fn merge_unique_strings(target: &mut Vec<Value>, additions: &[String]) {
    let mut existing: HashSet<String> = target
        .iter()
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect();
    for item in additions {
        let trimmed = item.trim();
        if !trimmed.is_empty() && existing.insert(trimmed.to_owned()) {
            target.push(Value::String(trimmed.to_owned()));
        }
    }
}

fn merge_json_sources(target: &mut Vec<Value>, additions: &[Value]) {
    let mut seen_refs: HashSet<String> = target
        .iter()
        .filter_map(|v| v.get("ref_id").and_then(Value::as_str).map(str::to_owned))
        .collect();
    for src in additions {
        if let Some(ref_id) = src.get("ref_id").and_then(Value::as_str)
            && !ref_id.trim().is_empty()
            && seen_refs.insert(ref_id.to_owned())
        {
            target.push(src.clone());
        }
    }
}

fn merge_json_links(target: &mut Vec<Value>, additions: &[Value]) {
    let mut seen: HashSet<(String, String)> = target
        .iter()
        .filter_map(|v| {
            let t = v.get("target").and_then(Value::as_str)?;
            let r = v.get("relation").and_then(Value::as_str)?;
            Some((t.to_owned(), r.to_owned()))
        })
        .collect();
    for link in additions {
        if let (Some(t), Some(r)) = (
            link.get("target").and_then(Value::as_str),
            link.get("relation").and_then(Value::as_str),
        ) && !t.trim().is_empty()
            && !r.trim().is_empty()
            && seen.insert((t.to_owned(), r.to_owned()))
        {
            target.push(link.clone());
        }
    }
}

fn format_append_line(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with("- ") || trimmed.starts_with("* ") {
        Some(trimmed.to_owned())
    } else {
        Some(format!("- {trimmed}"))
    }
}

/// Deterministically appends bullet lines to the end of a specific `## ...` section in `body_md`,
/// preserving every existing line verbatim. When appending to `[MY_STANCE]`, replaces the empty
/// placeholder line if present.
fn append_lines_to_section(body_md: &str, section_header: &str, lines: &[String]) -> String {
    let additions: Vec<String> = lines.iter().filter_map(|l| format_append_line(l)).collect();
    if additions.is_empty() {
        return body_md.to_owned();
    }
    let Some((target_level, target_title)) = parse_markdown_heading(section_header) else {
        return body_md.to_owned();
    };
    let match_stance = section_header == SECTION_MY_STANCE;

    let mut offset = 0usize;
    let mut found: Option<(usize, usize)> = None;
    let mut section_end = body_md.len();

    for raw_line in body_md.split_inclusive('\n') {
        let line_start = offset;
        offset += raw_line.len();
        let line = raw_line.trim_end_matches(['\r', '\n']);

        if let Some((level, title)) = parse_markdown_heading(line) {
            if let Some((found_level, _)) = found {
                if level <= found_level {
                    section_end = line_start;
                    break;
                }
            } else {
                let is_match = if match_stance {
                    is_stance_heading_title(title)
                } else {
                    level == target_level && title.eq_ignore_ascii_case(target_title)
                };
                if is_match {
                    found = Some((level, offset));
                }
            }
        }
    }

    let Some((_, body_start)) = found else {
        let mut out = body_md.trim_end().to_owned();
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(section_header);
        out.push('\n');
        out.push_str(&additions.join("\n"));
        out.push('\n');
        return out;
    };

    let prefix = &body_md[..body_start];
    let existing_section = &body_md[body_start..section_end];
    let suffix = &body_md[section_end..];

    let trimmed_existing = existing_section.trim();
    let keep_existing = if match_stance && is_empty_or_placeholder_stance(&normalize_section_text(trimmed_existing)) {
        ""
    } else {
        trimmed_existing
    };

    let mut merged_section = String::new();
    if !keep_existing.is_empty() {
        merged_section.push_str(keep_existing);
        merged_section.push('\n');
    }
    merged_section.push_str(&additions.join("\n"));
    merged_section.push('\n');
    if !suffix.is_empty() {
        merged_section.push('\n');
    }

    format!("{prefix}{merged_section}{suffix}")
}

/// Materializes incremental `action: "append"` operations onto their real on-disk pages so
/// subsequent `validate_patch_plan` and `write_and_commit_operations` run with full guarantees.
fn materialize_append_operations(
    plan: &mut WikiPatchPlan,
    existing_pages: &HashMap<String, ParsedPage>,
    timestamp: &str,
) {
    for op in &mut plan.operations {
        let is_append = op.action.eq_ignore_ascii_case("append")
            || (op.body_md.trim().is_empty() && op.append_sections.is_some());
        if !is_append {
            continue;
        }
        let Some(existing) = existing_pages.get(&op.slug) else {
            continue;
        };

        let mut fm = serde_json::to_value(&existing.frontmatter).unwrap_or_else(|_| json!({}));
        if let Some(obj) = fm.as_object_mut() {
            // Merge any explicit scalar frontmatter overrides if provided
            if let Some(op_fm) = op.frontmatter.as_object() {
                if let Some(conf) = op_fm.get("confidence").and_then(Value::as_f64) {
                    obj.insert("confidence".to_owned(), json!(conf));
                }
                if let Some(title) = op_fm.get("title").and_then(Value::as_str)
                    && !title.trim().is_empty()
                {
                    obj.insert("title".to_owned(), json!(title));
                }
            }
            if let Some(conf) = op.confidence {
                obj.insert("confidence".to_owned(), json!(conf));
            }
            obj.insert("updated_at".to_owned(), json!(timestamp));

            let dirs = obj
                .entry("directions".to_owned())
                .or_insert_with(|| json!([]));
            if let Some(arr) = dirs.as_array_mut() {
                merge_unique_strings(arr, &op.add_directions);
            }

            let methods = obj
                .entry("methodologies_applied".to_owned())
                .or_insert_with(|| json!([]));
            if let Some(arr) = methods.as_array_mut() {
                merge_unique_strings(arr, &op.add_methodologies);
            }

            let sources = obj
                .entry("sources".to_owned())
                .or_insert_with(|| json!([]));
            if let Some(arr) = sources.as_array_mut() {
                merge_json_sources(arr, &op.add_sources);
            }

            let links = obj.entry("links".to_owned()).or_insert_with(|| json!([]));
            if let Some(arr) = links.as_array_mut() {
                merge_json_links(arr, &op.add_links);
            }
        }

        let mut body = existing.body.clone();
        if let Some(ref sec) = op.append_sections {
            body = append_lines_to_section(&body, SECTION_FACT, &sec.fact);
            body = append_lines_to_section(&body, SECTION_EXT_VIEW, &sec.ext_view);
            body = append_lines_to_section(&body, SECTION_MY_STANCE, &sec.my_stance);
            body = append_lines_to_section(&body, SECTION_AI_INFERENCE, &sec.ai_inference);
            body = append_lines_to_section(&body, SECTION_EVOLUTION, &sec.evolution_log);
        }

        op.action = "upsert".to_owned();
        op.frontmatter = fm;
        op.body_md = body;
        op.confidence = None;
        op.add_directions.clear();
        op.add_methodologies.clear();
        op.add_sources.clear();
        op.add_links.clear();
        op.append_sections = None;
    }
}

fn validate_patch_plan(
    store: &WikiStore,
    plan: &WikiPatchPlan,
    trigger_kind: WikiTriggerKind,
    existing_pages: &HashMap<String, ParsedPage>,
) -> Vec<String> {
    let mut errors = Vec::new();
    if plan.operations.is_empty() {
        errors.push("operations array must not be empty".to_owned());
        return errors;
    }

    if !trigger_kind.allows_my_stance_edit() {
        for suggestion in &plan.profile_suggestions {
            if matches!(suggestion.kind.as_str(), "stance_add" | "stance_update") {
                errors.push(format!(
                    "trigger `{}` forbids profile suggestion kind `{}`",
                    trigger_kind.as_str(),
                    suggestion.kind
                ));
            }
        }
    }

    let cite_re = Regex::new(r"\[(S\d+)\]").expect("valid citation regex");

    for op in &plan.operations {
        if op.slug.trim().is_empty() || op.slug.contains("..") || op.slug.starts_with('/') {
            errors.push(format!("invalid wiki slug `{}`", op.slug));
            continue;
        }

        // Strict JSON Schema validation via llm-wiki-engine's SpaceTypeRegistry.
        match json_frontmatter_to_yaml_map(&op.frontmatter) {
            Ok(fm_map) => {
                if let Err(e) = store.validate_frontmatter_strict(&fm_map) {
                    errors.push(format!("slug `{}` schema validation failed: {e}", op.slug));
                }
            }
            Err(e) => errors.push(format!("slug `{}` invalid frontmatter: {e}", op.slug)),
        }

        // 5 required epistemic section headers (must be actual Markdown heading lines).
        for header in REQUIRED_SECTIONS {
            if !has_section_heading(&op.body_md, header) {
                errors.push(format!(
                    "slug `{}` missing required section header `{header}`",
                    op.slug
                ));
            }
        }

        // Reject duplicate `[MY_STANCE]` / `个人立场` headings to prevent section-bypass attacks.
        let stance_count = count_stance_headings(&op.body_md);
        if stance_count > 1 {
            errors.push(format!(
                "slug `{}` contains {stance_count} duplicate `{SECTION_MY_STANCE}` headings (at most 1 allowed)",
                op.slug
            ));
        }

        // HARD-BLOCK `[MY_STANCE]` edits for external bookmarks & passive reads.
        if !trigger_kind.allows_my_stance_edit() {
            let new_stance = normalize_section_text(extract_section_body(
                &op.body_md,
                SECTION_MY_STANCE,
            ));
            if let Some(prev) = existing_pages.get(&op.slug) {
                let prev_stance = normalize_section_text(extract_section_body(
                    &prev.body,
                    SECTION_MY_STANCE,
                ));
                if new_stance != prev_stance {
                    errors.push(format!(
                        "slug `{}` trigger `{}` is strictly forbidden from modifying `{SECTION_MY_STANCE}`",
                        op.slug,
                        trigger_kind.as_str()
                    ));
                }
            } else if !is_empty_or_placeholder_stance(&new_stance) {
                errors.push(format!(
                    "slug `{}` trigger `{}` is strictly forbidden from writing `{SECTION_MY_STANCE}` on new page (must be `{EMPTY_STANCE_PLACEHOLDER}`)",
                    op.slug,
                    trigger_kind.as_str()
                ));
            }
        }

        // Verify `[Sn]` citations in body exist in `frontmatter.sources[*].ref_id`.
        let defined_refs: HashSet<&str> = op
            .frontmatter
            .get("sources")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|s| s.get("ref_id").and_then(Value::as_str))
                    .collect()
            })
            .unwrap_or_default();

        for cap in cite_re.captures_iter(&op.body_md) {
            let ref_id = &cap[1];
            if !defined_refs.contains(ref_id) {
                errors.push(format!(
                    "slug `{}` cites `[{ref_id}]` not defined in frontmatter.sources",
                    op.slug
                ));
            }
        }
    }

    errors
}

fn write_operations_atomically(
    store: &WikiStore,
    ops: &[WikiPatchOperation],
) -> Result<Vec<String>> {
    let mut touched_slugs = Vec::with_capacity(ops.len());
    let mut seen = HashSet::new();

    for op in ops {
        let fm_map = json_frontmatter_to_yaml_map(&op.frontmatter)?;
        let body_with_links = project_frontmatter_links_to_wikilinks(&op.frontmatter, &op.body_md);
        let serialized = frontmatter::write(&fm_map, &body_with_links)
            .map_err(|e| CoreError::Wiki(format!("frontmatter::write failed: {e}")))?;

        let page_path = store.wiki_root().join(format!("{}.md", op.slug));
        write_file_atomic(&page_path, &serialized)?;

        if seen.insert(op.slug.clone()) {
            touched_slugs.push(op.slug.clone());
        }
    }

    Ok(touched_slugs)
}

/// Projects `frontmatter.links[*].target` into Markdown `[[target]]` wikilinks so
/// `llm-wiki-engine`'s `graph_build` extracts every link edge reliably.
fn project_frontmatter_links_to_wikilinks(frontmatter: &Value, body_md: &str) -> String {
    let Some(links) = frontmatter.get("links").and_then(Value::as_array) else {
        return body_md.to_owned();
    };

    let mut missing_targets: Vec<String> = Vec::new();
    for link in links {
        if let Some(target) = link.get("target").and_then(Value::as_str) {
            let clean = target.trim();
            if clean.is_empty() {
                continue;
            }
            let wikilink = format!("[[{clean}]]");
            if !body_md.contains(&wikilink) && !missing_targets.contains(&clean.to_owned()) {
                missing_targets.push(clean.to_owned());
            }
        }
    }

    if missing_targets.is_empty() {
        return body_md.to_owned();
    }

    let mut out = body_md.trim_end().to_owned();
    out.push_str("\n\n### 关联页面\n");
    for target in missing_targets {
        out.push_str(&format!("- [[{target}]]\n"));
    }
    out
}

fn snapshot_target_pages(
    store: &WikiStore,
    ops: &[WikiPatchOperation],
) -> Result<Vec<(PathBuf, Option<Vec<u8>>)>> {
    let mut snapshots = Vec::new();
    let mut seen_paths = HashSet::new();
    for op in ops {
        let page_path = store.wiki_root().join(format!("{}.md", op.slug));
        if seen_paths.insert(page_path.clone()) {
            let original = match fs::read(&page_path) {
                Ok(bytes) => Some(bytes),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
                Err(err) => return Err(CoreError::Io(err)),
            };
            snapshots.push((page_path, original));
        }
    }
    Ok(snapshots)
}

fn restore_page_snapshots(snapshots: &[(PathBuf, Option<Vec<u8>>)]) {
    for (path, original) in snapshots {
        match original {
            Some(bytes) => {
                if let Err(err) = fs::write(path, bytes) {
                    warn!(path = %path.display(), "wiki rollback failed to restore page: {err}");
                }
            }
            None => {
                if let Err(err) = fs::remove_file(path)
                    && err.kind() != std::io::ErrorKind::NotFound
                {
                    warn!(
                        path = %path.display(),
                        "wiki rollback failed to remove newly created page: {err}"
                    );
                }
            }
        }
    }
}

/// Writes all page patches and runs `content_commit` BEFORE `engine.refresh_index`,
/// rolling back all modified/created files if any write or `content_commit` fails.
fn write_and_commit_operations(
    store: &WikiStore,
    ops: &[WikiPatchOperation],
    commit_summary: &str,
) -> Result<(Vec<String>, String)> {
    let snapshots = snapshot_target_pages(store, ops)?;

    let touched_slugs = match write_operations_atomically(store, ops) {
        Ok(slugs) => slugs,
        Err(err) => {
            restore_page_snapshots(&snapshots);
            return Err(err);
        }
    };

    let wiki_name = store.wiki_name().to_owned();
    let commit_hash = match store.engine().with_state(|state| {
        content_commit(state, &wiki_name, &touched_slugs, false, Some(commit_summary))
    }) {
        Ok(hash) => hash,
        Err(err) => {
            restore_page_snapshots(&snapshots);
            return Err(CoreError::Wiki(format!("content_commit failed: {err}")));
        }
    };

    store
        .engine()
        .refresh_index(&wiki_name)
        .map_err(|e| CoreError::Wiki(format!("refresh_index failed: {e}")))?;

    Ok((touched_slugs, commit_hash))
}

// ---------------------------------------------------------------------------
// Schema, config, diff, and section helpers
// ---------------------------------------------------------------------------

fn normalize_wiki_compare_path(path: &Path) -> PathBuf {
    let resolved = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let s = resolved.to_string_lossy();
    if let Some(stripped) = s.strip_prefix(r"\\?\") {
        PathBuf::from(stripped)
    } else {
        resolved
    }
}

fn ensure_jieba_global_config(config_path: &Path, raw_repo_root: &Path) -> Result<bool> {
    if let Some(parent) = config_path.parent() {
        fs::create_dir_all(parent)?;
    }

    if !config_path.exists() {
        write_file_atomic(
            config_path,
            "[index]\ntokenizer = \"jieba\"\n\n[graph]\nsnapshot = false\n",
        )?;
        return Ok(false);
    }

    let mut cfg = load_global(config_path)
        .map_err(|e| CoreError::Wiki(format!("failed to load llm-wiki config: {e}")))?;
    let mut dirty = false;
    let mut rebound = false;

    let target_root = normalize_wiki_compare_path(raw_repo_root);
    let before_len = cfg.wikis.len();
    cfg.wikis.retain(|entry| {
        if entry.name != DEFAULT_WIKI_NAME {
            return true;
        }
        normalize_wiki_compare_path(&entry.path) == target_root
    });
    if cfg.wikis.len() != before_len {
        rebound = true;
        dirty = true;
    }

    if cfg.index.tokenizer != Tokenizer::Jieba || cfg.graph.snapshot {
        cfg.index.tokenizer = Tokenizer::Jieba;
        cfg.graph.snapshot = false;
        dirty = true;
    }

    if dirty {
        save_global(&cfg, config_path)
            .map_err(|e| CoreError::Wiki(format!("failed to save llm-wiki config: {e}")))?;
    }
    Ok(rebound)
}

fn ensure_ideadig_schemas(repo_root: &Path) -> Result<bool> {
    let schemas_dir = repo_root.join("schemas");
    fs::create_dir_all(&schemas_dir)?;
    let mut changed = false;

    for (type_name, desc) in SCHEMA_DESCRIPTIONS {
        let schema_path = schemas_dir.join(format!("{type_name}.json"));
        let schema_json = build_page_schema(type_name, desc);
        let serialized = serde_json::to_string_pretty(&schema_json)?;
        let needs_write = match fs::read_to_string(&schema_path) {
            Ok(existing) => existing != serialized,
            Err(_) => true,
        };
        if needs_write {
            write_file_atomic(&schema_path, &serialized)?;
            changed = true;
        }
    }

    Ok(changed)
}

fn build_page_schema(type_name: &str, description: &str) -> Value {
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": format!("IdeaDig {type_name} page"),
        "description": description,
        "type": "object",
        "required": [
            "id",
            "type",
            "title",
            "directions",
            "confidence",
            "updated_at",
            "methodologies_applied",
            "sources",
            "links"
        ],
        "properties": {
            "id": { "type": "string", "minLength": 1 },
            "type": { "type": "string", "const": type_name, "x-keyword": true },
            "title": { "type": "string", "minLength": 1 },
            "directions": {
                "type": "array",
                "items": { "type": "string" },
                "x-keyword": true
            },
            "confidence": {
                "type": "number",
                "minimum": 0.0,
                "maximum": 1.0
            },
            "updated_at": { "type": "string", "minLength": 1 },
            "methodologies_applied": {
                "type": "array",
                "items": { "type": "string" }
            },
            "sources": {
                "type": "array",
                "items": {
                    "type": "object",
                    "required": ["ref_id", "kind", "title", "locator", "captured_at"],
                    "properties": {
                        "ref_id": { "type": "string", "minLength": 1 },
                        "kind": { "type": "string", "minLength": 1 },
                        "title": { "type": "string" },
                        "locator": { "type": "string", "minLength": 1 },
                        "captured_at": { "type": "string", "minLength": 1 }
                    },
                    "additionalProperties": true
                }
            },
            "links": {
                "type": "array",
                "items": {
                    "type": "object",
                    "required": ["target", "relation"],
                    "properties": {
                        "target": { "type": "string", "minLength": 1 },
                        "relation": {
                            "type": "string",
                            "enum": ["builds_on", "supports", "contradicts", "inspires"]
                        }
                    },
                    "additionalProperties": true
                }
            }
        },
        "x-wiki-types": {
            type_name: description
        },
        "additionalProperties": true
    })
}

fn schema_summary_json() -> String {
    json!({
        "allowed_types": WIKI_PAGE_TYPES,
        "required_frontmatter_fields": [
            "id", "type", "title", "directions", "confidence (0.0..=1.0)",
            "updated_at", "methodologies_applied", "sources[{ref_id,kind,title,locator,captured_at}]",
            "links[{target,relation in builds_on|supports|contradicts|inspires}]"
        ],
        "required_body_sections": REQUIRED_SECTIONS,
    })
    .to_string()
}

fn json_frontmatter_to_yaml_map(val: &Value) -> Result<BTreeMap<String, serde_yaml::Value>> {
    let obj = val
        .as_object()
        .ok_or_else(|| CoreError::Wiki("frontmatter must be a JSON object".to_owned()))?;
    let mut map = BTreeMap::new();
    for (k, v) in obj {
        let yaml_v: serde_yaml::Value = serde_yaml::to_value(v)?;
        map.insert(k.clone(), yaml_v);
    }
    Ok(map)
}

fn parse_markdown_heading(line: &str) -> Option<(usize, &str)> {
    let trimmed = line.trim_start_matches([' ', '\t']);
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let rest = &trimmed[hashes..];
    if !rest.starts_with(' ') && !rest.starts_with('\t') {
        return None;
    }
    Some((hashes, rest.trim()))
}

fn is_stance_heading_title(title: &str) -> bool {
    title.to_ascii_uppercase().contains("[MY_STANCE]") || title.contains("个人立场")
}

fn count_stance_headings(body_md: &str) -> usize {
    body_md
        .lines()
        .filter_map(parse_markdown_heading)
        .filter(|(_, title)| is_stance_heading_title(title))
        .count()
}

fn has_section_heading(body_md: &str, section_header: &str) -> bool {
    let Some((target_level, target_title)) = parse_markdown_heading(section_header) else {
        return false;
    };
    body_md
        .lines()
        .filter_map(parse_markdown_heading)
        .any(|(level, title)| level == target_level && title.eq_ignore_ascii_case(target_title))
}

pub(crate) fn extract_section_body<'a>(body_md: &'a str, section_header: &str) -> &'a str {
    let Some((target_level, target_title)) = parse_markdown_heading(section_header) else {
        return "";
    };
    let match_stance = section_header == SECTION_MY_STANCE;

    let mut offset = 0usize;
    let mut found: Option<(usize, usize)> = None;

    for raw_line in body_md.split_inclusive('\n') {
        let line_start = offset;
        offset += raw_line.len();
        let line = raw_line.trim_end_matches(['\r', '\n']);

        if let Some((level, title)) = parse_markdown_heading(line) {
            if let Some((found_level, body_start)) = found {
                if level <= found_level {
                    return &body_md[body_start..line_start];
                }
            } else {
                let is_match = if match_stance {
                    is_stance_heading_title(title)
                } else {
                    level == target_level && title.eq_ignore_ascii_case(target_title)
                };
                if is_match {
                    found = Some((level, offset));
                }
            }
        }
    }

    match found {
        Some((_, body_start)) => &body_md[body_start..],
        None => "",
    }
}

fn normalize_section_text(section: &str) -> String {
    section
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn is_empty_or_placeholder_stance(normalized: &str) -> bool {
    if normalized.is_empty() {
        return true;
    }
    let stripped = normalized
        .trim_start_matches('-')
        .trim_start_matches('*')
        .trim();
    stripped == EMPTY_STANCE_PLACEHOLDER || stripped == "尚无已确认个人立场"
}

fn compute_tree_diff_for_path(
    repo: &Repository,
    parent_tree: Option<&Tree<'_>>,
    tree: &Tree<'_>,
    rel_path: &str,
) -> Result<String> {
    let mut opts = DiffOptions::new();
    opts.pathspec(rel_path);
    let diff = repo
        .diff_tree_to_tree(parent_tree, Some(tree), Some(&mut opts))
        .map_err(|e| CoreError::Wiki(format!("git2 diff_tree_to_tree failed: {e}")))?;

    let mut patch = String::new();
    diff.print(DiffFormat::Patch, |_delta, _hunk, line| {
        if matches!(line.origin(), '+' | '-' | ' ') {
            patch.push(line.origin());
        }
        patch.push_str(&String::from_utf8_lossy(line.content()));
        true
    })
    .map_err(|e| CoreError::Wiki(format!("git2 diff.print failed: {e}")))?;

    Ok(patch)
}

#[derive(Debug, Serialize)]
struct ProfileDiff {
    added_stances: Vec<Value>,
    modified_stances: Vec<Value>,
    removed_stances: Vec<Value>,
    worldview_changes: Vec<Value>,
    criteria_changes: Vec<Value>,
}

impl ProfileDiff {
    fn is_empty(&self) -> bool {
        self.added_stances.is_empty()
            && self.modified_stances.is_empty()
            && self.removed_stances.is_empty()
            && self.worldview_changes.is_empty()
            && self.criteria_changes.is_empty()
    }

    fn impact_keywords(&self) -> Vec<String> {
        let mut out = Vec::new();
        let push_terms = |text: &str, out: &mut Vec<String>| {
            for seg in text.split(|c: char| {
                c.is_whitespace()
                    || matches!(
                        c,
                        '，' | '。'
                            | '；'
                            | '：'
                            | '、'
                            | '！'
                            | '？'
                            | '（'
                            | '）'
                            | '「'
                            | '」'
                            | '『'
                            | '』'
                            | '《'
                            | '》'
                            | '【'
                            | '】'
                            | ','
                            | '.'
                            | ';'
                            | ':'
                            | '!'
                            | '?'
                            | '('
                            | ')'
                            | '['
                            | ']'
                            | '"'
                            | '\''
                    )
            }) {
                let seg = seg.trim();
                let len = seg.chars().count();
                if (2..=16).contains(&len) {
                    out.push(seg.to_owned());
                } else if len > 16 {
                    let prefix: String = seg.chars().take(8).collect();
                    out.push(prefix);
                }
            }
        };
        for item in self
            .added_stances
            .iter()
            .chain(self.modified_stances.iter())
            .chain(self.removed_stances.iter())
        {
            for key in ["position", "after", "before"] {
                if let Some(text) = item.get(key).and_then(Value::as_str) {
                    push_terms(text, &mut out);
                }
            }
        }
        for item in &self.worldview_changes {
            if let Some(s) = item
                .get("after")
                .or_else(|| item.get("before"))
                .and_then(Value::as_str)
            {
                push_terms(s, &mut out);
            }
        }
        for item in &self.criteria_changes {
            if let Some(name) = item.get("name").and_then(Value::as_str)
                && !name.trim().is_empty()
            {
                out.push(name.trim().to_owned());
            }
        }
        out
    }
}

fn compute_profile_diff(before: &ProfileConfig, after: &ProfileConfig) -> ProfileDiff {
    let before_stances: HashMap<&str, _> = before
        .stances
        .iter()
        .map(|s| (s.id.as_str(), s))
        .collect();
    let after_stances: HashMap<&str, _> = after
        .stances
        .iter()
        .map(|s| (s.id.as_str(), s))
        .collect();

    let mut added_stances = Vec::new();
    let mut modified_stances = Vec::new();
    let mut removed_stances = Vec::new();

    for (id, a) in &after_stances {
        match before_stances.get(*id) {
            None => added_stances.push(json!({
                "id": a.id,
                "position": a.position,
                "confidence": a.confidence,
            })),
            Some(b) if b.position != a.position || (b.confidence - a.confidence).abs() > 1e-6 => {
                modified_stances.push(json!({
                    "id": a.id,
                    "before": b.position,
                    "after": a.position,
                    "before_confidence": b.confidence,
                    "after_confidence": a.confidence,
                }));
            }
            _ => {}
        }
    }

    for (id, b) in &before_stances {
        if !after_stances.contains_key(id) {
            removed_stances.push(json!({
                "id": b.id,
                "before": b.position,
            }));
        }
    }

    let before_wv: HashMap<&str, &str> = before
        .worldview
        .iter()
        .map(|w| (w.id.as_str(), w.statement.as_str()))
        .collect();
    let after_wv: HashMap<&str, &str> = after
        .worldview
        .iter()
        .map(|w| (w.id.as_str(), w.statement.as_str()))
        .collect();
    let mut worldview_changes = Vec::new();
    for (id, stmt) in &after_wv {
        match before_wv.get(*id) {
            None => worldview_changes.push(json!({"id": id, "after": stmt})),
            Some(prev) if prev != stmt => {
                worldview_changes.push(json!({"id": id, "before": prev, "after": stmt}))
            }
            _ => {}
        }
    }
    for (id, prev) in &before_wv {
        if !after_wv.contains_key(id) {
            worldview_changes.push(json!({"id": id, "before": prev, "removed": true}));
        }
    }

    let before_cr: HashMap<&str, _> = before
        .criteria
        .iter()
        .map(|c| (c.id.as_str(), c))
        .collect();
    let after_cr: HashMap<&str, _> = after
        .criteria
        .iter()
        .map(|c| (c.id.as_str(), c))
        .collect();
    let mut criteria_changes = Vec::new();
    for (id, c) in &after_cr {
        match before_cr.get(*id) {
            None => criteria_changes.push(json!({"id": id, "name": c.name, "after": c.description})),
            Some(prev) if prev.description != c.description || prev.name != c.name => {
                criteria_changes.push(json!({
                    "id": id,
                    "name": c.name,
                    "before": prev.description,
                    "after": c.description,
                }))
            }
            _ => {}
        }
    }
    for (id, prev) in &before_cr {
        if !after_cr.contains_key(id) {
            criteria_changes.push(json!({"id": id, "name": prev.name, "before": prev.description, "removed": true}));
        }
    }

    ProfileDiff {
        added_stances,
        modified_stances,
        removed_stances,
        worldview_changes,
        criteria_changes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_wiki_updater_shutdown_drains_and_exits() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let paths = AppPaths::new(tmp.path().to_path_buf());
        paths.ensure_dirs().expect("dirs");
        let store = Arc::new(WikiStore::open(&paths).expect("open wiki"));
        let db = Arc::new(Database::open_in_memory().expect("db"));
        let llm = LlmClient::new("http://127.0.0.1:9", "", "test-model").expect("llm");

        let updater = WikiUpdater::spawn(Arc::clone(&store), db, paths, llm);
        assert_eq!(Arc::strong_count(&store), 2);

        updater.shutdown().await;
        for _ in 0..20 {
            if Arc::strong_count(&store) == 1 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(
            Arc::strong_count(&store),
            1,
            "worker task must exit and drop Arc<WikiStore> after shutdown"
        );
    }

    #[tokio::test]
    async fn test_wiki_updater_abort_and_shutdown_cancels_inflight_and_queued_immediately() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("addr");
        // Accept connections and hold them open for 30s without responding to simulate
        // slow/backlogged P07 LLM calls from `daily_high_gain_read`.
        let _stalled_server = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((socket, _)) = listener.accept().await {
                held.push(socket);
            }
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
            drop(held);
        });

        let tmp = tempfile::tempdir().expect("tempdir");
        let paths = AppPaths::new(tmp.path().to_path_buf());
        paths.ensure_dirs().expect("dirs");
        let store = Arc::new(WikiStore::open(&paths).expect("open wiki"));
        let db = Arc::new(Database::open_in_memory().expect("db"));
        let llm = LlmClient::new(format!("http://{addr}/v1"), "sk-test", "test-model")
            .expect("llm");

        let updater = WikiUpdater::spawn(Arc::clone(&store), db, paths, llm);
        assert_eq!(Arc::strong_count(&store), 2);

        let mut waiters = Vec::new();
        for idx in 0..5 {
            let u = updater.clone();
            waiters.push(tokio::spawn(async move {
                u.enqueue(WikiEvolveJob {
                    trigger_kind: WikiTriggerKind::DailyHighGainRead,
                    source: WikiSourcePayload {
                        source_id: format!("item_{idx}"),
                        kind: "feed_item".to_owned(),
                        title: format!("Stalled Article {idx}"),
                        locator: format!("https://example.com/{idx}"),
                        author: None,
                        content: "Long article body".to_owned(),
                        user_note: None,
                    },
                    hint_query: None,
                })
                .await
            }));
        }

        // Let the first request enter `process_evolve` -> `llm.chat_json`.
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        let started = std::time::Instant::now();
        updater.abort_and_shutdown().await;
        let elapsed = started.elapsed();

        assert!(
            elapsed < std::time::Duration::from_millis(500),
            "abort_and_shutdown must cancel in-flight + queued LLM calls immediately, took {elapsed:?}"
        );
        assert_eq!(
            Arc::strong_count(&store),
            1,
            "worker task must immediately release Arc<WikiStore> on abort_and_shutdown"
        );
        for h in waiters {
            assert!(h.await.expect("join").is_err());
        }
    }

    #[tokio::test]
    async fn test_wiki_updater_enqueue_with_timeout_cancels_stalled_job() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("addr");
        let _stalled = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((socket, _)) = listener.accept().await {
                held.push(socket);
            }
            tokio::time::sleep(Duration::from_secs(30)).await;
            drop(held);
        });

        let tmp = tempfile::tempdir().expect("tempdir");
        let paths = AppPaths::new(tmp.path().to_path_buf());
        paths.ensure_dirs().expect("dirs");
        let store = Arc::new(WikiStore::open(&paths).expect("open wiki"));
        let db = Arc::new(Database::open_in_memory().expect("db"));
        let llm = LlmClient::new(format!("http://{addr}/v1"), "sk-test", "test-model")
            .expect("llm");

        let updater = WikiUpdater::spawn(Arc::clone(&store), db, paths, llm);
        let started = std::time::Instant::now();
        let err = updater
            .enqueue_with_timeout(
                WikiEvolveJob {
                    trigger_kind: WikiTriggerKind::PiChatConfirmed,
                    source: WikiSourcePayload {
                        source_id: "pi_session_timeout".to_owned(),
                        kind: "pi_chat".to_owned(),
                        title: "超时测试".to_owned(),
                        locator: "session://timeout".to_owned(),
                        author: Some("user".to_owned()),
                        content: "测试超时取消".to_owned(),
                        user_note: None,
                    },
                    hint_query: Some("超时测试".to_owned()),
                },
                Duration::from_millis(250),
            )
            .await
            .expect_err("stalled request must time out");

        assert!(
            started.elapsed() < Duration::from_secs(2),
            "timeout must fire promptly, took {:?}",
            started.elapsed()
        );
        assert!(
            err.to_string().contains("超时"),
            "error must clearly explain timeout, got: {err}"
        );
        updater.abort_and_shutdown().await;
    }

    #[tokio::test]
    async fn test_wiki_updater_interactive_preempts_in_flight_background_job() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("addr");
        let bg_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let bg_hits_srv = Arc::clone(&bg_hits);
        let bg_entered = Arc::new(tokio::sync::Notify::new());
        let bg_entered_srv = Arc::clone(&bg_entered);

        let _server = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let bg_hits_srv = Arc::clone(&bg_hits_srv);
                let bg_entered_srv = Arc::clone(&bg_entered_srv);
                tokio::spawn(async move {
                    let mut raw = Vec::new();
                    let mut buf = [0u8; 4096];
                    let mut header_end = None;
                    let mut content_len = 0usize;
                    loop {
                        let Ok(n) = stream.read(&mut buf).await else {
                            return;
                        };
                        if n == 0 {
                            break;
                        }
                        raw.extend_from_slice(&buf[..n]);
                        if header_end.is_none()
                            && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n")
                        {
                            header_end = Some(pos + 4);
                            let head = String::from_utf8_lossy(&raw[..pos]);
                            for line in head.lines() {
                                if let Some((k, v)) = line.split_once(':')
                                    && k.eq_ignore_ascii_case("content-length")
                                {
                                    content_len = v.trim().parse().unwrap_or(0);
                                }
                            }
                        }
                        if let Some(hend) = header_end
                            && raw.len() >= hend + content_len
                        {
                            break;
                        }
                    }
                    let body = String::from_utf8_lossy(&raw[header_end.unwrap_or(raw.len())..]);
                    let is_interactive = body.contains("Interactive Followup");
                    if !is_interactive {
                        let attempt = bg_hits_srv.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        if attempt == 0 {
                            bg_entered_srv.notify_one();
                            // First background attempt stalls long enough to be preempted.
                            tokio::time::sleep(Duration::from_secs(15)).await;
                        }
                    }

                    let slug = if is_interactive {
                        "claims/interactive-urgent"
                    } else {
                        "claims/bg-resumed"
                    };
                    let stance = if is_interactive {
                        "- 已确认交互立场 [S1]"
                    } else {
                        EMPTY_STANCE_PLACEHOLDER
                    };
                    let plan_json = json!({
                        "commit_summary": format!("wiki({}): test", if is_interactive { "pi_chat_confirmed" } else { "daily_high_gain_read" }),
                        "methodologies_used": ["第一性原理 First Principles"],
                        "operations": [{
                            "action": "upsert",
                            "slug": slug,
                            "frontmatter": {
                                "id": slug,
                                "type": "claim",
                                "title": slug,
                                "directions": ["dir_test"],
                                "confidence": 0.8,
                                "updated_at": "2026-12-28T13:00:00Z",
                                "methodologies_applied": ["第一性原理 First Principles"],
                                "sources": [{
                                    "ref_id": "S1",
                                    "kind": "pi_chat",
                                    "title": "Test",
                                    "locator": "session://test",
                                    "captured_at": "2026-12-28T13:00:00Z"
                                }],
                                "links": []
                            },
                            "body_md": format!(
                                "## 客观事实 [FACT]\n- Fact [S1]\n\n## 外部观点 [EXT_VIEW]\n- Ext [S1]\n\n## 个人立场 [MY_STANCE]\n{stance}\n\n## AI 方法论推论 [AI_INFERENCE]\n- Inf\n\n## 观点演化记录\n- 2026-12-28: created"
                            )
                        }],
                        "profile_suggestions": []
                    });
                    let resp_body = json!({
                        "choices": [{
                            "message": { "content": plan_json.to_string() },
                            "finish_reason": "stop"
                        }]
                    })
                    .to_string();
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        resp_body.len(),
                        resp_body
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                });
            }
        });

        let tmp = tempfile::tempdir().expect("tempdir");
        let paths = AppPaths::new(tmp.path().to_path_buf());
        paths.ensure_dirs().expect("dirs");
        let store = Arc::new(WikiStore::open(&paths).expect("open wiki"));
        let db = Arc::new(Database::open_in_memory().expect("db"));
        let llm = LlmClient::new(format!("http://{addr}/v1"), "sk-test", "test-model")
            .expect("llm");

        let updater = WikiUpdater::spawn(Arc::clone(&store), db, paths, llm);

        let u_bg = updater.clone();
        let bg_handle = tokio::spawn(async move {
            u_bg.enqueue(WikiEvolveJob {
                trigger_kind: WikiTriggerKind::DailyHighGainRead,
                source: WikiSourcePayload {
                    source_id: "bg_1".to_owned(),
                    kind: "rss".to_owned(),
                    title: "Slow Background".to_owned(),
                    locator: "https://example.com/bg".to_owned(),
                    author: None,
                    content: "bg content".to_owned(),
                    user_note: None,
                },
                hint_query: None,
            })
            .await
        });

        // Deterministically wait until the background job is in-flight inside the stalled LLM call.
        tokio::time::timeout(Duration::from_secs(3), bg_entered.notified())
            .await
            .expect("background job must enter mock LLM server");

        let started = std::time::Instant::now();
        let interactive_res = updater
            .enqueue_with_timeout(
                WikiEvolveJob {
                    trigger_kind: WikiTriggerKind::PiChatConfirmed,
                    source: WikiSourcePayload {
                        source_id: "pi_1".to_owned(),
                        kind: "pi_chat".to_owned(),
                        title: "Interactive Followup".to_owned(),
                        locator: "session://pi_1".to_owned(),
                        author: Some("user".to_owned()),
                        content: "urgent user insight".to_owned(),
                        user_note: None,
                    },
                    hint_query: Some("Interactive Followup".to_owned()),
                },
                Duration::from_secs(5),
            )
            .await
            .expect("interactive job must preempt stalled background job and succeed");

        assert!(
            started.elapsed() < Duration::from_secs(3),
            "interactive job must not wait 15s for background job, took {:?}",
            started.elapsed()
        );
        assert_eq!(interactive_res.touched_slugs, vec!["claims/interactive-urgent"]);

        // Re-queued background job should also complete on its retry after interactive finishes.
        let bg_res = tokio::time::timeout(Duration::from_secs(5), bg_handle)
            .await
            .expect("requeued bg completes promptly")
            .expect("bg join")
            .expect("bg ok");
        assert_eq!(bg_res.touched_slugs, vec!["claims/bg-resumed"]);

        updater.abort_and_shutdown().await;
    }

    #[test]
    fn test_wiki_updater_append_mode_merges_existing_page_without_corruption() {
        let existing_raw = r#"---
id: claims/verification-engineering
type: claim
title: 验证工程决定 Agent 上限
directions:
- dir_ai_infra
confidence: 0.78
updated_at: 2026-12-25T10:00:00Z
methodologies_applied:
- 第一性原理 First Principles
sources:
- ref_id: S1
  kind: rss
  title: Original Source
  locator: https://example.com/s1
  captured_at: 2026-12-25T10:00:00Z
links:
- target: concepts/eval-loop
  relation: supports
---

## 客观事实 [FACT]
- 原有事实保持一字不差：Gartner 预测 2027 年 40% 企业将降级或关停自主代理 [S1]

## 外部观点 [EXT_VIEW]
- 原有外部观点 [S1]

## 个人立场 [MY_STANCE]
（尚无已确认个人立场）

## AI 方法论推论 [AI_INFERENCE]
- [第一性原理] 原有推论

## 观点演化记录
- 2026-12-25: 初始建立
"#;
        let parsed = frontmatter::parse(existing_raw, None);
        let mut existing = HashMap::new();
        existing.insert("claims/verification-engineering".to_owned(), parsed);

        let mut plan: WikiPatchPlan = serde_json::from_value(json!({
            "commit_summary": "wiki(pi_chat_confirmed): 追加追问沉淀",
            "methodologies_used": ["贝叶斯更新 Bayesian Updating"],
            "operations": [{
                "action": "append",
                "slug": "claims/verification-engineering",
                "confidence": 0.85,
                "add_methodologies": ["贝叶斯更新 Bayesian Updating"],
                "add_sources": [{
                    "ref_id": "S2",
                    "kind": "pi_chat",
                    "title": "追问沉淀：Addy Osmani",
                    "locator": "session://sess_1",
                    "captured_at": "2026-12-28T13:00:00Z"
                }],
                "add_links": [{
                    "target": "concepts/harness-engineering",
                    "relation": "supports"
                }],
                "append_sections": {
                    "fact": ["- Addy Osmani 强调让 AI 具备自验能力 [S2]"],
                    "ext_view": ["Addy Osmani 认为人类仍需握主导权 [S2]"],
                    "my_stance": ["- 确认验证闭环与人类主导权是核心护城河 [S2]"],
                    "ai_inference": ["- [贝叶斯更新] 实操经验强化先验（证伪条件：无验证闭环依然零缺陷）"],
                    "evolution_log": ["- 2026-12-28: 追问沉淀，置信度 0.78 -> 0.85"]
                }
            }],
            "profile_suggestions": []
        }))
        .expect("parse append plan");

        materialize_append_operations(&mut plan, &existing, "2026-12-28T13:00:00Z");

        let op = &plan.operations[0];
        assert_eq!(op.action, "upsert");
        assert_eq!(op.frontmatter["confidence"].as_f64(), Some(0.85));
        assert_eq!(op.frontmatter["sources"].as_array().unwrap().len(), 2);
        assert_eq!(op.frontmatter["links"].as_array().unwrap().len(), 2);
        assert!(op.body_md.contains("Gartner 预测 2027 年 40% 企业将降级或关停自主代理 [S1]"));
        assert!(op.body_md.contains("- Addy Osmani 强调让 AI 具备自验能力 [S2]"));
        assert!(op.body_md.contains("- Addy Osmani 认为人类仍需握主导权 [S2]"));
        assert!(op.body_md.contains("- 确认验证闭环与人类主导权是核心护城河 [S2]"));
        assert!(!op.body_md.contains(EMPTY_STANCE_PLACEHOLDER));
        assert!(op.body_md.contains("- 2026-12-25: 初始建立"));
        assert!(op.body_md.contains("- 2026-12-28: 追问沉淀，置信度 0.78 -> 0.85"));
    }
}
