//! Per-item recommendation filter debug logs stored under `<data_root>/filter-logs/`.
//!
//! Layout: `<data_root>/filter-logs/<track>/<YYYY-MM-DD>/<item_key>.json` with shared
//! batch prompts/outputs stored once under `<track>/<YYYY-MM-DD>/batches/<batch_id>.json`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use chrono::{SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tracing::warn;

use crate::config::write_file_atomic;
use crate::paths::AppPaths;

pub const FILTER_LOG_SCHEMA_VERSION: u32 = 1;
const MAX_SCAN_DATE_DIRS: usize = 30;

/// Isolated storage track under `<data_root>/filter-logs/`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FilterTrack {
    Rss,
    ActiveSearch,
    Bookmarks,
}

impl FilterTrack {
    pub fn dir_name(&self) -> &'static str {
        match self {
            Self::Rss => "rss",
            Self::ActiveSearch => "active-search",
            Self::Bookmarks => "bookmarks",
        }
    }

    pub fn from_item(platform: &str, is_bookmark: bool) -> Self {
        if is_bookmark {
            Self::Bookmarks
        } else {
            Self::original_for_platform(platform)
        }
    }

    fn original_for_platform(platform: &str) -> Self {
        if platform.eq_ignore_ascii_case("rss") {
            Self::Rss
        } else {
            Self::ActiveSearch
        }
    }

    fn from_dir_name(name: &str) -> Option<Self> {
        match name {
            "rss" => Some(Self::Rss),
            "active-search" => Some(Self::ActiveSearch),
            "bookmarks" => Some(Self::Bookmarks),
            _ => None,
        }
    }
}

/// Canonical stages of the v2 recommendation pipeline and bookmark track.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FilterStage {
    DedupeCluster,
    VectorPrefilter,
    UnderstandScore,
    CoarseRank,
    LlmRerank,
    SelectQuotaMmr,
    DeepAnalysis,
    BookmarkIngest,
    BookmarkPositiveSample,
}

impl FilterStage {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::DedupeCluster => "dedupe_cluster",
            Self::VectorPrefilter => "vector_prefilter",
            Self::UnderstandScore => "understand_score",
            Self::CoarseRank => "coarse_rank",
            Self::LlmRerank => "llm_rerank",
            Self::SelectQuotaMmr => "select_quota_mmr",
            Self::DeepAnalysis => "deep_analysis",
            Self::BookmarkIngest => "bookmark_ingest",
            Self::BookmarkPositiveSample => "bookmark_positive_sample",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::DedupeCluster => "去重与聚类",
            Self::VectorPrefilter => "向量初筛",
            Self::UnderstandScore => "理解与评分",
            Self::CoarseRank => "粗排",
            Self::LlmRerank => "精排",
            Self::SelectQuotaMmr => "筛选、配额与 MMR",
            Self::DeepAnalysis => "深度分析",
            Self::BookmarkIngest => "外部收藏入库",
            Self::BookmarkPositiveSample => "正样本注入",
        }
    }
}

/// Ordered 7 stages recorded on the `rss` and `active-search` tracks.
pub const PIPELINE_FILTER_STAGES: [FilterStage; 7] = [
    FilterStage::DedupeCluster,
    FilterStage::VectorPrefilter,
    FilterStage::UnderstandScore,
    FilterStage::CoarseRank,
    FilterStage::LlmRerank,
    FilterStage::SelectQuotaMmr,
    FilterStage::DeepAnalysis,
];

/// Ordered stages recorded on the `bookmarks` track.
pub const BOOKMARK_FILTER_STAGES: [FilterStage; 2] = [
    FilterStage::BookmarkIngest,
    FilterStage::BookmarkPositiveSample,
];

/// First 16 lowercase hex characters of SHA-256 of `canonical_url`.
pub fn filter_item_key(canonical_url: &str) -> String {
    let digest = Sha256::digest(canonical_url.as_bytes());
    hex::encode(&digest[..8])
}

/// Formatted key/label/value score entry for storage and `specta`-compatible IPC.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FilterScoreEntry {
    pub key: String,
    pub label: String,
    pub value: String,
}

impl FilterScoreEntry {
    pub fn new(
        key: impl Into<String>,
        label: impl Into<String>,
        value: impl Into<String>,
    ) -> Self {
        Self {
            key: key.into(),
            label: label.into(),
            value: value.into(),
        }
    }
}

