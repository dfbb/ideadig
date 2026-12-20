//! Checkpointed cold-start pipeline (Step A Map-Reduce -> Step B initial Wiki -> Step C defaults),
//! uploaded document ingestion, and watched-directory reconciliation.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::Utc;
use ideadig_connectors::{RawFeedItem, SocialConnector};
use ideadig_ingest::{
    DocFormat, ParsedDocument, detect_missing_sources, parse_file, scan_directory,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tracing::{info, warn};
use uuid::Uuid;

use crate::config::{
    InterestsConfig, MAX_BOOKMARKS_HARD_CAP, ProfileConfig, ensure_default_configs,
    load_interests, save_interests, save_profile,
};
use crate::db::{
    CorpusDocRow, Database, JobRunRow, NewCorpusDoc, NewFeedItem, NewFeedbackEvent, UpsertOutcome,
};
use crate::dedupe::{canonicalize_url, dedupe_and_cluster};
use crate::error::{CoreError, Result};
use crate::llm::LlmClient;
use crate::paths::AppPaths;
use crate::prompts::{p01_cold_start_doc_map, p02_cold_start_profile_reduce};
use crate::wiki::{WikiEvolveJob, WikiSourcePayload, WikiTriggerKind, WikiUpdater};

const DEFAULT_MAP_BATCH_SIZE: usize = 8;
const DOC_MAP_MAX_CHARS: usize = 4000;
const MAX_BOOKMARKS_PER_PLATFORM_FOR_WIKI: usize = 50;
const BOOKMARK_WIKI_BATCH_SIZE: usize = 5;

/// Options controlling a cold-start initialization run.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ColdStartOptions {
    #[serde(default)]
    pub corpus_dirs: Vec<PathBuf>,
    #[serde(default)]
    pub bookmark_platforms: Vec<String>,
    #[serde(default = "default_bookmark_cap")]
    pub max_bookmarks_per_platform: usize,
    #[serde(default = "default_batch_size")]
    pub batch_size: usize,
    #[serde(default)]
    pub resume_job_id: Option<String>,
    /// Maximum number of personal docs + bookmark clusters to seed into `wiki/` during Step B.
    #[serde(default = "default_initial_wiki_seed_limit")]
    pub initial_wiki_seed_limit: usize,
}

fn default_bookmark_cap() -> usize {
    MAX_BOOKMARKS_HARD_CAP
}

fn default_batch_size() -> usize {
    DEFAULT_MAP_BATCH_SIZE
}

fn default_initial_wiki_seed_limit() -> usize {
    6
}

impl Default for ColdStartOptions {
    fn default() -> Self {
        Self {
            corpus_dirs: Vec::new(),
            bookmark_platforms: Vec::new(),
            max_bookmarks_per_platform: MAX_BOOKMARKS_HARD_CAP,
            batch_size: DEFAULT_MAP_BATCH_SIZE,
            resume_job_id: None,
            initial_wiki_seed_limit: default_initial_wiki_seed_limit(),
        }
    }
}

/// Resumable checkpoint serialized into `job_runs.checkpoint_json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ColdStartCheckpoint {
    pub step_a_done: bool,
    pub completed_doc_batches: usize,
    pub doc_maps: Vec<Value>,
    pub bookmark_clusters: Vec<Value>,
    pub step_b_done: bool,
    pub wiki_seeded_count: usize,
    #[serde(default)]
    pub processed_doc_ids: Vec<String>,
    #[serde(default)]
    pub step_b_bookmark_batches_done: usize,
    pub step_c_done: bool,
}

/// Summary returned after cold start completes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ColdStartResult {
    pub job_id: String,
    pub docs_ingested: usize,
    pub bookmarks_ingested: usize,
    pub directions_count: usize,
    pub interest_nodes_count: usize,
    pub wiki_commits: usize,
}

/// Summary returned by [`ColdStartService::reconcile_watched_dirs`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ReconcileCorpusReport {
    pub marked_missing: usize,
    pub newly_ingested: usize,
    pub missing_paths: Vec<PathBuf>,
}

#[derive(Debug, Deserialize)]
struct P02ReduceOutput {
    interests: InterestsConfig,
    profile: ProfileConfig,
}

/// Orchestrates initial corpus & bookmark ingestion, checkpointed Map-Reduce profiling,
/// initial Wiki seeding, uploaded doc ingestion, and watched-directory reconciliation.
#[derive(Clone)]
pub struct ColdStartService {
    paths: AppPaths,
    db: Arc<Database>,
    llm: LlmClient,
    wiki_updater: Option<WikiUpdater>,
    social: Option<SocialConnector>,
}

