//! Core storage, configuration, deduplication/clustering, LLM clients, prompts,
//! ranking, feedback, LLM Wiki (`llm-wiki-engine` + `git2`), cold-start, daily sync,
//! document studio, and scheduling pipelines for IdeaDig.

pub mod cold_start;
pub mod config;
pub mod content_profile;
pub mod content_tools;
pub mod daily_sync;
pub mod db;
pub mod dedupe;
pub mod error;
pub mod feedback;
pub mod filter_log;
pub mod gpu;
pub mod llm;
pub mod llm_log;
pub mod local_ranker;
pub mod paths;
pub mod prompts;
pub mod ranking;
pub mod scheduler;
pub mod settings_commit;
pub mod studio;
pub mod translation;
pub mod translation_queue;
pub mod wiki;

pub use cold_start::{
    BookmarkSyncSummary, BootstrapReport, ColdStartCheckpoint, ColdStartOptions, ColdStartResult,
    ColdStartService, DiffLineKind, DirectionSkeleton, InterestDomain, InterestNodeSkeleton,
    InterestsSkeleton, PERSONA_EVOLVE_MIN_INTERACTIONS, PendingCandidateSkeleton,
    PersonaEvolutionReport, ReconcileCorpusReport, RssClassifySummary, TextDiffLine, VersionDiff,
    merge_preserved_interests, reconcile_watched_dirs,
};
pub use config::{
    ALL_BOOKMARK_PLATFORMS, ALL_SEARCH_PLATFORMS, ALLOWED_SCHEDULE_INTERVAL_MINS,
    CUSTOM_KEYWORDS_DIRECTION_ID, CUSTOM_KEYWORDS_DIRECTION_NAME,
    CriterionItem, DEFAULT_ACTIVE_SEARCH_INTERVAL_MINS, DEFAULT_ACTIVE_SEARCH_MAX_PER_HOUR,
    DEFAULT_ACTIVE_SEARCH_SCHEDULE_MINS, DEFAULT_ASR_BASE_MODEL, DEFAULT_ASR_MODEL,
    DEFAULT_BOOKMARK_INTERVAL_MINS, DEFAULT_LLM_BASE_MODEL, DEFAULT_LLM_MODEL,
    DEFAULT_METHODOLOGY_MD, DEFAULT_OPENROUTER_BASE_URL, DEFAULT_PREFILTER_MULTIPLIER,
    DEFAULT_RERANK_BUDGET_M, DEFAULT_RSS_INTERVAL_MINS, Direction,
    FeedbackSignalWeights, GlobalRankWeights, InterestNode, InterestsConfig,
    MAX_BOOKMARKS_HARD_CAP, NO_INTERESTS_ERROR, PendingInterestCandidate, ProfileConfig,
    RecommendationConfig, RssSourceConfig, SecretStore, Settings, StanceItem, WorldviewItem,
    WritingSample, WritingStyle, all_urls_share_origin_with, default_openrouter_base_url,
    encode_rss_source_config, ensure_default_configs,
    ensure_openrouter_floor_asr_model, ensure_openrouter_floor_model, is_openrouter_origin,
    load_interests, load_methodology, load_profile, load_settings, normalize_search_platform,
    parse_rss_source_config, resolve_asr_api_key, resolve_local_asr_api_key, same_url_origin,
    save_interests, save_methodology, save_profile,
    save_settings, split_deeplx_urls, update_interests, write_file_atomic,
};
pub use content_profile::{
    ContentProfileBlock, ContentProfileCatalog, ContentProfileCatalogConfig,
    ContentProfileCatalogSnapshot, ContentProfileContent, ContentProfileDefinition,
    ContentProfileEnrichment, ContentProfileOrigin, ContentProfilePolicy, ContentProfileRegistry,
    ContentSampling, LoadedContentProfile, ProfileQuotaRules, ProfileToolRules,
    builtin_default_half_lives, builtin_default_policy, default_block_title, is_valid_profile_id,
    parse_profile_route, read_prompt, resolve_builtin_profiles_dir, select_content,
    validate_definition, validate_profile_route,
};
pub use content_tools::{ToolHit, history_search, parse_duckduckgo_html, web_search};
pub use daily_sync::{
    DailySyncCheckpoint, DailySyncService, DailySyncStats, PipelineCandidate, PipelineInput,
    PipelineStats, RecommenderPipeline, SyncOptions, SyncProgress, SyncTrigger,
};
pub use db::{
    ActiveSearchTitleCandidate, ArticleDeepAnalysisUpdate, ArticleRerankUpdate, ArticleRow,
    ArticleUnderstandingUpdate, BlockRuleRow, BookmarkTreeEntryRow, ClearFetchedResult,
    CorpusDocRow, CorpusHit, DailyMetricsRow, Database, EffectivenessSummary,
    FeedEnrichmentUpdate, FeedFilter, FeedItemRow, FeedbackEventRow, FeedbackItemStateRow,
    FeedbackSignal, FeedbackTransitionResult, HistoryCandidate, InterestPersonaVersionRow,
    JobRunRow, LocalModelStateRow, MAX_RETAINED_VERSION_SNAPSHOTS, META_INTEREST_INPUTS_DIRTY,
    NewArticle, NewCorpusDoc, NewFeedItem, NewFeedbackEvent, NewProfileSuggestion,
    PoolOrderScoreUpdate, ProfileScoringRuleVersionRow, ProfileSuggestionRow, QuotaRow,
    BuiltinSyncOutcome, CUSTOM_TAG_PREFIX, ImportOpmlSummary, ListRssSourcesQuery,
    RssDeleteOutcome, RssDirectoryEntryRow, RssOverrideAction, RssOverview, RssSourceFilter,
    RssSourcePage, RssSourceReason, RssSourceRecord, RssSourceStatus, RssSourceTarget,
    RssTagEffect, RssTagSummary, STARTER_BUNDLE_TAG, SourceRow, StudioProjectRow,
    TARGET_SCHEMA_VERSION, USER_UPLOADED_TAG, UpsertOutcome, clear_legacy_filter_logs,
    rss_url_key,
};
pub use dedupe::{
    ClusteredBatch, DedupeLayer, EVENT_CLUSTER_COSINE_THRESHOLD, EVENT_CLUSTER_WINDOW_HOURS,
    EVENT_EMBEDDING_DIM, EventCluster, ExistingArticleRef, ExistingDuplicateMatch,
    SIMHASH_HAMMING_THRESHOLD, ThreeLayerCandidate, ThreeLayerDedupeReport, canonicalize_url,
    compute_simhash, dedupe_and_cluster, dedupe_and_cluster_three_layer, is_same_event,
    is_simhash_duplicate, simhash_hamming_distance, text_similarity,
};
pub use error::{CoreError, Result};
pub use feedback::{
    BlockRuleKind, ClusterRelatedProjection, EFFECTIVE_READ_DURATION_RATIO,
    EFFECTIVE_READ_SCROLL_THRESHOLD, FeedArticleProjection, FeedPoolAndFeedback, FeedView,
    FeedViewQuery, FeedbackAction, FeedbackResult, FeedbackService, HIGH_GAIN_READ_WIKI_THRESHOLD,
    MIN_EFFECTIVE_READ_SECS, MIN_EXPOSURE_VISIBLE_SECS, PendingWikiFeedback, PoolFeedbackApplied,
    PoolFeedbackEvent, PoolFeedbackOutcome, PreparedFeedback,
};
pub use filter_log::{
    BOOKMARK_FILTER_STAGES, FILTER_LOG_SCHEMA_VERSION, FilterBatchArtifact, FilterLogSession,
    FilterScoreEntry, FilterStage, FilterStepRecord, FilterTrack, ItemFilterLogFile,
    ItemFilterRun, LoadedItemFilterLog, PIPELINE_FILTER_STAGES, ResolvedFilterRun,
    ResolvedFilterStep, clear_track_filter_logs, filter_item_key, load_item_filter_log,
};
pub use gpu::{CachedGpuSampler, GpuSampler, sample_local_gpu_utilization_pct};
pub use llm::{
    AgentFreeRoute, AgentRoutingDecision, AgentTierEndpoint, ChatMessage, ConcurrencyBackoff,
    DEFAULT_LLM_INITIAL_CONCURRENCY, DEGRADED_LLM_NOTICE_KEY, LLM_CONCURRENCY_BACKOFF_STEP,
    LlmClient, LlmConcurrencyLimiter, LlmConcurrencyPermit, LlmPriority, LlmRoutingPlan,
    LocalGpuPriorityLimiter, LocalHealthSlot, LocalModelHealthRegistry, MIN_LLM_CONCURRENCY,
    ModelSlotKind, ResolvedLlmEndpoint, current_llm_priority, extract_json_payload,
    is_loopback_url, record_degraded_llm_notice, record_total_llm_failure,
    step_down_llm_concurrency, strip_think_tags, take_degraded_llm_notice, take_total_llm_failure,
    with_llm_priority,
};
pub use local_ranker::{
    ADAGRAD_FEATURE_DIM, ActiveSearchDedupItem, ActiveSearchDedupReport, ArticleFeatureInput,
    BUNDLED_MODEL_NAME, BUNDLED_MODEL_RESOURCE_SUBPATH, BlinkTextEncoder, DEFAULT_DAILY_TOP_N,
    DEFAULT_MODEL_HALF_LIFE_DAYS, EmbedCacheItem, INTEREST_EMBED_DIM, LocalEmbedder,
    LocalInterestModel, LocalInterestScore, LocalModelRetrainReport, LocalRankCandidate,
    ROCCHIO_LR_BLEND_K, SPARSE_FEATURE_DIM,
    ScoredInterestNode, TextEncoder, UNCLICKED_EXPOSURE_HOURS, build_adagrad_features,
    build_sparse_features, canonical_embedding_hash, dedupe_active_search_bm25, is_valid_model_dir,
    resolve_bundled_model_dir, tokenize_bilingual,
};
pub use paths::{AppPaths, STORAGE_CONFIG_FILENAME, StorageDirsConfig};
pub use prompts::PromptPair;
pub use ranking::{
    DEFAULT_DECAY_HALF_LIFE_DAYS, DEFAULT_DECAY_TAU_HOURS, DEFAULT_MMR_LAMBDA,
    DISLIKE_TOPIC_PENALTY_BASE, DISLIKE_TOPIC_PENALTY_CAP, DISLIKE_TOPIC_PENALTY_HALF_LIFE_DAYS,
    ExistingPoolMember, INFO_GAIN_LLM_WEIGHT, INFO_GAIN_NOVELTY_WEIGHT, LONG_FORM_DECAY_TAU_HOURS,
    OrderedPoolItem, PREFILTER_EXPLORE_WEIGHT, PREFILTER_INTEREST_WEIGHT, PoolOrderItem,
    PoolQuotaPolicy, PoolRejectStage, PoolSelectionCandidate, PoolSelectionDecision,
    PoolSelectionResult, REPEAT_EVENT_CLUSTER_PENALTY,
    RankedFeedItem, SimilarityHistoryRef, TopicPenaltyEvent, UnifiedRankBreakdown,
    UnifiedRankInput, compute_freshness, compute_info_gain,
    compute_max_history_similarity, compute_prefilter_score, compute_quality_10,
    compute_time_decay_multiplier, compute_time_decay_multiplier_hl,
    compute_topic_penalty, compute_unified_rank_score, cosine_similarity,
    effective_time_decayed_rank_score, freshness_tau_hours, is_repeat_event_cluster, mmr_rerank,
    mmr_rerank_top_k, order_pool, select_pool_candidates,
};
pub use scheduler::{
    DailyScheduler, INTEREST_REBUILD_COOLDOWN, ORCHESTRATOR_TICK_INTERVAL, OrchestratorActions,
    OrchestratorSnapshot, SLEEP_WAKE_JUMP_THRESHOLD, STARTUP_WAKE_QUIET_DELAY, SchedulerHandle,
    compute_next_scheduled_run, daily_time_to_cron, evaluate_orchestrator_tick, most_recent_slot,
    needs_catch_up, next_run_after, parse_schedule,
};
pub use settings_commit::{
    PlatformToggleDraft, SettingsChangeSummary, SettingsCommitDraft, SettingsCommitOutcome,
    commit_settings, dedup_dir_paths, normalize_extra_skill_dirs, same_dir_path,
};
pub use studio::{
    BlueprintCounterargument, BlueprintReference, BlueprintRequest, BlueprintSection,
    DocStudioService, DocumentBlueprint, StudioExportFormat,
};
pub use translation::{
    ContentTranslator, ItemTranslationNeed, MAX_AUTO_TRANSLATE_CHARS, MAX_TRANSLATE_CHUNK_CHARS,
    QUEUE_CONSECUTIVE_FAILURE_LIMIT, QueueItemOutcome, TARGET_TRANSLATE_CHUNK_CHARS,
    TITLE_TRANSLATE_BATCH_SIZE, TranslatableKind, TranslatedContent, can_offer_item_translation,
    chunk_markdown_for_translation, is_translatable_source, item_translation_need,
    needs_title_zh_translation, needs_zh_translation, probe_free_translator,
    split_arxiv_references_tail,
};
pub use translation_queue::{
    QUEUE_TITLE_BATCH_MAX, QueueEntry, QueueUnit, RunStats, TierCounts, TranslationQueue,
    TranslationSource, TranslationTier, UnitItemOutcome,
};
pub use wiki::{
    DEFAULT_WIKI_NAME, EMPTY_STANCE_PLACEHOLDER, SECTION_AI_INFERENCE, SECTION_EVOLUTION,
    SECTION_EXT_VIEW, SECTION_FACT, SECTION_MY_STANCE, WIKI_PAGE_TYPES, WIKI_PAGES_SUBDIR,
    WikiCommitReport, WikiConsolidationPlan, WikiEvolveJob, WikiGraphSnapshot, WikiHistoryCommit,
    WikiMergeGroup, WikiMergeReason, WikiPage, WikiPageSummary, WikiPatchOperation, WikiPatchPlan,
    WikiProfileSuggestion, WikiRepairKind, WikiSearchHit, WikiSemanticStatus, WikiSourcePayload,
    WikiStore, WikiStructuralRepair, WikiTriggerKind, WikiUpdater, slug_matches_type, type_dir,
};