/// Shared prompt/response artifact for batched LLM stages (P05/P21/P23).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FilterBatchArtifact {
    pub batch_id: String,
    pub stage: String,
    pub model: Option<String>,
    pub algorithm: String,
    pub prompt_system: Option<String>,
    pub prompt_user: Option<String>,
    pub raw_output: Option<String>,
    pub retried: bool,
    pub error: Option<String>,
    pub created_at: String,
}

/// Single recorded filtering step for an item run.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FilterStepRecord {
    pub stage: String,
    pub stage_label: String,
    pub outcome: String,
    pub algorithm: String,
    pub model: Option<String>,
    pub scores: Vec<FilterScoreEntry>,
    pub reason: String,
    pub prompt_system: Option<String>,
    pub prompt_user: Option<String>,
    pub raw_output: Option<String>,
    pub batch_ref: Option<String>,
    pub duration_ms: Option<u32>,
    pub recorded_at: String,
}

/// One pipeline execution trace for an item.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ItemFilterRun {
    pub run_id: String,
    pub track: String,
    pub started_at: String,
    pub feed_date: String,
    pub item_id: Option<String>,
    pub final_outcome: String,
    pub final_reason: String,
    pub final_profile_id: Option<String>,
    pub final_rank_score: Option<f64>,
    pub steps: Vec<FilterStepRecord>,
}

/// On-disk JSON document at `<data_root>/filter-logs/<track>/<YYYY-MM-DD>/<item_key>.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ItemFilterLogFile {
    pub schema_version: u32,
    pub item_key: String,
    pub canonical_url: String,
    pub title: String,
    pub platform: String,
    pub source_title: Option<String>,
    pub runs: Vec<ItemFilterRun>,
}

/// Step hydrated with its referenced `FilterBatchArtifact` payload (when `batch_ref` is set).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ResolvedFilterStep {
    pub stage: String,
    pub stage_label: String,
    pub outcome: String,
    pub algorithm: String,
    pub model: Option<String>,
    pub scores: Vec<FilterScoreEntry>,
    pub reason: String,
    pub prompt_system: Option<String>,
    pub prompt_user: Option<String>,
    pub raw_output: Option<String>,
    pub batch_ref: Option<String>,
    pub duration_ms: Option<u32>,
    pub recorded_at: String,
    pub retried: bool,
    pub batch_error: Option<String>,
}

/// Run returned by [`load_item_filter_log`] with source file path and hydrated steps.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ResolvedFilterRun {
    pub run_id: String,
    pub track: String,
    pub started_at: String,
    pub feed_date: String,
    pub item_id: Option<String>,
    pub final_outcome: String,
    pub final_reason: String,
    pub final_profile_id: Option<String>,
    pub final_rank_score: Option<f64>,
    pub log_file_path: String,
    pub steps: Vec<ResolvedFilterStep>,
}

/// Loaded and cross-track merged filter log view for an item.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LoadedItemFilterLog {
    pub found: bool,
    pub log_file_path: Option<String>,
    pub item_title: Option<String>,
    pub canonical_url: Option<String>,
    pub runs: Vec<ResolvedFilterRun>,
}

struct ItemTrace {
    track: FilterTrack,
    title: String,
    platform: String,
    source_title: Option<String>,
    item_id: Option<String>,
    final_outcome: String,
    final_reason: String,
    final_profile_id: Option<String>,
    final_rank_score: Option<f64>,
    steps: Vec<FilterStepRecord>,
}

/// In-memory collector for one sync or ingest run. No-op when `enabled == false`.
pub struct FilterLogSession {
    root: PathBuf,
    enabled: bool,
    run_id: String,
    feed_date: String,
    started_at: String,
    traces: BTreeMap<String, ItemTrace>,
}

