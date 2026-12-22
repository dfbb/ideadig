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
pub mod gpu;
pub mod jev;
pub mod llm;
pub mod llm_log;
pub mod local_ranker;
pub mod paths;
pub mod prompts;
pub mod ranking;
pub mod scheduler;
pub mod studio;
pub mod translation;
pub mod wiki;

pub use cold_start::{
    BookmarkSyncSummary, ColdStartCheckpoint, ColdStartOptions, ColdStartResult, ColdStartService,
    ReconcileCorpusReport, merge_preserved_interests,
};
pub use config::{
    ALLOWED_SCHEDULE_INTERVAL_MINS, CUSTOM_KEYWORDS_DIRECTION_ID, CUSTOM_KEYWORDS_DIRECTION_NAME,
    CriterionItem, DEFAULT_ACTIVE_SEARCH_INTERVAL_MINS, DEFAULT_ACTIVE_SEARCH_MAX_PER_HOUR,
    DEFAULT_ACTIVE_SEARCH_SCHEDULE_MINS, DEFAULT_ASR_BASE_MODEL, DEFAULT_ASR_MODEL,
    DEFAULT_BOOKMARK_INTERVAL_MINS, DEFAULT_JEV_MODEL, DEFAULT_LLM_BASE_MODEL, DEFAULT_LLM_MODEL,
    DEFAULT_METHODOLOGY_MD, DEFAULT_OPENROUTER_BASE_URL, DEFAULT_RSS_INTERVAL_MINS,
    DEFAULT_TYPESAFE_BASE_URL, Direction, InterestNode, InterestsConfig, MAX_BOOKMARKS_HARD_CAP,
    NO_INTERESTS_ERROR, PendingInterestCandidate, ProfileConfig, SecretStore, Settings, StanceItem,
    WorldviewItem, WritingSample, WritingStyle, default_openrouter_base_url,
    ensure_default_configs, ensure_openrouter_floor_asr_model, ensure_openrouter_floor_model,
    is_openrouter_origin, load_interests, load_methodology, load_profile, load_settings,
    resolve_asr_api_key, resolve_local_asr_api_key, resolve_local_translate_api_key,
    resolve_translate_api_key, same_url_origin, save_interests,
    save_methodology, save_profile, save_settings, update_interests, write_file_atomic,
};
pub use daily_sync::{
    DailySyncCheckpoint, DailySyncService, DailySyncStats, SyncOptions, SyncProgress, SyncTrigger,
};
pub use db::{
    ActiveSearchTitleCandidate, BookmarkTreeEntryRow, ClearFetchedResult, CorpusDocRow, CorpusHit,
    Database, EntityWeightRow, FeedEnrichmentUpdate, FeedFilter, FeedItemRow, FeedbackEventRow,
    JobRunRow, META_INTEREST_INPUTS_DIRTY, NewCorpusDoc, NewFeedItem, NewFeedbackEvent,
    NewProfileSuggestion, ProfileSuggestionRow, RssDirectoryEntryRow, SourceRow, StudioProjectRow,
    UpsertOutcome,
};
pub use dedupe::{ClusteredBatch, canonicalize_url, dedupe_and_cluster, text_similarity};
pub use error::{CoreError, Result};
pub use feedback::{
    FeedbackAction, FeedbackResult, FeedbackService, HIGH_GAIN_READ_WIKI_THRESHOLD,
    PendingWikiFeedback, PreparedFeedback,
};
pub use gpu::{CachedGpuSampler, GpuSampler, sample_local_gpu_utilization_pct};
pub use jev::{
    JevClient, JevEvaluation, JevInput, JevMode, JevNodeSpec, build_jev_request,
    normalize_five_level_score, passes_jev_gate,
};
pub use llm::{
    ChatMessage, ConcurrencyBackoff, DEFAULT_LLM_INITIAL_CONCURRENCY, LLM_CONCURRENCY_BACKOFF_STEP,
    LlmClient, LlmConcurrencyLimiter, LlmConcurrencyPermit, LlmPriority, LocalGpuPriorityLimiter,
    LocalHealthSlot, LocalModelHealthRegistry, MIN_LLM_CONCURRENCY, ModelSlotKind,
    current_llm_priority, extract_json_payload, is_loopback_url, record_total_llm_failure,
    step_down_llm_concurrency, strip_think_tags, take_total_llm_failure, with_llm_priority,
};
pub use local_ranker::{
    ActiveSearchDedupItem, ActiveSearchDedupReport, BUNDLED_MODEL_NAME,
    BUNDLED_MODEL_RESOURCE_SUBPATH, DEFAULT_DAILY_TOP_N, LocalEmbedder, LocalRankCandidate,
    LocalRankResult, LocalSemanticRanker, dedupe_active_search_bm25, is_valid_model_dir,
    resolve_bundled_model_dir, tokenize_bilingual,
};
pub use paths::{AppPaths, STORAGE_CONFIG_FILENAME, StorageDirsConfig};
pub use prompts::PromptPair;
pub use ranking::{
    DEFAULT_DECAY_TAU_HOURS, DEFAULT_MMR_LAMBDA, LONG_FORM_DECAY_TAU_HOURS, RankInput,
    RankedFeedItem, compute_freshness, compute_history_score, compute_rank_score,
    compute_time_decay_multiplier, cosine_similarity, effective_time_decayed_rank_score,
    freshness_tau_hours, mmr_rerank, mmr_rerank_top_k,
};
pub use scheduler::{
    DailyScheduler, INTEREST_REBUILD_COOLDOWN, ORCHESTRATOR_TICK_INTERVAL, OrchestratorActions,
    OrchestratorSnapshot, SLEEP_WAKE_JUMP_THRESHOLD, STARTUP_WAKE_QUIET_DELAY, SchedulerHandle,
    compute_next_scheduled_run, daily_time_to_cron, evaluate_orchestrator_tick, most_recent_slot,
    needs_catch_up, next_run_after, parse_schedule,
};
pub use studio::{
    BlueprintCounterargument, BlueprintReference, BlueprintRequest, BlueprintSection,
    DocStudioService, DocumentBlueprint, StudioExportFormat,
};
pub use translation::{
    ContentTranslator, MAX_AUTO_TRANSLATE_CHARS, MAX_TRANSLATE_CHUNK_CHARS,
    TARGET_TRANSLATE_CHUNK_CHARS, TITLE_TRANSLATE_BATCH_SIZE, TranslatableKind, TranslatedContent,
    can_offer_item_translation, chunk_markdown_for_translation, is_translatable_source,
    needs_title_zh_translation, needs_zh_translation, split_arxiv_references_tail,
};
pub use wiki::{
    DEFAULT_WIKI_NAME, EMPTY_STANCE_PLACEHOLDER, SECTION_AI_INFERENCE, SECTION_EVOLUTION,
    SECTION_EXT_VIEW, SECTION_FACT, SECTION_MY_STANCE, WIKI_PAGE_TYPES, WIKI_PAGES_SUBDIR,
    WikiCommitReport, WikiEvolveJob, WikiGraphSnapshot, WikiHistoryCommit, WikiPage,
    WikiPageSummary, WikiPatchOperation, WikiPatchPlan, WikiProfileSuggestion, WikiSearchHit,
    WikiSourcePayload, WikiStore, WikiTriggerKind, WikiUpdater,
};
