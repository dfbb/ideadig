//! Checkpointed cold-start pipeline (Step A Map-Reduce -> Step B initial Wiki -> Step C defaults),
//! uploaded document ingestion, watched-directory reconciliation, and `InterestDomain`.

mod bookmarks;
mod checkpoint;
mod classify;
mod corpus;
mod interest_domain;
mod merge;
mod pipeline;
#[cfg(test)]
mod tests;

pub use bookmarks::BookmarkSyncSummary;
pub use checkpoint::ColdStartCheckpoint;
pub use classify::RssClassifySummary;
pub use corpus::{ReconcileCorpusReport, reconcile_watched_dirs};
pub use interest_domain::*;
pub use merge::merge_preserved_interests;
pub use pipeline::ColdStartResult;

use std::path::PathBuf;
use std::sync::Arc;

use ideadig_connectors::SocialConnector;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use crate::config::MAX_BOOKMARKS_HARD_CAP;
use crate::content_profile::ContentProfileCatalog;
use crate::daily_sync::SyncProgress;
use crate::db::Database;
use crate::llm::LlmClient;
use crate::local_ranker::LocalInterestModel;
use crate::paths::AppPaths;
use crate::wiki::WikiUpdater;

const DEFAULT_MAP_BATCH_SIZE: usize = 4;
const DOC_MAP_MAX_CHARS: usize = 4000;
const P02_REDUCE_CHAR_BUDGET: usize = 24_000;
const MAX_P02_REDUCE_ROUNDS: usize = 3;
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
    /// When `true` (steady-state 7-day rebuild), skips Step B full Wiki re-seeding.
    #[serde(default)]
    pub skip_wiki_seed: bool,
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
            skip_wiki_seed: false,
        }
    }
}

/// Resumable checkpoint serialized into `job_runs.checkpoint_json`.

/// Orchestrates initial corpus & bookmark ingestion, checkpointed Map-Reduce profiling,
/// initial Wiki seeding, uploaded doc ingestion, and watched-directory reconciliation.
#[derive(Clone)]
pub struct ColdStartService {
    paths: AppPaths,
    db: Arc<Database>,
    llm: LlmClient,
    wiki_updater: Option<WikiUpdater>,
    social: Option<SocialConnector>,
    interest_model: Option<Arc<LocalInterestModel>>,
    profile_catalog: Option<Arc<ContentProfileCatalog>>,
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
            interest_model: None,
            profile_catalog: None,
        }
    }

    /// Attaches the local interest model so cold-start completion initializes the Rocchio
    /// prototype and v1 **兴趣画像** / **个性化评分规则** via `InterestDomain`.
    pub fn with_interest_model(mut self, interest_model: Arc<LocalInterestModel>) -> Self {
        self.interest_model = Some(interest_model);
        self
    }

    /// Attaches the shared `ContentProfileCatalog` used when bootstrapping v1 scoring rules.
    pub fn with_content_profile_catalog(
        mut self,
        profile_catalog: Arc<ContentProfileCatalog>,
    ) -> Self {
        self.profile_catalog = Some(profile_catalog);
        self
    }
}

fn emit_progress(
    tx: &Option<mpsc::Sender<SyncProgress>>,
    stage: &str,
    current: usize,
    total: usize,
    message: impl Into<String>,
) {
    if let Some(sender) = tx {
        let _ = sender.try_send(SyncProgress {
            stage: stage.to_owned(),
            current,
            total,
            message: message.into(),
        });
    }
}