impl FilterLogSession {
    pub fn new(
        paths: &AppPaths,
        enabled: bool,
        run_id: impl Into<String>,
        feed_date: impl Into<String>,
    ) -> Self {
        Self {
            root: paths.filter_logs_dir(),
            enabled,
            run_id: run_id.into(),
            feed_date: feed_date.into(),
            started_at: Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true),
            traces: BTreeMap::new(),
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn ensure_item(
        &mut self,
        canonical_url: &str,
        track: FilterTrack,
        title: &str,
        platform: &str,
        source_title: Option<&str>,
    ) {
        if !self.enabled {
            return;
        }
        let entry = self
            .traces
            .entry(canonical_url.to_owned())
            .or_insert_with(|| ItemTrace {
                track,
                title: title.to_owned(),
                platform: platform.to_owned(),
                source_title: source_title.map(str::to_owned),
                item_id: None,
                final_outcome: String::new(),
                final_reason: String::new(),
                final_profile_id: None,
                final_rank_score: None,
                steps: Vec::new(),
            });
        entry.track = track;
        entry.platform = platform.to_owned();
        if entry.title.is_empty() && !title.is_empty() {
            entry.title = title.to_owned();
        }
        if entry.source_title.is_none() {
            entry.source_title = source_title.map(str::to_owned);
        }
    }

    pub fn track_for(&self, canonical_url: &str) -> Option<FilterTrack> {
        self.traces.get(canonical_url).map(|t| t.track)
    }

    pub fn set_item_id(&mut self, canonical_url: &str, item_id: &str) {
        if !self.enabled {
            return;
        }
        if let Some(trace) = self.traces.get_mut(canonical_url) {
            trace.item_id = Some(item_id.to_owned());
        }
    }

    pub fn record_step(&mut self, canonical_url: &str, step: FilterStepRecord) {
        if !self.enabled {
            return;
        }
        if let Some(trace) = self.traces.get_mut(canonical_url) {
            trace.steps.push(step);
        }
    }

    /// Records a canonical v2 pipeline or bookmark stage step with standard ID and label.
    #[allow(clippy::too_many_arguments)]
    pub fn record_stage_step(
        &mut self,
        canonical_url: &str,
        stage: FilterStage,
        outcome: &str,
        algorithm: impl Into<String>,
        model: Option<String>,
        scores: Vec<FilterScoreEntry>,
        reason: impl Into<String>,
        batch_ref: Option<String>,
        duration_ms: Option<u32>,
    ) {
        if !self.enabled {
            return;
        }
        self.record_step(
            canonical_url,
            FilterStepRecord {
                stage: stage.as_str().to_owned(),
                stage_label: stage.label().to_owned(),
                outcome: outcome.to_owned(),
                algorithm: algorithm.into(),
                model,
                scores,
                reason: reason.into(),
                prompt_system: None,
                prompt_user: None,
                raw_output: None,
                batch_ref,
                duration_ms,
                recorded_at: Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true),
            },
        );
    }

    pub fn set_final(
        &mut self,
        canonical_url: &str,
        outcome: &str,
        reason: impl Into<String>,
        profile_id: Option<&str>,
        rank_score: Option<f64>,
    ) {
        if !self.enabled {
            return;
        }
        if let Some(trace) = self.traces.get_mut(canonical_url) {
            trace.final_outcome = outcome.to_owned();
            trace.final_reason = reason.into();
            trace.final_profile_id = profile_id.map(str::to_owned);
            trace.final_rank_score = rank_score;
        }
    }

    /// Persists a shared batch artifact under `<track>/<feed_date>/batches/<batch_id>.json`
    /// for each distinct track in `tracks`.
    pub fn write_batch_artifact(&self, tracks: &[FilterTrack], artifact: &FilterBatchArtifact) {
        if !self.enabled || tracks.is_empty() {
            return;
        }
        let encoded = match serde_json::to_string_pretty(artifact) {
            Ok(s) => s,
            Err(err) => {
                warn!(batch_id = %artifact.batch_id, "failed to serialize filter batch artifact: {err}");
                return;
            }
        };
        let mut written = [false; 3];
        for &track in tracks {
            let slot = match track {
                FilterTrack::Rss => 0,
                FilterTrack::ActiveSearch => 1,
                FilterTrack::Bookmarks => 2,
            };
            if written[slot] {
                continue;
            }
            written[slot] = true;
            let path = self
                .root
                .join(track.dir_name())
                .join(&self.feed_date)
                .join("batches")
                .join(format!("{}.json", artifact.batch_id));
            if let Err(err) = write_file_atomic(&path, &encoded) {
                warn!(path = %path.display(), "failed to write filter batch artifact: {err}");
            }
        }
    }