impl ColdStartService {
    pub fn new(
        paths: AppPaths,
        db: Arc<Database>,
        llm: LlmClient,
        wiki_updater: Option<WikiUpdater>,
        social: Option<SocialConnector>,
    ) -> Self {
        Self {
            paths,
            db,
            llm,
            wiki_updater,
            social,
        }
    }

    /// Runs (or resumes) the 3-step checkpointed cold-start pipeline:
    /// - Step A: scan watched dirs + bookmark clusters -> P01 Map batches -> P02 Reduce -> `interests.yaml` & `profile.yaml`
    /// - Step B: initial `wiki/` population via `WikiUpdater`
    /// - Step C: ensure default `methodology.md` & config files exist without clobbering user edits
    pub async fn run_cold_start(&self, opts: ColdStartOptions) -> Result<ColdStartResult> {
        self.paths.ensure_dirs()?;
        let started_at = Utc::now().to_rfc3339();

        let (job_id, mut checkpoint) = self.load_or_init_checkpoint(opts.resume_job_id.as_deref())?;
        self.save_job_state(&job_id, &started_at, "running", &checkpoint, None, None)?;

        let mut docs_ingested = 0usize;
        let mut bookmarks_ingested = 0usize;

        // ---- Step A: Ingest personal corpus + bookmarks & run Map-Reduce ----
        if !checkpoint.step_a_done {
            let mut existing_hashes = self.db.corpus_hash_map()?;
            for dir in &opts.corpus_dirs {
                if !dir.exists() {
                    warn!(dir = %dir.display(), "cold-start corpus dir does not exist; skipping");
                    continue;
                }
                let report = scan_directory(dir, &existing_hashes)
                    .map_err(|e| CoreError::Internal(format!("scan_directory failed: {e}")))?;
                for parsed in report.parsed {
                    existing_hashes.insert(parsed.path.clone(), parsed.sha256.clone());
                    self.upsert_parsed_doc(&parsed, "watched_dir")?;
                    docs_ingested += 1;
                }
            }

            if checkpoint.bookmark_clusters.is_empty()
                && let Some(social) = &self.social
            {
                let cap = opts.max_bookmarks_per_platform.clamp(1, MAX_BOOKMARKS_HARD_CAP);
                let mut raw_bookmarks: Vec<RawFeedItem> = Vec::new();
                for platform in &opts.bookmark_platforms {
                    let seen = self.db.get_seen_external_ids(platform, true)?;
                    match social.sync_bookmarks(platform, cap, &seen).await {
                        Ok(report) => {
                            let mut platform_selected = 0usize;
                            for item in report.items {
                                let canonical = canonicalize_url(&item.url);
                                let outcome = self.db.upsert_feed_item(&NewFeedItem {
                                    external_id: item.external_id.clone(),
                                    canonical_url: canonical,
                                    title: item.title.clone(),
                                    author: item.author.clone(),
                                    platform: item.platform.clone(),
                                    published_at: item.published_at.clone(),
                                    raw_text: item.content.clone(),
                                    full_text_fetched: !item.needs_full_text,
                                    is_bookmark: true,
                                    ..Default::default()
                                })?;
                                if let UpsertOutcome::BookmarkMerged(item_id) = outcome
                                    && !self.db.has_feedback_event(&item_id, "external_bookmark")?
                                {
                                    let author_key = item
                                        .author
                                        .as_deref()
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                        .map(|a| format!("author:{}:{}", item.platform, a));
                                    self.db.record_feedback(&NewFeedbackEvent {
                                        id: None,
                                        item_id,
                                        action: "external_bookmark".to_owned(),
                                        matched_node: None,
                                        author_key,
                                        created_at: None,
                                        wiki_synced: false,
                                    })?;
                                }
                                bookmarks_ingested += 1;
                                if platform_selected < MAX_BOOKMARKS_PER_PLATFORM_FOR_WIKI {
                                    raw_bookmarks.push(item);
                                    platform_selected += 1;
                                }
                            }
                        }
                        Err(err) => {
                            warn!(platform = %platform, "cold-start bookmark fetch skipped: {err}");
                        }
                    }
                }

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
                self.save_job_state(&job_id, &started_at, "running", &checkpoint, None, None)?;
            }

            let active_docs = self.db.list_corpus_docs(Some("active"))?;
            let batch_size = opts.batch_size.max(1);
            let chunks: Vec<&[CorpusDocRow]> = active_docs.chunks(batch_size).collect();
            let total_batches = chunks.len();

            for (idx, chunk) in chunks.iter().enumerate() {
                if idx < checkpoint.completed_doc_batches {
                    continue;
                }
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
                    &serde_json::to_string_pretty(&docs_payload)?,
                );
                let map_out: Value = match self.llm.chat_json(&prompt.system, &prompt.user).await {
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

                checkpoint.doc_maps.push(map_out);
                checkpoint.completed_doc_batches = idx + 1;
                self.save_job_state(&job_id, &started_at, "running", &checkpoint, None, None)?;
            }

            let reduce_prompt = p02_cold_start_profile_reduce(
                &serde_json::to_string_pretty(&checkpoint.doc_maps)?,
                &serde_json::to_string_pretty(&checkpoint.bookmark_clusters)?,
            );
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

            save_interests(&self.paths, &reduced.interests)?;
            save_profile(&self.paths, &reduced.profile)?;
            checkpoint.step_a_done = true;
            self.save_job_state(&job_id, &started_at, "running", &checkpoint, None, None)?;
        }

        // ---- Step B: Initial Wiki population ----
        if !checkpoint.step_b_done {
            if let Some(updater) = &self.wiki_updater {
                let seed_limit = opts.initial_wiki_seed_limit.max(1);
                let active_docs = self.db.list_corpus_docs(Some("active"))?;
                for doc in &active_docs {
                    if checkpoint.processed_doc_ids.len() >= seed_limit {
                        break;
                    }
                    if checkpoint.processed_doc_ids.iter().any(|id| id == &doc.id) {
                        continue;
                    }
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
                    };
                    if let Err(err) = updater.enqueue(job).await {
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
                    checkpoint.processed_doc_ids.push(doc.id.clone());
                    checkpoint.wiki_seeded_count += 1;
                    self.save_job_state(
                        &job_id,
                        &started_at,
                        "running",
                        &checkpoint,
                        None,
                        None,
                    )?;
                }

                // Seed high-signal bookmark clusters across platforms in bounded batches
                // strictly as ColdStartBookmark (NO `[MY_STANCE]`).
                for (batch_idx, batch) in checkpoint
                    .bookmark_clusters
                    .chunks(BOOKMARK_WIKI_BATCH_SIZE)
                    .enumerate()
                {
                    if batch_idx < checkpoint.step_b_bookmark_batches_done {
                        continue;
                    }
                    let job = WikiEvolveJob {
                        trigger_kind: WikiTriggerKind::ColdStartBookmark,
                        source: WikiSourcePayload {
                            source_id: format!("cold_start_bookmarks_batch_{}", batch_idx + 1),
                            kind: "bookmark".to_owned(),
                            title: format!("历史社媒收藏主题聚类（批次 {}）", batch_idx + 1),
                            locator: format!("bookmarks://cold_start/batch_{}", batch_idx + 1),
                            author: None,
                            content: serde_json::to_string_pretty(batch)?,
                            user_note: None,
                        },
                        hint_query: None,
                    };
                    if let Err(err) = updater.enqueue(job).await {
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
                    checkpoint.wiki_seeded_count += 1;
                    checkpoint.step_b_bookmark_batches_done = batch_idx + 1;
                    self.save_job_state(
                        &job_id,
                        &started_at,
                        "running",
                        &checkpoint,
                        None,
                        None,
                    )?;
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
        info!(job_id = %job_id, "cold-start completed");
        Ok(result)
    }

    /// Copies a user-uploaded document into `<data_dir>/uploads/`, indexes it into SQLite,
    /// and optionally enqueues a `UserUpload` evolution job into `WikiUpdater`.
    pub async fn ingest_uploaded_doc(&self, source_path: &Path) -> Result<CorpusDocRow> {
        self.paths.ensure_dirs()?;
        if !source_path.is_file() {
            return Err(CoreError::NotFound(format!(
                "upload file `{}` does not exist",
                source_path.display()
            )));
        }

        let target_path = if source_path.starts_with(self.paths.uploads_dir()) {
            source_path.to_path_buf()
        } else {
            let file_name = source_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("upload.md");
            let dest = self
                .paths
                .uploads_dir()
                .join(format!("{}-{file_name}", Uuid::new_v4().simple()));
            fs::copy(source_path, &dest)?;
            dest
        };

        let parsed = parse_file(&target_path)
            .map_err(|e| CoreError::InvalidInput(format!("failed to parse uploaded doc: {e}")))?;
        let doc_id = self.upsert_parsed_doc(&parsed, "uploaded")?;
        let row = self
            .db
            .get_corpus_doc(&doc_id)?
            .ok_or_else(|| CoreError::Internal("uploaded corpus doc missing after upsert".to_owned()))?;

        if let Some(updater) = &self.wiki_updater {
            let job = WikiEvolveJob {
                trigger_kind: WikiTriggerKind::UserUpload,
                source: WikiSourcePayload {
                    source_id: row.id.clone(),
                    kind: "personal_doc".to_owned(),
                    title: row.title.clone(),
                    locator: format!("corpus://{}", row.id),
                    author: None,
                    content: row.extracted_text.chars().take(DOC_MAP_MAX_CHARS).collect(),
                    user_note: None,
                },
                hint_query: Some(row.title.clone()),
            };
            updater.enqueue(job).await?;
        }

        Ok(row)
    }

    /// Reconciles watched directories against `corpus_docs`:
    /// - Marks deleted source files as `status = 'source_missing'` while preserving all Wiki pages/citations.
    /// - Incrementally ingests newly added or modified files.
    pub fn reconcile_watched_dirs(
        &self,
        watched_dirs: &[PathBuf],
    ) -> Result<ReconcileCorpusReport> {
        let active_docs = self.db.list_corpus_docs(Some("active"))?;
        let known_watched_paths: Vec<PathBuf> = active_docs
            .iter()
            .filter(|doc| doc.origin == "watched_dir")
            .map(|doc| PathBuf::from(&doc.path))
            .filter(|path| {
                watched_dirs.is_empty() || watched_dirs.iter().any(|dir| path.starts_with(dir))
            })
            .collect();

        let missing_paths = detect_missing_sources(&known_watched_paths);
        let marked_missing = self.db.mark_corpus_missing(&missing_paths)?;

        let mut existing_hashes = self.db.corpus_hash_map()?;
        let mut newly_ingested = 0usize;
        for dir in watched_dirs {
            if !dir.exists() {
                continue;
            }
            let report = scan_directory(dir, &existing_hashes)
                .map_err(|e| CoreError::Internal(format!("reconcile scan failed: {e}")))?;
            for parsed in report.parsed {
                existing_hashes.insert(parsed.path.clone(), parsed.sha256.clone());
                self.upsert_parsed_doc(&parsed, "watched_dir")?;
                newly_ingested += 1;
            }
        }

        Ok(ReconcileCorpusReport {
            marked_missing,
            newly_ingested,
            missing_paths,
        })
    }

    fn upsert_parsed_doc(&self, doc: &ParsedDocument, origin: &str) -> Result<String> {
        self.db.upsert_corpus_doc(&NewCorpusDoc {
            id: None,
            path: doc.path.to_string_lossy().into_owned(),
            sha256: doc.sha256.clone(),
            format: doc_format_str(doc.format).to_owned(),
            origin: origin.to_owned(),
            title: doc.title.clone(),
            extracted_text: doc.extracted_text.clone(),
            word_count: doc.word_count,
            ingested_at: None,
            status: Some("active".to_owned()),
        })
    }

    fn load_or_init_checkpoint(
        &self,
        resume_job_id: Option<&str>,
    ) -> Result<(String, ColdStartCheckpoint)> {
        if let Some(target_id) = resume_job_id {
            let runs = self.db.list_job_runs(Some("cold_start"), 20)?;
            if let Some(found) = runs.into_iter().find(|r| r.id == target_id) {
                let cp = found
                    .checkpoint_json
                    .as_deref()
                    .and_then(|raw| serde_json::from_str::<ColdStartCheckpoint>(raw).ok())
                    .unwrap_or_default();
                return Ok((found.id, cp));
            }
        }

        let job_id = format!("cold_start_{}", Uuid::new_v4().simple());
        Ok((job_id, ColdStartCheckpoint::default()))
    }

    fn save_job_state(
        &self,
        job_id: &str,
        started_at: &str,
        status: &str,
        checkpoint: &ColdStartCheckpoint,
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
            job_kind: "cold_start".to_owned(),
            checkpoint_json: Some(serde_json::to_string(checkpoint)?),
            started_at: started_at.to_owned(),
            finished_at,
            status: status.to_owned(),
            stats_json,
            error_summary,
        })
    }
}

fn doc_format_str(format: DocFormat) -> &'static str {
    match format {
        DocFormat::Markdown => "markdown",
        DocFormat::Text => "text",
        DocFormat::Docx => "docx",
        DocFormat::Pdf => "pdf",
    }
}
