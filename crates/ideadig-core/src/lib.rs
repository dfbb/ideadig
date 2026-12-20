//! Core storage, configuration, deduplication/clustering, LLM/JEV clients, prompts,
//! ranking, feedback, LLM Wiki (`llm-wiki-engine` + `git2`), cold-start, daily sync,
//! document studio, and scheduling pipelines for IdeaDig.

pub mod cold_start;
pub mod config;
pub mod daily_sync;
pub mod db;
pub mod dedupe;
pub mod error;
pub mod feedback;
pub mod jev;
pub mod llm;
pub mod llm_log;
pub mod local_ranker;
pub mod paths;
pub mod prompts;
pub mod ranking;
pub mod scheduler;
pub mod studio;
pub mod wiki;

pub use cold_start::{
    BookmarkSyncSummary, ColdStartCheckpoint, ColdStartOptions, ColdStartResult, ColdStartService,
    ReconcileCorpusReport,
};
pub use config::{
    CriterionItem, DEFAULT_JEV_MODEL, DEFAULT_LLM_MODEL, DEFAULT_METHODOLOGY_MD,
    DEFAULT_OPENROUTER_BASE_URL, DEFAULT_TYPESAFE_BASE_URL, Direction, InterestNode,
    InterestsConfig, MAX_BOOKMARKS_HARD_CAP, NO_INTERESTS_ERROR, PendingInterestCandidate,
    ProfileConfig, SecretStore, Settings, StanceItem, WorldviewItem, WritingSample, WritingStyle,
    default_openrouter_base_url, ensure_default_configs, load_interests, load_methodology,
    load_profile, load_settings, save_interests, save_methodology, save_profile, save_settings,
    write_file_atomic,
};
pub use daily_sync::{
    DailySyncCheckpoint, DailySyncService, DailySyncStats, SyncOptions, SyncProgress, SyncTrigger,
};
pub use db::{
    CorpusDocRow, CorpusHit, Database, EntityWeightRow, FeedEnrichmentUpdate, FeedFilter,
    FeedItemRow, FeedbackEventRow, JobRunRow, NewCorpusDoc, NewFeedItem, NewFeedbackEvent,
    NewProfileSuggestion, ProfileSuggestionRow, SourceRow, StudioProjectRow, UpsertOutcome,
};
pub use dedupe::{ClusteredBatch, canonicalize_url, dedupe_and_cluster, text_similarity};
pub use error::{CoreError, Result};
pub use feedback::{
    FeedbackAction, FeedbackResult, FeedbackService, HIGH_GAIN_READ_WIKI_THRESHOLD,
};
pub use jev::{
    JevClient, JevEvaluation, JevInput, JevMode, JevNodeSpec, build_jev_request,
    normalize_five_level_score, passes_jev_gate,
};
pub use llm::{
    ChatMessage, ConcurrencyBackoff, DEFAULT_LLM_INITIAL_CONCURRENCY, LLM_CONCURRENCY_BACKOFF_STEP,
    LlmClient, LlmConcurrencyLimiter, LlmConcurrencyPermit, MIN_LLM_CONCURRENCY,
    extract_json_payload, step_down_llm_concurrency, strip_think_tags,
};
pub use local_ranker::{
    BUNDLED_MODEL_NAME, BUNDLED_MODEL_RESOURCE_SUBPATH, DEFAULT_DAILY_TOP_N, LocalEmbedder,
    LocalRankCandidate, LocalRankResult, LocalSemanticRanker, is_valid_model_dir,
    resolve_bundled_model_dir, tokenize_bilingual,
};
pub use paths::{AppPaths, STORAGE_CONFIG_FILENAME, StorageDirsConfig};
pub use prompts::PromptPair;
pub use ranking::{
    DEFAULT_DECAY_TAU_HOURS, DEFAULT_MMR_LAMBDA, LONG_FORM_DECAY_TAU_HOURS, RankInput,
    RankedFeedItem, compute_freshness, compute_history_score, compute_rank_score,
    cosine_similarity, freshness_tau_hours, mmr_rerank,
};
pub use scheduler::{
    DailyScheduler, SchedulerHandle, daily_time_to_cron, most_recent_slot, needs_catch_up,
    next_run_after, parse_schedule,
};
pub use studio::{
    BlueprintCounterargument, BlueprintReference, BlueprintRequest, BlueprintSection,
    DocStudioService, DocumentBlueprint, StudioExportFormat,
};
pub use wiki::{
    DEFAULT_WIKI_NAME, EMPTY_STANCE_PLACEHOLDER, SECTION_AI_INFERENCE, SECTION_EVOLUTION,
    SECTION_EXT_VIEW, SECTION_FACT, SECTION_MY_STANCE, WIKI_PAGE_TYPES, WIKI_PAGES_SUBDIR,
    WikiCommitReport, WikiEvolveJob, WikiGraphSnapshot, WikiHistoryCommit, WikiPage,
    WikiPageSummary, WikiPatchOperation, WikiPatchPlan, WikiProfileSuggestion, WikiSearchHit,
    WikiSourcePayload, WikiStore, WikiTriggerKind, WikiUpdater,
};