    /// Atomically flushes recorded runs to `<track>/<feed_date>/<item_key>.json`,
    /// appending to existing files when present.
    pub fn flush(&mut self) {
        if !self.enabled || self.traces.is_empty() {
            return;
        }
        let traces = std::mem::take(&mut self.traces);
        for (canonical_url, trace) in traces {
            if canonical_url.trim().is_empty() || trace.steps.is_empty() {
                continue;
            }
            let item_key = filter_item_key(&canonical_url);
            if is_existing_dedupe_only(
                trace
                    .steps
                    .iter()
                    .map(|s| (s.stage.as_str(), s.outcome.as_str())),
            ) && has_existing_item_log(&self.root, trace.track, &item_key, &self.feed_date)
            {
                continue;
            }

            let final_outcome = if trace.final_outcome.is_empty() {
                "aborted".to_owned()
            } else {
                trace.final_outcome.clone()
            };
            let final_reason = if trace.final_outcome.is_empty() && trace.final_reason.is_empty() {
                "筛选流程未完成（任务中断或提前退出）".to_owned()
            } else {
                trace.final_reason.clone()
            };

            let path = self
                .root
                .join(trace.track.dir_name())
                .join(&self.feed_date)
                .join(format!("{item_key}.json"));

            let mut file = match fs::read_to_string(&path) {
                Ok(raw) => match serde_json::from_str::<ItemFilterLogFile>(&raw) {
                    Ok(existing) => existing,
                    Err(err) => {
                        warn!(path = %path.display(), "corrupt filter log file, overwriting: {err}");
                        new_item_log_file(&item_key, &canonical_url, &trace)
                    }
                },
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    new_item_log_file(&item_key, &canonical_url, &trace)
                }
                Err(err) => {
                    warn!(path = %path.display(), "failed to read filter log file: {err}");
                    continue;
                }
            };

            if !trace.title.is_empty() {
                file.title = trace.title;
            }
            if trace.source_title.is_some() {
                file.source_title = trace.source_title;
            }
            file.runs.push(ItemFilterRun {
                run_id: self.run_id.clone(),
                track: trace.track.dir_name().to_owned(),
                started_at: self.started_at.clone(),
                feed_date: self.feed_date.clone(),
                item_id: trace.item_id,
                final_outcome,
                final_reason,
                final_profile_id: trace.final_profile_id,
                final_rank_score: trace.final_rank_score,
                steps: trace.steps,
            });

            let encoded = match serde_json::to_string_pretty(&file) {
                Ok(s) => s,
                Err(err) => {
                    warn!(path = %path.display(), "failed to serialize filter log file: {err}");
                    continue;
                }
            };
            if let Err(err) = write_file_atomic(&path, &encoded) {
                warn!(path = %path.display(), "failed to write filter log file: {err}");
            }
        }
    }
}

impl Drop for FilterLogSession {
    fn drop(&mut self) {
        self.flush();
    }
}

/// Removes and recreates `<data_root>/filter-logs/<track>/`.
pub fn clear_track_filter_logs(paths: &AppPaths, track: FilterTrack) {
    let dir = paths.filter_logs_dir().join(track.dir_name());
    if dir.exists()
        && let Err(err) = fs::remove_dir_all(&dir)
    {
        warn!(path = %dir.display(), "failed to remove filter log track dir: {err}");
    }
    if let Err(err) = fs::create_dir_all(&dir) {
        warn!(path = %dir.display(), "failed to recreate filter log track dir: {err}");
    }
}

/// Loads and hydrates filter log runs for an item.
///
/// Checks `feed_date` first, then scans up to 30 most recent `YYYY-MM-DD` directories.
/// When `is_bookmark` is `true`, merges runs from both `bookmarks` and the original
/// platform track (`rss` or `active-search`), sorted by `started_at`.
pub fn load_item_filter_log(
    paths: &AppPaths,
    canonical_url: &str,
    platform: &str,
    is_bookmark: bool,
    feed_date: Option<&str>,
) -> LoadedItemFilterLog {
    let url = crate::dedupe::canonicalize_url(canonical_url);
    if url.is_empty() {
        return LoadedItemFilterLog {
            found: false,
            log_file_path: None,
            item_title: None,
            canonical_url: None,
            runs: Vec::new(),
        };
    }

    let root = paths.filter_logs_dir();
    let item_key = filter_item_key(&url);
    let tracks: Vec<FilterTrack> = if is_bookmark {
        vec![
            FilterTrack::Bookmarks,
            FilterTrack::original_for_platform(platform),
        ]
    } else {
        vec![FilterTrack::from_item(platform, false)]
    };

    let mut batch_cache: HashMap<PathBuf, Option<FilterBatchArtifact>> = HashMap::new();
    let mut item_title: Option<String> = None;
    let mut runs: Vec<ResolvedFilterRun> = Vec::new();

    for track in tracks {
        for path in find_item_log_files(&root, track, &item_key, feed_date) {
            let raw = match fs::read_to_string(&path) {
                Ok(s) => s,
                Err(err) => {
                    warn!(path = %path.display(), "failed to read filter log file: {err}");
                    continue;
                }
            };
            let file = match serde_json::from_str::<ItemFilterLogFile>(&raw) {
                Ok(f) => f,
                Err(err) => {
                    warn!(path = %path.display(), "failed to parse filter log file: {err}");
                    continue;
                }
            };
            if item_title.is_none() && !file.title.is_empty() {
                item_title = Some(file.title);
            }
            let log_file_path = path.to_string_lossy().into_owned();
            for run in file.runs {
                let run_track = FilterTrack::from_dir_name(&run.track).unwrap_or(track);
                let steps = run
                    .steps
                    .into_iter()
                    .map(|step| resolve_step(&root, run_track, &run.feed_date, step, &mut batch_cache))
                    .collect();
                runs.push(ResolvedFilterRun {
                    run_id: run.run_id,
                    track: run.track,
                    started_at: run.started_at,
                    feed_date: run.feed_date,
                    item_id: run.item_id,
                    final_outcome: run.final_outcome,
                    final_reason: run.final_reason,
                    final_profile_id: run.final_profile_id,
                    final_rank_score: run.final_rank_score,
                    log_file_path: log_file_path.clone(),
                    steps,
                });
            }
        }
    }

    runs.sort_by(|a, b| {
        a.started_at
            .cmp(&b.started_at)
            .then_with(|| a.run_id.cmp(&b.run_id))
    });

    let log_file_path = runs
        .iter()
        .rev()
        .find(|run| {
            !is_existing_dedupe_only(
                run.steps
                    .iter()
                    .map(|s| (s.stage.as_str(), s.outcome.as_str())),
            )
        })
        .or_else(|| runs.last())
        .map(|run| run.log_file_path.clone());

    LoadedItemFilterLog {
        found: !runs.is_empty(),
        log_file_path,
        item_title,
        canonical_url: Some(url.to_owned()),
        runs,
    }
}

fn new_item_log_file(item_key: &str, canonical_url: &str, trace: &ItemTrace) -> ItemFilterLogFile {
    ItemFilterLogFile {
        schema_version: FILTER_LOG_SCHEMA_VERSION,
        item_key: item_key.to_owned(),
        canonical_url: canonical_url.to_owned(),
        title: trace.title.clone(),
        platform: trace.platform.clone(),
        source_title: trace.source_title.clone(),
        runs: Vec::new(),
    }
}

fn is_existing_dedupe_only<'a>(mut steps: impl Iterator<Item = (&'a str, &'a str)>) -> bool {
    let mut saw_existing_dedupe_skip = false;
    for (stage, outcome) in steps.by_ref() {
        if stage == "cluster_dedupe" {
            continue;
        }
        if (stage == "existing_dedupe" || stage == "dedupe_cluster") && outcome == "skipped" {
            saw_existing_dedupe_skip = true;
        } else {
            return false;
        }
    }
    saw_existing_dedupe_skip
}

fn is_date_dir_name(name: &str) -> bool {
    let b = name.as_bytes();
    b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b.iter()
            .enumerate()
            .all(|(i, &c)| i == 4 || i == 7 || c.is_ascii_digit())
}

fn recent_date_dirs(track_dir: &Path, limit: usize) -> Vec<String> {
    let Ok(entries) = fs::read_dir(track_dir) else {
        return Vec::new();
    };
    let mut dates: Vec<String> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_str()?.to_owned();
            if is_date_dir_name(&name) && entry.file_type().ok()?.is_dir() {
                Some(name)
            } else {
                None
            }
        })
        .collect();
    dates.sort_by(|a, b| b.cmp(a));
    dates.truncate(limit);
    dates
}

fn find_item_log_files(
    root: &Path,
    track: FilterTrack,
    item_key: &str,
    feed_date: Option<&str>,
) -> Vec<PathBuf> {
    let track_dir = root.join(track.dir_name());
    let filename = format!("{item_key}.json");
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut found = Vec::new();
    if let Some(date) = feed_date.map(str::trim).filter(|s| !s.is_empty()) {
        let candidate = track_dir.join(date).join(&filename);
        if candidate.exists() && seen.insert(candidate.clone()) {
            found.push(candidate);
        }
    }
    for date in recent_date_dirs(&track_dir, MAX_SCAN_DATE_DIRS) {
        let candidate = track_dir.join(date).join(&filename);
        if candidate.exists() && seen.insert(candidate.clone()) {
            found.push(candidate);
        }
    }
    found
}

fn has_existing_item_log(root: &Path, track: FilterTrack, item_key: &str, feed_date: &str) -> bool {
    !find_item_log_files(root, track, item_key, Some(feed_date)).is_empty()
}

fn load_batch_artifact(
    root: &Path,
    track: FilterTrack,
    feed_date: &str,
    batch_ref: &str,
    cache: &mut HashMap<PathBuf, Option<FilterBatchArtifact>>,
) -> Option<FilterBatchArtifact> {
    if batch_ref.contains('/') || batch_ref.contains('\\') || batch_ref.contains("..") {
        return None;
    }
    let path = root
        .join(track.dir_name())
        .join(feed_date)
        .join("batches")
        .join(format!("{batch_ref}.json"));
    if let Some(cached) = cache.get(&path) {
        return cached.clone();
    }
    let loaded = match fs::read_to_string(&path) {
        Ok(raw) => match serde_json::from_str::<FilterBatchArtifact>(&raw) {
            Ok(artifact) => Some(artifact),
            Err(err) => {
                warn!(path = %path.display(), "failed to parse filter batch artifact: {err}");
                None
            }
        },
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(err) => {
            warn!(path = %path.display(), "failed to read filter batch artifact: {err}");
            None
        }
    };
    cache.insert(path, loaded.clone());
    loaded
}

fn resolve_step(
    root: &Path,
    track: FilterTrack,
    feed_date: &str,
    step: FilterStepRecord,
    cache: &mut HashMap<PathBuf, Option<FilterBatchArtifact>>,
) -> ResolvedFilterStep {
    let artifact = step
        .batch_ref
        .as_deref()
        .and_then(|batch_ref| load_batch_artifact(root, track, feed_date, batch_ref, cache));
    let (model, prompt_system, prompt_user, raw_output, retried, batch_error) = match artifact {
        Some(a) => (
            step.model.or(a.model),
            step.prompt_system.or(a.prompt_system),
            step.prompt_user.or(a.prompt_user),
            step.raw_output.or(a.raw_output),
            a.retried,
            a.error,
        ),
        None => (
            step.model,
            step.prompt_system,
            step.prompt_user,
            step.raw_output,
            false,
            None,
        ),
    };
    ResolvedFilterStep {
        stage: step.stage,
        stage_label: step.stage_label,
        outcome: step.outcome,
        algorithm: step.algorithm,
        model,
        scores: step.scores,
        reason: step.reason,
        prompt_system,
        prompt_user,
        raw_output,
        batch_ref: step.batch_ref,
        duration_ms: step.duration_ms,
        recorded_at: step.recorded_at,
        retried,
        batch_error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_step(stage: &str, outcome: &str, batch_ref: Option<&str>) -> FilterStepRecord {
        FilterStepRecord {
            stage: stage.to_owned(),
            stage_label: stage.to_owned(),
            outcome: outcome.to_owned(),
            algorithm: "test-algo".to_owned(),
            model: None,
            scores: vec![FilterScoreEntry::new("score", "得分", "0.85")],
            reason: format!("{stage}: {outcome}"),
            prompt_system: None,
            prompt_user: None,
            raw_output: None,
            batch_ref: batch_ref.map(str::to_owned),
            duration_ms: Some(12),
            recorded_at: "2026-12-24T09:00:00Z".to_owned(),
        }
    }

    #[test]
    fn disabled_session_writes_no_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = AppPaths::new(dir.path());
        let url = "https://example.com/disabled";

        let mut session = FilterLogSession::new(&paths, false, "run-1", "2026-12-24");
        session.ensure_item(url, FilterTrack::Rss, "Title", "rss", Some("Feed"));
        session.record_step(url, sample_step("cluster_dedupe", "passed", None));
        session.write_batch_artifact(
            &[FilterTrack::Rss],
            &FilterBatchArtifact {
                batch_id: "b0".to_owned(),
                stage: "profile_classify".to_owned(),
                model: Some("m".to_owned()),
                algorithm: "P21".to_owned(),
                prompt_system: Some("sys".to_owned()),
                prompt_user: Some("usr".to_owned()),
                raw_output: Some("raw".to_owned()),
                retried: false,
                error: None,
                created_at: "2026-12-24T09:00:00Z".to_owned(),
            },
        );
        session.flush();

        assert!(!paths.filter_logs_dir().exists());
        assert!(!load_item_filter_log(&paths, url, "rss", false, Some("2026-12-24")).found);
    }

    #[test]
    fn writes_batch_artifact_appends_runs_and_hydrates_inline() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = AppPaths::new(dir.path());
        let url = "https://example.com/article";

        let mut s1 = FilterLogSession::new(&paths, true, "run-1", "2026-12-24");
        s1.started_at = "2026-12-24T08:00:00Z".to_owned();
        s1.ensure_item(url, FilterTrack::Rss, "First Title", "rss", Some("HN"));
        s1.set_item_id(url, "fi_1");
        s1.write_batch_artifact(
            &[FilterTrack::Rss, FilterTrack::Rss],
            &FilterBatchArtifact {
                batch_id: "p21_b0".to_owned(),
                stage: "profile_classify".to_owned(),
                model: Some("qwen/test".to_owned()),
                algorithm: "LLM P21".to_owned(),
                prompt_system: Some("sys prompt".to_owned()),
                prompt_user: Some("user prompt".to_owned()),
                raw_output: Some("raw json".to_owned()),
                retried: true,
                error: Some("warn-note".to_owned()),
                created_at: "2026-12-24T08:00:01Z".to_owned(),
            },
        );
        s1.record_step(url, sample_step("profile_classify", "passed", Some("p21_b0")));
        s1.set_final(url, "recommended", "ok", Some("tech-news"), Some(0.82));
        s1.flush();

        let mut s2 = FilterLogSession::new(&paths, true, "run-2", "2026-12-24");
        s2.started_at = "2026-12-24T09:00:00Z".to_owned();
        s2.ensure_item(url, FilterTrack::Rss, "Updated Title", "rss", Some("HN"));
        s2.record_step(url, sample_step("rank_score", "passed", None));
        s2.set_final(url, "recommended", "reranked", Some("tech-news"), Some(0.88));
        s2.flush();

        let loaded = load_item_filter_log(&paths, url, "rss", false, Some("2026-12-24"));
        assert!(loaded.found);
        assert_eq!(loaded.runs.len(), 2);
        assert_eq!(loaded.item_title.as_deref(), Some("Updated Title"));
        let step0 = &loaded.runs[0].steps[0];
        assert_eq!(step0.prompt_system.as_deref(), Some("sys prompt"));
        assert_eq!(step0.prompt_user.as_deref(), Some("user prompt"));
        assert_eq!(step0.raw_output.as_deref(), Some("raw json"));
        assert_eq!(step0.model.as_deref(), Some("qwen/test"));
        assert!(step0.retried);
        assert_eq!(step0.batch_error.as_deref(), Some("warn-note"));
    }

    #[test]
    fn suppresses_existing_dedupe_skip_when_history_exists() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = AppPaths::new(dir.path());
        let url_with_history = "https://example.com/seen";
        let url_new_skip = "https://example.com/first-seen-skip";

        let mut s1 = FilterLogSession::new(&paths, true, "run-1", "2026-12-23");
        s1.started_at = "2026-12-23T08:00:00Z".to_owned();
        s1.ensure_item(url_with_history, FilterTrack::Rss, "Seen", "rss", None);
        s1.record_step(url_with_history, sample_step("rank_score", "passed", None));
        s1.set_final(url_with_history, "recommended", "ok", None, Some(0.7));
        s1.flush();

        let mut s2 = FilterLogSession::new(&paths, true, "run-2", "2026-12-24");
        s2.started_at = "2026-12-24T09:00:00Z".to_owned();
        s2.ensure_item(url_with_history, FilterTrack::Rss, "Seen", "rss", None);
        s2.record_step(url_with_history, sample_step("cluster_dedupe", "passed", None));
        s2.record_step(url_with_history, sample_step("existing_dedupe", "skipped", None));
        s2.set_final(url_with_history, "skipped", "already ingested", None, None);

        s2.ensure_item(url_new_skip, FilterTrack::Rss, "New Skip", "rss", None);
        s2.record_step(url_new_skip, sample_step("existing_dedupe", "skipped", None));
        s2.set_final(url_new_skip, "skipped", "already ingested", None, None);
        s2.flush();

        let seen = load_item_filter_log(&paths, url_with_history, "rss", false, Some("2026-12-24"));
        assert!(seen.found);
        assert_eq!(seen.runs.len(), 1);
        assert_eq!(seen.runs[0].run_id, "run-1");

        let new_skip = load_item_filter_log(&paths, url_new_skip, "rss", false, Some("2026-12-24"));
        assert!(new_skip.found);
        assert_eq!(new_skip.runs.len(), 1);
        assert_eq!(new_skip.runs[0].run_id, "run-2");
    }

    #[test]
    fn merges_bookmark_and_original_track_and_clears_tracks_in_isolation() {
        let dir = tempfile::tempdir().expect("tempdir");
        let paths = AppPaths::new(dir.path());
        let url = "https://news.ycombinator.com/item?id=42";

        let mut search_run = FilterLogSession::new(&paths, true, "run-search", "2026-12-23");
        search_run.started_at = "2026-12-23T10:00:00Z".to_owned();
        search_run.ensure_item(url, FilterTrack::ActiveSearch, "HN Post", "hn", None);
        search_run.record_step(url, sample_step("jev_filter", "passed", None));
        search_run.set_final(url, "recommended", "high gain", Some("news"), Some(0.9));
        search_run.flush();

        let mut bm_run = FilterLogSession::new(&paths, true, "run-bm", "2026-12-24");
        bm_run.started_at = "2026-12-24T11:00:00Z".to_owned();
        bm_run.ensure_item(url, FilterTrack::Bookmarks, "HN Post", "hn", None);
        bm_run.record_step(url, sample_step("existing_dedupe", "skipped", None));
        bm_run.set_final(url, "skipped", "already ingested", None, None);
        bm_run.flush();

        let merged = load_item_filter_log(&paths, url, "hn", true, Some("2026-12-24"));
        assert!(merged.found);
        assert_eq!(merged.runs.len(), 2);
        assert_eq!(merged.runs[0].run_id, "run-search");
        assert_eq!(merged.runs[1].run_id, "run-bm");
        // Latest non-existing_dedupe-only run wins log_file_path.
        assert!(
            merged
                .log_file_path
                .as_deref()
                .unwrap()
                .contains("active-search")
        );

        clear_track_filter_logs(&paths, FilterTrack::Rss);
        assert!(load_item_filter_log(&paths, url, "hn", true, Some("2026-12-24")).found);

        clear_track_filter_logs(&paths, FilterTrack::ActiveSearch);
        assert!(paths.filter_logs_dir().join("active-search").exists());
        let after_clear = load_item_filter_log(&paths, url, "hn", true, Some("2026-12-24"));
        assert!(after_clear.found);
        assert_eq!(after_clear.runs.len(), 1);
        assert_eq!(after_clear.runs[0].track, "bookmarks");
    }

    #[test]
    fn filter_item_key_is_16_lowercase_hex_chars() {
        let key = filter_item_key("https://example.com/test");
        assert_eq!(key.len(), 16);
        assert!(
            key.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        );
        assert_eq!(key, filter_item_key("https://example.com/test"));
        assert_ne!(key, filter_item_key("https://example.com/other"));
    }
}
