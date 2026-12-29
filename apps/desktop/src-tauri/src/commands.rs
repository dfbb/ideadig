//! Thin Tauri IPC layer delegating directly to C1–C7a deep modules (`ContentProfileCatalog`,
//! `InterestDomain`, `FeedPoolAndFeedback`, and `TaskCoordinator`).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::Utc;
use free_llm::providers::{ProviderTier, builtin_providers};
use free_llm::{ChatMessage as FreeChatMessage, ChatRequest as FreeChatRequest, LlmTaskProfile};
use free_translate::{
    FreeTranslator, LangCode, Priority, Tier1Config, Tier1Mode, Tier2Config, Tier3Config, TierKind,
    TranslateRequest, WaterfallConfig,
};
use ideadig_agent::{AgentMode, ChatTurnRequest, LOCAL_PROVIDER_ID, PiStreamEvent, StudioPptxPhase};
use ideadig_connectors::parse_opml;
use ideadig_core::{
    AppPaths, ArticleRow, BlockRuleKind, BlockRuleRow, BlueprintCounterargument,
    BlueprintReference, BlueprintRequest, BlueprintSection, ContentProfileCatalogConfig,
    ContentProfileCatalogSnapshot, ContentProfilePolicy, CriterionItem,
    DEFAULT_ACTIVE_SEARCH_INTERVAL_MINS, DEFAULT_ACTIVE_SEARCH_MAX_PER_HOUR,
    DEFAULT_ACTIVE_SEARCH_SCHEDULE_MINS, DEFAULT_BOOKMARK_INTERVAL_MINS,
    DEFAULT_LLM_INITIAL_CONCURRENCY, DEFAULT_RSS_INTERVAL_MINS, DailyMetricsRow, DiffLineKind,
    DirectionSkeleton, DocumentBlueprint, EffectivenessSummary, FeedArticleView, FeedView,
    FeedViewQuery, FeedbackSignalWeights, GlobalRankWeights, InterestNodeSkeleton,
    InterestPersonaVersionRow, InterestsSkeleton, LlmClient, LlmConcurrencyLimiter, LocalEmbedder,
    LocalGpuPriorityLimiter, MAX_BOOKMARKS_HARD_CAP, PersonaEvolutionReport, PoolFeedbackEvent,
    ProfileConfig, ProfileQuotaRules, ProfileScoringRuleVersionRow, ProfileToolRules,
    RecommendationConfig, STORAGE_CONFIG_FILENAME, SourceRow, StanceItem, StudioExportFormat,
    StudioProjectRow, SyncTrigger, TranslatableKind, VersionDiff, WikiEvolveJob, WikiSourcePayload,
    WikiTriggerKind, WorldviewItem, WritingSample, WritingStyle, can_offer_item_translation,
    compute_next_scheduled_run, is_translatable_source, load_methodology, load_profile,
    load_settings, needs_zh_translation, normalize_search_platform, same_url_origin,
    save_methodology as core_save_methodology, save_profile as core_save_profile,
    save_settings as core_save_settings, strip_think_tags, write_file_atomic,
};
use ideadig_ingest::parse_file;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use specta::Type;
use specta_typescript::Typescript;
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_dialog::DialogExt;
use tauri_specta::{Builder as SpectaBuilder, collect_commands};
use tracing::warn;
use uuid::Uuid;

use crate::host_event::HostEventMessage;
use crate::i18n::LocaleMode;
use crate::state::{AppState, InterestGenTrigger, PiSessionRecord, StudioPptxMeta};

// ---------------------------------------------------------------------------
// Enums (snake_case parity with types.ts)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum ReadState {
    Unread,
    Read,
    Like,
    Dislike,
    NotInterested,
    Disagree,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum VoteStateDto {
    Like,
    Dislike,
    NotInterested,
    Disagree,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum FeedbackActionDto {
    Like,
    Dislike,
    NotInterested,
    Disagree,
    ClearVote,
    Bookmark,
    Unbookmark,
    Click,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum BlockRuleKindDto {
    Source,
    Topic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum DiffLineKindDto {
    Unchanged,
    Added,
    Removed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum WikiPageType {
    Direction,
    Concept,
    Claim,
    Digest,
    Contradiction,
    Opportunity,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum WikiEdgeRelation {
    Related,
    BuildsOn,
    Supports,
    Contradicts,
    Inspires,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum OutputKind {
    Article,
    Report,
    Speech,
    Ppt,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum DocOutputKind {
    Article,
    Report,
    Speech,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum StudioPptxPhaseDto {
    Outline,
    Build,
    Revise,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum AgentModeKind {
    WikiChat,
    StudioPptx,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum JobKind {
    ColdStart,
    DailySync,
    ActiveSearch,
    BookmarkSync,
    WikiEvolve,
    DocIngest,
    ProfileReconcile,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    Running,
    Succeeded,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum FeedTabFilter {
    Recommended,
    All,
    Unread,
    HighGain,
    Bookmarks,
    ActiveSearch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum CorpusOrigin {
    WatchedDir,
    Uploaded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum CorpusStatus {
    Active,
    SourceMissing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum PiReferenceKind {
    Wiki,
    Corpus,
    Feed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum ExportFormatDto {
    Md,
    Docx,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum ProfileSuggestionKind {
    StanceAdd,
    StanceUpdate,
    CriterionAdd,
    CriterionUpdate,
    WorldviewHint,
    StyleUpdate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum ProfileSuggestionStatus {
    Pending,
    Accepted,
    Dismissed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum InterestNodeOrigin {
    Seed,
    User,
    Discovered,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum ThemeMode {
    Light,
    Dark,
    System,
    CatppuccinMocha,
    CatppuccinLatte,
    TokyoNight,
    TokyoNightDay,
    Dracula,
    GruvboxDark,
    Nord,
    RosePine,
    SolarizedDark,
    SolarizedLight,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type, Default)]
#[serde(rename_all = "snake_case")]
pub enum WidgetFeedMode {
    #[default]
    All,
    Recommended,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum PiChatEventKind {
    Delta,
    Thinking,
    ToolStart,
    ToolEnd,
    Citation,
    EvolutionProposal,
    Done,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum PiCitationKind {
    Wiki,
    Corpus,
    Source,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum StudioEventKind {
    DocDelta,
    DocDone,
    PptxOutline,
    PptxLog,
    PptxDone,
    Error,
}

// ---------------------------------------------------------------------------
// IPC DTOs (strictly u32/i32/f64 for specta-typescript 0.0.16 compatibility)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct AppStatus {
    pub initialized: bool,
    pub interests_ready: bool,
    pub interest_gen_running: bool,
    pub interest_gen_queued: u32,
    pub interest_gen_stage: Option<String>,
    pub data_dir: String,
    pub corpus_count: u32,
    pub wiki_page_count: u32,
    pub unread_feed_count: u32,
    pub syncing: bool,
    pub sync_stage: Option<String>,
    pub sync_progress_pct: Option<u32>,
    pub active_search_running: bool,
    pub active_search_stage: Option<String>,
    pub active_search_progress_pct: Option<u32>,
    pub bookmark_sync_running: bool,
    pub bookmark_sync_stage: Option<String>,
    pub bookmark_sync_progress_pct: Option<u32>,
    #[serde(default)]
    pub persona_evolve_running: bool,
    #[serde(default)]
    pub active_persona_version: Option<i32>,
    #[serde(default)]
    pub effective_interactions_since_persona: u32,
    pub next_scheduled_sync: Option<String>,
    pub last_sync_at: Option<String>,
    pub chrome_bridge_connected: bool,
    #[serde(default)]
    pub diting_running: bool,
    #[serde(default)]
    pub diting_version: Option<String>,
    #[serde(default)]
    pub diting_source: Option<String>,
    #[serde(default)]
    pub extension_connected: bool,
    #[serde(default)]
    pub chrome_unauthenticated_platforms: Vec<String>,
    #[serde(default)]
    pub pending_chrome_disconnect_dialog: bool,
    #[serde(default)]
    pub content_translation: ContentTranslationStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct RunColdStartRequest {
    pub corpus_dirs: Vec<String>,
    pub include_bookmarks: bool,
    pub bookmark_platforms: Vec<String>,
    pub max_bookmarks_per_platform: u32,
    #[serde(default)]
    pub reset_existing: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct ColdStartResultDto {
    pub job_id: String,
    pub ingested_docs: u32,
    pub bookmark_items: u32,
    pub directions_created: u32,
    pub wiki_pages_created: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct TriggerDailySyncRequest {
    pub force: bool,
    #[serde(default)]
    pub platforms: Option<Vec<String>>,
    #[serde(default)]
    pub rss_only: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, Type)]
pub struct TriggerActiveSearchRequest {
    #[serde(default)]
    pub platforms: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct BackgroundTaskStartResult {
    pub job_id: String,
    pub started: bool,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct DailySyncResultDto {
    pub job_id: String,
    pub fetched_total: u32,
    pub clustered_total: u32,
    pub new_bookmarks: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct FeedFilterRequest {
    pub tab: FeedTabFilter,
    #[serde(default)]
    pub date: Option<String>,
    #[serde(default)]
    pub platform: Option<String>,
    #[serde(default)]
    pub feedback: Option<String>,
    #[serde(default)]
    pub unread_only: bool,
    #[serde(default)]
    pub query: Option<String>,
    #[serde(default)]
    pub limit: Option<u32>,
    #[serde(default)]
    pub offset: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct MethodologyNoteDto {
    pub method: String,
    pub insight: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct EnrichmentBlockDto {
    pub id: String,
    pub title: String,
    pub content: String,
    pub source_refs: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct EnrichmentSourceDto {
    pub id: String,
    pub tool: String,
    pub block_id: String,
    pub title: String,
    pub url: String,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct EnrichmentDto {
    pub blocks: Vec<EnrichmentBlockDto>,
    pub sources: Vec<EnrichmentSourceDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct ClusterRelatedArticleDto {
    pub id: String,
    pub title: String,
    pub translated_title: Option<String>,
    pub platform: String,
    #[serde(default)]
    pub source_title: Option<String>,
    pub canonical_url: String,
    pub published_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct FeedItemDto {
    pub id: String,
    pub source_id: String,
    pub external_id: String,
    pub canonical_url: String,
    pub cluster_id: Option<String>,
    #[serde(default)]
    pub cluster_primary_id: Option<String>,
    #[serde(default)]
    pub cluster_related: Vec<ClusterRelatedArticleDto>,
    pub cluster_sources: Vec<String>,
    #[serde(default)]
    pub simhash_hex: Option<String>,
    pub title: String,
    pub translated_title: Option<String>,
    pub author: Option<String>,
    #[serde(default)]
    pub source_title: Option<String>,
    pub platform: String,
    pub published_at: Option<String>,
    pub fetched_at: String,
    pub raw_text: String,
    pub translated_text: Option<String>,
    pub full_text_fetched: bool,
    pub can_translate: bool,
    pub summary_md: String,
    #[serde(default)]
    pub summary_one_liner: Option<String>,
    pub recommend_reason: String,
    pub methodology_notes: Vec<MethodologyNoteDto>,
    #[serde(default)]
    pub topics: Vec<String>,
    #[serde(default)]
    pub keywords: Vec<String>,
    #[serde(default)]
    pub claims: Vec<String>,
    #[serde(default)]
    pub innovation: Option<String>,
    #[serde(default)]
    pub quality_score_10: Option<f64>,
    #[serde(default)]
    pub importance_score_10: Option<f64>,
    #[serde(default)]
    pub originality_score_10: Option<f64>,
    #[serde(default)]
    pub info_gain_score_10: Option<f64>,
    #[serde(default)]
    pub quality_10: Option<f64>,
    #[serde(default)]
    pub score_quality: Option<f64>,
    #[serde(default)]
    pub score_local_interest: Option<f64>,
    #[serde(default)]
    pub score_llm_semantic: Option<f64>,
    #[serde(default)]
    pub score_info_gain: Option<f64>,
    #[serde(default)]
    pub score_explore: Option<f64>,
    #[serde(default)]
    pub score_freshness: Option<f64>,
    #[serde(default)]
    pub score_penalty: Option<f64>,
    pub rank_score: f64,
    pub is_bookmark: bool,
    #[serde(default)]
    pub bookmarked_in_app: bool,
    #[serde(default)]
    pub in_pool: bool,
    pub read_state: ReadState,
    #[serde(default)]
    pub vote_state: Option<VoteStateDto>,
    #[serde(default)]
    pub effective_read: bool,
    #[serde(default)]
    pub dwell_secs: f64,
    #[serde(default)]
    pub scroll_progress: f64,
    #[serde(default)]
    pub exposed_at: Option<String>,
    #[serde(default)]
    pub clicked_at: Option<String>,
    pub is_arxiv: bool,
    pub feed_date: Option<String>,
    #[serde(default)]
    pub widget_clicked: bool,
    #[serde(default)]
    pub profile_id: Option<String>,
    #[serde(default)]
    pub profile_score: Option<f64>,
    #[serde(default)]
    pub profile_reason: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub enrichment: Option<EnrichmentDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GuiFeedReadStateEvent {
    pub item_id: String,
    pub read_state: ReadState,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct RssDirectoryRequest {
    pub date: String,
    #[serde(default)]
    pub query: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct RssDirectoryEntryDto {
    pub id: String,
    pub source_id: Option<String>,
    pub source_title: String,
    pub source_category: Option<String>,
    pub feed_date: String,
    pub title: String,
    pub translated_title: Option<String>,
    pub author: Option<String>,
    pub published_at: Option<String>,
    pub fetched_at: String,
    pub read_state: ReadState,
    pub is_recommended: bool,
    pub url: String,
    #[serde(default)]
    pub widget_clicked: bool,
    #[serde(default)]
    pub rank_score: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct BookmarkTreeRequest {
    #[serde(default)]
    pub query: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct BookmarkTreeEntryDto {
    pub id: String,
    pub platform: String,
    pub title: String,
    pub translated_title: Option<String>,
    pub author: Option<String>,
    pub published_at: Option<String>,
    pub fetched_at: String,
    pub read_state: ReadState,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct GetFeedItemDetailRequest {
    pub item_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct GetItemFilterLogRequest {
    #[serde(default)]
    pub item_id: Option<String>,
    #[serde(default)]
    pub canonical_url: Option<String>,
    #[serde(default)]
    pub platform: Option<String>,
    #[serde(default)]
    pub is_bookmark: Option<bool>,
    #[serde(default)]
    pub feed_date: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct FilterScoreEntryDto {
    pub key: String,
    pub label: String,
    pub value: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct ResolvedFilterStepDto {
    pub stage: String,
    pub stage_label: String,
    pub outcome: String,
    pub algorithm: String,
    pub model: Option<String>,
    pub scores: Vec<FilterScoreEntryDto>,
    pub reason: String,
    pub prompt_system: Option<String>,
    pub prompt_user: Option<String>,
    pub raw_output: Option<String>,
    pub batch_ref: Option<String>,
    pub retried: bool,
    pub batch_error: Option<String>,
    pub duration_ms: Option<u32>,
    pub recorded_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct ResolvedFilterRunDto {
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
    pub steps: Vec<ResolvedFilterStepDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct ItemFilterLogResponse {
    pub found: bool,
    pub log_file_path: Option<String>,
    pub item_title: Option<String>,
    pub canonical_url: Option<String>,
    pub runs: Vec<ResolvedFilterRunDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct ClearFetchedFeedResult {
    pub deleted_items: u32,
    pub reset_rss_sources: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct ClearFetchedActiveSearchResult {
    pub deleted_items: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct RecordExposureRequest {
    pub item_id: String,
    pub visible_secs: f64,
    #[serde(default)]
    pub date: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct RecordExposureResult {
    pub item_id: String,
    pub recorded: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct RecordReadingProgressRequest {
    pub item_id: String,
    pub dwell_secs: f64,
    pub scroll_progress: f64,
    #[serde(default)]
    pub estimated_read_secs: Option<f64>,
    pub window_focused: bool,
    pub page_visible: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct SubmitFeedbackRequest {
    pub item_id: String,
    pub action: FeedbackActionDto,
    #[serde(default)]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct SubmitFeedbackResult {
    pub item_id: String,
    pub recorded: bool,
    pub read_state: ReadState,
    pub vote_state: Option<VoteStateDto>,
    pub bookmarked_in_app: bool,
    pub effective_read: bool,
    pub dwell_secs: f64,
    pub scroll_progress: f64,
    pub model_updated: bool,
    pub reordered: bool,
    pub wiki_enqueued: bool,
    /// Latest authoritative **入选池** order for the item's `feed_date`, returned when reordered.
    #[serde(default)]
    pub pool_order: Option<Vec<FeedItemDto>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct BlockRuleDto {
    pub id: String,
    pub kind: BlockRuleKindDto,
    pub value: String,
    #[serde(default)]
    pub label: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct AddBlockRuleRequest {
    pub kind: BlockRuleKindDto,
    pub value: String,
    #[serde(default)]
    pub label: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct InterestPersonaVersionDto {
    pub version: i32,
    pub content_md: String,
    #[serde(default)]
    pub structured_json: Option<String>,
    pub effective_n_baseline: u32,
    pub trigger_reason: String,
    pub is_active: bool,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct ProfileScoringRuleVersionDto {
    pub profile_id: String,
    pub version: i32,
    pub rules_md: String,
    pub effective_n_baseline: u32,
    pub trigger_reason: String,
    pub is_active: bool,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct TextDiffLineDto {
    pub kind: DiffLineKindDto,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct VersionDiffDto {
    pub from_version: i32,
    pub to_version: i32,
    pub lines: Vec<TextDiffLineDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct PersonaEvolutionResultDto {
    pub persona: InterestPersonaVersionDto,
    pub profile_rules: Vec<ProfileScoringRuleVersionDto>,
    pub effective_n_baseline: u32,
    pub feedback_items_count: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct DailyMetricsDto {
    pub metric_date: String,
    pub pool_size: u32,
    pub exposures: u32,
    pub clicks: u32,
    pub effective_reads: u32,
    pub likes: u32,
    pub dislikes: u32,
    pub not_interested: u32,
    pub disagrees: u32,
    pub bookmarks: u32,
    pub topic_dedup_ratio: f64,
    pub avg_pairwise_cosine_distance: f64,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct EffectivenessSummaryDto {
    pub days: u32,
    pub start_date: String,
    pub end_date: String,
    pub pool_size: u32,
    pub exposures: u32,
    pub clicks: u32,
    pub effective_reads: u32,
    pub likes: u32,
    pub dislikes: u32,
    pub not_interested: u32,
    pub disagrees: u32,
    pub bookmarks: u32,
    pub like_rate: f64,
    pub dislike_rate: f64,
    pub effective_read_rate: f64,
    pub avg_topic_dedup_ratio: f64,
    pub avg_pairwise_cosine_distance: f64,
    pub daily: Vec<DailyMetricsDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct RecommenderEffectivenessResponse {
    pub last_7_days: EffectivenessSummaryDto,
    pub last_30_days: EffectivenessSummaryDto,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct HydrateItemRequest {
    pub item_id: String,
    #[serde(default)]
    pub parse_arxiv_pdf: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct HydrateItemResult {
    pub item_id: String,
    pub full_text: String,
    pub full_text_fetched: bool,
    pub char_count: u32,
    pub translated_title: Option<String>,
    pub translated_text: Option<String>,
    pub can_translate: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct TranslateItemRequest {
    pub item_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct TranslateItemResult {
    pub item_id: String,
    pub translated_title: Option<String>,
    pub translated_text: String,
    pub full_text: String,
    pub full_text_fetched: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum CollectionTaskKind {
    ColdStart,
    RssSync,
    ActiveSearch,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct CancelCollectionTaskRequest {
    pub task: CollectionTaskKind,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct CancelCollectionTaskResult {
    pub task: CollectionTaskKind,
    pub cancelled: bool,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct ClearGeneratedProfileResult {
    pub cleared_watched_docs: u32,
    pub preserved_custom_keywords: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct FeedComment {
    pub id: String,
    pub author: String,
    pub body: String,
    pub score: Option<i32>,
    pub created_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct LoadCommentsRequest {
    pub item_id: String,
    #[serde(default)]
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct WikiSourceRef {
    pub id: String,
    pub kind: String,
    pub title: String,
    pub locator: String,
    pub captured_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct WikiLinkRef {
    pub target: String,
    pub relation: WikiEdgeRelation,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct WikiPageSummaryDto {
    pub id: String,
    pub path: String,
    pub page_type: WikiPageType,
    pub title: String,
    pub directions: Vec<String>,
    pub confidence: f64,
    pub updated_at: String,
    pub source_count: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct WikiPageDetail {
    pub id: String,
    pub path: String,
    pub page_type: WikiPageType,
    pub title: String,
    pub directions: Vec<String>,
    pub confidence: f64,
    pub updated_at: String,
    pub methodologies_applied: Vec<String>,
    pub sources: Vec<WikiSourceRef>,
    pub links: Vec<WikiLinkRef>,
    pub markdown: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, Type)]
pub struct WikiListRequest {
    #[serde(default)]
    pub preview_only: bool,
    #[serde(default)]
    pub limit: Option<u32>,
    #[serde(default)]
    pub page_type: Option<WikiPageType>,
    #[serde(default)]
    pub direction: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct WikiSearchRequest {
    pub query: String,
    #[serde(default)]
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct WikiSearchHitDto {
    pub id: String,
    pub path: String,
    pub page_type: WikiPageType,
    pub title: String,
    pub snippet: String,
    pub score: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, Type)]
pub struct WikiGraphRequest {
    #[serde(default)]
    pub center_id: Option<String>,
    #[serde(default)]
    pub depth: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct WikiGraphNode {
    pub id: String,
    pub title: String,
    pub page_type: WikiPageType,
    pub confidence: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct WikiGraphEdge {
    pub source: String,
    pub target: String,
    pub relation: WikiEdgeRelation,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct WikiGraph {
    pub nodes: Vec<WikiGraphNode>,
    pub edges: Vec<WikiGraphEdge>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, Type)]
pub struct WikiHistoryRequest {
    #[serde(default)]
    pub page_id: Option<String>,
    #[serde(default)]
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct WikiCommitEntry {
    pub oid: String,
    pub short_oid: String,
    pub summary: String,
    pub timestamp: String,
    pub author: String,
    pub files_changed: Vec<String>,
    pub diff: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct CorpusSearchRequest {
    pub query: String,
    #[serde(default)]
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct CorpusHitDto {
    pub id: String,
    pub path: String,
    pub title: String,
    pub format: String,
    pub origin: CorpusOrigin,
    pub snippet: String,
    pub word_count: u32,
    pub status: CorpusStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct UploadPersonalDocRequest {
    pub file_name: String,
    #[serde(default)]
    pub content_text: Option<String>,
    #[serde(default)]
    pub source_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct UploadPersonalDocResult {
    pub doc_id: String,
    pub stored_path: String,
    pub title: String,
    pub word_count: u32,
    pub wiki_enqueued: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct PiSkillSummary {
    pub name: String,
    pub description: String,
    pub source_path: String,
    pub builtin: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct PiSessionMessageDto {
    pub id: String,
    pub role: String,
    pub content: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct PiSessionSummary {
    pub session_id: String,
    pub title: String,
    pub mode: AgentModeKind,
    pub updated_at: String,
    pub message_count: u32,
    pub active_skill: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub messages: Option<Vec<PiSessionMessageDto>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct PiReferenceContext {
    pub kind: PiReferenceKind,
    pub id: String,
    pub title: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct PiSendMessageRequest {
    pub session_id: Option<String>,
    pub mode: AgentModeKind,
    pub message: String,
    #[serde(default)]
    pub references: Vec<PiReferenceContext>,
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub pptx_phase: Option<StudioPptxPhaseDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct PiSendMessageResult {
    pub session_id: String,
    pub turn_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct PiAbortSessionRequest {
    pub session_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct PiConfirmEvolutionRequest {
    pub session_id: String,
    #[serde(default)]
    pub turn_id: Option<String>,
    pub summary_note: String,
    #[serde(default)]
    pub source_refs: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct PiConfirmEvolutionResult {
    pub commit_oid: String,
    pub touched_pages: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct PiRespondApprovalRequest {
    pub request_id: String,
    pub approved: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct BlueprintSectionDto {
    pub id: String,
    pub heading: String,
    pub key_points: Vec<String>,
    pub citations: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct BlueprintRefDto {
    pub id: String,
    pub label: String,
    pub locator: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct DocumentBlueprintDto {
    pub thesis: String,
    pub methodology_lenses: Vec<String>,
    pub sections: Vec<BlueprintSectionDto>,
    pub counter_arguments: Vec<String>,
    pub references: Vec<BlueprintRefDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct SlideOutlineItemDto {
    pub index: u32,
    pub title: String,
    pub core_claim: String,
    pub visual_suggestion: String,
    pub citations: Vec<String>,
    pub speaker_notes: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct StudioProject {
    pub id: String,
    pub topic: String,
    pub output_kind: OutputKind,
    pub pi_session_id: Option<String>,
    pub blueprint: Option<DocumentBlueprintDto>,
    pub draft_md: String,
    pub pptx_phase: Option<StudioPptxPhaseDto>,
    pub pptx_outline: Vec<SlideOutlineItemDto>,
    pub pptx_path: Option<String>,
    pub pptx_slide_summaries: Vec<String>,
    pub last_export_path: Option<String>,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct CreateDocBlueprintRequest {
    pub topic: String,
    pub output_kind: DocOutputKind,
    #[serde(default)]
    pub source_wiki_ids: Vec<String>,
    #[serde(default)]
    pub extra_notes: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct GenerateDocDraftRequest {
    pub project_id: String,
    pub blueprint: DocumentBlueprintDto,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct ExportDocRequest {
    pub project_id: String,
    pub format: ExportFormatDto,
    pub draft_md: String,
    #[serde(default)]
    pub output_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct ExportDocResult {
    pub project_id: String,
    pub format: ExportFormatDto,
    pub output_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct StartPptxRequest {
    pub project_id: Option<String>,
    pub topic: String,
    pub audience: String,
    pub target_slides: u32,
    pub phase: StudioPptxPhaseDto,
    #[serde(default)]
    pub outline: Option<Vec<SlideOutlineItemDto>>,
    #[serde(default)]
    pub revision_prompt: Option<String>,
    #[serde(default)]
    pub skill_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct StartPptxResult {
    pub project_id: String,
    pub session_id: String,
    pub phase: StudioPptxPhaseDto,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct ProfileStance {
    pub id: String,
    pub position: String,
    pub evidence_refs: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct WritingStyleProfile {
    pub tone: String,
    pub structure_preferences: Vec<String>,
    pub ppt_guidelines: String,
    pub excerpts: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct ProfileSuggestionDto {
    pub id: String,
    pub kind: ProfileSuggestionKind,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub detail_json: String,
    pub source_ref: String,
    pub status: ProfileSuggestionStatus,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct ProfileConfigDto {
    pub worldview: Vec<String>,
    pub stances: Vec<ProfileStance>,
    pub criteria: Vec<String>,
    pub writing_style: WritingStyleProfile,
    pub pending_suggestions: Vec<ProfileSuggestionDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct ResolveProfileSuggestionRequest {
    pub suggestion_id: String,
    pub accept: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct InterestNodeDto {
    pub id: String,
    pub name: String,
    pub origin: InterestNodeOrigin,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct InterestDirectionDto {
    pub id: String,
    pub name: String,
    pub description: String,
    pub nodes: Vec<InterestNodeDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct PendingInterestCandidateDto {
    pub id: String,
    pub proposed_name: String,
    pub suggested_direction_id: String,
    pub rationale: String,
    pub source_title: String,
    pub novel_signal: f64,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct InterestsConfigDto {
    pub directions: Vec<InterestDirectionDto>,
    #[serde(default)]
    pub custom_keywords: Vec<InterestNodeDto>,
    pub pending_candidates: Vec<PendingInterestCandidateDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct AcceptInterestCandidateRequest {
    pub candidate_id: String,
    pub accept: bool,
    #[serde(default)]
    pub direction_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct MethodologyDoc {
    pub content_md: String,
    pub updated_at: String,
}

// ---------------------------------------------------------------------------
// Content Profiles (Horizon-compatible)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct ContentProfileRulesDto {
    pub enabled: bool,
    pub min_score: Option<f64>,
    pub decay_half_life_days: f64,
    pub tools_web_search: bool,
    pub tools_history_search: bool,
    pub tools_max_requests: u32,
    pub quota_max_daily_items: Option<u32>,
    pub quota_max_topic_ratio: Option<f64>,
    pub quota_max_per_source: Option<u32>,
}

impl From<ContentProfilePolicy> for ContentProfileRulesDto {
    fn from(r: ContentProfilePolicy) -> Self {
        Self {
            enabled: r.enabled,
            min_score: r.min_score,
            decay_half_life_days: r.decay_half_life_days,
            tools_web_search: r.tools.web_search,
            tools_history_search: r.tools.history_search,
            tools_max_requests: r.tools.max_requests as u32,
            quota_max_daily_items: r
                .quota
                .max_daily_items
                .map(|v| v.min(u32::MAX as usize) as u32),
            quota_max_topic_ratio: r.quota.max_topic_ratio,
            quota_max_per_source: r
                .quota
                .max_per_source
                .map(|v| v.min(u32::MAX as usize) as u32),
        }
    }
}

impl TryFrom<ContentProfileRulesDto> for ContentProfilePolicy {
    type Error = String;

    fn try_from(d: ContentProfileRulesDto) -> Result<Self, Self::Error> {
        let max_requests = u8::try_from(d.tools_max_requests)
            .map_err(|_| "tools_max_requests 超出有效范围（0..=255）".to_owned())?;
        Ok(Self {
            enabled: d.enabled,
            min_score: d.min_score,
            decay_half_life_days: d.decay_half_life_days,
            tools: ProfileToolRules {
                web_search: d.tools_web_search,
                history_search: d.tools_history_search,
                max_requests,
            },
            quota: ProfileQuotaRules {
                max_daily_items: d.quota_max_daily_items.map(|v| v as usize),
                max_topic_ratio: d.quota_max_topic_ratio,
                max_per_source: d.quota_max_per_source.map(|v| v as usize),
            },
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct ContentProfileDto {
    pub id: String,
    pub name: String,
    pub display_name: String,
    #[serde(default)]
    pub display_names: BTreeMap<String, String>,
    pub origin: String,
    pub definition_json: String,
    pub match_md: String,
    pub analysis_md: String,
    pub enrichment_md: String,
    pub rules: ContentProfileRulesDto,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct ContentProfilesStateDto {
    pub default_profile: String,
    pub daily_max_items: u32,
    pub max_topic_ratio: f64,
    pub profiles: Vec<ContentProfileDto>,
    pub load_errors: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct SaveContentProfileRequest {
    pub id: String,
    pub match_md: String,
    pub analysis_md: String,
    pub enrichment_md: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct RssFeedSource {
    pub id: String,
    pub title: String,
    pub xml_url: String,
    pub category: Option<String>,
    pub enabled: bool,
    pub last_sync_at: Option<String>,
    pub last_error: Option<String>,
    #[serde(default)]
    pub profile_route: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct PlatformToggleConfig {
    pub platform: String,
    pub enabled: bool,
    #[serde(default)]
    pub profile_route: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct PlatformBookmarkStat {
    pub platform: String,
    pub fetched_count: u32,
    pub remote_total: Option<u32>,
}

fn default_true_bool() -> bool {
    true
}

fn default_active_search_max_per_hour_u32() -> u32 {
    DEFAULT_ACTIVE_SEARCH_MAX_PER_HOUR
}

fn default_active_search_interval_mins_u32() -> u32 {
    DEFAULT_ACTIVE_SEARCH_INTERVAL_MINS
}

fn default_ui_font_size_f64() -> f64 {
    crate::widget::DEFAULT_UI_FONT_SIZE
}

fn default_widget_font_size_f64() -> f64 {
    crate::widget::DEFAULT_WIDGET_FONT_SIZE
}

fn default_widget_page_interval_secs_u32() -> u32 {
    crate::widget::DEFAULT_WIDGET_PAGE_INTERVAL_SECS
}

fn default_rss_interval_mins_u32() -> u32 {
    DEFAULT_RSS_INTERVAL_MINS
}

fn default_bookmark_interval_mins_u32() -> u32 {
    DEFAULT_BOOKMARK_INTERVAL_MINS
}

fn default_active_search_schedule_mins_u32() -> u32 {
    DEFAULT_ACTIVE_SEARCH_SCHEDULE_MINS
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct UiPrefsDto {
    pub theme: ThemeMode,
    pub locale: LocaleMode,
    pub tray_enabled: bool,
    pub desktop_widget_enabled: bool,
    pub widget_x: Option<f64>,
    pub widget_y: Option<f64>,
    pub widget_width: f64,
    pub widget_height: f64,
    pub ui_font_family: String,
    pub ui_font_size: f64,
    pub widget_font_family: String,
    pub widget_font_size: f64,
    pub widget_feed_mode: WidgetFeedMode,
    pub widget_page_interval_secs: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, Type)]
pub struct UiAppearanceUpdateRequest {
    #[serde(default)]
    pub theme: Option<ThemeMode>,
    #[serde(default)]
    pub locale: Option<LocaleMode>,
    #[serde(default)]
    pub tray_enabled: Option<bool>,
    #[serde(default)]
    pub desktop_widget_enabled: Option<bool>,
    #[serde(default)]
    pub ui_font_family: Option<String>,
    #[serde(default)]
    pub ui_font_size: Option<f64>,
    #[serde(default)]
    pub widget_font_family: Option<String>,
    #[serde(default)]
    pub widget_font_size: Option<f64>,
    #[serde(default)]
    pub widget_feed_mode: Option<WidgetFeedMode>,
    #[serde(default)]
    pub widget_page_interval_secs: Option<u32>,
    #[serde(default)]
    pub reset_widget_bounds: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct ResizeDesktopWidgetRequest {
    pub width: f64,
    pub height: f64,
    pub persist: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct MoveDesktopWidgetRequest {
    pub drag_seq: u32,
    pub dx: f64,
    pub dy: f64,
    pub persist: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct GlobalRankWeightsDto {
    pub quality: f64,
    pub local_interest: f64,
    pub llm_semantic: f64,
    pub info_gain: f64,
    pub exploration: f64,
}

impl Default for GlobalRankWeightsDto {
    fn default() -> Self {
        Self::from(GlobalRankWeights::default())
    }
}

impl From<GlobalRankWeights> for GlobalRankWeightsDto {
    fn from(w: GlobalRankWeights) -> Self {
        Self {
            quality: w.quality,
            local_interest: w.local_interest,
            llm_semantic: w.llm_semantic,
            info_gain: w.info_gain,
            exploration: w.exploration,
        }
    }
}

impl From<GlobalRankWeightsDto> for GlobalRankWeights {
    fn from(w: GlobalRankWeightsDto) -> Self {
        Self {
            quality: w.quality,
            local_interest: w.local_interest,
            llm_semantic: w.llm_semantic,
            info_gain: w.info_gain,
            exploration: w.exploration,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct FeedbackSignalWeightsDto {
    pub like: f64,
    pub favorite: f64,
    pub external_bookmark: f64,
    pub effective_read: f64,
    pub click: f64,
    pub disagree: f64,
    pub dislike: f64,
    pub not_interested: f64,
    pub ignored_impression: f64,
}

impl Default for FeedbackSignalWeightsDto {
    fn default() -> Self {
        Self::from(FeedbackSignalWeights::default())
    }
}

impl From<FeedbackSignalWeights> for FeedbackSignalWeightsDto {
    fn from(w: FeedbackSignalWeights) -> Self {
        Self {
            like: w.like,
            favorite: w.favorite,
            external_bookmark: w.external_bookmark,
            effective_read: w.effective_read,
            click: w.click,
            disagree: w.disagree,
            dislike: w.dislike,
            not_interested: w.not_interested,
            ignored_impression: w.ignored_impression,
        }
    }
}

impl From<FeedbackSignalWeightsDto> for FeedbackSignalWeights {
    fn from(w: FeedbackSignalWeightsDto) -> Self {
        Self {
            like: w.like,
            favorite: w.favorite,
            external_bookmark: w.external_bookmark,
            effective_read: w.effective_read,
            click: w.click,
            disagree: w.disagree,
            dislike: w.dislike,
            not_interested: w.not_interested,
            ignored_impression: w.ignored_impression,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct RecommendationConfigDto {
    #[serde(default)]
    pub prefilter_budget_k: Option<u32>,
    pub rerank_budget_m: u32,
    #[serde(default)]
    pub rank_weights: GlobalRankWeightsDto,
    #[serde(default)]
    pub feedback_weights: FeedbackSignalWeightsDto,
}

impl Default for RecommendationConfigDto {
    fn default() -> Self {
        Self::from(RecommendationConfig::default())
    }
}

impl From<RecommendationConfig> for RecommendationConfigDto {
    fn from(c: RecommendationConfig) -> Self {
        Self {
            prefilter_budget_k: c
                .prefilter_budget_k
                .map(|v| v.min(u32::MAX as usize) as u32),
            rerank_budget_m: c.rerank_budget_m.min(u32::MAX as usize) as u32,
            rank_weights: GlobalRankWeightsDto::from(c.rank_weights),
            feedback_weights: FeedbackSignalWeightsDto::from(c.feedback_weights),
        }
    }
}

impl From<RecommendationConfigDto> for RecommendationConfig {
    fn from(c: RecommendationConfigDto) -> Self {
        Self {
            prefilter_budget_k: c.prefilter_budget_k.map(|v| v as usize),
            rerank_budget_m: c.rerank_budget_m as usize,
            rank_weights: GlobalRankWeights::from(c.rank_weights),
            feedback_weights: FeedbackSignalWeights::from(c.feedback_weights),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct SettingsConfig {
    pub rss_feeds: Vec<RssFeedSource>,
    pub active_search_platforms: Vec<PlatformToggleConfig>,
    #[serde(default = "default_active_search_max_per_hour_u32")]
    pub active_search_max_per_hour: u32,
    #[serde(default = "default_active_search_interval_mins_u32")]
    pub active_search_interval_mins: u32,
    pub bookmark_platforms: Vec<PlatformToggleConfig>,
    #[serde(default)]
    pub bookmark_platform_stats: Vec<PlatformBookmarkStat>,
    pub max_bookmarks_per_platform: u32,
    pub corpus_dirs: Vec<String>,
    pub skill_dirs: Vec<String>,
    pub llm_base_url: String,
    pub llm_model: String,
    pub llm_api_key_configured: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llm_api_key_input: Option<String>,
    pub asr_base_url: String,
    pub asr_model: String,
    pub asr_api_key_configured: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asr_api_key_input: Option<String>,
    #[serde(default)]
    pub local_llm_base_url: String,
    #[serde(default)]
    pub local_llm_model: String,
    #[serde(default)]
    pub local_llm_api_key_configured: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_llm_api_key_input: Option<String>,
    #[serde(default)]
    pub local_llm_available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_llm_last_error: Option<String>,
    #[serde(default)]
    pub local_asr_base_url: String,
    #[serde(default)]
    pub local_asr_model: String,
    #[serde(default)]
    pub local_asr_api_key_configured: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_asr_api_key_input: Option<String>,
    #[serde(default)]
    pub local_asr_available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_asr_last_error: Option<String>,
    #[serde(default = "default_true_bool")]
    pub free_llm_fallback_enabled: bool,
    #[serde(default = "default_true_bool")]
    pub free_llm_auto_discover: bool,
    #[serde(default)]
    pub deeplx_urls: Vec<String>,
    #[serde(default)]
    pub deeplx_token_configured: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deeplx_token_input: Option<String>,
    #[serde(default)]
    pub free_service_health: FreeServiceHealthSummary,
    #[serde(default)]
    pub recommendation: RecommendationConfigDto,
    pub schedule_cron: String,
    pub schedule_time_label: String,
    #[serde(default = "default_rss_interval_mins_u32")]
    pub rss_interval_mins: u32,
    #[serde(default = "default_bookmark_interval_mins_u32")]
    pub bookmark_interval_mins: u32,
    #[serde(default = "default_active_search_schedule_mins_u32")]
    pub active_search_schedule_mins: u32,
    #[serde(default = "default_true_bool")]
    pub diting_auto_update: bool,
    #[serde(default)]
    pub debug_recommendation_log: bool,
    pub tray_enabled: bool,
    pub catch_up_on_start: bool,
    pub theme: ThemeMode,
    #[serde(default)]
    pub desktop_widget_enabled: bool,
    #[serde(default)]
    pub ui_font_family: String,
    #[serde(default = "default_ui_font_size_f64")]
    pub ui_font_size: f64,
    #[serde(default)]
    pub widget_font_family: String,
    #[serde(default = "default_widget_font_size_f64")]
    pub widget_font_size: f64,
    #[serde(default)]
    pub widget_feed_mode: WidgetFeedMode,
    #[serde(default = "default_widget_page_interval_secs_u32")]
    pub widget_page_interval_secs: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct ImportOpmlRequest {
    #[serde(default)]
    pub opml_xml: Option<String>,
    #[serde(default)]
    pub file_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct ImportOpmlResult {
    pub imported_count: u32,
    pub total_feeds: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, Type)]
pub struct TestApiConnectivityRequest {
    #[serde(default)]
    pub target_tier: Option<String>,
    #[serde(default)]
    pub llm_base_url: Option<String>,
    #[serde(default)]
    pub llm_model: Option<String>,
    #[serde(default)]
    pub llm_api_key_input: Option<String>,
    #[serde(default)]
    pub asr_base_url: Option<String>,
    #[serde(default)]
    pub asr_model: Option<String>,
    #[serde(default)]
    pub asr_api_key_input: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct ApiConnectivityResult {
    pub llm_ok: bool,
    pub llm_latency_ms: Option<u32>,
    pub llm_message: String,
    pub asr_ok: bool,
    pub asr_latency_ms: Option<u32>,
    pub asr_message: String,
    pub embedder_ok: bool,
    pub embedder_latency_ms: Option<u32>,
    pub embedder_message: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, Type)]
pub struct FreeServiceHealthSummary {
    pub free_translate_available_count: u32,
    pub free_translate_cooling_count: u32,
    pub deeplx_active: bool,
    pub free_llm_available_count: u32,
    pub free_llm_cooling_count: u32,
    pub free_llm_discovered_count: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, Type)]
pub struct TestFreeServicesRequest {
    #[serde(default)]
    pub deeplx_urls: Option<Vec<String>>,
    #[serde(default)]
    pub deeplx_token_input: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct FreeServicesTestResult {
    pub translate_ok: bool,
    pub translate_latency_ms: Option<u32>,
    pub translate_tier: Option<String>,
    pub translate_provider: Option<String>,
    pub translate_message: String,
    pub llm_ok: bool,
    pub llm_latency_ms: Option<u32>,
    pub llm_tier: Option<String>,
    pub llm_provider: Option<String>,
    pub llm_message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct DiscoverFreeLlmResult {
    pub not_modified: bool,
    pub candidates_found: u32,
    pub probed_count: u32,
    pub active_count: u32,
    pub health: FreeServiceHealthSummary,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct PlatformAuthStatus {
    pub platform: String,
    pub logged_in: bool,
    pub account_hint: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct ChromeBridgeDiagnostics {
    pub connected: bool,
    pub endpoint: String,
    pub extension_version: Option<String>,
    #[serde(default)]
    pub diting_running: bool,
    #[serde(default)]
    pub diting_version: Option<String>,
    #[serde(default)]
    pub diting_source: Option<String>,
    #[serde(default)]
    pub extension_connected: bool,
    #[serde(default = "default_true_bool")]
    pub diting_auto_update: bool,
    pub platforms: Vec<PlatformAuthStatus>,
    pub checked_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct CheckDitingUpdateRequest {
    pub apply: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct DitingUpdateResult {
    pub current_version: Option<String>,
    pub latest_version: Option<String>,
    pub update_available: bool,
    pub applied: bool,
    pub hot_swapped: bool,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct TriggerPlatformLoginRequest {
    pub platform: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct TriggerPlatformLoginResult {
    pub platform: String,
    pub started: bool,
    pub logged_in: bool,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct JobRunRecord {
    pub id: String,
    pub job_kind: JobKind,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub status: JobStatus,
    pub stats_summary: String,
    pub error_summary: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct OpenExternalPathRequest {
    pub target: String,
    #[serde(default)]
    pub reveal_in_folder: Option<bool>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, Type)]
pub struct PickDirectoryRequest {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub default_path: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, Type)]
pub struct SyncBookmarksRequest {
    #[serde(default)]
    pub reset_existing: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct SyncBookmarksResult {
    pub fetched_count: u32,
    pub total_bookmarks: u32,
    pub bridge_connected: bool,
    pub interest_gen_enqueued: bool,
    pub interest_gen_queued_behind_active: bool,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct StorageSubdirectoryEntry {
    pub name: String,
    pub label: String,
    pub description: String,
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct StorageDirectoriesStatus {
    pub bootstrap_config_path: String,
    pub current_path: String,
    pub default_path: String,
    pub is_custom: bool,
    pub requires_restart: bool,
    pub subdirectories: Vec<StorageSubdirectoryEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct UpdateStorageDirectoryRequest {
    #[serde(default)]
    pub new_path: Option<String>,
    pub move_existing_contents: bool,
    #[serde(default)]
    pub restart_if_needed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct UpdateStorageDirectoryResult {
    pub directories: StorageDirectoriesStatus,
    pub app_status: AppStatus,
    pub settings: SettingsConfig,
    pub moved_items_count: u32,
    pub requires_restart: bool,
    pub restarting: bool,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum InterestGenerationEventKind {
    Started,
    Progress,
    Queued,
    Completed,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct InterestGenerationEvent {
    pub kind: InterestGenerationEventKind,
    pub stage: String,
    pub detail: String,
    pub completed: u32,
    pub total: u32,
    pub queued_count: u32,
    pub directions_count: u32,
    pub nodes_count: u32,
    pub interests_ready: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

// ---------------------------------------------------------------------------
// 6 Tauri Event Payloads
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct SyncProgressEvent {
    pub job_id: String,
    pub stage: String,
    pub detail: String,
    pub completed: u32,
    pub total: u32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum ContentTranslationPhase {
    #[default]
    Idle,
    Running,
    Backoff,
    Paused,
    Done,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum TranslationTierDto {
    ActiveSearch,
    RssPool,
    Bookmarks,
    RssRest,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct TranslationTierCounts {
    pub active_search: u32,
    pub rss_pool: u32,
    pub bookmarks: u32,
    pub rss_rest: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct ContentTranslationStatus {
    #[serde(default)]
    pub seq: u32,
    pub phase: ContentTranslationPhase,
    pub run_id: Option<String>,
    pub completed: u32,
    pub total: u32,
    pub succeeded: u32,
    pub failed: u32,
    pub active_tier: Option<TranslationTierDto>,
    pub current_title: Option<String>,
    pub remaining: TranslationTierCounts,
    pub backoff_until: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct ContentTranslationEvent {
    pub stage: String,
    pub detail: String,
    pub level: String,
    pub status: ContentTranslationStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct ContentTranslationActionResult {
    pub accepted: bool,
    pub pending: u32,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct WikiEvolvedEvent {
    pub commit_oid: String,
    pub summary: String,
    pub touched_pages: Vec<String>,
    pub trigger_kind: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct PiCitationDto {
    pub code: String,
    pub title: String,
    pub target_id: String,
    pub kind: PiCitationKind,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct PiChatEvent {
    pub session_id: String,
    pub turn_id: String,
    pub kind: PiChatEventKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_args: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_output: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub citation: Option<PiCitationDto>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proposal_summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct PiApprovalRequestEvent {
    pub request_id: String,
    pub session_id: String,
    pub tool_name: String,
    pub args_preview: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct StudioEvent {
    pub project_id: String,
    pub kind: StudioEventKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outline: Option<Vec<SlideOutlineItemDto>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pptx_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slide_summaries: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct JobErrorEvent {
    pub job_id: String,
    pub job_kind: JobKind,
    pub message: String,
    pub recoverable: bool,
}

// ---------------------------------------------------------------------------
// 41 Frozen Tauri Commands
// ---------------------------------------------------------------------------

pub async fn build_app_status(state: &Arc<AppState>) -> Result<AppStatus, String> {
    let st = Arc::clone(state);
    let (
        paths,
        interests_ready,
        corpus_count,
        wiki_page_count,
        unread_feed_count,
        runtime,
        active_search_runtime,
        bookmark_sync_runtime,
        interest_runtime,
        persona_evolve_running,
        active_persona_version,
        effective_interactions_since_persona,
    ) = tokio::task::spawn_blocking(move || -> Result<_, String> {
        let paths = st.paths();
        let db = st.db();
        let wiki_store = st.wiki_store();
        let interests_ready = st.has_interests_ready();
        let (corpus_count, unread_feed_count) = db.sidebar_counts().map_err(|e| e.to_string())?;
        let wiki_page_count = wiki_store.page_count().map_err(|e| e.to_string())?;
        let runtime = st
            .sync_status
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let active_search_runtime = st
            .active_search_status
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let bookmark_sync_runtime = st
            .bookmark_sync_status
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let interest_runtime = st.interest_gen_runtime();
        let persona_evolve_running = st.task_coordinator().is_persona_evolve_running();
        let active_persona_version = st
            .interest_domain()
            .active_persona()
            .ok()
            .flatten()
            .map(|p| clamp_i64_to_i32(p.version));
        let effective_interactions_since_persona = st
            .interest_domain()
            .effective_interactions_since_active()
            .map(clamp_u64_to_u32)
            .unwrap_or(0);
        Ok((
            paths,
            interests_ready,
            corpus_count,
            wiki_page_count,
            unread_feed_count,
            runtime,
            active_search_runtime,
            bookmark_sync_runtime,
            interest_runtime,
            persona_evolve_running,
            active_persona_version,
            effective_interactions_since_persona,
        ))
    })
    .await
    .map_err(|e| e.to_string())??;

    let bridge = state.social().bridge_status().await;
    let bridge_connected = bridge.connected || bridge.diting_running || bridge.extension_connected;
    if bridge_connected {
        state.mark_chrome_bridge_connected();
    }
    let (snapshot, _snap_settings) = state
        .build_orchestrator_snapshot(Utc::now(), Some(bridge_connected), false)
        .await
        .map_err(|e| e.to_string())?;
    let next_scheduled_sync =
        compute_next_scheduled_run(&snapshot, Some(state.quiet_until_utc()))
            .map(|dt| dt.format("%Y-%m-%d %H:%M UTC").to_string());
    let chrome_alert = state.chrome_alert_snapshot();
    let content_translation = state.translation_snapshot();

    Ok(AppStatus {
        initialized: interests_ready || corpus_count > 0 || wiki_page_count > 0,
        interests_ready,
        interest_gen_running: interest_runtime.running,
        interest_gen_queued: interest_runtime.queued_count,
        interest_gen_stage: interest_runtime.stage,
        data_dir: paths.root.display().to_string(),
        corpus_count,
        wiki_page_count,
        unread_feed_count,
        syncing: runtime.syncing,
        sync_stage: runtime.sync_stage,
        sync_progress_pct: runtime.sync_progress_pct,
        active_search_running: active_search_runtime.syncing,
        active_search_stage: active_search_runtime.sync_stage,
        active_search_progress_pct: active_search_runtime.sync_progress_pct,
        bookmark_sync_running: bookmark_sync_runtime.syncing,
        bookmark_sync_stage: bookmark_sync_runtime.sync_stage,
        bookmark_sync_progress_pct: bookmark_sync_runtime.sync_progress_pct,
        persona_evolve_running,
        active_persona_version,
        effective_interactions_since_persona,
        next_scheduled_sync,
        last_sync_at: runtime.last_sync_at,
        chrome_bridge_connected: bridge_connected,
        diting_running: bridge.diting_running,
        diting_version: bridge.diting_version,
        diting_source: bridge.diting_source.map(diting_source_string),
        extension_connected: bridge.extension_connected,
        chrome_unauthenticated_platforms: chrome_alert.unauthenticated_platforms,
        pending_chrome_disconnect_dialog: chrome_alert.pending_disconnect_dialog,
        content_translation,
    })
}

// 1. get_app_status
#[tauri::command(rename_all = "snake_case")]
pub async fn get_app_status(state: State<'_, Arc<AppState>>) -> Result<AppStatus, String> {
    build_app_status(state.inner()).await
}

// 2. run_cold_start
#[tauri::command(rename_all = "snake_case")]
pub async fn run_cold_start(
    req: RunColdStartRequest,
    _app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<ColdStartResultDto, String> {
    if state.is_storage_migration_running() {
        return Err("存储目录正在切换中，请稍后再执行冷启动".to_owned());
    }
    if req.reset_existing {
        let daily_syncing = state
            .sync_status
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .syncing;
        if daily_syncing
            || state.is_active_search_running()
            || state.interest_gen_runtime().running
            || state.is_bookmark_sync_running()
        {
            return Err(
                "RSS 采集、主动搜索、冷启动或社媒收藏抓取正在进行中，请等待完成后再清空重新冷启动"
                    .to_owned(),
            );
        }
        let (cleared_bm, cleared_docs, _preserved_kw) = state
            .reset_for_cold_start_rerun()
            .await
            .map_err(|e| e.to_string())?;
        state.emit_interest_event(InterestGenerationEvent {
            kind: InterestGenerationEventKind::Progress,
            stage: "corpus_scan".to_owned(),
            detail: format!(
                "已清空 {cleared_bm} 条已抓取社媒收藏、{cleared_docs} 条本地文档缓存、旧个人知识库与历史断点，重新开始分阶段认知冷启动…"
            ),
            completed: 0,
            total: 1,
            queued_count: 0,
            directions_count: 0,
            nodes_count: 0,
            interests_ready: state.has_interests_ready(),
            error: None,
        });
    }
    let dirs: Vec<PathBuf> = dedup_dir_paths(&req.corpus_dirs);
    let paths = state.paths();
    if !dirs.is_empty()
        && let Ok(mut settings) = load_settings(&paths)
    {
        settings.corpus_dirs = dirs.clone();
        let _ = core_save_settings(&paths, &settings);
        state.inner().restart_watcher(dirs.clone());
    }

    let trigger = InterestGenTrigger {
        reason: if req.reset_existing {
            "清空已抓取数据并重新执行认知冷启动".to_owned()
        } else {
            "手动执行认知冷启动与关注点生成".to_owned()
        },
        corpus_dirs: dirs,
        include_bookmarks: req.include_bookmarks,
        bookmark_platforms: req.bookmark_platforms,
        max_bookmarks_per_platform: (req.max_bookmarks_per_platform as usize)
            .clamp(1, MAX_BOOKMARKS_HARD_CAP),
        resume_incomplete: !req.reset_existing,
        auto_chain_collection: false,
        skip_wiki_seed: false,
    };

    let res = state
        .inner()
        .enqueue_interest_generation_and_wait(trigger)
        .await?;

    Ok(ColdStartResultDto {
        job_id: res.job_id,
        ingested_docs: res.docs_ingested as u32,
        bookmark_items: res.bookmarks_ingested as u32,
        directions_created: res.directions_count as u32,
        wiki_pages_created: res.wiki_commits as u32,
    })
}

// 3. trigger_daily_sync
#[tauri::command(rename_all = "snake_case")]
pub async fn trigger_daily_sync(
    req: TriggerDailySyncRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<DailySyncResultDto, String> {
    let job_id = if req.rss_only {
        state.start_rss_sync_background(SyncTrigger::Manual, req.force)?
    } else {
        state
            .start_all_collection_tracks_background(SyncTrigger::Manual, req.force, req.platforms)?
            .into_iter()
            .next()
            .unwrap_or_else(|| format!("sync_{}", Uuid::new_v4().simple()))
    };
    Ok(DailySyncResultDto {
        job_id,
        fetched_total: 0,
        clustered_total: 0,
        new_bookmarks: 0,
    })
}

#[tauri::command(rename_all = "snake_case")]
pub async fn trigger_active_search(
    req: Option<TriggerActiveSearchRequest>,
    state: State<'_, Arc<AppState>>,
) -> Result<BackgroundTaskStartResult, String> {
    let platforms = req.and_then(|r| r.platforms);
    let job_id = state.start_active_search_background(SyncTrigger::Manual, platforms)?;
    Ok(BackgroundTaskStartResult {
        job_id,
        started: true,
        message: crate::i18n::tr(crate::i18n::active_locale(), "shell.activeSearch.started"),
    })
}

fn clamp_u64_to_u32(v: u64) -> u32 {
    v.min(u32::MAX as u64) as u32
}

fn clamp_i64_to_i32(v: i64) -> i32 {
    v.clamp(i32::MIN as i64, i32::MAX as i64) as i32
}

fn parse_vote_state(raw: Option<&str>) -> Option<VoteStateDto> {
    match raw.map(str::trim) {
        Some("like") => Some(VoteStateDto::Like),
        Some("dislike") => Some(VoteStateDto::Dislike),
        Some("not_interested") => Some(VoteStateDto::NotInterested),
        Some("disagree") => Some(VoteStateDto::Disagree),
        _ => None,
    }
}

#[derive(Default)]
struct ParsedArticleFeatures {
    topics: Vec<String>,
    keywords: Vec<String>,
    claims: Vec<String>,
    innovation: Option<String>,
}

fn parse_article_features(raw: Option<&str>) -> ParsedArticleFeatures {
    let Some(text) = raw.filter(|s| !s.trim().is_empty()) else {
        return ParsedArticleFeatures::default();
    };
    let Ok(val) = serde_json::from_str::<Value>(text) else {
        return ParsedArticleFeatures::default();
    };
    let extract_vec = |key: &str| -> Vec<String> {
        val.get(key)
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    };
    let innovation = val
        .get("innovation")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    ParsedArticleFeatures {
        topics: extract_vec("topics"),
        keywords: extract_vec("keywords"),
        claims: extract_vec("claims"),
        innovation,
    }
}

fn build_rss_source_title_map(db: &ideadig_core::Database) -> HashMap<String, String> {
    db.list_sources(Some("rss"))
        .unwrap_or_default()
        .into_iter()
        .filter_map(|s| {
            let title = serde_json::from_str::<Value>(&s.config_json)
                .ok()
                .and_then(|v| {
                    v.get("title")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|t| !t.is_empty())
                        .map(str::to_owned)
                })?;
            Some((s.id, title))
        })
        .collect()
}

fn map_article_to_dto(
    row: ArticleRow,
    bookmarked_in_app: bool,
    cluster_related: Vec<ClusterRelatedArticleDto>,
    rss_source_titles: &HashMap<String, String>,
) -> FeedItemDto {
    let methodology_notes = parse_methodology_notes(row.methodology_notes_json.as_deref());
    let tags = parse_tags_json(row.tags_json.as_deref());
    let enrichment = parse_enrichment_json(row.enrichment_blocks_json.as_deref());
    let features = parse_article_features(row.features_json.as_deref());
    let topics = if !features.topics.is_empty() {
        features.topics
    } else {
        tags.clone()
    };
    let is_arxiv =
        row.platform.eq_ignore_ascii_case("arxiv") || row.canonical_url.contains("arxiv.org");
    let can_translate = can_offer_item_translation(
        &row.platform,
        &row.canonical_url,
        &row.title,
        &row.raw_text,
        row.full_text_fetched,
    );
    let source_title = if row.platform.eq_ignore_ascii_case("rss") {
        row.source_id
            .as_deref()
            .and_then(|id| rss_source_titles.get(id).cloned())
    } else {
        None
    };
    let mut cluster_sources = Vec::new();
    let mut seen_sources = HashSet::new();
    let primary_label = source_title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(row.platform.as_str());
    if !primary_label.is_empty() && seen_sources.insert(primary_label.to_ascii_lowercase()) {
        cluster_sources.push(primary_label.to_owned());
    }
    for rel in &cluster_related {
        let label = rel
            .source_title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(rel.platform.as_str());
        if !label.is_empty() && seen_sources.insert(label.to_ascii_lowercase()) {
            cluster_sources.push(label.to_owned());
        }
    }
    let vote_state = parse_vote_state(row.vote_state.as_deref());

    FeedItemDto {
        id: row.id,
        source_id: row.source_id.unwrap_or_default(),
        external_id: row.external_id,
        canonical_url: row.canonical_url,
        cluster_id: row.cluster_id,
        cluster_primary_id: row.cluster_primary_id,
        cluster_related,
        cluster_sources,
        simhash_hex: row.simhash.map(|s| format!("{s:016x}")),
        title: row.title,
        translated_title: row.translated_title,
        author: row.author,
        source_title,
        platform: row.platform,
        published_at: row.published_at,
        fetched_at: row.fetched_at,
        raw_text: row.raw_text,
        translated_text: row.translated_text,
        full_text_fetched: row.full_text_fetched,
        can_translate,
        summary_md: row.summary_md.unwrap_or_default(),
        summary_one_liner: row.summary_one_liner,
        recommend_reason: row.recommend_reason.unwrap_or_default(),
        methodology_notes,
        topics,
        keywords: features.keywords,
        claims: features.claims,
        innovation: features.innovation,
        quality_score_10: row.quality_score_10,
        importance_score_10: row.importance_score_10,
        originality_score_10: row.originality_score_10,
        info_gain_score_10: row.info_gain_score_10,
        quality_10: row.quality_10,
        score_quality: row.score_quality,
        score_local_interest: row.score_local_interest,
        score_llm_semantic: row.score_llm_semantic,
        score_info_gain: row.score_info_gain,
        score_explore: row.score_explore,
        score_freshness: row.score_freshness,
        score_penalty: row.score_penalty,
        rank_score: row.rank_score,
        is_bookmark: row.is_bookmark,
        bookmarked_in_app,
        in_pool: row.in_pool,
        read_state: parse_read_state(&row.read_state),
        vote_state,
        effective_read: row.effective_read,
        dwell_secs: row.dwell_secs,
        scroll_progress: row.scroll_progress,
        exposed_at: row.exposed_at,
        clicked_at: row.clicked_at,
        is_arxiv,
        feed_date: row.feed_date,
        widget_clicked: row.widget_clicked,
        profile_id: row.profile_id,
        profile_score: row.profile_score,
        profile_reason: row.profile_reason.unwrap_or_default(),
        tags,
        enrichment,
    }
}

fn build_cluster_related_dtos(
    related_rows: &[ArticleRow],
    exclude_id: &str,
    rss_source_titles: &HashMap<String, String>,
) -> Vec<ClusterRelatedArticleDto> {
    related_rows
        .iter()
        .filter(|r| r.id != exclude_id)
        .map(|r| {
            let source_title = if r.platform.eq_ignore_ascii_case("rss") {
                r.source_id
                    .as_deref()
                    .and_then(|id| rss_source_titles.get(id).cloned())
            } else {
                None
            };
            ClusterRelatedArticleDto {
                id: r.id.clone(),
                title: r.title.clone(),
                translated_title: r.translated_title.clone(),
                platform: r.platform.clone(),
                source_title,
                canonical_url: r.canonical_url.clone(),
                published_at: r.published_at.clone(),
            }
        })
        .collect()
}

fn map_view_list_to_dtos(
    db: &ideadig_core::Database,
    views: Vec<FeedArticleView>,
) -> Vec<FeedItemDto> {
    let resolved: Vec<(ArticleRow, bool)> = views
        .into_iter()
        .filter_map(|v| {
            let row = db.get_article(&v.id).ok().flatten()?;
            Some((row, v.bookmarked_in_app))
        })
        .collect();
    let mut related_by_primary: HashMap<String, Vec<ArticleRow>> = HashMap::new();
    for (row, _) in &resolved {
        let primary_id = row.cluster_primary_id.as_deref().unwrap_or(row.id.as_str());
        if !related_by_primary.contains_key(primary_id) {
            let rels = db
                .list_cluster_related_articles(primary_id)
                .unwrap_or_default();
            related_by_primary.insert(primary_id.to_owned(), rels);
        }
    }
    let need_rss_titles = resolved
        .iter()
        .any(|(r, _)| r.platform.eq_ignore_ascii_case("rss"))
        || related_by_primary
            .values()
            .flatten()
            .any(|r| r.platform.eq_ignore_ascii_case("rss"));
    let rss_source_titles = if need_rss_titles {
        build_rss_source_title_map(db)
    } else {
        HashMap::new()
    };
    resolved
        .into_iter()
        .map(|(row, bookmarked_in_app)| {
            let primary_id = row.cluster_primary_id.as_deref().unwrap_or(row.id.as_str());
            let cluster_related = related_by_primary
                .get(primary_id)
                .map(|rows| build_cluster_related_dtos(rows, &row.id, &rss_source_titles))
                .unwrap_or_default();
            map_article_to_dto(row, bookmarked_in_app, cluster_related, &rss_source_titles)
        })
        .collect()
}

fn query_pool_dtos_for_date(state: &AppState, feed_date: Option<&str>) -> Result<Vec<FeedItemDto>, String> {
    let query = FeedViewQuery {
        view: FeedView::Recommended,
        feed_date: feed_date
            .map(str::trim)
            .filter(|d| !d.is_empty())
            .map(str::to_owned),
        limit: 200,
        ..Default::default()
    };
    let views = state.feed_pool().query(&query).map_err(|e| e.to_string())?;
    Ok(map_view_list_to_dtos(&state.db(), views))
}

/// Queries authoritative feed views strictly through `FeedPoolAndFeedback::query_view`.
pub async fn query_feed_items(
    state: &Arc<AppState>,
    filter: FeedFilterRequest,
) -> Result<Vec<FeedItemDto>, String> {
    let state = Arc::clone(state);
    tokio::task::spawn_blocking(move || {
        let feed_date = filter
            .date
            .as_deref()
            .map(str::trim)
            .filter(|d| !d.is_empty())
            .map(str::to_owned);
        let view = match filter.tab {
            FeedTabFilter::Recommended | FeedTabFilter::Unread => FeedView::Recommended,
            FeedTabFilter::All => {
                if feed_date.is_some() {
                    FeedView::AllRss
                } else {
                    FeedView::AllNonBookmark
                }
            }
            FeedTabFilter::HighGain => FeedView::HighGain,
            FeedTabFilter::Bookmarks => FeedView::Bookmarks,
            FeedTabFilter::ActiveSearch => FeedView::ActiveSearch,
        };
        let query = FeedViewQuery {
            view,
            feed_date,
            platform: filter.platform,
            feedback: filter.feedback,
            unread_only: filter.unread_only || filter.tab == FeedTabFilter::Unread,
            search_query: filter.query,
            limit: filter.limit.unwrap_or(100) as usize,
            offset: filter.offset.unwrap_or(0) as usize,
        };
        let views = state.feed_pool().query(&query).map_err(|e| e.to_string())?;
        Ok(map_view_list_to_dtos(&state.db(), views))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command(rename_all = "snake_case")]
pub async fn list_feed(
    filter: FeedFilterRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<Vec<FeedItemDto>, String> {
    query_feed_items(state.inner(), filter).await
}

fn build_submit_feedback_result(
    state: &AppState,
    outcome: ideadig_core::PoolFeedbackOutcome,
) -> Result<SubmitFeedbackResult, String> {
    let fb_state = state
        .db()
        .get_feedback_item_state(&outcome.item_id)
        .map_err(|e| e.to_string())?;
    let article = state
        .db()
        .get_article(&outcome.item_id)
        .map_err(|e| e.to_string())?;
    let pool_order = if outcome.reordered {
        let feed_date = article.as_ref().and_then(|a| a.feed_date.as_deref());
        Some(query_pool_dtos_for_date(state, feed_date)?)
    } else {
        None
    };
    Ok(SubmitFeedbackResult {
        item_id: outcome.item_id,
        recorded: outcome.recorded,
        read_state: parse_read_state(&outcome.read_state),
        vote_state: parse_vote_state(outcome.vote_state.as_deref()),
        bookmarked_in_app: fb_state.as_ref().is_some_and(|s| s.bookmarked_in_app),
        effective_read: outcome.effective_read,
        dwell_secs: fb_state.as_ref().map_or(0.0, |s| s.dwell_secs),
        scroll_progress: fb_state.as_ref().map_or(0.0, |s| s.scroll_progress),
        model_updated: outcome.model_updated,
        reordered: outcome.reordered,
        wiki_enqueued: outcome.pending_wiki.is_some(),
        pool_order,
    })
}

/// Applies a single `PoolFeedbackEvent`, spawns any async Wiki update, and returns the
/// latest authoritative **入选池** order whenever the unread pool is reordered.
pub async fn apply_pool_feedback(
    state: &Arc<AppState>,
    item_id: String,
    event: PoolFeedbackEvent,
) -> Result<SubmitFeedbackResult, String> {
    let st_record = Arc::clone(state);
    let item_for_record = item_id.clone();
    let (outcome, result) = tokio::task::spawn_blocking(move || -> Result<_, String> {
        let now = Utc::now();
        let pool_date = st_record
            .db()
            .get_article(&item_for_record)
            .ok()
            .flatten()
            .and_then(|a| a.feed_date);
        let outcome = st_record
            .feed_pool()
            .record_feedback(&item_for_record, event, now, pool_date.as_deref())
            .map_err(|e| e.to_string())?;
        let res = build_submit_feedback_result(&st_record, outcome.clone())?;
        Ok((outcome, res))
    })
    .await
    .map_err(|e| e.to_string())??;

    if let Some(pending) = outcome.pending_wiki {
        let feed_pool = state.feed_pool();
        let host_event = state.host_event();
        let trigger_label = pending.job.trigger_kind.as_str().to_owned();
        tokio::spawn(async move {
            match feed_pool.run_pending_wiki(pending).await {
                Ok(report) => {
                    host_event.emit(HostEventMessage::WikiEvolved {
                        commit_oid: report.commit_hash,
                        summary: report.commit_summary,
                        touched_pages: report.touched_slugs,
                        trigger_kind: trigger_label,
                    });
                }
                Err(err) => {
                    warn!("background WikiUpdater evolution after feedback failed: {err}");
                }
            }
        });
    }

    Ok(result)
}

#[tauri::command(rename_all = "snake_case")]
pub async fn record_feed_exposure(
    req: RecordExposureRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<RecordExposureResult, String> {
    let res = apply_pool_feedback(
        state.inner(),
        req.item_id,
        PoolFeedbackEvent::Exposure {
            date: req.date,
            visible_secs: req.visible_secs,
        },
    )
    .await?;
    Ok(RecordExposureResult {
        item_id: res.item_id,
        recorded: res.recorded,
    })
}

#[tauri::command(rename_all = "snake_case")]
pub async fn record_widget_click(
    item_id: String,
    state: State<'_, Arc<AppState>>,
) -> Result<bool, String> {
    let res = apply_pool_feedback(state.inner(), item_id, PoolFeedbackEvent::WidgetClick).await?;
    Ok(res.recorded)
}

#[tauri::command(rename_all = "snake_case")]
pub async fn record_reading_progress(
    req: RecordReadingProgressRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<SubmitFeedbackResult, String> {
    apply_pool_feedback(
        state.inner(),
        req.item_id,
        PoolFeedbackEvent::ReadingProgress {
            dwell_secs: req.dwell_secs,
            scroll_progress: req.scroll_progress,
            estimated_read_secs: req.estimated_read_secs,
            window_focused: req.window_focused,
            page_visible: req.page_visible,
        },
    )
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn submit_feedback(
    req: SubmitFeedbackRequest,
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<SubmitFeedbackResult, String> {
    let note = req.note;
    let event = match req.action {
        FeedbackActionDto::Like => PoolFeedbackEvent::Like { note },
        FeedbackActionDto::Dislike => PoolFeedbackEvent::Dislike { note },
        FeedbackActionDto::NotInterested => PoolFeedbackEvent::NotInterested { note },
        FeedbackActionDto::Disagree => PoolFeedbackEvent::Disagree { note },
        FeedbackActionDto::ClearVote => PoolFeedbackEvent::ClearVote,
        FeedbackActionDto::Bookmark => PoolFeedbackEvent::Bookmark,
        FeedbackActionDto::Unbookmark => PoolFeedbackEvent::Unbookmark,
        FeedbackActionDto::Click => PoolFeedbackEvent::Click,
    };
    let result = apply_pool_feedback(state.inner(), req.item_id, event).await?;
    let _ = app.emit_to(
        crate::widget::WIDGET_WINDOW_LABEL,
        "gui_feed_read_state",
        GuiFeedReadStateEvent {
            item_id: result.item_id.clone(),
            read_state: result.read_state,
        },
    );
    Ok(result)
}

fn block_rule_kind_to_core(kind: BlockRuleKindDto) -> BlockRuleKind {
    match kind {
        BlockRuleKindDto::Source => BlockRuleKind::Source,
        BlockRuleKindDto::Topic => BlockRuleKind::Topic,
    }
}

fn block_rule_row_to_dto(row: BlockRuleRow) -> BlockRuleDto {
    let kind = if row.kind.eq_ignore_ascii_case("topic") {
        BlockRuleKindDto::Topic
    } else {
        BlockRuleKindDto::Source
    };
    BlockRuleDto {
        id: row.id,
        kind,
        value: row.value,
        label: row.label,
        created_at: row.created_at,
    }
}

#[tauri::command(rename_all = "snake_case")]
pub async fn list_block_rules(
    kind: Option<BlockRuleKindDto>,
    state: State<'_, Arc<AppState>>,
) -> Result<Vec<BlockRuleDto>, String> {
    let db = state.db();
    tokio::task::spawn_blocking(move || {
        ideadig_core::FeedPoolAndFeedback::list_block_rules(
            &db,
            kind.map(block_rule_kind_to_core),
        )
        .map(|rows| rows.into_iter().map(block_rule_row_to_dto).collect())
        .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command(rename_all = "snake_case")]
pub async fn add_block_rule(
    req: AddBlockRuleRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<BlockRuleDto, String> {
    let db = state.db();
    tokio::task::spawn_blocking(move || {
        ideadig_core::FeedPoolAndFeedback::add_block_rule(
            &db,
            block_rule_kind_to_core(req.kind),
            &req.value,
            req.label.as_deref(),
        )
        .map(block_rule_row_to_dto)
        .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command(rename_all = "snake_case")]
pub async fn remove_block_rule(
    id: String,
    state: State<'_, Arc<AppState>>,
) -> Result<bool, String> {
    let db = state.db();
    tokio::task::spawn_blocking(move || {
        ideadig_core::FeedPoolAndFeedback::remove_block_rule(&db, &id)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

pub async fn hydrate_feed_item(
    state: &Arc<AppState>,
    req: HydrateItemRequest,
) -> Result<HydrateItemResult, String> {
    let db = state.db();
    let item = db
        .get_feed_item(&req.item_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("Feed item '{}' not found", req.item_id))?;

    let full_text = if req.parse_arxiv_pdf.unwrap_or(false)
        && item.canonical_url.contains("arxiv.org")
    {
        fetch_and_parse_arxiv_pdf(&state.paths().cache_dir(), &item.canonical_url).await?
    } else {
        state
            .social()
            .hydrate_full_text(&item.canonical_url, &item.platform)
            .await
            .map_err(|e| e.to_string())?
    };

    let (translated_title, translated_text) = if !full_text.trim().is_empty() {
        db.update_feed_item_full_text(&item.id, &full_text)
            .map_err(|e| e.to_string())?;
        let maybe_kind = is_translatable_source(&item.platform, &item.canonical_url).or_else(|| {
            item.platform
                .eq_ignore_ascii_case("rss")
                .then_some(TranslatableKind::General)
        });
        if let Some(kind) = maybe_kind
            && needs_zh_translation(&item.title, &full_text)
        {
            let translator = state.content_translator().map_err(|e| e.to_string())?;
            match translator.translate_item(kind, &item.title, &full_text).await {
                Ok(tr) => match db.update_feed_item_translation(
                    &item.id,
                    &full_text,
                    tr.translated_title.as_deref(),
                    &tr.translated_text,
                ) {
                    Ok(true) => (tr.translated_title, Some(tr.translated_text)),
                    Ok(false) => {
                        warn!(
                            item_id = %item.id,
                            "discarded stale post-hydrate translation because raw_text changed concurrently"
                        );
                        (item.translated_title, None)
                    }
                    Err(err) => {
                        warn!(item_id = %item.id, "failed to persist translation after hydrate: {err}");
                        (item.translated_title, None)
                    }
                },
                Err(err) => {
                    warn!(item_id = %item.id, "auto-translation after hydrate failed: {err}");
                    (
                        item.translated_title,
                        if full_text == item.raw_text {
                            item.translated_text
                        } else {
                            None
                        },
                    )
                }
            }
        } else if full_text == item.raw_text {
            (item.translated_title, item.translated_text)
        } else {
            (item.translated_title, None)
        }
    } else {
        (item.translated_title, item.translated_text)
    };

    let final_text = if full_text.trim().is_empty() {
        item.raw_text
    } else {
        full_text
    };
    let char_count = final_text.chars().count() as u32;
    let can_translate = can_offer_item_translation(
        &item.platform,
        &item.canonical_url,
        &item.title,
        &final_text,
        true,
    );

    Ok(HydrateItemResult {
        item_id: item.id,
        full_text: final_text,
        full_text_fetched: true,
        char_count,
        translated_title,
        translated_text,
        can_translate,
    })
}

// 6. hydrate_item
#[tauri::command(rename_all = "snake_case")]
pub async fn hydrate_item(
    req: HydrateItemRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<HydrateItemResult, String> {
    hydrate_feed_item(state.inner(), req).await
}

// 7. load_comments
#[tauri::command(rename_all = "snake_case")]
pub async fn load_comments(
    req: LoadCommentsRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<Vec<FeedComment>, String> {
    let item = state
        .db()
        .get_feed_item(&req.item_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("Feed item '{}' not found", req.item_id))?;

    let limit = req.limit.unwrap_or(20).clamp(1, 100) as usize;
    let comments = state
        .social()
        .fetch_comments(&item.canonical_url, &item.platform, limit)
        .await
        .map_err(|e| e.to_string())?;

    Ok(comments
        .into_iter()
        .enumerate()
        .map(|(idx, c)| FeedComment {
            id: c.id.unwrap_or_else(|| format!("c-{}", idx + 1)),
            author: c.author.unwrap_or_else(|| "匿名用户".to_owned()),
            body: c.content,
            score: c.likes.map(|n| n.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32),
            created_at: c.published_at,
        })
        .collect())
}

// 8. wiki_list
#[tauri::command(rename_all = "snake_case")]
pub async fn wiki_list(
    req: WikiListRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<Vec<WikiPageSummaryDto>, String> {
    list_wiki_pages(state.inner(), req).await
}

pub async fn list_wiki_pages(
    state: &Arc<AppState>,
    req: WikiListRequest,
) -> Result<Vec<WikiPageSummaryDto>, String> {
    let state = Arc::clone(state);
    tokio::task::spawn_blocking(move || {
        let wiki_store = state.wiki_store();
        let type_str = req.page_type.map(wiki_page_type_str);
        let limit = req.limit.unwrap_or(500).min(wiki_store.page_count().map_err(|e| e.to_string())?);
        if limit == 0 {
            return Ok(Vec::new());
        }
        let listed = wiki_store
            .list(type_str, 1, limit as usize)
            .map_err(|e| e.to_string())?;

        let dir_filter = req
            .direction
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let mut out = Vec::with_capacity(listed.len());
        for summary in listed {
            // 目录只用索引字段。按方向筛选或读取完整元数据时才打开 Markdown。
            let detail = if req.preview_only && dir_filter.is_none() {
                None
            } else {
                wiki_store.read(&summary.slug).ok()
            };
            let (directions, updated_at, source_count) = if let Some(ref page) = detail {
                (
                    extract_string_list(&page.frontmatter, "directions"),
                    extract_string(&page.frontmatter, "updated_at").unwrap_or_default(),
                    extract_sources(&page.frontmatter).len() as u32,
                )
            } else {
                (Vec::new(), String::new(), 0)
            };

            if let Some(dir) = dir_filter
                && !directions.iter().any(|d| d.eq_ignore_ascii_case(dir) || d.contains(dir))
            {
                continue;
            }

            out.push(WikiPageSummaryDto {
                id: summary.slug.clone(),
                path: format!("{}.md", summary.slug),
                page_type: parse_wiki_page_type(&summary.page_type),
                title: summary.title,
                directions,
                confidence: f64::from(summary.confidence),
                updated_at,
                source_count,
            });
        }

        Ok(out)
    })
    .await
    .map_err(|e| e.to_string())?
}

// 9. wiki_read
#[tauri::command(rename_all = "snake_case")]
pub async fn wiki_read(
    page_id: String,
    state: State<'_, Arc<AppState>>,
) -> Result<WikiPageDetail, String> {
    let state = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || {
        let page = state
            .wiki_store()
            .read(&page_id)
            .map_err(|e| e.to_string())?;
        let fm = &page.frontmatter;
        let confidence = fm
            .get("confidence")
            .and_then(Value::as_f64)
            .unwrap_or(0.75);

        Ok(WikiPageDetail {
            id: page.slug.clone(),
            path: format!("{}.md", page.slug),
            page_type: parse_wiki_page_type(&page.page_type),
            title: page.title,
            directions: extract_string_list(fm, "directions"),
            confidence,
            updated_at: extract_string(fm, "updated_at").unwrap_or_default(),
            methodologies_applied: extract_string_list(fm, "methodologies_applied"),
            sources: extract_sources(fm),
            links: extract_links(fm),
            markdown: page.body_md,
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

// 10. wiki_search
#[tauri::command(rename_all = "snake_case")]
pub async fn wiki_search(
    req: WikiSearchRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<Vec<WikiSearchHitDto>, String> {
    let state = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || {
        let wiki_store = state.wiki_store();
        let limit = req.limit.unwrap_or(12).clamp(1, 50) as usize;
        let hits = wiki_store
            .search(&req.query, None, limit)
            .map_err(|e| e.to_string())?;

        Ok(hits
            .into_iter()
            .map(|h| {
                let page_type = wiki_store
                    .read(&h.slug)
                    .map(|p| parse_wiki_page_type(&p.page_type))
                    .unwrap_or(WikiPageType::Digest);
                WikiSearchHitDto {
                    id: h.slug.clone(),
                    path: format!("{}.md", h.slug),
                    page_type,
                    title: h.title,
                    snippet: h.excerpt.unwrap_or_default(),
                    score: f64::from(h.score),
                }
            })
            .collect())
    })
    .await
    .map_err(|e| e.to_string())?
}

// 11. wiki_graph
#[tauri::command(rename_all = "snake_case")]
pub async fn wiki_graph(
    req: WikiGraphRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<WikiGraph, String> {
    let state = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || {
        let wiki_store = state.wiki_store();
        let root = req
            .center_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let depth = req.depth.map(|d| (d as usize).clamp(1, 3));
        let snap = wiki_store
            .graph(root, depth)
            .map_err(|e| e.to_string())?;

        let mut nodes: Vec<WikiGraphNode> = Vec::new();
        let mut edges: Vec<WikiGraphEdge> = Vec::new();

        if let Some(arr) = snap.graph.get("nodes").and_then(Value::as_array) {
            for n in arr {
                let id = n
                    .get("slug")
                    .or_else(|| n.get("id"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                if id.is_empty() {
                    continue;
                }
                let title = n
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or(&id)
                    .to_owned();
                let page_type = n
                    .get("type")
                    .or_else(|| n.get("page_type"))
                    .and_then(Value::as_str)
                    .map(parse_wiki_page_type)
                    .unwrap_or(WikiPageType::Concept);
                let confidence = n.get("confidence").and_then(Value::as_f64);
                nodes.push(WikiGraphNode {
                    id,
                    title,
                    page_type,
                    confidence,
                });
            }
        }

        if let Some(arr) = snap.graph.get("edges").and_then(Value::as_array) {
            for e in arr {
                let source = e
                    .get("source")
                    .or_else(|| e.get("from"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let target = e
                    .get("target")
                    .or_else(|| e.get("to"))
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                if source.is_empty() || target.is_empty() {
                    continue;
                }
                let relation = e
                    .get("relation")
                    .or_else(|| e.get("label"))
                    .and_then(Value::as_str)
                    .map(parse_wiki_edge_relation)
                    .unwrap_or(WikiEdgeRelation::Related);
                edges.push(WikiGraphEdge {
                    source,
                    target,
                    relation,
                });
            }
        }

        // Fallback: if graph JSON used a different schema or was empty, synthesize from wiki pages.
        if nodes.is_empty() && root.is_none()
            && let Ok(pages) = wiki_store.list(None, 1, 200)
        {
            for p in pages {
                nodes.push(WikiGraphNode {
                    id: p.slug.clone(),
                    title: p.title,
                    page_type: parse_wiki_page_type(&p.page_type),
                    confidence: Some(f64::from(p.confidence)),
                });
                if let Ok(detail) = wiki_store.read(&p.slug) {
                    for link in extract_links(&detail.frontmatter) {
                        edges.push(WikiGraphEdge {
                            source: p.slug.clone(),
                            target: link.target,
                            relation: link.relation,
                        });
                    }
                }
            }
        }

        Ok(WikiGraph { nodes, edges })
    })
    .await
    .map_err(|e| e.to_string())?
}

// 12. wiki_history
#[tauri::command(rename_all = "snake_case")]
pub async fn wiki_history(
    req: WikiHistoryRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<Vec<WikiCommitEntry>, String> {
    let state = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || {
        let wiki_store = state.wiki_store();
        let limit = req.limit.unwrap_or(20).clamp(1, 100) as usize;
        if let Some(page_id) = req
            .page_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let commits = wiki_store
                .history(page_id, limit)
                .map_err(|e| e.to_string())?;
            return Ok(commits
                .into_iter()
                .map(|c| {
                    let short_oid: String = c.hash.chars().take(7).collect();
                    WikiCommitEntry {
                        oid: c.hash,
                        short_oid,
                        summary: c.message,
                        timestamp: c.date,
                        author: c.author,
                        files_changed: vec![format!("{page_id}.md")],
                        diff: c.diff,
                    }
                })
                .collect());
        }

        // Aggregate recent history across indexed pages when no specific page_id is selected.
        let pages = wiki_store
            .list(None, 1, 50)
            .map_err(|e| e.to_string())?;
        let mut by_oid: HashMap<String, WikiCommitEntry> = HashMap::new();
        for p in pages {
            if let Ok(commits) = wiki_store.history(&p.slug, 5) {
                for c in commits {
                    let file_name = format!("{}.md", p.slug);
                    by_oid
                        .entry(c.hash.clone())
                        .and_modify(|existing| {
                            if !existing.files_changed.contains(&file_name) {
                                existing.files_changed.push(file_name.clone());
                            }
                        })
                        .or_insert_with(|| {
                            let short_oid: String = c.hash.chars().take(7).collect();
                            WikiCommitEntry {
                                oid: c.hash,
                                short_oid,
                                summary: c.message,
                                timestamp: c.date,
                                author: c.author,
                                files_changed: vec![file_name],
                                diff: c.diff,
                            }
                        });
                }
            }
        }

        let mut entries: Vec<WikiCommitEntry> = by_oid.into_values().collect();
        entries.sort_by(|a, b| b.timestamp.cmp(&a.timestamp));
        entries.truncate(limit);
        Ok(entries)
    })
    .await
    .map_err(|e| e.to_string())?
}

// 13. corpus_search
#[tauri::command(rename_all = "snake_case")]
pub async fn corpus_search(
    req: CorpusSearchRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<Vec<CorpusHitDto>, String> {
    let state = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || {
        let db = state.db();
        let limit = req.limit.unwrap_or(20).clamp(1, 100) as usize;
        let hits = db
            .search_corpus(&req.query, limit)
            .map_err(|e| e.to_string())?;

        let mut out = Vec::with_capacity(hits.len());
        for hit in hits {
            let doc = db.get_corpus_doc(&hit.doc_id).ok().flatten();
            let (format, origin, word_count) = if let Some(d) = doc {
                (
                    d.format,
                    if d.origin == "uploaded" {
                        CorpusOrigin::Uploaded
                    } else {
                        CorpusOrigin::WatchedDir
                    },
                    d.word_count as u32,
                )
            } else {
                ("md".to_owned(), CorpusOrigin::WatchedDir, 0)
            };
            out.push(CorpusHitDto {
                id: hit.doc_id,
                path: hit.path,
                title: hit.title,
                format,
                origin,
                snippet: hit.snippet,
                word_count,
                status: if hit.status == "source_missing" {
                    CorpusStatus::SourceMissing
                } else {
                    CorpusStatus::Active
                },
            });
        }
        Ok(out)
    })
    .await
    .map_err(|e| e.to_string())?
}

// 14. upload_personal_doc
#[tauri::command(rename_all = "snake_case")]
pub async fn upload_personal_doc(
    req: UploadPersonalDocRequest,
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<UploadPersonalDocResult, String> {
    let paths = state.paths();
    paths.ensure_dirs().map_err(|e| e.to_string())?;
    let safe_name = Path::new(&req.file_name)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("upload.md");

    let target_path = if let Some(ref src) = req.source_path {
        PathBuf::from(src)
    } else if let Some(ref text) = req.content_text {
        let dest = paths
            .uploads_dir()
            .join(format!("{}-{safe_name}", Uuid::new_v4().simple()));
        fs::write(&dest, text).map_err(|e| e.to_string())?;
        dest
    } else {
        return Err("Either source_path or content_text must be provided".to_owned());
    };

    let svc = state.cold_start_service();
    let row = svc
        .ingest_uploaded_doc(&target_path)
        .await
        .map_err(|e| e.to_string())?;

    let _ = app.emit(
        "wiki_evolved",
        WikiEvolvedEvent {
            commit_oid: row.id.clone(),
            summary: format!("吸收上传写作：{}", row.title),
            touched_pages: Vec::new(),
            trigger_kind: "user_upload".to_owned(),
        },
    );

    let _ = state.db().set_interest_inputs_dirty(true);
    if !state.has_interests_ready() {
        state
            .inner()
            .try_trigger_immediate_icebreaker_if_needed(&format!("上传个人文档《{}》", row.title))
            .await;
    }

    Ok(UploadPersonalDocResult {
        doc_id: row.id,
        stored_path: row.path,
        title: row.title,
        word_count: row.word_count as u32,
        wiki_enqueued: true,
    })
}

const ATTACHED_FEED_PRIMARY_BODY_MAX_CHARS: usize = 9_000;
const ATTACHED_FEED_ORIGINAL_BODY_MAX_CHARS: usize = 4_000;
const ATTACHED_FEED_SUMMARY_MAX_CHARS: usize = 2_000;

fn truncate_with_notice(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    let mut chars = trimmed.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{prefix}\n...(已截断，原文更长)")
    } else {
        prefix
    }
}

pub fn build_attached_feed_context(row: &ideadig_core::FeedItemRow) -> String {
    let mut lines = Vec::new();
    lines.push(format!("article_id: {}", row.id));
    if let Some(zh_title) = row
        .translated_title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        lines.push(format!("translated_title: {zh_title}"));
    }
    if !row.title.trim().is_empty() {
        lines.push(format!("title: {}", row.title.trim()));
    }
    if !row.platform.trim().is_empty() {
        lines.push(format!("platform: {}", row.platform.trim()));
    }
    if let Some(author) = row
        .author
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        lines.push(format!("author: {author}"));
    }
    if let Some(published_at) = row
        .published_at
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        lines.push(format!("published_at: {published_at}"));
    }
    if !row.canonical_url.trim().is_empty() {
        lines.push(format!("canonical_url: {}", row.canonical_url.trim()));
    }
    if let Some(summary) = row
        .summary_md
        .as_deref()
        .or(row.summary_one_liner.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        lines.push(format!(
            "\n[文章摘要]\n{}",
            truncate_with_notice(summary, ATTACHED_FEED_SUMMARY_MAX_CHARS)
        ));
    }
    if let Some(reason) = row
        .recommend_reason
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        lines.push(format!("\n[推荐理由]\n{reason}"));
    }

    let translated = row
        .translated_text
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let raw = row.raw_text.trim();

    match (translated, !raw.is_empty()) {
        (Some(zh), true) => {
            lines.push(format!(
                "\n[文章正文（中文译文）]\n{}",
                truncate_with_notice(zh, ATTACHED_FEED_PRIMARY_BODY_MAX_CHARS)
            ));
            if raw != zh {
                lines.push(format!(
                    "\n[原文摘录]\n{}",
                    truncate_with_notice(raw, ATTACHED_FEED_ORIGINAL_BODY_MAX_CHARS)
                ));
            }
        }
        (Some(zh), false) => {
            lines.push(format!(
                "\n[文章正文]\n{}",
                truncate_with_notice(zh, ATTACHED_FEED_PRIMARY_BODY_MAX_CHARS)
            ));
        }
        (None, true) => {
            lines.push(format!(
                "\n[文章正文]\n{}",
                truncate_with_notice(raw, ATTACHED_FEED_PRIMARY_BODY_MAX_CHARS + ATTACHED_FEED_ORIGINAL_BODY_MAX_CHARS)
            ));
        }
        (None, false) => {}
    }

    lines.join("\n")
}

pub fn derive_pi_session_title(
    existing_title: Option<&str>,
    message: &str,
    references: &[PiReferenceContext],
) -> String {
    if let Some(existing) = existing_title
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return existing.to_owned();
    }
    if let Some(feed_ref) = references
        .iter()
        .find(|r| r.kind == PiReferenceKind::Feed && !r.title.trim().is_empty())
    {
        return format!("追问：{}", feed_ref.title.trim())
            .chars()
            .take(36)
            .collect();
    }
    let msg_title: String = message.trim().chars().take(36).collect();
    if msg_title.is_empty() {
        "新对话".to_owned()
    } else {
        msg_title
    }
}

// 15. pi_send_message
#[tauri::command(rename_all = "snake_case")]
pub async fn pi_send_message(
    req: PiSendMessageRequest,
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<PiSendMessageResult, String> {
    let (provider, fallback_provider) = state
        .build_pi_provider_configs()
        .await
        .map_err(|e| e.to_string())?;

    let paths = state.paths();
    let mode = match req.mode {
        AgentModeKind::WikiChat => AgentMode::WikiChat,
        AgentModeKind::StudioPptx => {
            let project_id = req
                .project_id
                .clone()
                .unwrap_or_else(|| format!("ppt_{}", Uuid::new_v4().simple()));
            let export_dir = paths.exports_dir().join(format!("studio-{project_id}"));
            let phase = match req.pptx_phase.unwrap_or(StudioPptxPhaseDto::Outline) {
                StudioPptxPhaseDto::Outline => StudioPptxPhase::Outline,
                StudioPptxPhaseDto::Build => StudioPptxPhase::Build,
                StudioPptxPhaseDto::Revise => StudioPptxPhase::Revise,
            };
            AgentMode::StudioPptx {
                project_id,
                export_dir,
                phase,
            }
        }
    };

    let profile = load_profile(&paths).unwrap_or_default();
    let methodology_md = load_methodology(&paths).unwrap_or_default();
    let methodology_names = extract_methodology_names(&methodology_md);
    let profile_summary = format_profile_summary(&profile);

    let attached_wiki_slugs: Vec<String> = req
        .references
        .iter()
        .filter(|r| r.kind == PiReferenceKind::Wiki)
        .map(|r| r.id.clone())
        .collect();
    let attached_feed_item_id = req
        .references
        .iter()
        .find(|r| r.kind == PiReferenceKind::Feed)
        .map(|r| r.id.clone());
    let attached_feed_context = attached_feed_item_id.as_deref().and_then(|feed_id| {
        state
            .db()
            .get_feed_item(feed_id)
            .ok()
            .flatten()
            .map(|row| build_attached_feed_context(&row))
            .filter(|ctx| !ctx.trim().is_empty())
    });

    let turn_id = format!("turn_{}", Uuid::new_v4().simple());
    let primary_is_local = provider.provider_id == LOCAL_PROVIDER_ID;
    let turn_req = ChatTurnRequest {
        session_id: req.session_id.clone(),
        mode,
        provider,
        fallback_provider,
        primary_is_local,
        user_message: req.message.clone(),
        profile_summary: Some(profile_summary),
        methodology_names,
        attached_wiki_slugs,
        attached_feed_item_id,
        attached_feed_context,
        studio_topic: None,
        studio_target_audience: None,
        studio_expected_slides: None,
        studio_phase_payload: None,
        max_tool_iterations: Some(12),
        python_bin: load_settings(&paths).ok().and_then(|s| s.python_path),
    };

    let mut rx = state
        .pi_host
        .send_turn(turn_req)
        .await
        .map_err(|e| e.to_string())?;

    let mut resolved_session_id = req
        .session_id
        .clone()
        .unwrap_or_else(|| format!("sess_{}", Uuid::new_v4().simple()));

    // Read initial SessionReady event synchronously so caller gets the exact session_id.
    if let Some(first_ev) = rx.recv().await {
        match first_ev {
            PiStreamEvent::SessionReady { session_id, .. } => {
                resolved_session_id = session_id;
            }
            other => {
                emit_pi_chat_event(&app, &resolved_session_id, &turn_id, other, &state);
            }
        }
    }

    let active_skill = req
        .message
        .trim_start()
        .strip_prefix("/skill:")
        .and_then(|rest| rest.split_whitespace().next())
        .map(str::to_owned);

    let prev_record = state
        .pi_sessions
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(&resolved_session_id)
        .cloned();
    let prev_count = prev_record.as_ref().map(|r| r.message_count).unwrap_or(0);
    let title = derive_pi_session_title(
        prev_record.as_ref().map(|r| r.title.as_str()),
        &req.message,
        &req.references,
    );
    state.record_pi_session(PiSessionRecord {
        session_id: resolved_session_id.clone(),
        title,
        mode: match req.mode {
            AgentModeKind::WikiChat => "wiki_chat".to_owned(),
            AgentModeKind::StudioPptx => "studio_pptx".to_owned(),
        },
        updated_at: Utc::now().to_rfc3339(),
        message_count: prev_count + 1,
        active_skill: active_skill.or_else(|| prev_record.and_then(|r| r.active_skill)),
    });

    let stream_sid = resolved_session_id.clone();
    let stream_tid = turn_id.clone();
    let state_arc = Arc::clone(state.inner());
    tokio::spawn(async move {
        while let Some(ev) = rx.recv().await {
            emit_pi_chat_event(&app, &stream_sid, &stream_tid, ev, &state_arc);
        }
    });

    Ok(PiSendMessageResult {
        session_id: resolved_session_id,
        turn_id,
    })
}

// 16. pi_abort_session
#[tauri::command(rename_all = "snake_case")]
pub async fn pi_abort_session(
    req: PiAbortSessionRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<(), String> {
    state
        .pi_host
        .abort_session(&req.session_id)
        .await
        .map_err(|e| e.to_string())
}

// 17. pi_list_skills
#[tauri::command(rename_all = "snake_case")]
pub async fn pi_list_skills(
    state: State<'_, Arc<AppState>>,
) -> Result<Vec<PiSkillSummary>, String> {
    let builtin_dir = state.paths().skills_dir();
    Ok(state
        .pi_host
        .list_skills()
        .into_iter()
        .map(|s| PiSkillSummary {
            name: s.name,
            description: s.description,
            builtin: s.file_path.starts_with(&builtin_dir),
            source_path: s.file_path.display().to_string(),
        })
        .collect())
}

// 18. pi_list_sessions
#[tauri::command(rename_all = "snake_case")]
pub async fn pi_list_sessions(
    state: State<'_, Arc<AppState>>,
    preview_only: Option<bool>,
    session_id: Option<String>,
) -> Result<Vec<PiSessionSummary>, String> {
    list_pi_sessions(state.inner(), preview_only.unwrap_or(false), session_id.as_deref()).await
}

pub async fn list_pi_sessions(
    state: &Arc<AppState>,
    preview_only: bool,
    session_id: Option<&str>,
) -> Result<Vec<PiSessionSummary>, String> {
    let records: Vec<PiSessionRecord> = {
        let sessions = state.pi_sessions.lock().unwrap_or_else(|p| p.into_inner());
        match session_id {
            Some(id) => sessions.get(id).cloned().into_iter().collect(),
            None => sessions.values().cloned().collect(),
        }
    };

    let mut items = Vec::with_capacity(records.len());
    let mut set = tokio::task::JoinSet::new();
    for r in records {
        let mut summary = PiSessionSummary {
            session_id: r.session_id,
            title: r.title,
            mode: if r.mode == "studio_pptx" {
                AgentModeKind::StudioPptx
            } else {
                AgentModeKind::WikiChat
            },
            updated_at: r.updated_at,
            message_count: r.message_count,
            active_skill: r.active_skill,
            messages: None,
        };
        // 侧栏只需要会话索引，选中后才加载对应的历史文件。
        if preview_only {
            items.push(summary);
            continue;
        }
        let pi_host = Arc::clone(&state.pi_host);
        let selected = session_id.is_some();
        set.spawn(async move {
            match pi_host.load_session_messages(&summary.session_id).await {
                Ok(msgs) if !msgs.is_empty() => {
                    summary.messages = Some(
                        msgs.into_iter()
                            .map(|m| PiSessionMessageDto {
                                id: m.id,
                                role: m.role,
                                content: m.content,
                                created_at: m.created_at,
                            })
                            .collect(),
                    );
                }
                Err(err) if selected => return Err(err.to_string()),
                _ => {}
            }
            Ok(summary)
        });
    }
    while let Some(res) = set.join_next().await {
        items.push(res.map_err(|e| e.to_string())??);
    }
    items.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    Ok(items)
}

/// Maximum wall-clock duration allowed for an interactive `pi_confirm_evolution` call
/// before cancelling the in-flight LLM evolution and returning an actionable timeout error.
pub const PI_CONFIRM_EVOLUTION_TIMEOUT_SECS: u64 = 90;

/// Builds the `WikiEvolveJob` for `pi_confirm_evolution`, preserving full follow-up context
/// and deriving a meaningful topic `hint_query` instead of querying the opaque session ID.
pub fn build_pi_confirm_evolution_job(
    req: &PiConfirmEvolutionRequest,
    proposal: Option<crate::backend_impl::PendingEvolutionProposal>,
    session_title: Option<&str>,
    attached_feed_title: Option<&str>,
) -> WikiEvolveJob {
    let note_clean: String = req.summary_note.trim().chars().take(6_000).collect();
    let topic_label = attached_feed_title
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            session_title
                .map(str::trim)
                .map(|s| {
                    s.strip_prefix("追问：")
                        .or_else(|| s.strip_prefix("追问:"))
                        .unwrap_or(s)
                        .trim()
                })
                .filter(|s| !s.is_empty() && !s.starts_with("Pi 对话"))
        });

    let (title, content, hint_query) = if let Some(prop) = proposal {
        (
            prop.title.unwrap_or_else(|| prop.target_slug.clone()),
            format!(
                "目标页: {}\n层级: {}\n摘要: {}\n\n{}\n\n用户确认说明: {}",
                prop.target_slug, prop.layer, prop.summary, prop.content_markdown, note_clean
            ),
            Some(prop.target_slug),
        )
    } else {
        let title = match topic_label {
            Some(t) => format!("追问沉淀：{t}"),
            None => format!("Pi 对话沉淀 ({})", req.session_id),
        };
        let note_first_line = note_clean
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or("");
        let query_str: String = match (topic_label, note_first_line.is_empty()) {
            (Some(t), false) => format!("{t} {note_first_line}"),
            (Some(t), true) => t.to_owned(),
            (None, false) => note_first_line.to_owned(),
            (None, true) => String::new(),
        }
        .chars()
        .take(160)
        .collect();
        let hint_query = if query_str.trim().is_empty() {
            None
        } else {
            Some(query_str)
        };
        let content = match topic_label {
            Some(t) => format!("讨论主题/当前文章：{t}\n\n{note_clean}"),
            None => note_clean.clone(),
        };
        (title, content, hint_query)
    };

    let note_brief: String = note_clean.chars().take(240).collect();
    let user_note = if req.source_refs.is_empty() {
        Some(note_brief)
    } else {
        Some(format!(
            "{note_brief} (refs: {})",
            req.source_refs.join(", ")
        ))
    };

    WikiEvolveJob {
        trigger_kind: WikiTriggerKind::PiChatConfirmed,
        source: WikiSourcePayload {
            source_id: format!("pi_session_{}", req.session_id),
            kind: "pi_chat".to_owned(),
            title,
            locator: format!("session://{}", req.session_id),
            author: Some("user".to_owned()),
            content,
            user_note,
        },
        hint_query,
    }
}

// 19. pi_confirm_evolution
#[tauri::command(rename_all = "snake_case")]
pub async fn pi_confirm_evolution(
    req: PiConfirmEvolutionRequest,
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<PiConfirmEvolutionResult, String> {
    let proposal = state
        .tool_backend
        .take_proposal_for_turn(&req.session_id, req.turn_id.as_deref());
    let session_title = state
        .pi_sessions
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(&req.session_id)
        .map(|r| r.title.clone());
    let attached_feed_title = req
        .source_refs
        .iter()
        .find(|r| r.starts_with("item_"))
        .and_then(|feed_id| state.db().get_feed_item(feed_id).ok().flatten())
        .map(|row| {
            row.translated_title
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&row.title)
                .to_owned()
        });

    let job = build_pi_confirm_evolution_job(
        &req,
        proposal,
        session_title.as_deref(),
        attached_feed_title.as_deref(),
    );

    let report = state
        .wiki_updater()
        .enqueue_with_timeout(
            job,
            std::time::Duration::from_secs(PI_CONFIRM_EVOLUTION_TIMEOUT_SECS),
        )
        .await
        .map_err(|e| e.to_string())?;

    let _ = app.emit(
        "wiki_evolved",
        WikiEvolvedEvent {
            commit_oid: report.commit_hash.clone(),
            summary: report.commit_summary,
            touched_pages: report.touched_slugs.clone(),
            trigger_kind: "pi_chat_confirmed".to_owned(),
        },
    );

    Ok(PiConfirmEvolutionResult {
        commit_oid: report.commit_hash,
        touched_pages: report.touched_slugs,
    })
}

// 20. pi_respond_approval
#[tauri::command(rename_all = "snake_case")]
pub async fn pi_respond_approval(
    req: PiRespondApprovalRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<(), String> {
    let sender = {
        let mut guard = state
            .pending_approvals
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        guard.remove(&req.request_id)
    };
    if let Some(tx) = sender {
        let _ = tx.send(req.approved);
    }
    Ok(())
}

// 21. studio_list_projects
#[tauri::command(rename_all = "snake_case")]
pub async fn studio_list_projects(
    state: State<'_, Arc<AppState>>,
    detail_ids: Option<Vec<String>>,
) -> Result<Vec<StudioProject>, String> {
    list_studio_projects(state.inner(), detail_ids).await
}

pub async fn list_studio_projects(
    state: &Arc<AppState>,
    detail_ids: Option<Vec<String>>,
) -> Result<Vec<StudioProject>, String> {
    let state = Arc::clone(state);
    tokio::task::spawn_blocking(move || {
        let db = state.db();
        let mut rows = db.query_studio_projects(detail_ids.is_some()).map_err(|e| e.to_string())?;
        // 旧调用方仍获取完整项目。侧栏只需标题，首次打开时附带最新项目。
        let mut detailed = HashSet::new();
        if let Some(ids) = detail_ids {
            detailed.extend(ids);
            if detailed.is_empty() && let Some(first) = rows.first() {
                detailed.insert(first.id.clone());
            }
            for row in &mut rows {
                if detailed.contains(&row.id) {
                    *row = db.get_studio_project(&row.id).map_err(|e| e.to_string())?
                        .ok_or_else(|| "项目已移除，请刷新创作台".to_owned())?;
                }
            }
        }
        let meta = state.studio_pptx_meta.lock().unwrap_or_else(|p| p.into_inner());
        let empty = HashMap::new();
        Ok(rows.into_iter().map(|row| {
            let source = if detailed.is_empty() || detailed.contains(&row.id) { &*meta } else { &empty };
            map_studio_project_row(row, source)
        }).collect())
    })
    .await
    .map_err(|e| e.to_string())?
}

// 22. studio_create_doc_blueprint
#[tauri::command(rename_all = "snake_case")]
pub async fn studio_create_doc_blueprint(
    req: CreateDocBlueprintRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<StudioProject, String> {
    let kind_str = match req.output_kind {
        DocOutputKind::Article => "article",
        DocOutputKind::Report => "report",
        DocOutputKind::Speech => "speech",
    };

    let mut extra = req.extra_notes.unwrap_or_default();
    if !req.source_wiki_ids.is_empty() {
        if !extra.is_empty() {
            extra.push('\n');
        }
        extra.push_str(&format!(
            "优先引用 Wiki 页面: {}",
            req.source_wiki_ids.join(", ")
        ));
    }

    let svc = state.doc_studio_service();
    let (row, _bp) = svc
        .generate_blueprint(BlueprintRequest {
            topic: req.topic,
            output_kind: kind_str.to_owned(),
            target_audience: None,
            target_length_words: None,
            extra_instructions: (!extra.is_empty()).then_some(extra),
        })
        .await
        .map_err(|e| {
            state.flush_degraded_llm_notice();
            e.to_string()
        })?;
    state.flush_degraded_llm_notice();

    let pptx_meta_map = state
        .studio_pptx_meta
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    Ok(map_studio_project_row(row, &pptx_meta_map))
}

// 23. studio_generate_doc_draft
#[tauri::command(rename_all = "snake_case")]
pub async fn studio_generate_doc_draft(
    req: GenerateDocDraftRequest,
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<(), String> {
    if let Some(existing) = state
        .db()
        .get_studio_project(&req.project_id)
        .map_err(|e| e.to_string())?
        && existing.output_kind == "ppt"
    {
        return Err(format!(
            "Project '{}' is a PPT project and cannot be overwritten as a document draft",
            existing.topic
        ));
    }

    let core_bp = dto_to_core_blueprint(&req.blueprint);
    let svc = state.doc_studio_service();
    let mut rx = svc
        .generate_draft_stream(&req.project_id, &core_bp)
        .await
        .map_err(|e| {
            state.flush_degraded_llm_notice();
            e.to_string()
        })?;
    state.flush_degraded_llm_notice();

    let project_id = req.project_id;
    let state_arc = Arc::clone(state.inner());
    tokio::spawn(async move {
        let mut failed = false;
        let mut accumulated = String::new();
        while let Some(chunk_res) = rx.recv().await {
            match chunk_res {
                Ok(chunk) => {
                    accumulated.push_str(&chunk);
                    let _ = app.emit(
                        "studio_event",
                        StudioEvent {
                            project_id: project_id.clone(),
                            kind: StudioEventKind::DocDelta,
                            text: Some(chunk),
                            outline: None,
                            pptx_path: None,
                            slide_summaries: None,
                            error: None,
                        },
                    );
                }
                Err(err) => {
                    failed = true;
                    state_arc.flush_degraded_llm_notice();
                    let _ = app.emit(
                        "studio_event",
                        StudioEvent {
                            project_id: project_id.clone(),
                            kind: StudioEventKind::Error,
                            text: None,
                            outline: None,
                            pptx_path: None,
                            slide_summaries: None,
                            error: Some(err.to_string()),
                        },
                    );
                    break;
                }
            }
        }
        state_arc.flush_degraded_llm_notice();
        if !failed {
            if accumulated.trim().is_empty() {
                let _ = app.emit(
                    "studio_event",
                    StudioEvent {
                        project_id,
                        kind: StudioEventKind::Error,
                        text: None,
                        outline: None,
                        pptx_path: None,
                        slide_summaries: None,
                        error: Some("Document draft generation returned empty output".to_owned()),
                    },
                );
                return;
            }
            match state_arc.db().get_studio_project(&project_id) {
                Ok(Some(row))
                    if row
                        .draft_md
                        .as_deref()
                        .is_some_and(|d| !d.trim().is_empty()) =>
                {
                    let _ = app.emit(
                        "studio_event",
                        StudioEvent {
                            project_id,
                            kind: StudioEventKind::DocDone,
                            text: None,
                            outline: None,
                            pptx_path: None,
                            slide_summaries: None,
                            error: None,
                        },
                    );
                }
                Ok(_) => {
                    let _ = app.emit(
                        "studio_event",
                        StudioEvent {
                            project_id,
                            kind: StudioEventKind::Error,
                            text: None,
                            outline: None,
                            pptx_path: None,
                            slide_summaries: None,
                            error: Some(
                                "Document draft was not persisted to studio_projects".to_owned(),
                            ),
                        },
                    );
                }
                Err(err) => {
                    let _ = app.emit(
                        "studio_event",
                        StudioEvent {
                            project_id,
                            kind: StudioEventKind::Error,
                            text: None,
                            outline: None,
                            pptx_path: None,
                            slide_summaries: None,
                            error: Some(format!("Failed to verify saved draft: {err}")),
                        },
                    );
                }
            }
        }
    });

    Ok(())
}

// 24. studio_export_doc
#[tauri::command(rename_all = "snake_case")]
pub async fn studio_export_doc(
    req: ExportDocRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<ExportDocResult, String> {
    let db = state.db();
    if let Some(mut proj) = db
        .get_studio_project(&req.project_id)
        .map_err(|e| e.to_string())?
    {
        if proj.output_kind == "ppt" {
            return Err("不能以文档模式导出 PPT 项目".to_string());
        }
        proj.draft_md = Some(req.draft_md);
        proj.updated_at = Utc::now().to_rfc3339();
        db.upsert_studio_project(&proj)
            .map_err(|e| e.to_string())?;
    }

    let core_fmt = match req.format {
        ExportFormatDto::Md => StudioExportFormat::Markdown,
        ExportFormatDto::Docx => StudioExportFormat::Docx,
    };
    let custom_out = req
        .output_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);

    let svc = state.doc_studio_service();
    let exported = svc
        .export_document(&req.project_id, core_fmt, custom_out)
        .map_err(|e| e.to_string())?;

    Ok(ExportDocResult {
        project_id: req.project_id,
        format: req.format,
        output_path: exported.display().to_string(),
    })
}

// 25. studio_start_pptx
#[tauri::command(rename_all = "snake_case")]
pub async fn studio_start_pptx(
    req: StartPptxRequest,
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<StartPptxResult, String> {
    let project_id = req
        .project_id
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format!("ppt_{}", Uuid::new_v4().simple()));
    let paths = state.paths();
    let db = state.db();
    let export_dir = paths.exports_dir().join(format!("studio-{project_id}"));
    fs::create_dir_all(&export_dir).map_err(|e| e.to_string())?;

    let phase = match req.phase {
        StudioPptxPhaseDto::Outline => StudioPptxPhase::Outline,
        StudioPptxPhaseDto::Build => StudioPptxPhase::Build,
        StudioPptxPhaseDto::Revise => StudioPptxPhase::Revise,
    };

    let existing_row = db.get_studio_project(&project_id).ok().flatten();
    if let Some(ref row) = existing_row
        && row.output_kind != "ppt"
    {
        return Err(format!(
            "Project '{}' is a '{}' document project and cannot be overwritten as PPT; create a new PPT project instead",
            row.topic, row.output_kind
        ));
    }
    let existing_session_id = existing_row.as_ref().and_then(|r| r.pi_session_id.clone());
    let before_pptx = if req.phase != StudioPptxPhaseDto::Outline {
        pptx_artifact_signature(&export_dir)
    } else {
        None
    };

    let skill_name = req
        .skill_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("pptx");

    let phase_payload = match req.phase {
        StudioPptxPhaseDto::Outline => format!(
            "/skill:{skill_name} 请先检索个人 PPT 写作规范与本地知识库，为主题「{}」（受众：{}，目标页数：{}）生成 JSON 格式逐页大纲（包含 index, title, core_claim, visual_suggestion, citations, speaker_notes）。仅输出大纲，不要写盘。",
            req.topic, req.audience, req.target_slides
        ),
        StudioPptxPhaseDto::Build => {
            let outline_json = serde_json::to_string_pretty(&req.outline.clone().unwrap_or_default())
                .unwrap_or_else(|_| "[]".to_owned());
            format!(
                "/skill:{skill_name} 请严格按照用户确认的大纲在当前隔离目录编写 slides_spec.json 与 build_deck.py，并调用 studio_run_pptx_python 生成且校验 deck.pptx：\n\n```json\n{outline_json}\n```"
            )
        }
        StudioPptxPhaseDto::Revise => {
            let rev = req
                .revision_prompt
                .as_deref()
                .unwrap_or("请按要求局部优化并重新生成 deck.pptx");
            format!(
                "/skill:{skill_name} 请在当前隔离目录局部修改目标页面并重新调用 studio_run_pptx_python 生成与校验 deck.pptx：\n{rev}"
            )
        }
    };

    let (provider, fallback_provider) = state
        .build_pi_provider_configs()
        .await
        .map_err(|e| e.to_string())?;
    let primary_is_local = provider.provider_id == LOCAL_PROVIDER_ID;
    let turn_req = ChatTurnRequest {
        session_id: existing_session_id.clone(),
        mode: AgentMode::StudioPptx {
            project_id: project_id.clone(),
            export_dir: export_dir.clone(),
            phase,
        },
        provider,
        fallback_provider,
        primary_is_local,
        user_message: phase_payload.clone(),
        profile_summary: None,
        methodology_names: Vec::new(),
        attached_wiki_slugs: Vec::new(),
        attached_feed_item_id: None,
        attached_feed_context: None,
        studio_topic: Some(req.topic.clone()),
        studio_target_audience: Some(req.audience.clone()),
        studio_expected_slides: Some(req.target_slides),
        studio_phase_payload: Some(phase_payload),
        max_tool_iterations: Some(16),
        python_bin: load_settings(&paths).ok().and_then(|s| s.python_path),
    };

    let mut rx = state
        .pi_host
        .send_turn(turn_req)
        .await
        .map_err(|e| e.to_string())?;

    let mut resolved_session_id = existing_session_id
        .unwrap_or_else(|| format!("sess_ppt_{}", Uuid::new_v4().simple()));
    if let Some(first_ev) = rx.recv().await {
        match first_ev {
            PiStreamEvent::SessionReady { session_id, .. } => {
                resolved_session_id = session_id;
            }
            other => {
                emit_studio_pptx_log(&app, &project_id, &other);
            }
        }
    }

    let proj_row = StudioProjectRow {
        id: project_id.clone(),
        topic: req.topic.clone(),
        output_kind: "ppt".to_owned(),
        pi_session_id: Some(resolved_session_id.clone()),
        blueprint_json: existing_row.and_then(|r| r.blueprint_json),
        draft_md: None,
        last_export_path: None,
        updated_at: Utc::now().to_rfc3339(),
    };
    db.upsert_studio_project(&proj_row)
        .map_err(|e| e.to_string())?;

    let mut meta = state
        .studio_pptx_meta
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(&project_id)
        .cloned()
        .unwrap_or_default();
    meta.pptx_phase = Some(phase.as_str().to_owned());
    if let Some(outline) = req.outline.clone() {
        meta.pptx_outline = outline;
    }
    state.save_studio_pptx_meta(&project_id, meta);

    let bg_project_id = project_id.clone();
    let bg_phase = req.phase;
    let bg_export_dir = export_dir;
    let state_arc = Arc::clone(state.inner());

    tokio::spawn(async move {
        let mut full_text = String::new();
        while let Some(ev) = rx.recv().await {
            match &ev {
                PiStreamEvent::TextDelta { delta, .. } => {
                    full_text.push_str(delta);
                    emit_studio_pptx_log(&app, &bg_project_id, &ev);
                }
                PiStreamEvent::ToolStart { .. } | PiStreamEvent::ToolEnd { .. } => {
                    emit_studio_pptx_log(&app, &bg_project_id, &ev);
                }
                PiStreamEvent::TurnComplete { full_text: final_txt, .. } => {
                    let combined = if final_txt.trim().is_empty() {
                        full_text.clone()
                    } else {
                        final_txt.clone()
                    };
                    if bg_phase == StudioPptxPhaseDto::Outline {
                        let outline = parse_slide_outline_from_text(&combined);
                        let mut cur_meta = state_arc
                            .studio_pptx_meta
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .get(&bg_project_id)
                            .cloned()
                            .unwrap_or_default();
                        cur_meta.pptx_phase = Some("outline".to_owned());
                        cur_meta.pptx_outline = outline.clone();
                        state_arc.save_studio_pptx_meta(&bg_project_id, cur_meta);
                        let _ = app.emit(
                            "studio_event",
                            StudioEvent {
                                project_id: bg_project_id.clone(),
                                kind: StudioEventKind::PptxOutline,
                                text: Some(combined),
                                outline: Some(outline),
                                pptx_path: None,
                                slide_summaries: None,
                                error: None,
                            },
                        );
                    } else {
                        let after_pptx = pptx_artifact_signature(&bg_export_dir);
                        let produced_fresh = match (&before_pptx, &after_pptx) {
                            (_, None) => false,
                            (_, Some((_, _, len))) if *len == 0 => false,
                            (None, Some(_)) => true,
                            (Some((bp, bm, bl)), Some((ap, am, al))) => {
                                bp != ap || bm != am || bl != al
                            }
                        };
                        if !produced_fresh {
                            let _ = app.emit(
                                "studio_event",
                                StudioEvent {
                                    project_id: bg_project_id.clone(),
                                    kind: StudioEventKind::Error,
                                    text: None,
                                    outline: None,
                                    pptx_path: None,
                                    slide_summaries: None,
                                    error: Some(
                                        "PPTX generation did not produce an updated .pptx artifact"
                                            .to_owned(),
                                    ),
                                },
                            );
                            continue;
                        }
                        let pptx_path_str = after_pptx
                            .as_ref()
                            .map(|(p, _, _)| p.display().to_string());
                        let mut cur_meta = state_arc
                            .studio_pptx_meta
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .get(&bg_project_id)
                            .cloned()
                            .unwrap_or_default();
                        cur_meta.pptx_phase = Some(match bg_phase {
                            StudioPptxPhaseDto::Revise => "revise".to_owned(),
                            _ => "build".to_owned(),
                        });
                        cur_meta.pptx_path = pptx_path_str.clone();
                        let summaries: Vec<String> = if !cur_meta.pptx_outline.is_empty() {
                            cur_meta
                                .pptx_outline
                                .iter()
                                .map(|s| format!("P{} {}：{}", s.index, s.title, s.core_claim))
                                .collect()
                        } else {
                            combined
                                .lines()
                                .map(str::trim)
                                .filter(|l| !l.is_empty())
                                .take(12)
                                .map(str::to_owned)
                                .collect()
                        };
                        cur_meta.pptx_slide_summaries = summaries.clone();
                        state_arc.save_studio_pptx_meta(&bg_project_id, cur_meta);

                        if let Some(ref p_str) = pptx_path_str
                            && let Ok(Some(mut row)) = state_arc.db().get_studio_project(&bg_project_id)
                        {
                            row.last_export_path = Some(p_str.clone());
                            row.updated_at = Utc::now().to_rfc3339();
                            let _ = state_arc.db().upsert_studio_project(&row);
                        }

                        let _ = app.emit(
                            "studio_event",
                            StudioEvent {
                                project_id: bg_project_id.clone(),
                                kind: StudioEventKind::PptxDone,
                                text: Some(combined),
                                outline: None,
                                pptx_path: pptx_path_str,
                                slide_summaries: Some(summaries),
                                error: None,
                            },
                        );
                    }
                }
                PiStreamEvent::Error { message, .. } => {
                    let _ = app.emit(
                        "studio_event",
                        StudioEvent {
                            project_id: bg_project_id.clone(),
                            kind: StudioEventKind::Error,
                            text: None,
                            outline: None,
                            pptx_path: None,
                            slide_summaries: None,
                            error: Some(message.clone()),
                        },
                    );
                }
                _ => {}
            }
        }
    });

    Ok(StartPptxResult {
        project_id,
        session_id: resolved_session_id,
        phase: req.phase,
    })
}

// 26. get_profile
#[tauri::command(rename_all = "snake_case")]
pub async fn get_profile(state: State<'_, Arc<AppState>>) -> Result<ProfileConfigDto, String> {
    let state = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || build_profile_dto(&state))
        .await
        .map_err(|e| e.to_string())?
}

// 27. save_profile
#[tauri::command(rename_all = "snake_case")]
pub async fn save_profile(
    profile: ProfileConfigDto,
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<ProfileConfigDto, String> {
    let paths = state.paths();
    let before = load_profile(&paths).map_err(|e| e.to_string())?;
    let after = dto_to_core_profile(&profile, &before);
    core_save_profile(&paths, &after).map_err(|e| e.to_string())?;

    let updater = state.wiki_updater();
    tokio::spawn(async move {
        match updater.reconcile_profile(&before, &after).await {
            Ok(Some(report)) => {
                let _ = app.emit(
                    "wiki_evolved",
                    WikiEvolvedEvent {
                        commit_oid: report.commit_hash,
                        summary: report.commit_summary,
                        touched_pages: report.touched_slugs,
                        trigger_kind: "profile_reconcile".to_owned(),
                    },
                );
            }
            Ok(None) => {}
            Err(err) => warn!("profile reconcile skipped/failed: {err}"),
        }
    });

    build_profile_dto(&state)
}

// 28. resolve_profile_suggestion
#[tauri::command(rename_all = "snake_case")]
pub async fn resolve_profile_suggestion(
    req: ResolveProfileSuggestionRequest,
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<ProfileConfigDto, String> {
    let paths = state.paths();
    let db = state.db();
    let suggestions = db
        .list_profile_suggestions(Some("pending"))
        .map_err(|e| e.to_string())?;
    let target = suggestions
        .into_iter()
        .find(|s| s.id == req.suggestion_id)
        .ok_or_else(|| format!("Profile suggestion '{}' not found", req.suggestion_id))?;

    if req.accept {
        let before = load_profile(&paths).map_err(|e| e.to_string())?;
        let mut profile = before.clone();
        apply_profile_suggestion_to_config(
            &mut profile,
            &target.kind,
            &target.payload_json,
            &target.source_ref,
        );
        core_save_profile(&paths, &profile).map_err(|e| e.to_string())?;

        let updater = state.wiki_updater();
        tokio::spawn(async move {
            match updater.reconcile_profile(&before, &profile).await {
                Ok(Some(report)) => {
                    let _ = app.emit(
                        "wiki_evolved",
                        WikiEvolvedEvent {
                            commit_oid: report.commit_hash,
                            summary: report.commit_summary,
                            touched_pages: report.touched_slugs,
                            trigger_kind: "profile_reconcile".to_owned(),
                        },
                    );
                }
                Ok(None) => {}
                Err(err) => warn!("profile suggestion reconcile skipped/failed: {err}"),
            }
        });
    }

    let next_status = if req.accept { "accepted" } else { "dismissed" };
    db.update_profile_suggestion_status(&req.suggestion_id, next_status)
        .map_err(|e| e.to_string())?;

    build_profile_dto(&state)
}

// 29. get_interests
#[tauri::command(rename_all = "snake_case")]
pub async fn get_interests(state: State<'_, Arc<AppState>>) -> Result<InterestsConfigDto, String> {
    let state = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || {
        let skeleton = state.interest_domain().skeleton().map_err(|e| e.to_string())?;
        Ok(skeleton_to_dto_interests(&skeleton, &state.db()))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command(rename_all = "snake_case")]
pub async fn save_interests(
    interests: InterestsConfigDto,
    state: State<'_, Arc<AppState>>,
) -> Result<InterestsConfigDto, String> {
    let state = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || {
        let domain = state.interest_domain();
        let existing = domain.skeleton().map_err(|e| e.to_string())?;
        let next = dto_to_skeleton_interests(&interests, &existing);
        let saved = domain.replace_skeleton(next).map_err(|e| e.to_string())?;
        Ok(skeleton_to_dto_interests(&saved, &state.db()))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command(rename_all = "snake_case")]
pub async fn accept_interest_candidate(
    req: AcceptInterestCandidateRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<InterestsConfigDto, String> {
    let state = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || {
        let saved = state
            .interest_domain()
            .accept_candidate(
                &req.candidate_id,
                req.accept,
                req.direction_id.as_deref(),
            )
            .map_err(|e| e.to_string())?;
        Ok(skeleton_to_dto_interests(&saved, &state.db()))
    })
    .await
    .map_err(|e| e.to_string())?
}

fn persona_row_to_dto(row: InterestPersonaVersionRow) -> InterestPersonaVersionDto {
    InterestPersonaVersionDto {
        version: clamp_i64_to_i32(row.version),
        content_md: row.content_md,
        structured_json: row.structured_json,
        effective_n_baseline: clamp_u64_to_u32(row.effective_n_baseline),
        trigger_reason: row.trigger_reason,
        is_active: row.is_active,
        created_at: row.created_at,
    }
}

fn profile_rule_row_to_dto(row: ProfileScoringRuleVersionRow) -> ProfileScoringRuleVersionDto {
    ProfileScoringRuleVersionDto {
        profile_id: row.profile_id,
        version: clamp_i64_to_i32(row.version),
        rules_md: row.rules_md,
        effective_n_baseline: clamp_u64_to_u32(row.effective_n_baseline),
        trigger_reason: row.trigger_reason,
        is_active: row.is_active,
        created_at: row.created_at,
    }
}

fn version_diff_to_dto(diff: VersionDiff) -> VersionDiffDto {
    VersionDiffDto {
        from_version: clamp_i64_to_i32(diff.from_version),
        to_version: clamp_i64_to_i32(diff.to_version),
        lines: diff
            .lines
            .into_iter()
            .map(|l| TextDiffLineDto {
                kind: match l.kind {
                    DiffLineKind::Unchanged => DiffLineKindDto::Unchanged,
                    DiffLineKind::Added => DiffLineKindDto::Added,
                    DiffLineKind::Removed => DiffLineKindDto::Removed,
                },
                text: l.text,
            })
            .collect(),
    }
}

fn persona_report_to_dto(report: PersonaEvolutionReport) -> PersonaEvolutionResultDto {
    PersonaEvolutionResultDto {
        persona: persona_row_to_dto(report.persona),
        profile_rules: report
            .profile_rules
            .into_iter()
            .map(profile_rule_row_to_dto)
            .collect(),
        effective_n_baseline: clamp_u64_to_u32(report.effective_n_baseline),
        feedback_items_count: report.feedback_items_count.min(u32::MAX as usize) as u32,
    }
}

fn daily_metrics_row_to_dto(row: DailyMetricsRow) -> DailyMetricsDto {
    DailyMetricsDto {
        metric_date: row.metric_date,
        pool_size: clamp_u64_to_u32(row.pool_size),
        exposures: clamp_u64_to_u32(row.exposures),
        clicks: clamp_u64_to_u32(row.clicks),
        effective_reads: clamp_u64_to_u32(row.effective_reads),
        likes: clamp_u64_to_u32(row.likes),
        dislikes: clamp_u64_to_u32(row.dislikes),
        not_interested: clamp_u64_to_u32(row.not_interested),
        disagrees: clamp_u64_to_u32(row.disagrees),
        bookmarks: clamp_u64_to_u32(row.bookmarks),
        topic_dedup_ratio: row.topic_dedup_ratio,
        avg_pairwise_cosine_distance: row.avg_pairwise_cosine_distance,
        updated_at: row.updated_at,
    }
}

fn effectiveness_summary_to_dto(s: EffectivenessSummary) -> EffectivenessSummaryDto {
    EffectivenessSummaryDto {
        days: s.days,
        start_date: s.start_date,
        end_date: s.end_date,
        pool_size: clamp_u64_to_u32(s.pool_size),
        exposures: clamp_u64_to_u32(s.exposures),
        clicks: clamp_u64_to_u32(s.clicks),
        effective_reads: clamp_u64_to_u32(s.effective_reads),
        likes: clamp_u64_to_u32(s.likes),
        dislikes: clamp_u64_to_u32(s.dislikes),
        not_interested: clamp_u64_to_u32(s.not_interested),
        disagrees: clamp_u64_to_u32(s.disagrees),
        bookmarks: clamp_u64_to_u32(s.bookmarks),
        like_rate: s.like_rate,
        dislike_rate: s.dislike_rate,
        effective_read_rate: s.effective_read_rate,
        avg_topic_dedup_ratio: s.avg_topic_dedup_ratio,
        avg_pairwise_cosine_distance: s.avg_pairwise_cosine_distance,
        daily: s.daily.into_iter().map(daily_metrics_row_to_dto).collect(),
    }
}

#[tauri::command(rename_all = "snake_case")]
pub async fn list_persona_versions(
    limit: Option<u32>,
    state: State<'_, Arc<AppState>>,
) -> Result<Vec<InterestPersonaVersionDto>, String> {
    let state = Arc::clone(state.inner());
    let capped = limit.unwrap_or(30).clamp(1, 30) as usize;
    tokio::task::spawn_blocking(move || {
        state
            .interest_domain()
            .list_persona_versions(capped)
            .map(|rows| rows.into_iter().map(persona_row_to_dto).collect())
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command(rename_all = "snake_case")]
pub async fn diff_persona_versions(
    from_version: i32,
    to_version: i32,
    state: State<'_, Arc<AppState>>,
) -> Result<VersionDiffDto, String> {
    let state = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || {
        state
            .interest_domain()
            .diff_persona_versions(i64::from(from_version), i64::from(to_version))
            .map(version_diff_to_dto)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command(rename_all = "snake_case")]
pub async fn rollback_persona_version(
    version: i32,
    state: State<'_, Arc<AppState>>,
) -> Result<InterestPersonaVersionDto, String> {
    let state = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || {
        state
            .interest_domain()
            .rollback_persona(i64::from(version))
            .map(persona_row_to_dto)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command(rename_all = "snake_case")]
pub async fn list_profile_rule_versions(
    profile_id: String,
    limit: Option<u32>,
    state: State<'_, Arc<AppState>>,
) -> Result<Vec<ProfileScoringRuleVersionDto>, String> {
    let state = Arc::clone(state.inner());
    let capped = limit.unwrap_or(30).clamp(1, 30) as usize;
    tokio::task::spawn_blocking(move || {
        state
            .interest_domain()
            .list_profile_rule_versions(&profile_id, capped)
            .map(|rows| rows.into_iter().map(profile_rule_row_to_dto).collect())
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command(rename_all = "snake_case")]
pub async fn diff_profile_rule_versions(
    profile_id: String,
    from_version: i32,
    to_version: i32,
    state: State<'_, Arc<AppState>>,
) -> Result<VersionDiffDto, String> {
    let state = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || {
        state
            .interest_domain()
            .diff_profile_rule_versions(
                &profile_id,
                i64::from(from_version),
                i64::from(to_version),
            )
            .map(version_diff_to_dto)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command(rename_all = "snake_case")]
pub async fn rollback_profile_rule_version(
    profile_id: String,
    version: i32,
    state: State<'_, Arc<AppState>>,
) -> Result<ProfileScoringRuleVersionDto, String> {
    let state = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || {
        state
            .interest_domain()
            .rollback_profile_rule(&profile_id, i64::from(version))
            .map(profile_rule_row_to_dto)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command(rename_all = "snake_case")]
pub async fn trigger_persona_evolution(
    state: State<'_, Arc<AppState>>,
) -> Result<PersonaEvolutionResultDto, String> {
    let report = state
        .task_coordinator()
        .evolve_persona_now("manual_refresh")
        .await?;
    Ok(persona_report_to_dto(report))
}

#[tauri::command(rename_all = "snake_case")]
pub async fn get_recommender_effectiveness(
    end_date: Option<String>,
    state: State<'_, Arc<AppState>>,
) -> Result<RecommenderEffectivenessResponse, String> {
    let state = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || {
        let today = chrono::Local::now().format("%Y-%m-%d").to_string();
        let effective_end = end_date
            .as_deref()
            .map(str::trim)
            .filter(|d| !d.is_empty())
            .unwrap_or(&today);
        if effective_end == today {
            let _ = state.feed_pool().refresh_daily_metrics(effective_end);
        }
        let last_7 = state
            .feed_pool()
            .effectiveness(7, effective_end)
            .map_err(|e| e.to_string())?;
        let last_30 = state
            .feed_pool()
            .effectiveness(30, effective_end)
            .map_err(|e| e.to_string())?;
        Ok(RecommenderEffectivenessResponse {
            last_7_days: effectiveness_summary_to_dto(last_7),
            last_30_days: effectiveness_summary_to_dto(last_30),
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

// 32. get_methodology
#[tauri::command(rename_all = "snake_case")]
pub async fn get_methodology(state: State<'_, Arc<AppState>>) -> Result<MethodologyDoc, String> {
    let state = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || {
        let paths = state.paths();
        let content_md = load_methodology(&paths).map_err(|e| e.to_string())?;
        let updated_at = fs::metadata(paths.methodology_path())
            .ok()
            .and_then(|m| m.modified().ok())
            .map(|t| chrono::DateTime::<Utc>::from(t).to_rfc3339())
            .unwrap_or_else(|| Utc::now().to_rfc3339());
        Ok(MethodologyDoc {
            content_md,
            updated_at,
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

// 33. save_methodology
#[tauri::command(rename_all = "snake_case")]
pub async fn save_methodology(
    content_md: String,
    state: State<'_, Arc<AppState>>,
) -> Result<MethodologyDoc, String> {
    let paths = state.paths();
    core_save_methodology(&paths, &content_md).map_err(|e| e.to_string())?;
    Ok(MethodologyDoc {
        content_md,
        updated_at: Utc::now().to_rfc3339(),
    })
}

impl ThemeMode {
    pub fn preference(self) -> String {
        match self {
            Self::Light => "light",
            Self::Dark => "dark",
            Self::System => "system",
            Self::CatppuccinMocha => "catppuccin_mocha",
            Self::CatppuccinLatte => "catppuccin_latte",
            Self::TokyoNight => "tokyo_night",
            Self::TokyoNightDay => "tokyo_night_day",
            Self::Dracula => "dracula",
            Self::GruvboxDark => "gruvbox_dark",
            Self::Nord => "nord",
            Self::RosePine => "rose_pine",
            Self::SolarizedDark => "solarized_dark",
            Self::SolarizedLight => "solarized_light",
        }
        .to_owned()
    }

    pub fn from_preference(theme: &str) -> Self {
        let normalized: String = theme
            .trim()
            .chars()
            .map(|c| {
                if c == ' ' || c == '-' {
                    '_'
                } else {
                    c.to_ascii_lowercase()
                }
            })
            .collect();
        match normalized.as_str() {
            "dark" => Self::Dark,
            "system" => Self::System,
            "catppuccin_mocha" => Self::CatppuccinMocha,
            "catppuccin_latte" => Self::CatppuccinLatte,
            "tokyo_night" | "tokyonight" => Self::TokyoNight,
            "tokyo_night_day" | "tokyonight_day" => Self::TokyoNightDay,
            "dracula" => Self::Dracula,
            "gruvbox_dark" => Self::GruvboxDark,
            "nord" => Self::Nord,
            "rose_pine" => Self::RosePine,
            "solarized_dark" => Self::SolarizedDark,
            "solarized_light" => Self::SolarizedLight,
            _ => Self::Light,
        }
    }
}

impl WidgetFeedMode {
    fn preference(self) -> String {
        match self {
            Self::All => "all",
            Self::Recommended => "recommended",
        }
        .to_owned()
    }

    fn from_preference(mode: &str) -> Self {
        if mode.trim().eq_ignore_ascii_case("recommended") {
            Self::Recommended
        } else {
            Self::All
        }
    }
}

fn ui_prefs_to_dto(prefs: &crate::state::UiPrefs) -> UiPrefsDto {
    UiPrefsDto {
        theme: ThemeMode::from_preference(&prefs.theme),
        locale: LocaleMode::from_preference(&prefs.locale),
        tray_enabled: prefs.tray_enabled,
        desktop_widget_enabled: prefs.desktop_widget_enabled,
        widget_x: prefs.widget_x,
        widget_y: prefs.widget_y,
        widget_width: prefs.widget_width,
        widget_height: prefs.widget_height,
        ui_font_family: prefs.ui_font_family.clone(),
        ui_font_size: prefs.ui_font_size,
        widget_font_family: prefs.widget_font_family.clone(),
        widget_font_size: prefs.widget_font_size,
        widget_feed_mode: WidgetFeedMode::from_preference(&prefs.widget_feed_mode),
        widget_page_interval_secs: prefs.widget_page_interval_secs,
    }
}

// 切换外观不应重新配置模型、订阅、调度器和文件监听。
#[tauri::command(rename_all = "snake_case")]
pub async fn theme_preference(
    theme: Option<ThemeMode>,
    state: State<'_, Arc<AppState>>,
) -> Result<ThemeMode, String> {
    let prefs = if let Some(theme) = theme {
        let updated = state
            .update_ui_prefs(|p| p.theme = theme.preference())
            .map_err(|e| e.to_string())?;
        if let Some(app) = state.app_handle() {
            let latest = read_ui_appearance(state.inner());
            let _ = app.emit("ui_prefs_updated", latest);
        }
        updated
    } else {
        state
            .ui_prefs
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    };
    Ok(ThemeMode::from_preference(&prefs.theme))
}

pub fn read_ui_appearance(state: &AppState) -> UiPrefsDto {
    let prefs = state
        .ui_prefs
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    ui_prefs_to_dto(&prefs)
}

#[tauri::command(rename_all = "snake_case")]
pub async fn get_ui_appearance(
    state: State<'_, Arc<AppState>>,
) -> Result<UiPrefsDto, String> {
    Ok(read_ui_appearance(state.inner()))
}

pub fn apply_ui_appearance(
    state: &AppState,
    req: UiAppearanceUpdateRequest,
) -> Result<UiPrefsDto, String> {
    if req.reset_widget_bounds {
        crate::widget::cancel_pending_move_persist();
    }
    let restore_position = req.reset_widget_bounds;
    let locale_requested = req.locale.is_some();
    let prev_locale = crate::i18n::active_locale();
    let updated = state
        .update_ui_prefs(|prefs| {
            if let Some(theme) = req.theme {
                prefs.theme = theme.preference();
            }
            if let Some(locale) = req.locale {
                prefs.locale = locale.preference();
            }
            if let Some(tray_enabled) = req.tray_enabled {
                prefs.tray_enabled = tray_enabled;
            }
            if let Some(enabled) = req.desktop_widget_enabled {
                prefs.desktop_widget_enabled = enabled;
            }
            if let Some(font_family) = req.ui_font_family {
                prefs.ui_font_family = font_family;
            }
            if let Some(font_size) = req.ui_font_size {
                prefs.ui_font_size = font_size;
            }
            if let Some(font_family) = req.widget_font_family {
                prefs.widget_font_family = font_family;
            }
            if let Some(font_size) = req.widget_font_size {
                prefs.widget_font_size = font_size;
            }
            if let Some(feed_mode) = req.widget_feed_mode {
                prefs.widget_feed_mode = feed_mode.preference();
            }
            if let Some(interval) = req.widget_page_interval_secs {
                prefs.widget_page_interval_secs = interval;
            }
            if req.reset_widget_bounds {
                prefs.widget_x = None;
                prefs.widget_y = None;
                prefs.widget_width = crate::widget::DEFAULT_WIDGET_WIDTH;
                prefs.widget_height = crate::widget::DEFAULT_WIDGET_HEIGHT;
            }
        })
        .map_err(|e| e.to_string())?;
    let next_locale =
        crate::i18n::apply_locale_mode(LocaleMode::from_preference(&updated.locale));
    if let Some(app) = state.app_handle() {
        if locale_requested || next_locale != prev_locale {
            #[cfg(target_os = "macos")]
            if let Err(err) = crate::apply_macos_menu(&app, next_locale) {
                warn!("failed to refresh macOS menu after locale switch: {err}");
            }
            crate::tray::refresh_tray_menu(&app, next_locale);
        }
        crate::widget::sync_desktop_widget_window_with_opts(&app, restore_position);
        let latest = read_ui_appearance(state);
        let _ = app.emit("ui_prefs_updated", latest.clone());
        return Ok(latest);
    }
    Ok(ui_prefs_to_dto(&updated))
}

#[tauri::command(rename_all = "snake_case")]
pub async fn update_ui_appearance(
    req: UiAppearanceUpdateRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<UiPrefsDto, String> {
    apply_ui_appearance(state.inner(), req)
}

#[tauri::command(rename_all = "snake_case")]
pub async fn resize_desktop_widget(
    req: ResizeDesktopWidgetRequest,
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<UiPrefsDto, String> {
    let prefs = crate::widget::resize_desktop_widget_window(
        &app,
        state.inner(),
        req.width,
        req.height,
        req.persist,
    )
    .await?;
    Ok(ui_prefs_to_dto(&prefs))
}

#[tauri::command(rename_all = "snake_case")]
pub async fn move_desktop_widget(
    req: MoveDesktopWidgetRequest,
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<UiPrefsDto, String> {
    let prefs = crate::widget::move_desktop_widget_window(
        &app,
        state.inner(),
        req.drag_seq,
        req.dx,
        req.dy,
        req.persist,
    )
    .await?;
    Ok(ui_prefs_to_dto(&prefs))
}

pub fn mark_item_read_quiet(
    state: &AppState,
    item_id: String,
) -> Result<bool, String> {
    let changed = state
        .db()
        .mark_feed_item_read_if_unread(&item_id)
        .map_err(|e| e.to_string())?;
    if changed
        && let Some(app) = state.app_handle()
    {
        let _ = app.emit("widget_item_read", item_id);
    }
    Ok(changed)
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct WidgetOpenItemEvent {
    pub item_id: String,
    pub feed_date: String,
    pub target_tab: FeedTabFilter,
    pub platform: String,
}

pub fn resolve_widget_open_item(
    state: &AppState,
    item_id: String,
) -> Result<WidgetOpenItemEvent, String> {
    let row = state
        .db()
        .get_article(&item_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "未找到对应条目".to_owned())?;
    let _ = state.feed_pool().record_feedback(
        &item_id,
        PoolFeedbackEvent::WidgetClick,
        Utc::now(),
        row.feed_date.as_deref(),
    );

    let target_tab = if row.is_bookmark {
        FeedTabFilter::Bookmarks
    } else if row.in_pool {
        FeedTabFilter::Recommended
    } else if row.platform.eq_ignore_ascii_case("rss") {
        FeedTabFilter::All
    } else {
        FeedTabFilter::ActiveSearch
    };

    let feed_date = row
        .feed_date
        .as_deref()
        .map(str::trim)
        .filter(|d| !d.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| chrono::Local::now().format("%Y-%m-%d").to_string());

    Ok(WidgetOpenItemEvent {
        item_id: row.id,
        feed_date,
        target_tab,
        platform: row.platform,
    })
}

#[tauri::command(rename_all = "snake_case")]
pub async fn open_widget_item_in_main(
    item_id: String,
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<WidgetOpenItemEvent, String> {
    let state = Arc::clone(state.inner());
    let ev = tokio::task::spawn_blocking(move || resolve_widget_open_item(&state, item_id))
    .await
    .map_err(|e| e.to_string())??;

    crate::tray::show_main_window(&app);
    let _ = app.emit_to("main", "widget_open_feed_item", ev.clone());
    Ok(ev)
}

#[tauri::command(rename_all = "snake_case")]
pub async fn mark_feed_item_read_quiet(
    item_id: String,
    widget_only: Option<bool>,
    state: State<'_, Arc<AppState>>,
) -> Result<bool, String> {
    let state = Arc::clone(state.inner());
    let widget_only = widget_only.unwrap_or(false);
    tokio::task::spawn_blocking(move || {
        if widget_only {
            state
                .feed_pool()
                .record_feedback(&item_id, PoolFeedbackEvent::WidgetClick, Utc::now(), None)
                .map(|o| o.recorded)
                .map_err(|e| e.to_string())
        } else {
            mark_item_read_quiet(&state, item_id)
        }
    })
    .await
    .map_err(|e| e.to_string())?
}

// 34. get_settings
#[tauri::command(rename_all = "snake_case")]
pub async fn get_settings(state: State<'_, Arc<AppState>>) -> Result<SettingsConfig, String> {
    let state = Arc::clone(state.inner());
    let _ = state.refresh_free_service_health().await;
    tokio::task::spawn_blocking(move || build_settings_dto(&state))
        .await
        .map_err(|e| e.to_string())?
}

fn split_deeplx_urls(raw: &[String]) -> Vec<String> {
    raw.iter()
        .flat_map(|s| s.split([',', '\n']))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

fn all_urls_share_origin_with(candidates: &[String], saved: &[String]) -> bool {
    !candidates.is_empty()
        && candidates
            .iter()
            .all(|cand| saved.iter().any(|prev| same_url_origin(cand, prev)))
}

pub async fn apply_settings(
    state: &Arc<AppState>,
    settings: SettingsConfig,
) -> Result<SettingsConfig, String> {
    let paths = state.paths();
    let secrets = state.secrets();
    let db = state.db();
    let mut core_settings = load_settings(&paths).map_err(|e| e.to_string())?;
    let catalog = state.profile_catalog();
    for feed in &settings.rss_feeds {
        if let Some(ref route_id) = feed.profile_route {
            catalog
                .validate_route(Some(route_id.as_str()))
                .map_err(|e| format!("RSS 源「{}」的内容 Profile 路由无效：{e}", feed.title))?;
        }
    }
    let mut next_search_platform_profiles = BTreeMap::new();
    for plat in &settings.active_search_platforms {
        if let Some(ref route_id) = plat.profile_route {
            catalog
                .validate_route(Some(route_id.as_str()))
                .map_err(|e| format!("搜索平台「{}」的内容 Profile 路由无效：{e}", plat.platform))?;
            next_search_platform_profiles
                .insert(normalize_search_platform(&plat.platform), route_id.trim().to_owned());
        }
    }
    core_settings.search_platform_profiles = next_search_platform_profiles;
    core_settings.schedule_cron = settings.schedule_cron.clone();
    if let Some(hhmm) = extract_hhmm(&settings.schedule_time_label) {
        core_settings.daily_time = hhmm;
    }
    core_settings.rss_interval_mins = settings.rss_interval_mins;
    core_settings.bookmark_interval_mins = settings.bookmark_interval_mins;
    core_settings.active_search_schedule_mins = settings.active_search_schedule_mins;
    core_settings.diting_auto_update = settings.diting_auto_update;
    core_settings.debug_recommendation_log = settings.debug_recommendation_log;
    let prev_llm_base_url = core_settings.llm_base_url.clone();
    let prev_llm_model = core_settings.llm_model.clone();
    let prev_asr_base_url = core_settings.asr_base_url.clone();
    let prev_local_llm_base_url = core_settings.local_llm_base_url.clone();
    let prev_local_llm_model = core_settings.local_llm_model.clone();
    let prev_local_asr_base_url = core_settings.local_asr_base_url.clone();
    let prev_local_asr_model = core_settings.local_asr_model.clone();
    let prev_deeplx_urls = split_deeplx_urls(&core_settings.deeplx_urls);
    let prev_free_llm_fallback_enabled = core_settings.free_llm_fallback_enabled;
    let prev_free_llm_auto_discover = core_settings.free_llm_auto_discover;
    let deeplx_token_provided = settings
        .deeplx_token_input
        .as_deref()
        .map(str::trim)
        .is_some_and(|s| !s.is_empty());
    core_settings.llm_base_url = settings.llm_base_url.clone();
    core_settings.llm_model = settings.llm_model.clone();
    core_settings.asr_base_url = settings.asr_base_url.clone();
    core_settings.asr_model = settings.asr_model.clone();
    core_settings.local_llm_base_url = settings.local_llm_base_url.clone();
    core_settings.local_llm_model = settings.local_llm_model.clone();
    core_settings.local_asr_base_url = settings.local_asr_base_url.clone();
    core_settings.local_asr_model = settings.local_asr_model.clone();
    core_settings.free_llm_fallback_enabled = settings.free_llm_fallback_enabled;
    core_settings.free_llm_auto_discover = settings.free_llm_auto_discover;
    core_settings.deeplx_urls = split_deeplx_urls(&settings.deeplx_urls);
    core_settings.recommendation = RecommendationConfig::from(settings.recommendation.clone());
    core_settings.max_bookmarks_per_platform =
        (settings.max_bookmarks_per_platform as usize).clamp(1, MAX_BOOKMARKS_HARD_CAP);
    core_settings.active_search_max_per_hour = settings.active_search_max_per_hour.clamp(1, 500);
    core_settings.active_search_interval_mins = settings.active_search_interval_mins.min(60);
    core_settings.enabled_search_platforms = settings
        .active_search_platforms
        .iter()
        .filter(|p| p.enabled)
        .map(|p| p.platform.clone())
        .collect();
    core_settings.enabled_bookmark_platforms = settings
        .bookmark_platforms
        .iter()
        .filter(|p| p.enabled)
        .map(|p| p.platform.clone())
        .collect();
    let prev_corpus_dirs = core_settings.corpus_dirs.clone();
    core_settings.corpus_dirs = dedup_dir_paths(&settings.corpus_dirs);
    core_settings.extra_skill_dirs =
        normalize_extra_skill_dirs(&paths.skills_dir(), &settings.skill_dirs);

    core_settings.normalize();
    core_save_settings(&paths, &core_settings).map_err(|e| e.to_string())?;
    state
        .social()
        .set_diting_auto_update(core_settings.diting_auto_update);

    // Persist secrets in local AES-256-GCM encrypted file (never in settings.toml or models.json).
    secrets
        .purge_legacy_translate_keys()
        .map_err(|e| e.to_string())?;
    if let Some(token) = settings
        .llm_api_key_input
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        secrets
            .set_openrouter_token(token)
            .map_err(|e| e.to_string())?;
    } else if !same_url_origin(&prev_llm_base_url, &core_settings.llm_base_url) {
        secrets
            .delete_openrouter_token()
            .map_err(|e| e.to_string())?;
    }
    if let Some(deeplx_token) = settings
        .deeplx_token_input
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        secrets
            .set_deeplx_token(deeplx_token)
            .map_err(|e| e.to_string())?;
    } else if core_settings.deeplx_urls.is_empty()
        || !all_urls_share_origin_with(&core_settings.deeplx_urls, &prev_deeplx_urls)
    {
        secrets
            .delete_deeplx_token()
            .map_err(|e| e.to_string())?;
    }
    if let Some(asr_key) = settings
        .asr_api_key_input
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        secrets
            .set_asr_api_key(asr_key)
            .map_err(|e| e.to_string())?;
    } else if !same_url_origin(&prev_asr_base_url, &core_settings.asr_base_url) {
        secrets
            .delete_asr_api_key()
            .map_err(|e| e.to_string())?;
    }

    let mut local_llm_key_changed = false;
    if let Some(token) = settings
        .local_llm_api_key_input
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        secrets
            .set_local_llm_api_key(token)
            .map_err(|e| e.to_string())?;
        local_llm_key_changed = true;
    } else if core_settings.local_llm_base_url.trim().is_empty()
        || !same_url_origin(&prev_local_llm_base_url, &core_settings.local_llm_base_url)
    {
        secrets
            .delete_local_llm_api_key()
            .map_err(|e| e.to_string())?;
    }
    let mut local_asr_key_changed = false;
    if let Some(asr_key) = settings
        .local_asr_api_key_input
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        secrets
            .set_local_asr_api_key(asr_key)
            .map_err(|e| e.to_string())?;
        local_asr_key_changed = true;
    } else if core_settings.local_asr_base_url.trim().is_empty()
        || !same_url_origin(&prev_local_asr_base_url, &core_settings.local_asr_base_url)
    {
        secrets
            .delete_local_asr_api_key()
            .map_err(|e| e.to_string())?;
    }

    // Reset health state for any local slot whose endpoint, model, or key changed.
    if prev_local_llm_base_url.trim() != core_settings.local_llm_base_url.trim()
        || prev_local_llm_model.trim() != core_settings.local_llm_model.trim()
        || local_llm_key_changed
    {
        state.local_model_health.llm.mark_available();
    }
    if prev_local_asr_base_url.trim() != core_settings.local_asr_base_url.trim()
        || prev_local_asr_model.trim() != core_settings.local_asr_model.trim()
        || local_asr_key_changed
    {
        state.local_model_health.asr.mark_available();
    }

    // Persist RSS feed enabled flags, entries, and deletions into SQLite sources table.
    // Pass None for last_sync_at/last_error so ON CONFLICT atomically preserves DB runtime state.
    let mut keep_ids: HashSet<String> = HashSet::with_capacity(settings.rss_feeds.len());
    for feed in &settings.rss_feeds {
        keep_ids.insert(feed.id.clone());
        let mut cfg_obj = serde_json::Map::new();
        cfg_obj.insert("title".to_owned(), json!(feed.title));
        cfg_obj.insert("xml_url".to_owned(), json!(feed.xml_url));
        cfg_obj.insert("category".to_owned(), json!(feed.category));
        if let Some(ref route_id) = feed.profile_route {
            cfg_obj.insert("profile_route".to_owned(), json!(route_id.trim()));
        }
        let cfg_json = Value::Object(cfg_obj).to_string();
        let _ = db.upsert_source(&SourceRow {
            id: feed.id.clone(),
            kind: "rss".to_owned(),
            platform: "rss".to_owned(),
            config_json: cfg_json,
            cursor: None,
            etag: None,
            last_modified: None,
            enabled: feed.enabled,
            last_sync_at: None,
            last_error: None,
        });
    }
    db.delete_rss_sources_except(&keep_ids)
        .map_err(|e| e.to_string())?;

    state
        .update_ui_prefs(|prefs| {
            prefs.catch_up_on_start = settings.catch_up_on_start;
            prefs.schedule_time_label = settings.schedule_time_label.clone();
        })
        .map_err(|e| e.to_string())?;
    if prev_llm_base_url.trim() != core_settings.llm_base_url.trim()
        || prev_llm_model.trim() != core_settings.llm_model.trim()
        || prev_local_llm_base_url.trim() != core_settings.local_llm_base_url.trim()
        || prev_local_llm_model.trim() != core_settings.local_llm_model.trim()
    {
        LlmConcurrencyLimiter::global().reset(DEFAULT_LLM_INITIAL_CONCURRENCY);
        LocalGpuPriorityLimiter::global().reset(DEFAULT_LLM_INITIAL_CONCURRENCY);
    }
    state.refresh_clients().await.map_err(|e| e.to_string())?;
    state.restart_watcher(core_settings.corpus_dirs.clone());
    state.restart_scheduler();

    let added_corpus_dirs: Vec<PathBuf> = core_settings
        .corpus_dirs
        .iter()
        .filter(|dir| {
            dir.is_dir()
                && !prev_corpus_dirs
                    .iter()
                    .any(|old| same_dir_path(old, dir))
        })
        .cloned()
        .collect();
    if !state.has_interests_ready() {
        let _ = state.db().set_interest_inputs_dirty(true);
        state
            .try_trigger_immediate_icebreaker_if_needed("保存设置")
            .await;
    } else if !added_corpus_dirs.is_empty() {
        let st_bg = Arc::clone(state);
        tokio::spawn(async move {
            let paths = st_bg.paths();
            let db = st_bg.db();
            let count = added_corpus_dirs.len();
            let dirs_for_task = added_corpus_dirs.clone();
            let res = tokio::task::spawn_blocking(move || {
                let dummy_llm = LlmClient::new("", "", "")?;
                let svc =
                    ideadig_core::ColdStartService::new(paths, db, dummy_llm, None, None);
                svc.reconcile_watched_dirs(&dirs_for_task)
            })
            .await;
            match res {
                Ok(Ok(report)) if !report.newly_ingested_docs.is_empty() => {
                    st_bg.handle_newly_ingested_personal_docs(
                        report.newly_ingested_docs,
                        &format!("新增 {count} 个本地个人文档目录"),
                    );
                }
                Ok(Ok(_)) => {}
                Ok(Err(err)) => {
                    warn!("reconcile added corpus dirs failed: {err}");
                }
                Err(err) => {
                    warn!("reconcile added corpus dirs task panicked: {err}");
                }
            }
        });
    }

    let _ = state.refresh_free_service_health().await;
    let free_translation_config_changed = core_settings.deeplx_urls != prev_deeplx_urls
        || deeplx_token_provided
        || core_settings.free_llm_fallback_enabled != prev_free_llm_fallback_enabled
        || core_settings.free_llm_auto_discover != prev_free_llm_auto_discover;
    if free_translation_config_changed {
        let state_tq = Arc::clone(state);
        tokio::spawn(async move {
            let _ = state_tq
                .submit_translation(
                    crate::task_coordinator::TranslationTrigger::FreeServiceRecovered,
                )
                .await;
        });
    }
    build_settings_dto(state)
}

// 35. save_settings
#[tauri::command(rename_all = "snake_case")]
pub async fn save_settings(
    settings: SettingsConfig,
    state: State<'_, Arc<AppState>>,
) -> Result<SettingsConfig, String> {
    apply_settings(state.inner(), settings).await
}

// 36. import_opml
#[tauri::command(rename_all = "snake_case")]
pub async fn import_opml(
    req: ImportOpmlRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<ImportOpmlResult, String> {
    let xml = if let Some(raw) = req.opml_xml.filter(|s| !s.trim().is_empty()) {
        raw
    } else if let Some(path) = req.file_path.filter(|s| !s.trim().is_empty()) {
        fs::read_to_string(path).map_err(|e| e.to_string())?
    } else {
        return Err("Either opml_xml or file_path must be provided".to_owned());
    };

    let db = state.db();
    let feeds = parse_opml(&xml).map_err(|e| e.to_string())?;
    let existing = db
        .list_sources(Some("rss"))
        .map_err(|e| e.to_string())?;
    let mut existing_urls: HashSet<String> = existing
        .iter()
        .filter_map(|s| {
            serde_json::from_str::<Value>(&s.config_json)
                .ok()
                .and_then(|v| v.get("xml_url").and_then(Value::as_str).map(str::to_owned))
        })
        .collect();

    let mut imported_count = 0u32;
    for feed in feeds {
        if existing_urls.insert(feed.xml_url.clone()) {
            let cfg_json = json!({
                "title": feed.title,
                "xml_url": feed.xml_url,
                "html_url": feed.html_url,
                "category": feed.category,
            })
            .to_string();
            db.upsert_source(&SourceRow {
                    id: format!("rss_{}", Uuid::new_v4().simple()),
                    kind: "rss".to_owned(),
                    platform: "rss".to_owned(),
                    config_json: cfg_json,
                    cursor: None,
                    etag: None,
                    last_modified: None,
                    enabled: true,
                    last_sync_at: None,
                    last_error: None,
                })
                .map_err(|e| e.to_string())?;
            imported_count += 1;
        }
    }

    let total_feeds = db
        .list_sources(Some("rss"))
        .map(|v| v.len() as u32)
        .unwrap_or(imported_count);

    Ok(ImportOpmlResult {
        imported_count,
        total_feeds,
    })
}

/// Runs primary LLM, translation LLM, OpenRouter ASR (when key is configured), and local embedder
/// connectivity probes concurrently using optional unsaved draft overrides
/// (falling back to persisted settings and secrets when a field or API key is omitted).
pub async fn run_api_connectivity_test(
    state: &AppState,
    req: Option<TestApiConnectivityRequest>,
) -> Result<ApiConnectivityResult, String> {
    let req_ref = req.as_ref();
    let is_local_tier = req_ref
        .and_then(|r| r.target_tier.as_deref())
        .is_some_and(|t| t.trim().eq_ignore_ascii_case("local"));

    if is_local_tier {
        return run_local_api_connectivity_test(state, req_ref).await;
    }

    let llm = state
        .build_llm_client_with_overrides(
            req_ref.and_then(|r| r.llm_base_url.as_deref()),
            req_ref.and_then(|r| r.llm_model.as_deref()),
            req_ref.and_then(|r| r.llm_api_key_input.as_deref()),
        )
        .map_err(|e| e.to_string())?
        .without_free_fallback();
    let asr_cfg = state
        .resolve_asr_config_with_overrides(req_ref)
        .map_err(|e| e.to_string())?;
    let paths = state.paths();

    let llm_fut = async {
        let start = Instant::now();
        match llm.chat_text("Reply with a single word OK.", "Ping").await {
            Ok(_) => (
                true,
                Some(start.elapsed().as_millis() as u32),
                format!("{} 响应正常", llm.model()),
            ),
            Err(err) => (false, None, format!("LLM 连接失败：{err}")),
        }
    };

    let asr_fut = async {
        let Some(api_key) = asr_cfg
            .api_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return (
                false,
                None,
                "未配置 OpenRouter ASR API Key（仅无字幕 YouTube 音频转写需要）".to_owned(),
            );
        };
        let base = asr_cfg.base_url.trim().trim_end_matches('/');
        let root = base.strip_suffix("/audio/transcriptions").unwrap_or(base);
        let probe_url = format!("{root}/models");
        let start = Instant::now();
        let client = match reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
        {
            Ok(c) => c,
            Err(err) => return (false, None, format!("OpenRouter ASR 客户端初始化失败：{err}")),
        };
        match client.get(&probe_url).bearer_auth(api_key).send().await {
            Ok(resp) if resp.status().is_success() => (
                true,
                Some(start.elapsed().as_millis() as u32),
                format!("{} 认证就绪", asr_cfg.model),
            ),
            Ok(resp) => (
                false,
                None,
                format!("OpenRouter ASR 验证失败：HTTP {}", resp.status().as_u16()),
            ),
            Err(err) => (false, None, format!("OpenRouter ASR 连接失败：{err}")),
        }
    };

    let res_dir = state.resource_dir.clone();
    let data_dir = paths.root.clone();
    let embedder_fut = async move {
        let start = Instant::now();
        let probe_res = tokio::task::spawn_blocking(move || {
            let embedder =
                LocalEmbedder::load_bundled(res_dir.as_deref(), Some(data_dir.as_path()))?;
            let (dim, sim) = embedder.probe();
            Ok::<(String, usize, f64), ideadig_core::CoreError>((
                embedder.model_id().to_owned(),
                dim,
                sim,
            ))
        })
        .await;
        match probe_res {
            Ok(Ok((model_id, dim, sim))) => (
                true,
                Some(start.elapsed().as_millis() as u32),
                format!("本地 CPU 向量模型就绪：{model_id}（{dim}维，跨语言语义校验 {sim:.2}）"),
            ),
            Ok(Err(err)) => (false, None, format!("本地 CPU 向量模型加载失败：{err}")),
            Err(err) => (false, None, format!("本地 CPU 向量模型检测异常：{err}")),
        }
    };

    let (
        (llm_ok, llm_latency_ms, llm_message),
        (asr_ok, asr_latency_ms, asr_message),
        (embedder_ok, embedder_latency_ms, embedder_message),
    ) = tokio::join!(llm_fut, asr_fut, embedder_fut);

    Ok(ApiConnectivityResult {
        llm_ok,
        llm_latency_ms,
        llm_message,
        asr_ok,
        asr_latency_ms,
        asr_message,
        embedder_ok,
        embedder_latency_ms,
        embedder_message,
    })
}

// 37. test_api_connectivity
async fn run_local_api_connectivity_test(
    state: &AppState,
    req_ref: Option<&TestApiConnectivityRequest>,
) -> Result<ApiConnectivityResult, String> {
    let paths = state.paths();
    let secrets = state.secrets();
    let saved = load_settings(&paths).map_err(|e| e.to_string())?;

    let llm_base_override = req_ref
        .and_then(|r| r.llm_base_url.as_deref())
        .map(str::trim);
    let llm_base = llm_base_override
        .unwrap_or(&saved.local_llm_base_url)
        .trim_end_matches('/')
        .to_owned();
    let llm_model = req_ref
        .and_then(|r| r.llm_model.as_deref())
        .map(str::trim)
        .unwrap_or(&saved.local_llm_model)
        .to_owned();
    let allow_saved_llm_key =
        llm_base_override.is_none() || same_url_origin(&llm_base, &saved.local_llm_base_url);
    let llm_key = req_ref
        .and_then(|r| r.llm_api_key_input.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            allow_saved_llm_key
                .then(|| secrets.get_local_llm_api_key())
                .flatten()
        })
        .unwrap_or_default();

    let asr_base_override = req_ref
        .and_then(|r| r.asr_base_url.as_deref())
        .map(str::trim);
    let asr_base = asr_base_override
        .unwrap_or(&saved.local_asr_base_url)
        .trim_end_matches('/')
        .to_owned();
    let asr_model = req_ref
        .and_then(|r| r.asr_model.as_deref())
        .map(str::trim)
        .unwrap_or(&saved.local_asr_model)
        .to_owned();
    let allow_saved_asr_key =
        asr_base_override.is_none() || same_url_origin(&asr_base, &saved.local_asr_base_url);
    let asr_key = req_ref
        .and_then(|r| r.asr_api_key_input.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            allow_saved_asr_key
                .then(|| secrets.get_local_asr_api_key())
                .flatten()
        })
        .or_else(|| {
            if !llm_base.is_empty() && same_url_origin(&asr_base, &llm_base) && !llm_key.is_empty()
            {
                Some(llm_key.clone())
            } else {
                None
            }
        });

    let llm_matches_saved = llm_base == saved.local_llm_base_url.trim_end_matches('/')
        && llm_model == saved.local_llm_model
        && req_ref
            .and_then(|r| r.llm_api_key_input.as_deref())
            .map(str::trim)
            .unwrap_or("")
            .is_empty();
    let asr_matches_saved = asr_base == saved.local_asr_base_url.trim_end_matches('/')
        && asr_model == saved.local_asr_model
        && req_ref
            .and_then(|r| r.asr_api_key_input.as_deref())
            .map(str::trim)
            .unwrap_or("")
            .is_empty();

    let llm_fut = async {
        if llm_base.is_empty() || llm_model.is_empty() {
            return (
                false,
                None,
                "未配置本地 LLM（运行时自动使用外部模型）".to_owned(),
            );
        }
        let client = match LlmClient::with_timeout(
            llm_base.clone(),
            llm_key.clone(),
            llm_model.clone(),
            Duration::from_secs(15),
        ) {
            Ok(c) => c.without_free_fallback().without_total_failure_reporting(),
            Err(err) => return (false, None, format!("本地 LLM 初始化失败：{err}")),
        };
        let start = Instant::now();
        match client.chat_text("Reply with a single word OK.", "Ping").await {
            Ok(_) => {
                if llm_matches_saved {
                    state.local_model_health.llm.mark_available();
                }
                (
                    true,
                    Some(start.elapsed().as_millis() as u32),
                    format!("{} 响应正常", client.model()),
                )
            }
            Err(err) => (false, None, format!("本地 LLM 连接失败：{err}")),
        }
    };

    let asr_fut = async {
        if asr_base.is_empty() || asr_model.is_empty() {
            return (
                false,
                None,
                "未配置本地 ASR（运行时自动使用外部模型）".to_owned(),
            );
        }
        let root = asr_base
            .strip_suffix("/audio/transcriptions")
            .unwrap_or(&asr_base);
        let probe_url = format!("{root}/models");
        let start = Instant::now();
        let mut builder = reqwest::Client::builder().timeout(Duration::from_secs(10));
        if url::Url::parse(&probe_url)
            .ok()
            .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
            .is_some_and(|h| matches!(h.as_str(), "127.0.0.1" | "localhost" | "::1" | "[::1]"))
        {
            builder = builder.no_proxy();
        }
        let client = match builder.build() {
            Ok(c) => c,
            Err(err) => return (false, None, format!("本地 ASR 客户端初始化失败：{err}")),
        };
        let mut req_builder = client.get(&probe_url);
        if let Some(api_key) = asr_key.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            req_builder = req_builder.bearer_auth(api_key);
        }
        match req_builder.send().await {
            Ok(resp) if resp.status().is_success() => {
                if asr_matches_saved {
                    state.local_model_health.asr.mark_available();
                }
                (
                    true,
                    Some(start.elapsed().as_millis() as u32),
                    format!("{asr_model} 响应正常"),
                )
            }
            Ok(resp) => (
                false,
                None,
                format!("本地 ASR 验证失败：HTTP {}", resp.status().as_u16()),
            ),
            Err(err) => (false, None, format!("本地 ASR 连接失败：{err}")),
        }
    };

    let res_dir = state.resource_dir.clone();
    let data_dir = paths.root.clone();
    let embedder_fut = async move {
        let start = Instant::now();
        let probe_res = tokio::task::spawn_blocking(move || {
            let embedder =
                LocalEmbedder::load_bundled(res_dir.as_deref(), Some(data_dir.as_path()))?;
            let (dim, sim) = embedder.probe();
            Ok::<(String, usize, f64), ideadig_core::CoreError>((
                embedder.model_id().to_owned(),
                dim,
                sim,
            ))
        })
        .await;
        match probe_res {
            Ok(Ok((model_id, dim, sim))) => (
                true,
                Some(start.elapsed().as_millis() as u32),
                format!("本地 CPU 向量模型就绪：{model_id}（{dim}维，跨语言语义校验 {sim:.2}）"),
            ),
            Ok(Err(err)) => (false, None, format!("本地 CPU 向量模型加载失败：{err}")),
            Err(err) => (false, None, format!("本地 CPU 向量模型检测异常：{err}")),
        }
    };

    let (
        (llm_ok, llm_latency_ms, llm_message),
        (asr_ok, asr_latency_ms, asr_message),
        (embedder_ok, embedder_latency_ms, embedder_message),
    ) = tokio::join!(llm_fut, asr_fut, embedder_fut);

    Ok(ApiConnectivityResult {
        llm_ok,
        llm_latency_ms,
        llm_message,
        asr_ok,
        asr_latency_ms,
        asr_message,
        embedder_ok,
        embedder_latency_ms,
        embedder_message,
    })
}

#[tauri::command(rename_all = "snake_case")]
pub async fn test_api_connectivity(
    req: Option<TestApiConnectivityRequest>,
    state: State<'_, Arc<AppState>>,
) -> Result<ApiConnectivityResult, String> {
    run_api_connectivity_test(state.inner(), req).await
}

/// Runs concurrent short synthetic probes against free translation (applying optional unsaved
/// DeepLX draft overrides with strict `same_url_origin` secret isolation) and free LLM.
pub async fn run_free_services_test(
    state: &AppState,
    req: Option<TestFreeServicesRequest>,
) -> Result<FreeServicesTestResult, String> {
    let saved = load_settings(&state.paths()).map_err(|e| e.to_string())?;
    let secrets = state.secrets();
    let saved_urls = split_deeplx_urls(&saved.deeplx_urls);
    let draft_urls = req
        .as_ref()
        .and_then(|r| r.deeplx_urls.as_deref())
        .map(split_deeplx_urls);
    let draft_token = req
        .as_ref()
        .and_then(|r| r.deeplx_token_input.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let has_draft_override =
        draft_urls.as_ref().is_some_and(|urls| urls != &saved_urls) || draft_token.is_some();

    let probe_translator = if has_draft_override {
        let allow_saved_token = match &draft_urls {
            None => !saved_urls.is_empty(),
            Some(urls) => all_urls_share_origin_with(urls, &saved_urls),
        };
        let resolved_urls = draft_urls.unwrap_or(saved_urls);
        let resolved_token = draft_token.or_else(|| {
            allow_saved_token
                .then(|| secrets.get_deeplx_token())
                .flatten()
        });
        let cfg = WaterfallConfig {
            tier1: Tier1Config {
                mode: Tier1Mode::SelfHostedOnly,
                skip_warm: true,
                dl_session: None,
                self_hosted_deeplx_urls: resolved_urls,
                self_hosted_token: resolved_token,
                ..Tier1Config::default()
            },
            tier2: Tier2Config::default(),
            tier3: Tier3Config {
                enabled: saved.free_llm_fallback_enabled,
            },
            persist_path: None,
            ..WaterfallConfig::default()
        };
        Arc::new(
            FreeTranslator::builder()
                .config(cfg)
                .free_llm(state.free_llm())
                .build()
                .map_err(|e| e.to_string())?,
        )
    } else {
        state.free_translator()
    };

    let free_llm = state.free_llm();
    let tr_fut = async move {
        let start = Instant::now();
        match probe_translator
            .translate(TranslateRequest {
                text: "Hello".to_owned(),
                source_lang: LangCode::En,
                target_lang: LangCode::ZhHans,
                priority: Priority::Interactive,
                timeout: Some(Duration::from_secs(15)),
                accept_unchanged: false,
                protected_tokens: Vec::new(),
                cancel: None,
            })
            .await
        {
            Ok(resp) => {
                let tier = match resp.tier_used {
                    TierKind::Tier1DeepL => "tier1",
                    TierKind::Tier2FreePool => "tier2",
                    TierKind::Tier3KeylessLlm => "tier3",
                };
                let provider = resp.provider_id.into_owned();
                (
                    true,
                    Some(start.elapsed().as_millis() as u32),
                    Some(tier.to_owned()),
                    Some(provider.clone()),
                    format!("{tier} / {provider} 响应正常"),
                )
            }
            Err(err) => (false, None, None, None, format!("免费翻译不可用：{err}")),
        }
    };

    let llm_fut = async move {
        let start = Instant::now();
        match free_llm
            .chat(FreeChatRequest {
                messages: vec![FreeChatMessage::user("Reply OK")],
                profile: LlmTaskProfile::ShortScalar { codepoints: 8 },
                max_tokens: Some(16),
                temperature: Some(0.0),
                tools: None,
                timeout: Some(Duration::from_secs(15)),
                cancel: None,
            })
            .await
        {
            Ok(resp) => {
                let tier = builtin_providers()
                    .iter()
                    .find(|s| s.id == resp.provider_id.as_ref())
                    .map(|s| match s.tier {
                        ProviderTier::Mainstream => "mainstream",
                        ProviderTier::Fallback => "fallback",
                    })
                    .unwrap_or("discovered");
                let provider = resp.provider_id.into_owned();
                (
                    true,
                    Some(start.elapsed().as_millis() as u32),
                    Some(tier.to_owned()),
                    Some(provider.clone()),
                    format!("{provider} ({}) 响应正常", resp.model_id),
                )
            }
            Err(err) => (false, None, None, None, format!("免费 LLM 不可用：{err}")),
        }
    };

    let (
        (
            translate_ok,
            translate_latency_ms,
            translate_tier,
            translate_provider,
            translate_message,
        ),
        (llm_ok, llm_latency_ms, llm_tier, llm_provider, llm_message),
    ) = tokio::join!(tr_fut, llm_fut);

    if translate_ok && !has_draft_override {
        let coord = Arc::clone(state.task_coordinator());
        tokio::spawn(async move {
            let _ = coord
                .submit_translation(
                    crate::task_coordinator::TranslationTrigger::FreeServiceRecovered,
                )
                .await;
        });
    }

    Ok(FreeServicesTestResult {
        translate_ok,
        translate_latency_ms,
        translate_tier,
        translate_provider,
        translate_message,
        llm_ok,
        llm_latency_ms,
        llm_tier,
        llm_provider,
        llm_message,
    })
}

#[tauri::command(rename_all = "snake_case")]
pub async fn test_free_services(
    req: Option<TestFreeServicesRequest>,
    state: State<'_, Arc<AppState>>,
) -> Result<FreeServicesTestResult, String> {
    run_free_services_test(state.inner(), req).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn discover_free_llm_endpoints(
    state: State<'_, Arc<AppState>>,
) -> Result<DiscoverFreeLlmResult, String> {
    let report = state
        .free_llm()
        .discover_now()
        .await
        .map_err(|e| e.to_string())?;
    let health = state.refresh_free_service_health().await;
    Ok(DiscoverFreeLlmResult {
        not_modified: report.not_modified,
        candidates_found: report.candidates_found as u32,
        probed_count: report.probed_count as u32,
        active_count: report.active_count as u32,
        health,
    })
}

#[tauri::command(rename_all = "snake_case")]
pub async fn reset_free_service_cooldowns(
    state: State<'_, Arc<AppState>>,
) -> Result<FreeServiceHealthSummary, String> {
    state.free_translator().reset_cooldowns().await;
    state.free_llm().reset_cooldowns().await;
    let health = state.refresh_free_service_health().await;
    let state_tq = Arc::clone(state.inner());
    tokio::spawn(async move {
        let _ = state_tq
            .submit_translation(crate::task_coordinator::TranslationTrigger::FreeServiceRecovered)
            .await;
    });
    Ok(health)
}

// 38. check_chrome_bridge
#[tauri::command(rename_all = "snake_case")]
pub async fn check_chrome_bridge(
    state: State<'_, Arc<AppState>>,
) -> Result<ChromeBridgeDiagnostics, String> {
    let social = state.social();
    // Bind L2 embedded bridge (19825) and warm up L1 diting sidecar concurrently so a cold start
    // does not fast-fail before diting launches or Chrome extension reconnects.
    let (_, _) = tokio::join!(
        social.bridge_status(),
        social.webcli().ensure_diting_running(),
    );
    let mut bridge = social.bridge_status().await;
    let bridge_connected = bridge.connected || bridge.diting_running || bridge.extension_connected;
    let endpoint = format!("http://127.0.0.1:{}", bridge.port);
    let targets = ["twitter", "zhihu", "weibo", "reddit"];

    // Fast-fail when neither L1 diting nor L2 Chrome Extension is connected.
    let platforms = if !bridge_connected {
        targets
            .iter()
            .map(|p| PlatformAuthStatus {
                platform: (*p).to_owned(),
                logged_in: false,
                account_hint: None,
                message: "Chrome 扩展未连接，请在 Chrome 中启用 OpenCLI Browser Bridge 扩展"
                    .to_owned(),
            })
            .collect()
    } else {
        state.mark_chrome_bridge_connected();
        let rows = match social.auth_status(&targets).await {
            Ok(rows) => {
                let enabled_social: HashSet<String> = load_settings(&state.paths())
                    .map(|s| {
                        s.enabled_bookmark_platforms
                            .into_iter()
                            .chain(s.enabled_search_platforms)
                            .map(|p| {
                                let lower = p.trim().to_ascii_lowercase();
                                if lower == "x" {
                                    "twitter".to_owned()
                                } else {
                                    lower
                                }
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let scope_vec: Vec<String> =
                    targets.iter().map(|s| (*s).to_owned()).collect();
                let unauth: Vec<String> = rows
                    .iter()
                    .filter(|r| {
                        let site = r.site.trim().to_ascii_lowercase();
                        let norm = if site == "x" { "twitter" } else { site.as_str() };
                        r.logged_in == Some(false) && enabled_social.contains(norm)
                    })
                    .map(|r| r.site.clone())
                    .collect();
                state.set_chrome_unauthenticated_platforms_for_scope(&scope_vec, &unauth, false);

                rows.into_iter()
                    .map(|r| PlatformAuthStatus {
                        platform: r.site,
                        logged_in: r.logged_in.unwrap_or(false),
                        account_hint: (!r.identity.trim().is_empty()).then_some(r.identity),
                        message: r.error.unwrap_or(r.status),
                    })
                    .collect()
            }
            Err(err) => targets
                .iter()
                .map(|p| PlatformAuthStatus {
                    platform: (*p).to_owned(),
                    logged_in: false,
                    account_hint: None,
                    message: err.to_string(),
                })
                .collect(),
        };
        bridge = social.bridge_status().await;
        rows
    };

    let connected = bridge.connected || bridge.diting_running || bridge.extension_connected;
    Ok(ChromeBridgeDiagnostics {
        connected,
        endpoint,
        extension_version: bridge.extension_version.or(bridge.daemon_version),
        diting_running: bridge.diting_running,
        diting_version: bridge.diting_version,
        diting_source: bridge.diting_source.map(diting_source_string),
        extension_connected: bridge.extension_connected,
        diting_auto_update: social.webcli().diting_auto_update(),
        platforms,
        checked_at: Utc::now().to_rfc3339(),
    })
}

// 53. check_diting_update
#[tauri::command(rename_all = "snake_case")]
pub async fn check_diting_update(
    req: CheckDitingUpdateRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<DitingUpdateResult, String> {
    let report = state
        .social()
        .check_diting_update(req.apply)
        .await
        .map_err(|e| e.to_string())?;
    Ok(DitingUpdateResult {
        current_version: report.current_version,
        latest_version: report.latest_version,
        update_available: report.update_available,
        applied: report.applied,
        hot_swapped: report.hot_swapped,
        message: report.message,
    })
}

fn diting_source_string(source: ideadig_connectors::social::DitingBinarySource) -> String {
    match source {
        ideadig_connectors::social::DitingBinarySource::EnvOverride => "env_override".to_owned(),
        ideadig_connectors::social::DitingBinarySource::AutoUpdated => "auto_updated".to_owned(),
        ideadig_connectors::social::DitingBinarySource::Bundled => "bundled".to_owned(),
        ideadig_connectors::social::DitingBinarySource::Path => "path".to_owned(),
    }
}

// 39. trigger_platform_login
#[tauri::command(rename_all = "snake_case")]
pub async fn trigger_platform_login(
    req: TriggerPlatformLoginRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<TriggerPlatformLoginResult, String> {
    match state.social().auth_login(&req.platform).await {
        Ok(res) => {
            if res.logged_in {
                state.mark_chrome_bridge_connected();
                state.set_chrome_unauthenticated_platforms_for_scope(std::slice::from_ref(&req.platform), &[], false);
            }
            Ok(TriggerPlatformLoginResult {
                platform: res.site,
                started: true,
                logged_in: res.logged_in,
                message: if res.logged_in {
                    crate::i18n::tr_args(
                        crate::i18n::active_locale(),
                        "shell.platformLogin.loggedIn",
                        &[("platform", &req.platform), ("identity", &res.identity)],
                    )
                } else {
                    res.status
                },
            })
        }
        Err(err) => Ok(TriggerPlatformLoginResult {
            platform: req.platform,
            started: false,
            logged_in: false,
            message: err.to_string(),
        }),
    }
}

// 40. list_job_runs
#[tauri::command(rename_all = "snake_case")]
pub async fn list_job_runs(
    limit: Option<u32>,
    state: State<'_, Arc<AppState>>,
) -> Result<Vec<JobRunRecord>, String> {
    let state = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || {
        let lim = limit.unwrap_or(20).clamp(1, 200) as usize;
        let rows = state
            .db()
            .list_job_runs(None, lim)
            .map_err(|e| e.to_string())?;

        Ok(rows
            .into_iter()
            .map(|r| JobRunRecord {
                id: r.id,
                job_kind: parse_job_kind(&r.job_kind),
                started_at: r.started_at,
                finished_at: r.finished_at,
                status: parse_job_status(&r.status),
                stats_summary: r.stats_json.unwrap_or_default(),
                error_summary: r.error_summary,
            })
            .collect())
    })
    .await
    .map_err(|e| e.to_string())?
}

// 41. open_external_path
#[tauri::command(rename_all = "snake_case")]
pub async fn open_external_path(
    req: OpenExternalPathRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<(), String> {
    let target = req.target.trim();
    if target.is_empty() {
        return Err("target path or URL must not be empty".to_owned());
    }
    if target.chars().any(char::is_control) {
        return Err("target must not contain control characters or newlines".to_owned());
    }

    if target.starts_with("http://") || target.starts_with("https://") {
        let parsed = url::Url::parse(target).map_err(|e| format!("invalid URL: {e}"))?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(format!("unsupported URL scheme: {}", parsed.scheme()));
        }
        let safe_url = parsed.as_str();

        #[cfg(target_os = "macos")]
        {
            Command::new("open")
                .args(["-u", safe_url])
                .spawn()
                .map_err(|e| format!("failed to launch open: {e}"))?;
        }

        #[cfg(target_os = "windows")]
        {
            Command::new("rundll32")
                .args(["url.dll,FileProtocolHandler", safe_url])
                .spawn()
                .map_err(|e| format!("failed to open URL: {e}"))?;
        }

        #[cfg(all(unix, not(target_os = "macos")))]
        {
            Command::new("xdg-open")
                .arg(safe_url)
                .spawn()
                .map_err(|e| format!("failed to launch xdg-open: {e}"))?;
        }

        return Ok(());
    }

    let canonical = fs::canonicalize(target)
        .map_err(|e| format!("target path does not exist or cannot be canonicalized: {e}"))?;

    let paths = state.paths();
    let mut allowed_roots = Vec::new();
    if let Ok(canon) = fs::canonicalize(&paths.root) {
        allowed_roots.push(canon);
    }
    if let Ok(settings) = load_settings(&paths) {
        for dir in settings.corpus_dirs {
            if let Ok(canon_dir) = fs::canonicalize(&dir) {
                allowed_roots.push(canon_dir);
            }
        }
    }

    if !allowed_roots.iter().any(|root| canonical.starts_with(root)) {
        return Err(
            "access denied: target path is outside allowed IdeaDig data or corpus directories"
                .to_owned(),
        );
    }

    let reveal = req.reveal_in_folder.unwrap_or(false);
    let path_str = canonical.to_string_lossy().into_owned();

    #[cfg(target_os = "macos")]
    {
        let mut cmd = Command::new("open");
        if reveal {
            cmd.args(["-R", "--", &path_str]);
        } else {
            cmd.args(["--", &path_str]);
        }
        cmd.spawn()
            .map_err(|e| format!("failed to launch open: {e}"))?;
    }

    #[cfg(target_os = "windows")]
    {
        if reveal {
            Command::new("explorer")
                .arg(format!("/select,{}", canonical.display()))
                .spawn()
                .map_err(|e| format!("failed to launch explorer: {e}"))?;
        } else {
            Command::new("rundll32")
                .args(["url.dll,FileProtocolHandler", &path_str])
                .spawn()
                .map_err(|e| format!("failed to open target: {e}"))?;
        }
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let target_arg = if reveal {
            canonical
                .parent()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or(path_str)
        } else {
            path_str
        };
        Command::new("xdg-open")
            .arg(&target_arg)
            .spawn()
            .map_err(|e| format!("failed to launch xdg-open: {e}"))?;
    }

    Ok(())
}

// 42. pick_directory
#[tauri::command(rename_all = "snake_case")]
pub async fn pick_directory(
    req: Option<PickDirectoryRequest>,
    app: AppHandle,
) -> Result<Option<String>, String> {
    let mut builder = app.dialog().file();
    if let Some(title) = req
        .as_ref()
        .and_then(|r| r.title.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        builder = builder.set_title(title);
    }
    if let Some(default_path) = req
        .as_ref()
        .and_then(|r| r.default_path.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let candidate = PathBuf::from(default_path);
        if candidate.is_dir() {
            builder = builder.set_directory(candidate);
        }
    }
    if let Some(window) = app.get_webview_window("main") {
        builder = builder.set_parent(&window);
    }

    let (tx, rx) = tokio::sync::oneshot::channel();
    builder.pick_folder(move |folder| {
        let selected = folder
            .and_then(|fp| fp.into_path().ok())
            .map(|p| p.to_string_lossy().into_owned());
        let _ = tx.send(selected);
    });

    rx.await
        .map_err(|_| "folder picker dialog closed unexpectedly".to_owned())
}

#[tauri::command(rename_all = "snake_case")]
pub async fn sync_social_bookmarks(
    req: Option<SyncBookmarksRequest>,
    state: State<'_, Arc<AppState>>,
) -> Result<SyncBookmarksResult, String> {
    let reset_existing = req.is_some_and(|r| r.reset_existing);
    let (_job_id, start_detail) =
        state.start_bookmark_sync_background(SyncTrigger::Manual, reset_existing)?;
    let total_bookmarks: usize = state
        .db()
        .count_bookmarks_by_platform()
        .map(|m| m.values().sum())
        .unwrap_or(0);
    Ok(SyncBookmarksResult {
        fetched_count: 0,
        total_bookmarks: total_bookmarks as u32,
        bridge_connected: true,
        interest_gen_enqueued: false,
        interest_gen_queued_behind_active: false,
        message: start_detail,
    })
}

/// Builds a snapshot of the main data root directory and all read-only subdirectories derived from it.
pub fn build_storage_directories_status(
    paths: &AppPaths,
    bootstrap_dir: &Path,
) -> StorageDirectoriesStatus {
    let locale = crate::i18n::active_locale();
    let entry = |name: &str, path: PathBuf| StorageSubdirectoryEntry {
        label: crate::i18n::tr(locale, &format!("shell.storage.subdir.{name}.label")),
        description: crate::i18n::tr(locale, &format!("shell.storage.subdir.{name}.desc")),
        name: name.to_owned(),
        path: path.display().to_string(),
    };
    let subdirectories = vec![
        entry("config", paths.config_dir()),
        entry("db", paths.db_dir()),
        entry("wiki", paths.wiki_dir()),
        entry("cache", paths.cache_dir()),
        entry("media", paths.media_dir()),
        entry("uploads", paths.uploads_dir()),
        entry("exports", paths.exports_dir()),
        entry("sessions", paths.sessions_dir()),
        entry("filter-logs", paths.filter_logs_dir()),
    ];

    StorageDirectoriesStatus {
        bootstrap_config_path: AppPaths::storage_config_path_in(bootstrap_dir)
            .display()
            .to_string(),
        current_path: paths.root.display().to_string(),
        default_path: bootstrap_dir.display().to_string(),
        is_custom: !same_dir_path_normalized(&paths.root, bootstrap_dir),
        requires_restart: true,
        subdirectories,
    }
}

fn lexical_normalize_path(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn normalize_path_for_prefix(path: &Path) -> PathBuf {
    let clean = lexical_normalize_path(path);
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let mut cur = clean.as_path();
    loop {
        if cur.exists() {
            let mut base = fs::canonicalize(cur).unwrap_or_else(|_| cur.to_path_buf());
            let s = base.to_string_lossy();
            if let Some(stripped) = s.strip_prefix(r"\\?\") {
                base = PathBuf::from(stripped);
            }
            for seg in tail.into_iter().rev() {
                base.push(seg);
            }
            return base;
        }
        if let Some(name) = cur.file_name() {
            tail.push(name.to_os_string());
        }
        match cur.parent() {
            Some(parent) if parent != cur => cur = parent,
            _ => return clean,
        }
    }
}

fn same_dir_path_normalized(a: &Path, b: &Path) -> bool {
    normalize_path_for_prefix(a) == normalize_path_for_prefix(b)
}

fn is_descendant_path(candidate: &Path, ancestor: &Path) -> bool {
    let norm_cand = normalize_path_for_prefix(candidate);
    let norm_anc = normalize_path_for_prefix(ancestor);
    norm_cand != norm_anc && norm_cand.starts_with(&norm_anc)
}

#[derive(Default)]
struct MigrationCopyManifest {
    created_files: Vec<PathBuf>,
    created_dirs: Vec<PathBuf>,
    source_files: Vec<PathBuf>,
    source_dirs: Vec<PathBuf>,
    wal_source_dirs: Vec<PathBuf>,
    copied_count: u32,
}

impl MigrationCopyManifest {
    /// Removes only files and directories newly created at the destination during this migration.
    fn rollback_targets(&self) {
        for file in self.created_files.iter().rev() {
            let _ = fs::remove_file(file);
        }
        for dir in self.created_dirs.iter().rev() {
            let _ = fs::remove_dir(dir);
        }
    }

    /// Cleans up migrated source files & empty source directories ONLY after the new paths have
    /// been live-reloaded and `storage.json` persisted.
    fn cleanup_sources(&self) {
        for src_file in &self.source_files {
            if let Err(err) = fs::remove_file(src_file) {
                warn!(
                    path = %src_file.display(),
                    "migrated source file could not be removed after switch: {err}"
                );
            }
        }
        for wal_dir in &self.wal_source_dirs {
            let _ = fs::remove_file(wal_dir.join("ideadig.db-wal"));
            let _ = fs::remove_file(wal_dir.join("ideadig.db-shm"));
        }
        for src_dir in self.source_dirs.iter().rev() {
            let _ = fs::remove_dir(src_dir);
        }
    }
}

fn ensure_dir_tracked(dir: &Path, manifest: &mut MigrationCopyManifest) -> Result<(), String> {
    if dir.is_dir() {
        return Ok(());
    }
    let mut to_create = Vec::new();
    let mut cur = dir;
    while !cur.exists() {
        to_create.push(cur.to_path_buf());
        match cur.parent() {
            Some(parent) if parent != cur => cur = parent,
            _ => break,
        }
    }
    for next in to_create.into_iter().rev() {
        fs::create_dir(&next)
            .map_err(|e| format!("创建目标目录 {} 失败：{e}", next.display()))?;
        manifest.created_dirs.push(next);
    }
    Ok(())
}

fn preflight_check_dir_conflicts(
    src: &Path,
    dst: &Path,
    skip_sqlite_wal_sidecars: bool,
) -> Result<(), String> {
    if skip_sqlite_wal_sidecars {
        for db_file in ["ideadig.db", "ideadig.db-wal", "ideadig.db-shm"] {
            let candidate = dst.join(db_file);
            if fs::symlink_metadata(&candidate).is_ok() {
                return Err(format!(
                    "目标数据库目录已存在 {}；为避免覆盖已有数据，请选择空目录或选择「仅切换目录（不移动内容）」",
                    candidate.display()
                ));
            }
        }
    }

    if !src.is_dir() {
        return Ok(());
    }

    let entries = fs::read_dir(src)
        .map_err(|e| format!("读取原目录 {} 失败：{e}", src.display()))?;
    for entry_res in entries {
        let entry = entry_res.map_err(|e| format!("遍历目录项失败：{e}"))?;
        let name = entry.file_name();
        if let Some(name_str) = name.to_str() {
            if name_str == STORAGE_CONFIG_FILENAME {
                continue;
            }
            if skip_sqlite_wal_sidecars
                && (name_str.ends_with("-wal") || name_str.ends_with("-shm"))
            {
                continue;
            }
        }

        let src_path = entry.path();
        let dst_path = dst.join(&name);
        let ft = entry
            .file_type()
            .map_err(|e| format!("读取文件类型 {} 失败：{e}", src_path.display()))?;

        if let Ok(dst_meta) = fs::symlink_metadata(&dst_path) {
            if ft.is_dir() && dst_meta.is_dir() && !dst_meta.file_type().is_symlink() {
                preflight_check_dir_conflicts(&src_path, &dst_path, skip_sqlite_wal_sidecars)?;
            } else {
                return Err(format!(
                    "目标目录已存在同名文件或目录：{}；为避免覆盖已有数据，请选择空目录或选择「仅切换目录（不移动内容）」",
                    dst_path.display()
                ));
            }
        }
    }

    Ok(())
}

fn copy_directory_tracked(
    src: &Path,
    dst: &Path,
    skip_sqlite_wal_sidecars: bool,
    manifest: &mut MigrationCopyManifest,
) -> Result<(), String> {
    if !src.is_dir() {
        return Ok(());
    }
    ensure_dir_tracked(dst, manifest)?;
    if skip_sqlite_wal_sidecars {
        manifest.wal_source_dirs.push(src.to_path_buf());
    }

    let entries = fs::read_dir(src)
        .map_err(|e| format!("读取原目录 {} 失败：{e}", src.display()))?;
    for entry_res in entries {
        let entry = entry_res.map_err(|e| format!("遍历目录项失败：{e}"))?;
        let name = entry.file_name();
        if let Some(name_str) = name.to_str() {
            if name_str == STORAGE_CONFIG_FILENAME {
                continue;
            }
            if skip_sqlite_wal_sidecars
                && (name_str.ends_with("-wal") || name_str.ends_with("-shm"))
            {
                continue;
            }
        }

        let src_path = entry.path();
        let dst_path = dst.join(&name);
        let ft = entry
            .file_type()
            .map_err(|e| format!("读取文件类型 {} 失败：{e}", src_path.display()))?;

        if ft.is_dir() {
            manifest.source_dirs.push(src_path.clone());
            copy_directory_tracked(&src_path, &dst_path, skip_sqlite_wal_sidecars, manifest)?;
        } else {
            #[cfg(unix)]
            if ft.is_symlink() {
                let target = fs::read_link(&src_path)
                    .map_err(|e| format!("读取符号链接 {} 失败：{e}", src_path.display()))?;
                std::os::unix::fs::symlink(&target, &dst_path).map_err(|e| {
                    format!(
                        "复制符号链接 {} -> {} 失败：{e}",
                        src_path.display(),
                        dst_path.display()
                    )
                })?;
                manifest.created_files.push(dst_path);
                manifest.source_files.push(src_path);
                manifest.copied_count = manifest.copied_count.saturating_add(1);
                continue;
            }

            fs::copy(&src_path, &dst_path).map_err(|e| {
                format!(
                    "复制文件 {} -> {} 失败：{e}",
                    src_path.display(),
                    dst_path.display()
                )
            })?;
            manifest.created_files.push(dst_path);
            manifest.source_files.push(src_path);
            manifest.copied_count = manifest.copied_count.saturating_add(1);
        }
    }

    Ok(())
}

fn remap_export_path(path_str: &str, old_exports: &Path, new_exports: &Path) -> Option<String> {
    let p = Path::new(path_str);
    if let Ok(rel) = p.strip_prefix(old_exports) {
        return Some(new_exports.join(rel).display().to_string());
    }
    let old_norm = normalize_path_for_prefix(old_exports);
    let p_norm = normalize_path_for_prefix(p);
    if let Ok(rel) = p_norm.strip_prefix(&old_norm) {
        return Some(new_exports.join(rel).display().to_string());
    }
    None
}

fn remap_studio_pptx_meta_files(
    new_exports_dir: &Path,
    old_exports_dir: &Path,
) -> Result<(), String> {
    let Ok(entries) = fs::read_dir(new_exports_dir) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !name_str.starts_with("studio-") {
            continue;
        }
        let meta_path = entry.path().join("meta.json");
        if !meta_path.is_file() {
            continue;
        }
        let raw = fs::read_to_string(&meta_path)
            .map_err(|e| format!("读取导出元数据 {} 失败：{e}", meta_path.display()))?;
        let Ok(mut meta) = serde_json::from_str::<StudioPptxMeta>(&raw) else {
            continue;
        };
        if let Some(ref old_pptx_path) = meta.pptx_path
            && let Some(remapped) = remap_export_path(old_pptx_path, old_exports_dir, new_exports_dir)
        {
            meta.pptx_path = Some(remapped);
            let encoded = serde_json::to_string_pretty(&meta).map_err(|e| e.to_string())?;
            write_file_atomic(&meta_path, &encoded).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

fn restart_background_tasks_for_paths(state: &Arc<AppState>, paths: &AppPaths) {
    let dirs = load_settings(paths)
        .map(|s| s.corpus_dirs)
        .unwrap_or_default();
    state.restart_watcher(dirs);
    state.restart_scheduler();
}

/// Applies a main data root directory update (or reset to default), optionally migrating all
/// managed subdirectories via conflict-checked copy-first -> reload -> persist -> cleanup,
/// hot-reloading `AppState`, and persisting `<bootstrap_dir>/storage.json`.
pub async fn apply_storage_directory_update(
    state: &Arc<AppState>,
    bootstrap_dir: Option<&Path>,
    req: UpdateStorageDirectoryRequest,
) -> Result<UpdateStorageDirectoryResult, String> {
    let _migration_guard = state.try_acquire_maintenance_guard()?;

    let bootstrap_dir_buf = bootstrap_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(AppPaths::default_user_dir);
    let old_paths = state.paths();

    let requested_path = req
        .new_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);

    if let Some(ref p) = requested_path {
        if !p.is_absolute() {
            return Err("存储目录路径必须是绝对路径".to_owned());
        }
        if p.exists() && !p.is_dir() {
            return Err(format!("目标路径 {} 已存在且不是目录", p.display()));
        }
    }

    let effective_override =
        requested_path.filter(|p| !same_dir_path_normalized(p, &bootstrap_dir_buf));
    let mut cfg = ideadig_core::StorageDirsConfig {
        data_root: effective_override,
    };
    cfg.normalize();

    let new_paths = AppPaths::from_storage_config(&bootstrap_dir_buf, cfg.clone());
    let old_dir = old_paths.root.clone();
    let new_dir = new_paths.root.clone();

    if same_dir_path_normalized(&old_dir, &new_dir) {
        AppPaths::save_storage_config_to(&bootstrap_dir_buf, &cfg).map_err(|e| e.to_string())?;
        let directories = build_storage_directories_status(&old_paths, &bootstrap_dir_buf);
        let app_status = build_app_status(state).await?;
        let st = Arc::clone(state);
        let settings = tokio::task::spawn_blocking(move || build_settings_dto(&st))
            .await
            .map_err(|e| e.to_string())??;
        return Ok(UpdateStorageDirectoryResult {
            directories,
            app_status,
            settings,
            moved_items_count: 0,
            requires_restart: false,
            restarting: false,
            message: "数据主目录路径未发生变化".to_owned(),
        });
    }

    if req.move_existing_contents && is_descendant_path(&new_dir, &old_dir) {
        return Err(format!(
            "不能将数据主目录内容移动到当前目录的子目录中（{} -> {}）",
            old_dir.display(),
            new_dir.display()
        ));
    }

    state.task_coordinator().cancel_translation_queue_for_migration();

    let old_exports_dir = old_paths.exports_dir();
    let new_exports_dir = new_paths.exports_dir();
    let old_uploads_dir = old_paths.uploads_dir();
    let new_uploads_dir = new_paths.uploads_dir();

    let migration_manifest: Option<MigrationCopyManifest> = if req.move_existing_contents {
        state.stop_scheduler_and_watcher();
        state.wiki_updater().abort_and_shutdown().await;
        if let Err(err) = state.db().checkpoint_wal() {
            restart_background_tasks_for_paths(state, &old_paths);
            return Err(format!("数据库 WAL 刷盘失败：{err}"));
        }

        let old_paths_move = old_paths.clone();
        let new_paths_move = new_paths.clone();
        let old_exports_move = old_exports_dir.clone();
        let new_exports_move = new_exports_dir.clone();

        let copy_res = tokio::task::spawn_blocking(move || -> Result<MigrationCopyManifest, String> {
            const MANAGED_SUBDIRS: [(&str, bool); 12] = [
                ("config", false),
                ("db", true),
                ("wiki", false),
                ("cache", false),
                ("media", false),
                ("uploads", false),
                ("exports", false),
                ("sessions", false),
                ("skills", false),
                ("pi-agent", false),
                ("adapters", false),
                ("filter-logs", false),
            ];

            let mut pairs: Vec<(PathBuf, PathBuf, bool)> = Vec::new();
            for (subdir, skip_wal) in MANAGED_SUBDIRS {
                let src_sub = old_paths_move.root.join(subdir);
                let dst_sub = new_paths_move.root.join(subdir);
                if src_sub.is_dir() && !same_dir_path_normalized(&src_sub, &dst_sub) {
                    pairs.push((src_sub, dst_sub, skip_wal));
                }
            }

            // 1. Preflight conflict scan BEFORE writing a single byte to target.
            for (src, dst, skip_wal) in &pairs {
                preflight_check_dir_conflicts(src, dst, *skip_wal)?;
            }

            // 2. Copy all managed subdirectories into destination, rolling back on any error.
            let mut manifest = MigrationCopyManifest::default();
            if let Err(err) = ensure_dir_tracked(&new_paths_move.root, &mut manifest) {
                manifest.rollback_targets();
                return Err(err);
            }
            for (src, dst, skip_wal) in &pairs {
                manifest.source_dirs.push(src.clone());
                if let Err(err) = copy_directory_tracked(src, dst, *skip_wal, &mut manifest) {
                    manifest.rollback_targets();
                    return Err(err);
                }
            }

            // 3. Remap Studio PPTX `meta.json` paths on copied destination before live reload.
            if let Err(err) =
                remap_studio_pptx_meta_files(&new_exports_move, &old_exports_move)
            {
                manifest.rollback_targets();
                return Err(err);
            }

            Ok(manifest)
        })
        .await
        .map_err(|e| e.to_string())?;

        match copy_res {
            Ok(manifest) => Some(manifest),
            Err(err) => {
                restart_background_tasks_for_paths(state, &old_paths);
                return Err(err);
            }
        }
    } else {
        None
    };

    if let Err(err) = state.reload_storage_paths(new_paths.clone()).await {
        if let Some(ref manifest) = migration_manifest {
            manifest.rollback_targets();
        }
        restart_background_tasks_for_paths(state, &old_paths);
        return Err(err.to_string());
    }

    if let Err(err) = AppPaths::save_storage_config_to(&bootstrap_dir_buf, &cfg) {
        let _ = state.reload_storage_paths(old_paths.clone()).await;
        if let Some(ref manifest) = migration_manifest {
            manifest.rollback_targets();
        }
        return Err(err.to_string());
    }

    if req.move_existing_contents {
        if let Err(err) = state
            .db()
            .remap_studio_export_paths(&old_exports_dir, &new_exports_dir)
        {
            warn!("failed to remap studio_projects.last_export_path after export dir migration: {err}");
        }
        if let Err(err) = state
            .db()
            .remap_uploaded_corpus_paths(&old_uploads_dir, &new_uploads_dir)
        {
            warn!("failed to remap corpus_docs.path after uploads dir migration: {err}");
        }
    }

    let moved_items_count = if let Some(manifest) = migration_manifest {
        let count = manifest.copied_count;
        let _ = tokio::task::spawn_blocking(move || {
            manifest.cleanup_sources();
        })
        .await;
        count
    } else {
        0
    };

    drop(_migration_guard);
    let state_tq = Arc::clone(state);
    tokio::spawn(async move {
        let _ = state_tq
            .submit_translation(crate::task_coordinator::TranslationTrigger::Startup)
            .await;
    });

    let requires_restart = true;
    let directories = build_storage_directories_status(&new_paths, &bootstrap_dir_buf);
    let app_status = build_app_status(state).await?;
    let st = Arc::clone(state);
    let settings = tokio::task::spawn_blocking(move || build_settings_dto(&st))
        .await
        .map_err(|e| e.to_string())??;

    if let Some(app) = state.app_handle() {
        let next_locale = crate::i18n::active_locale();
        #[cfg(target_os = "macos")]
        if let Err(err) = crate::apply_macos_menu(&app, next_locale) {
            warn!("failed to refresh macOS menu after storage switch: {err}");
        }
        crate::tray::refresh_tray_menu(&app, next_locale);
        crate::widget::sync_desktop_widget_window_with_opts(&app, true);
        let latest = read_ui_appearance(state);
        let _ = app.emit("ui_prefs_updated", latest);
        let _ = app.emit("rss_feed_cleared", ());
    }

    let locale = crate::i18n::active_locale();
    let dir_str = new_dir.display().to_string();
    let message = if req.move_existing_contents {
        let count_str = moved_items_count.to_string();
        crate::i18n::tr_args(
            locale,
            "shell.storage.switched.moved",
            &[("path", &dir_str), ("count", &count_str)],
        )
    } else {
        crate::i18n::tr_args(
            locale,
            "shell.storage.switched.unmoved",
            &[("path", &dir_str)],
        )
    };

    Ok(UpdateStorageDirectoryResult {
        directories,
        app_status,
        settings,
        moved_items_count,
        requires_restart,
        restarting: false,
        message,
    })
}

// 44. get_storage_directories
#[tauri::command(rename_all = "snake_case")]
pub async fn get_storage_directories(
    state: State<'_, Arc<AppState>>,
) -> Result<StorageDirectoriesStatus, String> {
    let paths = state.paths();
    let bootstrap_dir = AppPaths::default_user_dir();
    Ok(build_storage_directories_status(&paths, &bootstrap_dir))
}

// 45. update_storage_directory
#[tauri::command(rename_all = "snake_case")]
pub async fn update_storage_directory(
    req: UpdateStorageDirectoryRequest,
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<UpdateStorageDirectoryResult, String> {
    let restart_if_needed = req.restart_if_needed;
    let mut result = apply_storage_directory_update(state.inner(), None, req).await?;
    if result.requires_restart && restart_if_needed {
        result.restarting = true;
        let app_clone = app.clone();
        let state_clone = Arc::clone(state.inner());
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(450)).await;
            state_clone.shutdown_background_tasks();
            app_clone.restart();
        });
    }
    Ok(result)
}

// 46. restart_app
#[tauri::command(rename_all = "snake_case")]
pub async fn restart_app(
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<(), String> {
    let app_clone = app.clone();
    let state_clone = Arc::clone(state.inner());
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(250)).await;
        state_clone.shutdown_background_tasks();
        app_clone.restart();
    });
    Ok(())
}

pub async fn query_bookmark_tree(
    state: &Arc<AppState>,
    req: BookmarkTreeRequest,
) -> Result<Vec<BookmarkTreeEntryDto>, String> {
    let state = Arc::clone(state);
    tokio::task::spawn_blocking(move || {
        let rows = state
            .db()
            .list_bookmark_tree(req.query.as_deref())
            .map_err(|e| e.to_string())?;
        Ok(rows
            .into_iter()
            .map(|row| BookmarkTreeEntryDto {
                id: row.id,
                platform: row.platform,
                title: row.title,
                translated_title: row.translated_title,
                author: row.author,
                published_at: row.published_at,
                fetched_at: row.fetched_at,
                read_state: parse_read_state(&row.read_state),
            })
            .collect())
    })
    .await
    .map_err(|e| e.to_string())?
}

// 47. list_bookmark_tree
#[tauri::command(rename_all = "snake_case")]
pub async fn list_bookmark_tree(
    req: BookmarkTreeRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<Vec<BookmarkTreeEntryDto>, String> {
    query_bookmark_tree(state.inner(), req).await
}

pub async fn load_feed_item_detail(
    state: &Arc<AppState>,
    req: GetFeedItemDetailRequest,
) -> Result<FeedItemDto, String> {
    let state = Arc::clone(state);
    tokio::task::spawn_blocking(move || {
        let db = state.db();
        let row = db
            .get_article(&req.item_id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "未找到对应条目".to_owned())?;
        let bookmarked_in_app = db
            .get_feedback_item_state(&row.id)
            .map_err(|e| e.to_string())?
            .is_some_and(|s| s.bookmarked_in_app);
        let primary_id = row.cluster_primary_id.as_deref().unwrap_or(row.id.as_str());
        let related_rows = db
            .list_cluster_related_articles(primary_id)
            .unwrap_or_default();
        let need_rss_titles = row.platform.eq_ignore_ascii_case("rss")
            || related_rows
                .iter()
                .any(|r| r.platform.eq_ignore_ascii_case("rss"));
        let rss_source_titles = if need_rss_titles {
            build_rss_source_title_map(&db)
        } else {
            HashMap::new()
        };
        let cluster_related = build_cluster_related_dtos(&related_rows, &row.id, &rss_source_titles);
        Ok(map_article_to_dto(
            row,
            bookmarked_in_app,
            cluster_related,
            &rss_source_titles,
        ))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command(rename_all = "snake_case")]
pub async fn get_feed_item_detail(
    req: GetFeedItemDetailRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<FeedItemDto, String> {
    load_feed_item_detail(state.inner(), req).await
}

pub fn resolve_item_filter_log(
    state: &Arc<AppState>,
    req: GetItemFilterLogRequest,
) -> Result<ItemFilterLogResponse, String> {
    let mut canonical_url = req
        .canonical_url
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let mut platform = req
        .platform
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_default();
    let mut is_bookmark = req.is_bookmark.unwrap_or(false);
    let mut feed_date = req
        .feed_date
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let mut item_title: Option<String> = None;

    if let Some(item_id) = req
        .item_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && let Some(row) = state.db().get_feed_item(item_id).map_err(|e| e.to_string())?
    {
        let row_url = row.canonical_url.trim();
        if !row_url.is_empty() {
            canonical_url = Some(row_url.to_owned());
        }
        platform = row.platform;
        is_bookmark = row.is_bookmark;
        feed_date = row
            .feed_date
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .or(feed_date);
        if !row.title.is_empty() {
            item_title = Some(row.title);
        }
    }

    let Some(url) = canonical_url else {
        return Ok(ItemFilterLogResponse {
            found: false,
            log_file_path: None,
            item_title,
            canonical_url: None,
            runs: Vec::new(),
        });
    };

    let loaded = ideadig_core::load_item_filter_log(
        &state.paths(),
        &url,
        &platform,
        is_bookmark,
        feed_date.as_deref(),
    );
    Ok(ItemFilterLogResponse {
        found: loaded.found,
        log_file_path: loaded.log_file_path,
        item_title: loaded.item_title.or(item_title),
        canonical_url: loaded.canonical_url,
        runs: loaded
            .runs
            .into_iter()
            .map(|run| ResolvedFilterRunDto {
                run_id: run.run_id,
                track: run.track,
                started_at: run.started_at,
                feed_date: run.feed_date,
                item_id: run.item_id,
                final_outcome: run.final_outcome,
                final_reason: run.final_reason,
                final_profile_id: run.final_profile_id,
                final_rank_score: run.final_rank_score,
                log_file_path: run.log_file_path,
                steps: run
                    .steps
                    .into_iter()
                    .map(|step| ResolvedFilterStepDto {
                        stage: step.stage,
                        stage_label: step.stage_label,
                        outcome: step.outcome,
                        algorithm: step.algorithm,
                        model: step.model,
                        scores: step
                            .scores
                            .into_iter()
                            .map(|s| FilterScoreEntryDto {
                                key: s.key,
                                label: s.label,
                                value: s.value,
                            })
                            .collect(),
                        reason: step.reason,
                        prompt_system: step.prompt_system,
                        prompt_user: step.prompt_user,
                        raw_output: step.raw_output,
                        batch_ref: step.batch_ref,
                        retried: step.retried,
                        batch_error: step.batch_error,
                        duration_ms: step.duration_ms,
                        recorded_at: step.recorded_at,
                    })
                    .collect(),
            })
            .collect(),
    })
}

// 63. get_item_filter_log
#[tauri::command(rename_all = "snake_case")]
pub async fn get_item_filter_log(
    req: GetItemFilterLogRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<ItemFilterLogResponse, String> {
    let state = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || resolve_item_filter_log(&state, req))
        .await
        .map_err(|e| e.to_string())?
}

pub async fn clear_rss_feed(
    state: &Arc<AppState>,
) -> Result<ClearFetchedFeedResult, String> {
    let state = Arc::clone(state);
    tokio::task::spawn_blocking(move || {
        let rss_st = state
            .sync_status
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if state.is_storage_migration_running() {
            return Err("存储目录正在切换中，请稍后再清除抓取".to_owned());
        }
        if rss_st.syncing {
            return Err("RSS 采集正在进行中，请等待完成后再清除 RSS 抓取".to_owned());
        }
        state.evict_translation_source(ideadig_core::TranslationSource::Rss);
        let res = state
            .db()
            .clear_fetched_rss_items()
            .map_err(|e| e.to_string())?;
        let rss_dir = state.paths().rss_dir();
        if rss_dir.exists() {
            let _ = fs::remove_dir_all(&rss_dir);
        }
        let _ = fs::create_dir_all(&rss_dir);
        ideadig_core::clear_track_filter_logs(&state.paths(), ideadig_core::FilterTrack::Rss);
        drop(rss_st);
        if let Some(app) = state.app_handle() {
            let _ = app.emit("rss_feed_cleared", ());
        }
        Ok(ClearFetchedFeedResult {
            deleted_items: res.deleted_items as u32,
            reset_rss_sources: res.reset_rss_sources as u32,
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

// 49. clear_fetched_feed
#[tauri::command(rename_all = "snake_case")]
pub async fn clear_fetched_feed(
    state: State<'_, Arc<AppState>>,
) -> Result<ClearFetchedFeedResult, String> {
    clear_rss_feed(state.inner()).await
}

pub async fn clear_active_search_feed(
    state: &Arc<AppState>,
) -> Result<ClearFetchedActiveSearchResult, String> {
    let state = Arc::clone(state);
    tokio::task::spawn_blocking(move || {
        let search_st = state
            .active_search_status
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if state.is_storage_migration_running() {
            return Err("存储目录正在切换中，请稍后再清除主动搜索内容".to_owned());
        }
        if search_st.syncing {
            return Err("6 平台主动搜索正在进行中，请等待完成后再清除主动搜索内容".to_owned());
        }
        state.evict_translation_source(ideadig_core::TranslationSource::ActiveSearch);
        let deleted = state
            .db()
            .clear_fetched_active_search_items()
            .map_err(|e| e.to_string())?;
        ideadig_core::clear_track_filter_logs(
            &state.paths(),
            ideadig_core::FilterTrack::ActiveSearch,
        );
        drop(search_st);
        if let Some(app) = state.app_handle() {
            let _ = app.emit("rss_feed_cleared", ());
        }
        Ok(ClearFetchedActiveSearchResult {
            deleted_items: deleted as u32,
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

// 52. clear_fetched_active_search
#[tauri::command(rename_all = "snake_case")]
pub async fn clear_fetched_active_search(
    state: State<'_, Arc<AppState>>,
) -> Result<ClearFetchedActiveSearchResult, String> {
    clear_active_search_feed(state.inner()).await
}

pub async fn query_rss_directory_tree(
    state: &Arc<AppState>,
    req: RssDirectoryRequest,
) -> Result<Vec<RssDirectoryEntryDto>, String> {
    let state = Arc::clone(state);
    tokio::task::spawn_blocking(move || {
        let date = req.date.trim();
        let rows = state
            .db()
            .list_rss_directory(date, req.query.as_deref())
            .map_err(|e| e.to_string())?;
        Ok(rows
            .into_iter()
            .map(|row| RssDirectoryEntryDto {
                id: row.id,
                source_id: row.source_id,
                source_title: row.source_title,
                source_category: row.source_category,
                feed_date: row.feed_date,
                title: row.title,
                translated_title: row.translated_title,
                author: row.author,
                published_at: row.published_at,
                fetched_at: row.fetched_at,
                read_state: parse_read_state(&row.read_state),
                is_recommended: row.is_recommended,
                url: row.url,
                widget_clicked: row.widget_clicked,
                rank_score: row.rank_score,
            })
            .collect())
    })
    .await
    .map_err(|e| e.to_string())?
}

// 51. list_rss_directory_tree
#[tauri::command(rename_all = "snake_case")]
pub async fn list_rss_directory_tree(
    req: RssDirectoryRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<Vec<RssDirectoryEntryDto>, String> {
    query_rss_directory_tree(state.inner(), req).await
}

pub async fn translate_feed_item(
    state: &Arc<AppState>,
    req: TranslateItemRequest,
) -> Result<TranslateItemResult, String> {
    let db = state.db();
    let item = db
        .get_feed_item(&req.item_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("Feed item '{}' not found", req.item_id))?;

    let kind = is_translatable_source(&item.platform, &item.canonical_url)
        .unwrap_or(TranslatableKind::General);

    let mut full_text = item.raw_text.clone();
    let mut full_text_fetched = item.full_text_fetched;

    if !full_text_fetched {
        match kind {
            TranslatableKind::Youtube => {
                let fetched = state
                    .social()
                    .hydrate_full_text(&item.canonical_url, &item.platform)
                    .await
                    .map_err(|e| e.to_string())?;
                if fetched.trim().is_empty() {
                    return Err("未能获取该 YouTube 视频的字幕或音频转写内容".to_owned());
                }
                db.update_feed_item_full_text(&item.id, &fetched)
                    .map_err(|e| e.to_string())?;
                full_text = fetched;
                full_text_fetched = true;
            }
            TranslatableKind::Twitter | TranslatableKind::Arxiv | TranslatableKind::General => {
                match state
                    .social()
                    .hydrate_full_text(&item.canonical_url, &item.platform)
                    .await
                {
                    Ok(fetched)
                        if !fetched.trim().is_empty()
                            && (full_text.trim().is_empty()
                                || fetched.len() > full_text.len()) =>
                    {
                        db.update_feed_item_full_text(&item.id, &fetched)
                            .map_err(|e| e.to_string())?;
                        full_text = fetched;
                        full_text_fetched = true;
                    }
                    Ok(_) => {
                        if full_text.trim().is_empty() {
                            return Err("未能抓取到正文内容，无法翻译".to_owned());
                        }
                    }
                    Err(err) => {
                        if full_text.trim().is_empty() {
                            return Err(err.to_string());
                        }
                        warn!(
                            item_id = %item.id,
                            "best-effort hydrate before translate failed, falling back to existing raw_text: {err}"
                        );
                    }
                }
            }
        }
    }

    let translator = state.content_translator().map_err(|e| e.to_string())?;
    let translated = translator
        .translate_item(kind, &item.title, &full_text)
        .await
        .map_err(|e| e.to_string())?;

    let updated = db
        .update_feed_item_translation(
            &item.id,
            &full_text,
            translated.translated_title.as_deref(),
            &translated.translated_text,
        )
        .map_err(|e| e.to_string())?;
    if !updated {
        return Err("条目正文在翻译期间已更新，请重新点击翻译".to_owned());
    }

    Ok(TranslateItemResult {
        item_id: item.id,
        translated_title: translated.translated_title,
        translated_text: translated.translated_text,
        full_text,
        full_text_fetched,
    })
}

// 53. translate_item
#[tauri::command(rename_all = "snake_case")]
pub async fn translate_item(
    req: TranslateItemRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<TranslateItemResult, String> {
    translate_feed_item(state.inner(), req).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn cancel_collection_task(
    req: CancelCollectionTaskRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<CancelCollectionTaskResult, String> {
    let (cancelled, message) = state.cancel_collection_task(req.task);
    Ok(CancelCollectionTaskResult {
        task: req.task,
        cancelled,
        message,
    })
}

#[tauri::command(rename_all = "snake_case")]
pub async fn clear_generated_profile_and_wiki(
    state: State<'_, Arc<AppState>>,
) -> Result<ClearGeneratedProfileResult, String> {
    let (cleared_watched_docs, preserved_custom_keywords) = state
        .clear_generated_profile_and_wiki()
        .await
        .map_err(|e| e.to_string())?;
    Ok(ClearGeneratedProfileResult {
        cleared_watched_docs: cleared_watched_docs as u32,
        preserved_custom_keywords: preserved_custom_keywords as u32,
    })
}

#[tauri::command(rename_all = "snake_case")]
pub async fn dismiss_chrome_disconnect_dialog(
    state: State<'_, Arc<AppState>>,
) -> Result<(), String> {
    state
        .dismiss_chrome_disconnect_dialog()
        .map_err(|e| e.to_string())
}

// ---------------------------------------------------------------------------
// Content Profiles (delegated directly to C5 `ContentProfileCatalog`)
// ---------------------------------------------------------------------------

fn snapshot_to_content_profiles_dto(
    snap: ContentProfileCatalogSnapshot,
) -> ContentProfilesStateDto {
    let mut items: Vec<_> = snap
        .profiles
        .into_iter()
        .map(|loaded| {
            let id = loaded.definition.id.clone();
            let name = loaded.definition.name.clone();
            let display_name = loaded
                .definition
                .display_name_for_locale(crate::i18n::active_locale().as_code());
            let display_names = loaded.definition.display_names.clone();
            let origin_enum = loaded.origin;
            let definition_json = fs::read_to_string(loaded.dir.join("profile.json"))
                .unwrap_or_else(|_| {
                    serde_json::to_string_pretty(&loaded.definition).unwrap_or_default()
                });
            let rules = ContentProfileRulesDto::from(snap.config.policy_for(&id));
            (
                origin_enum,
                id.clone(),
                ContentProfileDto {
                    id,
                    name,
                    display_name,
                    display_names,
                    origin: origin_enum.as_str().to_owned(),
                    definition_json,
                    match_md: loaded.match_md,
                    analysis_md: loaded.analysis_md,
                    enrichment_md: loaded.enrichment_md,
                    rules,
                },
            )
        })
        .collect();
    items.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    ContentProfilesStateDto {
        default_profile: snap.config.default_profile,
        daily_max_items: snap.config.daily_max_items.min(u32::MAX as usize) as u32,
        max_topic_ratio: snap.config.max_topic_ratio,
        profiles: items.into_iter().map(|(_, _, dto)| dto).collect(),
        load_errors: snap
            .load_errors
            .into_iter()
            .map(|(dir, err)| format!("{dir}: {err}"))
            .collect(),
    }
}

/// Thin DTO projection over `ContentProfileCatalog::snapshot`.
pub fn content_profiles_state_dto(state: &AppState) -> ContentProfilesStateDto {
    snapshot_to_content_profiles_dto(state.profile_catalog().snapshot())
}

#[tauri::command(rename_all = "snake_case")]
pub async fn list_content_profiles(
    state: State<'_, Arc<AppState>>,
) -> Result<ContentProfilesStateDto, String> {
    let state = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || Ok(content_profiles_state_dto(&state)))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command(rename_all = "snake_case")]
pub async fn save_content_profile(
    req: SaveContentProfileRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<ContentProfilesStateDto, String> {
    let state = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || {
        state
            .profile_catalog()
            .save_profile(&req.id, &req.match_md, &req.analysis_md, &req.enrichment_md)
            .map(snapshot_to_content_profiles_dto)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command(rename_all = "snake_case")]
pub async fn clone_content_profile(
    source_id: String,
    new_id: String,
    new_name: String,
    state: State<'_, Arc<AppState>>,
) -> Result<ContentProfilesStateDto, String> {
    let state = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || {
        state
            .profile_catalog()
            .clone_profile(&source_id, &new_id, &new_name)
            .map(snapshot_to_content_profiles_dto)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command(rename_all = "snake_case")]
pub async fn delete_content_profile(
    id: String,
    state: State<'_, Arc<AppState>>,
) -> Result<ContentProfilesStateDto, String> {
    let state = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || {
        state
            .profile_catalog()
            .delete_profile(&id, &state.db())
            .map(snapshot_to_content_profiles_dto)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command(rename_all = "snake_case")]
pub async fn import_content_profile(
    dir: String,
    state: State<'_, Arc<AppState>>,
) -> Result<ContentProfilesStateDto, String> {
    let state = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || {
        state
            .profile_catalog()
            .import_profile(Path::new(dir.trim()))
            .map(snapshot_to_content_profiles_dto)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command(rename_all = "snake_case")]
pub async fn save_content_profiles_config(
    state: ContentProfilesStateDto,
    app_state: State<'_, Arc<AppState>>,
) -> Result<ContentProfilesStateDto, String> {
    let app_state = Arc::clone(app_state.inner());
    tokio::task::spawn_blocking(move || {
        let catalog = app_state.profile_catalog();
        let existing = catalog.config();
        let mut profiles_map = BTreeMap::new();
        for p in state.profiles {
            profiles_map.insert(p.id, ContentProfilePolicy::try_from(p.rules)?);
        }
        let next = ContentProfileCatalogConfig {
            default_profile: state.default_profile,
            daily_max_items: state.daily_max_items as usize,
            max_topic_ratio: state.max_topic_ratio,
            deleted_builtins: existing.deleted_builtins,
            profiles: profiles_map,
        };
        catalog
            .save_config(next)
            .map(snapshot_to_content_profiles_dto)
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

// ---------------------------------------------------------------------------
// tauri-specta Builder & TypeScript export
// ---------------------------------------------------------------------------

/// Manually clears pause/backoff/failure skips, rescans all four tiers, and starts translation.
pub async fn run_trigger_content_translation(
    state: &Arc<AppState>,
) -> Result<ContentTranslationActionResult, String> {
    let res = state
        .submit_translation(crate::task_coordinator::TranslationTrigger::Manual)
        .await?;
    let locale = crate::i18n::active_locale();
    let message = if res.pending > 0 {
        let count = res.pending.to_string();
        crate::i18n::tr_args(locale, "shell.translation.started", &[("count", &count)])
    } else {
        crate::i18n::tr(locale, "shell.translation.allDone")
    };
    Ok(ContentTranslationActionResult {
        accepted: true,
        pending: res.pending,
        message,
    })
}

#[tauri::command(rename_all = "snake_case")]
pub async fn trigger_content_translation(
    state: State<'_, Arc<AppState>>,
) -> Result<ContentTranslationActionResult, String> {
    run_trigger_content_translation(state.inner()).await
}

/// Pauses the background content translation queue, cancels in-flight work, and clears queued items.
pub fn run_pause_content_translation(state: &Arc<AppState>) -> ContentTranslationActionResult {
    let pending = state.pause_translation();
    ContentTranslationActionResult {
        accepted: true,
        pending,
        message: crate::i18n::tr(crate::i18n::active_locale(), "shell.translation.paused"),
    }
}

#[tauri::command(rename_all = "snake_case")]
pub async fn pause_content_translation(
    state: State<'_, Arc<AppState>>,
) -> Result<ContentTranslationActionResult, String> {
    Ok(run_pause_content_translation(state.inner()))
}

/// Builds the `tauri-specta` builder with all IdeaDig IPC commands registered.
pub fn build_specta_builder() -> SpectaBuilder<tauri::Wry> {
    SpectaBuilder::<tauri::Wry>::new().commands(collect_commands![
        get_app_status,
        run_cold_start,
        trigger_daily_sync,
        list_feed,
        record_feed_exposure,
        record_widget_click,
        record_reading_progress,
        submit_feedback,
        list_block_rules,
        add_block_rule,
        remove_block_rule,
        hydrate_item,
        load_comments,
        wiki_list,
        wiki_read,
        wiki_search,
        wiki_graph,
        wiki_history,
        corpus_search,
        upload_personal_doc,
        pi_send_message,
        pi_abort_session,
        pi_list_skills,
        pi_list_sessions,
        pi_confirm_evolution,
        pi_respond_approval,
        studio_list_projects,
        studio_create_doc_blueprint,
        studio_generate_doc_draft,
        studio_export_doc,
        studio_start_pptx,
        get_profile,
        save_profile,
        resolve_profile_suggestion,
        get_interests,
        save_interests,
        accept_interest_candidate,
        list_persona_versions,
        diff_persona_versions,
        rollback_persona_version,
        list_profile_rule_versions,
        diff_profile_rule_versions,
        rollback_profile_rule_version,
        trigger_persona_evolution,
        get_recommender_effectiveness,
        get_methodology,
        save_methodology,
        get_settings,
        theme_preference,
        get_ui_appearance,
        update_ui_appearance,
        resize_desktop_widget,
        move_desktop_widget,
        open_widget_item_in_main,
        mark_feed_item_read_quiet,
        save_settings,
        import_opml,
        test_api_connectivity,
        test_free_services,
        discover_free_llm_endpoints,
        reset_free_service_cooldowns,
        check_chrome_bridge,
        check_diting_update,
        trigger_platform_login,
        list_job_runs,
        open_external_path,
        pick_directory,
        sync_social_bookmarks,
        get_storage_directories,
        update_storage_directory,
        restart_app,
        list_bookmark_tree,
        get_feed_item_detail,
        get_item_filter_log,
        clear_fetched_feed,
        clear_fetched_active_search,
        trigger_active_search,
        list_rss_directory_tree,
        translate_item,
        cancel_collection_task,
        clear_generated_profile_and_wiki,
        dismiss_chrome_disconnect_dialog,
        list_content_profiles,
        save_content_profile,
        clone_content_profile,
        delete_content_profile,
        import_content_profile,
        save_content_profiles_config,
        trigger_content_translation,
        pause_content_translation,
    ])
}

/// Exports generated `tauri-specta` TypeScript bindings to `output_path`.
pub fn export_typescript_bindings(output_path: &Path) -> Result<(), String> {
    build_specta_builder()
        .export(Typescript::default(), output_path)
        .map_err(|e| e.to_string())
}

// ---------------------------------------------------------------------------
// Internal helpers & DTO mappers
// ---------------------------------------------------------------------------

fn emit_pi_chat_event(
    app: &AppHandle,
    session_id: &str,
    turn_id: &str,
    ev: PiStreamEvent,
    state: &Arc<AppState>,
) {
    match ev {
        PiStreamEvent::TextDelta { delta, .. } => {
            let _ = app.emit(
                "pi_chat_event",
                PiChatEvent {
                    session_id: session_id.to_owned(),
                    turn_id: turn_id.to_owned(),
                    kind: PiChatEventKind::Delta,
                    text: Some(delta),
                    tool_name: None,
                    tool_args: None,
                    tool_output: None,
                    citation: None,
                    proposal_summary: None,
                    error: None,
                },
            );
        }
        PiStreamEvent::ThinkingDelta { delta, .. } => {
            let _ = app.emit(
                "pi_chat_event",
                PiChatEvent {
                    session_id: session_id.to_owned(),
                    turn_id: turn_id.to_owned(),
                    kind: PiChatEventKind::Thinking,
                    text: Some(delta),
                    tool_name: None,
                    tool_args: None,
                    tool_output: None,
                    citation: None,
                    proposal_summary: None,
                    error: None,
                },
            );
        }
        PiStreamEvent::ToolStart {
            tool_name, args, ..
        } => {
            let _ = app.emit(
                "pi_chat_event",
                PiChatEvent {
                    session_id: session_id.to_owned(),
                    turn_id: turn_id.to_owned(),
                    kind: PiChatEventKind::ToolStart,
                    text: None,
                    tool_name: Some(tool_name),
                    tool_args: Some(serde_json::to_string(&args).unwrap_or_default()),
                    tool_output: None,
                    citation: None,
                    proposal_summary: None,
                    error: None,
                },
            );
        }
        PiStreamEvent::ToolEnd {
            tool_name,
            is_error,
            output_preview,
            ..
        } => {
            let _ = app.emit(
                "pi_chat_event",
                PiChatEvent {
                    session_id: session_id.to_owned(),
                    turn_id: turn_id.to_owned(),
                    kind: PiChatEventKind::ToolEnd,
                    text: None,
                    tool_name: Some(tool_name.clone()),
                    tool_args: None,
                    tool_output: Some(output_preview),
                    citation: None,
                    proposal_summary: None,
                    error: None,
                },
            );
            if tool_name == "wiki_propose_evolution"
                && !is_error
                && let Some(prop) = state
                    .tool_backend
                    .bind_latest_proposal_context(session_id, turn_id)
            {
                let _ = app.emit(
                    "pi_chat_event",
                    PiChatEvent {
                        session_id: session_id.to_owned(),
                        turn_id: turn_id.to_owned(),
                        kind: PiChatEventKind::EvolutionProposal,
                        text: None,
                        tool_name: None,
                        tool_args: None,
                        tool_output: None,
                        citation: None,
                        proposal_summary: Some(prop.summary),
                        error: None,
                    },
                );
            }
        }
        PiStreamEvent::TurnComplete { full_text, .. } => {
            for cit in extract_inline_citations(&full_text) {
                let _ = app.emit(
                    "pi_chat_event",
                    PiChatEvent {
                        session_id: session_id.to_owned(),
                        turn_id: turn_id.to_owned(),
                        kind: PiChatEventKind::Citation,
                        text: None,
                        tool_name: None,
                        tool_args: None,
                        tool_output: None,
                        citation: Some(cit),
                        proposal_summary: None,
                        error: None,
                    },
                );
            }
            let _ = app.emit(
                "pi_chat_event",
                PiChatEvent {
                    session_id: session_id.to_owned(),
                    turn_id: turn_id.to_owned(),
                    kind: PiChatEventKind::Done,
                    text: Some(full_text),
                    tool_name: None,
                    tool_args: None,
                    tool_output: None,
                    citation: None,
                    proposal_summary: None,
                    error: None,
                },
            );
        }
        PiStreamEvent::Error { message, .. } => {
            let _ = app.emit(
                "pi_chat_event",
                PiChatEvent {
                    session_id: session_id.to_owned(),
                    turn_id: turn_id.to_owned(),
                    kind: PiChatEventKind::Error,
                    text: None,
                    tool_name: None,
                    tool_args: None,
                    tool_output: None,
                    citation: None,
                    proposal_summary: None,
                    error: Some(message),
                },
            );
        }
        PiStreamEvent::SessionReady { .. } => {}
    }
}

fn emit_studio_pptx_log(app: &AppHandle, project_id: &str, ev: &PiStreamEvent) {
    let text = match ev {
        PiStreamEvent::TextDelta { delta, .. } => Some(delta.clone()),
        PiStreamEvent::ToolStart { tool_name, .. } => Some(format!("[tool] {tool_name}...\n")),
        PiStreamEvent::ToolEnd {
            tool_name,
            is_error,
            ..
        } => Some(format!(
            "[tool] {tool_name} {}\n",
            if *is_error { "failed" } else { "done" }
        )),
        _ => None,
    };
    if let Some(t) = text {
        let _ = app.emit(
            "studio_event",
            StudioEvent {
                project_id: project_id.to_owned(),
                kind: StudioEventKind::PptxLog,
                text: Some(t),
                outline: None,
                pptx_path: None,
                slide_summaries: None,
                error: None,
            },
        );
    }
}

fn build_profile_dto(state: &AppState) -> Result<ProfileConfigDto, String> {
    let core = load_profile(&state.paths()).map_err(|e| e.to_string())?;
    let suggestions = state
        .db()
        .list_profile_suggestions(Some("pending"))
        .map_err(|e| e.to_string())?;

    Ok(ProfileConfigDto {
        worldview: core.worldview.into_iter().map(|w| w.statement).collect(),
        stances: core
            .stances
            .into_iter()
            .map(|s| ProfileStance {
                id: s.id,
                position: s.position,
                evidence_refs: s.source_doc_ids,
            })
            .collect(),
        criteria: core
            .criteria
            .into_iter()
            .map(|c| {
                if c.description.trim().is_empty() {
                    c.name
                } else {
                    format!("{}：{}", c.name, c.description)
                }
            })
            .collect(),
        writing_style: WritingStyleProfile {
            tone: core.writing_style.tone,
            structure_preferences: core.writing_style.structure_rules,
            ppt_guidelines: core.writing_style.ppt_rules.join("\n"),
            excerpts: core
                .writing_style
                .samples
                .into_iter()
                .map(|s| s.excerpt)
                .collect(),
        },
        pending_suggestions: suggestions
            .into_iter()
            .map(|s| {
                let kind = parse_suggestion_kind(&s.kind);
                let (summary, reason) = format_profile_suggestion_display(kind, &s.payload_json);
                ProfileSuggestionDto {
                    id: s.id,
                    kind,
                    summary,
                    reason,
                    detail_json: s.payload_json,
                    source_ref: s.source_ref,
                    status: parse_suggestion_status(&s.status),
                    created_at: s.created_at,
                }
            })
            .collect(),
    })
}

fn dto_to_core_profile(dto: &ProfileConfigDto, existing: &ProfileConfig) -> ProfileConfig {
    let mut used_wv: HashSet<usize> = HashSet::new();
    let worldview = dto
        .worldview
        .iter()
        .map(|stmt| {
            let matched = existing
                .worldview
                .iter()
                .enumerate()
                .find(|(idx, w)| !used_wv.contains(idx) && w.statement == *stmt);
            if let Some((idx, prev)) = matched {
                used_wv.insert(idx);
                WorldviewItem {
                    id: prev.id.clone(),
                    statement: stmt.clone(),
                    source_doc_ids: prev.source_doc_ids.clone(),
                }
            } else {
                WorldviewItem {
                    id: format!("wv_{}", Uuid::new_v4().simple()),
                    statement: stmt.clone(),
                    source_doc_ids: Vec::new(),
                }
            }
        })
        .collect();

    let mut used_cr: HashSet<usize> = HashSet::new();
    let criteria = dto
        .criteria
        .iter()
        .map(|line| {
            let (name, desc) = line
                .split_once('：')
                .or_else(|| line.split_once(':'))
                .map(|(a, b)| (a.trim().to_owned(), b.trim().to_owned()))
                .unwrap_or_else(|| (line.clone(), String::new()));
            let matched = existing
                .criteria
                .iter()
                .enumerate()
                .find(|(idx, c)| !used_cr.contains(idx) && c.name == name && c.description == desc);
            if let Some((idx, prev)) = matched {
                used_cr.insert(idx);
                CriterionItem {
                    id: prev.id.clone(),
                    name,
                    description: desc,
                    source_doc_ids: prev.source_doc_ids.clone(),
                }
            } else {
                CriterionItem {
                    id: format!("cr_{}", Uuid::new_v4().simple()),
                    name,
                    description: desc,
                    source_doc_ids: Vec::new(),
                }
            }
        })
        .collect();

    let summary = if !existing.writing_style.summary.trim().is_empty() {
        existing.writing_style.summary.clone()
    } else {
        dto.writing_style.tone.clone()
    };

    let mut used_samples: HashSet<usize> = HashSet::new();
    let samples = dto
        .writing_style
        .excerpts
        .iter()
        .map(|ex| {
            let matched = existing
                .writing_style
                .samples
                .iter()
                .enumerate()
                .find(|(idx, s)| !used_samples.contains(idx) && s.excerpt == *ex);
            if let Some((idx, prev)) = matched {
                used_samples.insert(idx);
                WritingSample {
                    doc_id: prev.doc_id.clone(),
                    excerpt: ex.clone(),
                }
            } else {
                WritingSample {
                    doc_id: format!("sample_{}", Uuid::new_v4().simple()),
                    excerpt: ex.clone(),
                }
            }
        })
        .collect();

    let stance_confidences: HashMap<&str, f64> = existing
        .stances
        .iter()
        .map(|s| (s.id.as_str(), s.confidence))
        .collect();

    ProfileConfig {
        worldview,
        stances: dto
            .stances
            .iter()
            .map(|s| StanceItem {
                id: s.id.clone(),
                position: s.position.clone(),
                confidence: stance_confidences
                    .get(s.id.as_str())
                    .copied()
                    .unwrap_or(0.80)
                    .clamp(0.0, 1.0),
                source_doc_ids: s.evidence_refs.clone(),
            })
            .collect(),
        criteria,
        writing_style: WritingStyle {
            summary,
            tone: dto.writing_style.tone.clone(),
            structure_rules: dto.writing_style.structure_preferences.clone(),
            ppt_rules: dto
                .writing_style
                .ppt_guidelines
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(str::to_owned)
                .collect(),
            samples,
        },
    }
}

fn skeleton_to_dto_interests(
    cfg: &InterestsSkeleton,
    db: &ideadig_core::Database,
) -> InterestsConfigDto {
    let default_dir_id = cfg
        .directions
        .first()
        .map(|d| d.id.clone())
        .unwrap_or_default();

    InterestsConfigDto {
        directions: cfg
            .directions
            .iter()
            .map(|d| InterestDirectionDto {
                id: d.id.clone(),
                name: d.name.clone(),
                description: d.description.clone(),
                nodes: d
                    .nodes
                    .iter()
                    .map(|n| InterestNodeDto {
                        id: n.id.clone(),
                        name: n.name.clone(),
                        origin: match n.source.as_str() {
                            "user" => InterestNodeOrigin::User,
                            "discovered" => InterestNodeOrigin::Discovered,
                            _ => InterestNodeOrigin::Seed,
                        },
                    })
                    .collect(),
            })
            .collect(),
        custom_keywords: cfg
            .custom_keywords
            .iter()
            .map(|n| InterestNodeDto {
                id: n.id.clone(),
                name: n.name.clone(),
                origin: match n.source.as_str() {
                    "user" => InterestNodeOrigin::User,
                    "discovered" => InterestNodeOrigin::Discovered,
                    _ => InterestNodeOrigin::Seed,
                },
            })
            .collect(),
        pending_candidates: cfg
            .pending_candidates
            .iter()
            .map(|c| {
                let source_title = c
                    .source_item_id
                    .as_deref()
                    .and_then(|id| db.get_article(id).ok().flatten())
                    .map(|it| it.title)
                    .unwrap_or_else(|| c.name.clone());
                PendingInterestCandidateDto {
                    id: c.id.clone(),
                    proposed_name: c.name.clone(),
                    suggested_direction_id: c
                        .suggested_direction_id
                        .clone()
                        .unwrap_or_else(|| default_dir_id.clone()),
                    rationale: if c.reason.is_empty() {
                        c.description.clone()
                    } else {
                        c.reason.clone()
                    },
                    source_title,
                    novel_signal: 0.80,
                    created_at: c.created_at.clone(),
                }
            })
            .collect(),
    }
}

pub fn dto_to_skeleton_interests(
    dto: &InterestsConfigDto,
    existing: &InterestsSkeleton,
) -> InterestsSkeleton {
    let existing_nodes: HashMap<&str, &InterestNodeSkeleton> = existing
        .directions
        .iter()
        .flat_map(|d| d.nodes.iter())
        .chain(existing.custom_keywords.iter())
        .map(|n| (n.id.as_str(), n))
        .collect();

    let map_node = |n: &InterestNodeDto, force_user: bool| -> InterestNodeSkeleton {
        let prev = existing_nodes.get(n.id.as_str()).copied();
        let is_new_or_renamed = match prev {
            None => true,
            Some(old) => old.name.trim() != n.name.trim(),
        };
        let source = if force_user || is_new_or_renamed {
            "user".to_owned()
        } else {
            match n.origin {
                InterestNodeOrigin::Seed => "seed".to_owned(),
                InterestNodeOrigin::User => "user".to_owned(),
                InterestNodeOrigin::Discovered => "discovered".to_owned(),
            }
        };
        InterestNodeSkeleton {
            id: n.id.clone(),
            name: n.name.clone(),
            description: prev
                .map(|old| old.description.clone())
                .unwrap_or_default(),
            source,
        }
    };

    InterestsSkeleton {
        directions: dto
            .directions
            .iter()
            .map(|d| DirectionSkeleton {
                id: d.id.clone(),
                name: d.name.clone(),
                description: d.description.clone(),
                nodes: d.nodes.iter().map(|n| map_node(n, false)).collect(),
            })
            .collect(),
        custom_keywords: dto
            .custom_keywords
            .iter()
            .map(|n| map_node(n, true))
            .collect(),
        pending_candidates: existing.pending_candidates.clone(),
    }
}

pub fn build_settings_dto(state: &AppState) -> Result<SettingsConfig, String> {
    let paths = state.paths();
    let secrets = state.secrets();
    let db = state.db();
    let settings = load_settings(&paths).map_err(|e| e.to_string())?;
    let prefs = state
        .ui_prefs
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();

    let catalog = state.profile_catalog();

    let rss_sources = db
        .list_sources(Some("rss"))
        .map_err(|e| e.to_string())?;
    let rss_feeds: Vec<RssFeedSource> = rss_sources
        .into_iter()
        .map(|s| {
            let parsed: Value = serde_json::from_str(&s.config_json).unwrap_or(Value::Null);
            let xml_url = parsed
                .get("xml_url")
                .or_else(|| parsed.get("url"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let title = parsed
                .get("title")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .filter(|t| !t.is_empty())
                .unwrap_or_else(|| xml_url.clone());
            let category = parsed
                .get("category")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let profile_route = catalog.resolve_route(parsed.get("profile_route"));
            RssFeedSource {
                id: s.id,
                title,
                xml_url,
                category,
                enabled: s.enabled,
                last_sync_at: s.last_sync_at,
                last_error: s.last_error,
                profile_route,
            }
        })
        .collect();

    let all_search = ["twitter", "zhihu", "reddit", "hn", "arxiv", "youtube"];
    let active_search_platforms = all_search
        .iter()
        .map(|p| {
            let norm = normalize_search_platform(p);
            let profile_route = settings
                .search_platform_profiles
                .get(&norm)
                .filter(|id| catalog.get(id).is_some())
                .cloned();
            PlatformToggleConfig {
                platform: (*p).to_owned(),
                enabled: settings.enabled_search_platforms.iter().any(|e| e == p),
                profile_route,
            }
        })
        .collect();

    let all_bm = ["twitter", "zhihu", "weibo", "reddit"];
    let bookmark_platforms = all_bm
        .iter()
        .map(|p| PlatformToggleConfig {
            platform: (*p).to_owned(),
            enabled: settings.enabled_bookmark_platforms.iter().any(|e| e == p),
            profile_route: None,
        })
        .collect();
    let fetched_bm_counts = db.count_bookmarks_by_platform().unwrap_or_default();
    let remote_bm_totals = db.list_bookmark_remote_totals().unwrap_or_default();
    let bookmark_platform_stats = all_bm
        .iter()
        .map(|p| {
            let fetched = fetched_bm_counts.get(*p).copied().unwrap_or(0) as u32;
            let remote_total = remote_bm_totals
                .get(*p)
                .copied()
                .map(|n| (n as u32).max(fetched));
            PlatformBookmarkStat {
                platform: (*p).to_owned(),
                fetched_count: fetched,
                remote_total,
            }
        })
        .collect();

    let llm_api_key_configured = secrets.get_openrouter_token().is_some();
    let asr_api_key_configured = secrets.get_asr_api_key().is_some();
    let local_llm_api_key_configured = secrets.get_local_llm_api_key().is_some();
    let local_asr_api_key_configured = secrets.get_local_asr_api_key().is_some();
    let deeplx_token_configured = secrets.get_deeplx_token().is_some();
    let local_llm_available = state.local_model_health.llm.is_available();
    let local_llm_last_error = state.local_model_health.llm.last_error();
    let local_asr_available = state.local_model_health.asr.is_available();
    let local_asr_last_error = state.local_model_health.asr.last_error();
    let free_service_health = state.cached_free_service_health();

    let skill_dirs = collect_skill_dirs(&paths.skills_dir(), &settings.extra_skill_dirs);

    Ok(SettingsConfig {
        rss_feeds,
        active_search_platforms,
        active_search_max_per_hour: settings.active_search_max_per_hour,
        active_search_interval_mins: settings.active_search_interval_mins,
        bookmark_platforms,
        bookmark_platform_stats,
        max_bookmarks_per_platform: settings.max_bookmarks_per_platform as u32,
        corpus_dirs: settings
            .corpus_dirs
            .iter()
            .map(|p| p.display().to_string())
            .collect(),
        skill_dirs,
        llm_base_url: settings.llm_base_url,
        llm_model: settings.llm_model,
        llm_api_key_configured,
        llm_api_key_input: None,
        asr_base_url: settings.asr_base_url,
        asr_model: settings.asr_model,
        asr_api_key_configured,
        asr_api_key_input: None,
        local_llm_base_url: settings.local_llm_base_url,
        local_llm_model: settings.local_llm_model,
        local_llm_api_key_configured,
        local_llm_api_key_input: None,
        local_llm_available,
        local_llm_last_error,
        local_asr_base_url: settings.local_asr_base_url,
        local_asr_model: settings.local_asr_model,
        local_asr_api_key_configured,
        local_asr_api_key_input: None,
        local_asr_available,
        local_asr_last_error,
        free_llm_fallback_enabled: settings.free_llm_fallback_enabled,
        free_llm_auto_discover: settings.free_llm_auto_discover,
        deeplx_urls: settings.deeplx_urls,
        deeplx_token_configured,
        deeplx_token_input: None,
        free_service_health,
        recommendation: RecommendationConfigDto::from(settings.recommendation),
        schedule_cron: settings.schedule_cron,
        schedule_time_label: prefs.schedule_time_label,
        rss_interval_mins: settings.rss_interval_mins,
        bookmark_interval_mins: settings.bookmark_interval_mins,
        active_search_schedule_mins: settings.active_search_schedule_mins,
        diting_auto_update: settings.diting_auto_update,
        debug_recommendation_log: settings.debug_recommendation_log,
        tray_enabled: prefs.tray_enabled,
        catch_up_on_start: prefs.catch_up_on_start,
        theme: ThemeMode::from_preference(&prefs.theme),
        desktop_widget_enabled: prefs.desktop_widget_enabled,
        ui_font_family: prefs.ui_font_family,
        ui_font_size: prefs.ui_font_size,
        widget_font_family: prefs.widget_font_family,
        widget_font_size: prefs.widget_font_size,
        widget_feed_mode: WidgetFeedMode::from_preference(&prefs.widget_feed_mode),
        widget_page_interval_secs: prefs.widget_page_interval_secs,
    })
}

fn map_studio_project_row(
    row: StudioProjectRow,
    pptx_meta_map: &HashMap<String, StudioPptxMeta>,
) -> StudioProject {
    let blueprint = row
        .blueprint_json
        .as_deref()
        .and_then(|raw| serde_json::from_str::<DocumentBlueprint>(raw).ok())
        .map(|bp| core_to_dto_blueprint(&bp));

    let meta = pptx_meta_map.get(&row.id);
    let pptx_phase = meta.and_then(|m| m.pptx_phase.as_deref()).map(|s| match s {
        "build" => StudioPptxPhaseDto::Build,
        "revise" => StudioPptxPhaseDto::Revise,
        _ => StudioPptxPhaseDto::Outline,
    });

    StudioProject {
        id: row.id.clone(),
        topic: row.topic,
        output_kind: match row.output_kind.as_str() {
            "report" => OutputKind::Report,
            "speech" => OutputKind::Speech,
            "ppt" => OutputKind::Ppt,
            _ => OutputKind::Article,
        },
        pi_session_id: row.pi_session_id,
        blueprint,
        draft_md: row.draft_md.unwrap_or_default(),
        pptx_phase,
        pptx_outline: meta.map(|m| m.pptx_outline.clone()).unwrap_or_default(),
        pptx_path: meta
            .and_then(|m| m.pptx_path.clone())
            .or_else(|| (row.output_kind == "ppt").then(|| row.last_export_path.clone()).flatten()),
        pptx_slide_summaries: meta
            .map(|m| m.pptx_slide_summaries.clone())
            .unwrap_or_default(),
        last_export_path: row.last_export_path,
        updated_at: row.updated_at,
    }
}

fn core_to_dto_blueprint(bp: &DocumentBlueprint) -> DocumentBlueprintDto {
    DocumentBlueprintDto {
        thesis: bp.core_thesis.clone(),
        methodology_lenses: bp.methodology_lenses.clone(),
        sections: bp
            .sections
            .iter()
            .enumerate()
            .map(|(i, s)| BlueprintSectionDto {
                id: format!("sec_{}", i + 1),
                heading: s.heading.clone(),
                key_points: s.key_points.clone(),
                citations: s.evidence_refs.clone(),
            })
            .collect(),
        counter_arguments: bp
            .counterarguments_to_address
            .iter()
            .map(|c| {
                if c.response_strategy.is_empty() {
                    c.view.clone()
                } else {
                    format!("{} — {}", c.view, c.response_strategy)
                }
            })
            .collect(),
        references: bp
            .references
            .iter()
            .map(|r| BlueprintRefDto {
                id: r.ref_id.clone(),
                label: r.label.clone(),
                locator: r.locator.clone(),
            })
            .collect(),
    }
}

fn dto_to_core_blueprint(dto: &DocumentBlueprintDto) -> DocumentBlueprint {
    DocumentBlueprint {
        title_candidates: Vec::new(),
        core_thesis: dto.thesis.clone(),
        methodology_lenses: dto.methodology_lenses.clone(),
        sections: dto
            .sections
            .iter()
            .map(|s| BlueprintSection {
                heading: s.heading.clone(),
                key_points: s.key_points.clone(),
                evidence_refs: s.citations.clone(),
                suggested_table_or_callout: None,
            })
            .collect(),
        counterarguments_to_address: dto
            .counter_arguments
            .iter()
            .map(|c| BlueprintCounterargument {
                view: c.clone(),
                response_strategy: String::new(),
                evidence_refs: Vec::new(),
            })
            .collect(),
        references: dto
            .references
            .iter()
            .map(|r| BlueprintReference {
                ref_id: r.id.clone(),
                label: r.label.clone(),
                locator: r.locator.clone(),
            })
            .collect(),
    }
}

async fn fetch_and_parse_arxiv_pdf(cache_dir: &Path, url: &str) -> Result<String, String> {
    let pdf_url = if url.contains("/abs/") {
        format!("{}.pdf", url.replace("/abs/", "/pdf/"))
    } else if url.contains("/html/") {
        format!("{}.pdf", url.replace("/html/", "/pdf/"))
    } else if url.ends_with(".pdf") {
        url.to_owned()
    } else {
        format!("{url}.pdf")
    };

    let bytes = reqwest::get(&pdf_url)
        .await
        .map_err(|e| format!("failed to fetch arXiv PDF: {e}"))?
        .error_for_status()
        .map_err(|e| format!("arXiv PDF HTTP error: {e}"))?
        .bytes()
        .await
        .map_err(|e| format!("failed to read arXiv PDF bytes: {e}"))?;

    let pdf_dir = cache_dir.join("arxiv-pdf");
    fs::create_dir_all(&pdf_dir).map_err(|e| e.to_string())?;
    let tmp_pdf = pdf_dir.join(format!("{}.pdf", Uuid::new_v4().simple()));
    fs::write(&tmp_pdf, &bytes).map_err(|e| e.to_string())?;

    let parsed = parse_file(&tmp_pdf).map_err(|e| format!("arXiv PDF parse failed: {e}"));
    let _ = fs::remove_file(&tmp_pdf);
    parsed.map(|doc| doc.extracted_text)
}

fn parse_tags_json(raw: Option<&str>) -> Vec<String> {
    let Some(json_str) = raw.filter(|s| !s.trim().is_empty()) else {
        return Vec::new();
    };
    serde_json::from_str::<Vec<String>>(json_str).unwrap_or_default()
}

fn parse_enrichment_json(raw: Option<&str>) -> Option<EnrichmentDto> {
    let json_str = raw.filter(|s| !s.trim().is_empty())?;
    serde_json::from_str::<EnrichmentDto>(json_str).ok()
}

fn parse_methodology_notes(raw: Option<&str>) -> Vec<MethodologyNoteDto> {
    let Some(json_str) = raw.filter(|s| !s.trim().is_empty()) else {
        return Vec::new();
    };
    let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(json_str) else {
        return Vec::new();
    };
    arr.into_iter()
        .filter_map(|v| {
            let method = v
                .get("method")
                .or_else(|| v.get("methodology"))
                .or_else(|| v.get("name"))
                .and_then(Value::as_str)?
                .to_owned();
            let insight = v
                .get("insight")
                .or_else(|| v.get("note"))
                .or_else(|| v.get("analysis"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            Some(MethodologyNoteDto { method, insight })
        })
        .collect()
}

fn parse_read_state(raw: &str) -> ReadState {
    match raw {
        "read" => ReadState::Read,
        "like" | "agreed" => ReadState::Like,
        "dislike" | "useless" => ReadState::Dislike,
        "not_interested" => ReadState::NotInterested,
        "disagree" | "disagreed" => ReadState::Disagree,
        _ => ReadState::Unread,
    }
}

fn parse_wiki_page_type(raw: &str) -> WikiPageType {
    match raw {
        "direction" => WikiPageType::Direction,
        "concept" => WikiPageType::Concept,
        "claim" => WikiPageType::Claim,
        "contradiction" => WikiPageType::Contradiction,
        "opportunity" => WikiPageType::Opportunity,
        _ => WikiPageType::Digest,
    }
}

fn wiki_page_type_str(t: WikiPageType) -> &'static str {
    match t {
        WikiPageType::Direction => "direction",
        WikiPageType::Concept => "concept",
        WikiPageType::Claim => "claim",
        WikiPageType::Digest => "digest",
        WikiPageType::Contradiction => "contradiction",
        WikiPageType::Opportunity => "opportunity",
    }
}

fn parse_wiki_edge_relation(raw: &str) -> WikiEdgeRelation {
    match raw {
        "builds_on" => WikiEdgeRelation::BuildsOn,
        "contradicts" => WikiEdgeRelation::Contradicts,
        "inspires" => WikiEdgeRelation::Inspires,
        "supports" => WikiEdgeRelation::Supports,
        _ => WikiEdgeRelation::Related,
    }
}

pub fn parse_suggestion_kind(raw: &str) -> ProfileSuggestionKind {
    match raw.trim() {
        "stance_add" => ProfileSuggestionKind::StanceAdd,
        "stance_update" => ProfileSuggestionKind::StanceUpdate,
        "criterion_add" | "criteria_add" => ProfileSuggestionKind::CriterionAdd,
        "criterion_update" | "criteria_update" => ProfileSuggestionKind::CriterionUpdate,
        "worldview_hint" | "worldview_add" | "worldview_update" => {
            ProfileSuggestionKind::WorldviewHint
        }
        "style_update" => ProfileSuggestionKind::StyleUpdate,
        _ => ProfileSuggestionKind::StanceUpdate,
    }
}

fn clean_suggestion_text(raw: &str) -> String {
    strip_think_tags(raw).trim().to_owned()
}

fn extract_suggestion_str(payload: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        payload
            .get(*key)
            .and_then(Value::as_str)
            .map(clean_suggestion_text)
            .filter(|s| !s.is_empty())
    })
}

fn extract_suggestion_str_list(payload: &Value, keys: &[&str]) -> Vec<String> {
    for key in keys {
        if let Some(arr) = payload.get(*key).and_then(Value::as_array) {
            let items: Vec<String> = arr
                .iter()
                .filter_map(Value::as_str)
                .map(clean_suggestion_text)
                .filter(|s| !s.is_empty())
                .collect();
            if !items.is_empty() {
                return items;
            }
        }
    }
    Vec::new()
}

fn format_name_description(payload: &Value) -> Option<String> {
    let name = extract_suggestion_str(payload, &["name", "title", "proposed_name"]);
    let desc = extract_suggestion_str(
        payload,
        &["description", "proposed_description", "rule", "summary", "content"],
    );
    match (name, desc) {
        (Some(n), Some(d)) if n == d => Some(n),
        (Some(n), Some(d)) => Some(format!("{n}：{d}")),
        (Some(n), None) => Some(n),
        (None, Some(d)) => Some(d),
        (None, None) => None,
    }
}

fn fallback_object_summary(payload: &Value) -> String {
    if let Some(pair) = format_name_description(payload) {
        return pair;
    }
    if let Some(text) = extract_suggestion_str(
        payload,
        &[
            "summary",
            "proposed_position",
            "position",
            "statement",
            "proposed_statement",
            "description",
            "tone",
            "name",
            "title",
            "content",
            "reason",
        ],
    ) {
        return text;
    }
    if let Some(map) = payload.as_object() {
        let mut entries: Vec<(&String, String)> = map
            .iter()
            .filter(|(k, _)| {
                !matches!(
                    k.as_str(),
                    "id" | "stance_id"
                        | "criterion_id"
                        | "worldview_id"
                        | "kind"
                        | "status"
                        | "source_ref"
                        | "confidence"
                        | "reason"
                        | "rationale"
                )
            })
            .filter_map(|(k, v)| {
                let s = clean_suggestion_text(v.as_str()?);
                (!s.is_empty()).then_some((k, s))
            })
            .collect();
        entries.sort_by(|a, b| a.0.cmp(b.0));
        if !entries.is_empty() {
            return entries
                .into_iter()
                .map(|(_, s)| s)
                .collect::<Vec<_>>()
                .join(" · ");
        }
    }
    "画像更新建议".to_owned()
}

/// Formats a `profile_suggestions` row into clean human-readable `(summary, reason)` text,
/// ensuring raw JSON or `<think>` reasoning markup never leaks to the UI.
pub fn format_profile_suggestion_display(
    kind: ProfileSuggestionKind,
    payload_json: &str,
) -> (String, Option<String>) {
    let Ok(payload) = serde_json::from_str::<Value>(payload_json) else {
        let cleaned = clean_suggestion_text(payload_json);
        let summary = if cleaned.is_empty() {
            "画像更新建议".to_owned()
        } else {
            cleaned
        };
        return (summary, None);
    };

    if let Some(s) = payload.as_str() {
        let cleaned = clean_suggestion_text(s);
        let summary = if cleaned.is_empty() {
            "画像更新建议".to_owned()
        } else {
            cleaned
        };
        return (summary, None);
    }

    let reason = extract_suggestion_str(&payload, &["reason", "rationale"]);
    let summary = match kind {
        ProfileSuggestionKind::CriterionAdd | ProfileSuggestionKind::CriterionUpdate => {
            format_name_description(&payload).unwrap_or_else(|| fallback_object_summary(&payload))
        }
        ProfileSuggestionKind::StanceAdd | ProfileSuggestionKind::StanceUpdate => {
            extract_suggestion_str(
                &payload,
                &[
                    "proposed_position",
                    "position",
                    "summary",
                    "statement",
                    "claim",
                    "description",
                    "content",
                ],
            )
            .unwrap_or_else(|| fallback_object_summary(&payload))
        }
        ProfileSuggestionKind::WorldviewHint => extract_suggestion_str(
            &payload,
            &[
                "statement",
                "proposed_statement",
                "summary",
                "description",
                "content",
            ],
        )
        .unwrap_or_else(|| fallback_object_summary(&payload)),
        ProfileSuggestionKind::StyleUpdate => {
            let mut parts = Vec::new();
            if let Some(tone) = extract_suggestion_str(&payload, &["tone"]) {
                parts.push(format!("语气：{tone}"));
            }
            let rules =
                extract_suggestion_str_list(&payload, &["structure_rules", "structure_preferences"]);
            if !rules.is_empty() {
                parts.push(format!("结构偏好：{}", rules.join("；")));
            }
            let ppt = extract_suggestion_str_list(&payload, &["ppt_rules", "ppt_guidelines"]);
            if !ppt.is_empty() {
                parts.push(format!("PPT 规范：{}", ppt.join("；")));
            }
            if parts.is_empty() {
                fallback_object_summary(&payload)
            } else {
                parts.join("；")
            }
        }
    };

    let reason = reason.filter(|r| r != &summary);
    (summary, reason)
}

/// Applies an accepted `profile_suggestions` item to `ProfileConfig` without ever
/// persisting raw JSON strings into user-facing profile fields.
pub fn apply_profile_suggestion_to_config(
    profile: &mut ProfileConfig,
    kind_raw: &str,
    payload_json: &str,
    source_ref: &str,
) {
    let kind = parse_suggestion_kind(kind_raw);
    let payload: Value = serde_json::from_str(payload_json).unwrap_or(Value::Null);
    let source_doc_ids = if source_ref.trim().is_empty() {
        Vec::new()
    } else {
        vec![source_ref.to_owned()]
    };

    match kind {
        ProfileSuggestionKind::StanceAdd => {
            let Some(position) = extract_suggestion_str(
                &payload,
                &[
                    "proposed_position",
                    "position",
                    "summary",
                    "statement",
                    "claim",
                    "description",
                    "content",
                ],
            ) else {
                return;
            };
            let confidence = payload
                .get("confidence")
                .and_then(Value::as_f64)
                .unwrap_or(0.75)
                .clamp(0.0, 1.0);
            profile.stances.push(StanceItem {
                id: format!("st_{}", Uuid::new_v4().simple()),
                position,
                confidence,
                source_doc_ids,
            });
        }
        ProfileSuggestionKind::StanceUpdate => {
            let stance_id = payload.get("stance_id").and_then(Value::as_str);
            let new_pos = extract_suggestion_str(
                &payload,
                &[
                    "proposed_position",
                    "position",
                    "summary",
                    "statement",
                    "claim",
                    "description",
                    "content",
                ],
            );
            let new_conf = payload.get("confidence").and_then(Value::as_f64);
            if let Some(st) = profile
                .stances
                .iter_mut()
                .find(|s| stance_id.is_some_and(|id| s.id == id))
            {
                if let Some(pos) = new_pos {
                    st.position = pos;
                }
                if let Some(conf) = new_conf {
                    st.confidence = conf.clamp(0.0, 1.0);
                }
                if !source_ref.is_empty() && !st.source_doc_ids.iter().any(|r| r == source_ref) {
                    st.source_doc_ids.push(source_ref.to_owned());
                }
            } else if let Some(pos) = new_pos {
                profile.stances.push(StanceItem {
                    id: format!("st_{}", Uuid::new_v4().simple()),
                    position: pos,
                    confidence: new_conf.unwrap_or(0.75).clamp(0.0, 1.0),
                    source_doc_ids,
                });
            }
        }
        ProfileSuggestionKind::CriterionAdd | ProfileSuggestionKind::CriterionUpdate => {
            let criterion_id = payload.get("criterion_id").and_then(Value::as_str);
            let name = extract_suggestion_str(&payload, &["name", "title", "proposed_name"]);
            let desc = extract_suggestion_str(
                &payload,
                &["description", "proposed_description", "rule", "summary", "content"],
            );
            if name.is_none() && desc.is_none() {
                return;
            }
            if let Some(existing) = profile.criteria.iter_mut().find(|c| {
                criterion_id.is_some_and(|id| c.id == id)
                    || name.as_deref().is_some_and(|n| !n.is_empty() && c.name == n)
            }) {
                if let Some(n) = name {
                    existing.name = n;
                }
                if let Some(d) = desc {
                    existing.description = d;
                }
                if !source_ref.is_empty()
                    && !existing.source_doc_ids.iter().any(|r| r == source_ref)
                {
                    existing.source_doc_ids.push(source_ref.to_owned());
                }
            } else {
                profile.criteria.push(CriterionItem {
                    id: format!("cr_{}", Uuid::new_v4().simple()),
                    name: name.unwrap_or_default(),
                    description: desc.unwrap_or_default(),
                    source_doc_ids,
                });
            }
        }
        ProfileSuggestionKind::WorldviewHint => {
            if let Some(stmt) = extract_suggestion_str(
                &payload,
                &[
                    "statement",
                    "proposed_statement",
                    "summary",
                    "description",
                    "content",
                ],
            ) {
                profile.worldview.push(WorldviewItem {
                    id: format!("wv_{}", Uuid::new_v4().simple()),
                    statement: stmt,
                    source_doc_ids,
                });
            }
        }
        ProfileSuggestionKind::StyleUpdate => {
            if let Some(tone) = extract_suggestion_str(&payload, &["tone"]) {
                profile.writing_style.tone = tone;
            }
            for rule in extract_suggestion_str_list(
                &payload,
                &["structure_rules", "structure_preferences"],
            ) {
                if !profile.writing_style.structure_rules.contains(&rule) {
                    profile.writing_style.structure_rules.push(rule);
                }
            }
            for rule in extract_suggestion_str_list(&payload, &["ppt_rules", "ppt_guidelines"]) {
                if !profile.writing_style.ppt_rules.contains(&rule) {
                    profile.writing_style.ppt_rules.push(rule);
                }
            }
        }
    }
}

fn parse_suggestion_status(raw: &str) -> ProfileSuggestionStatus {
    match raw {
        "accepted" => ProfileSuggestionStatus::Accepted,
        "dismissed" => ProfileSuggestionStatus::Dismissed,
        _ => ProfileSuggestionStatus::Pending,
    }
}

fn parse_job_kind(raw: &str) -> JobKind {
    match raw {
        "cold_start" => JobKind::ColdStart,
        "active_search" => JobKind::ActiveSearch,
        "bookmark_sync" => JobKind::BookmarkSync,
        "wiki_evolve" => JobKind::WikiEvolve,
        "doc_ingest" => JobKind::DocIngest,
        "profile_reconcile" => JobKind::ProfileReconcile,
        _ => JobKind::DailySync,
    }
}

fn parse_job_status(raw: &str) -> JobStatus {
    match raw {
        "running" => JobStatus::Running,
        "failed" => JobStatus::Failed,
        "cancelled" => JobStatus::Cancelled,
        _ => JobStatus::Succeeded,
    }
}

fn extract_string(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn extract_string_list(v: &Value, key: &str) -> Vec<String> {
    v.get(key)
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn extract_sources(fm: &Value) -> Vec<WikiSourceRef> {
    fm.get("sources")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .enumerate()
                .map(|(i, item)| {
                    if let Some(s) = item.as_str() {
                        WikiSourceRef {
                            id: format!("S{}", i + 1),
                            kind: "source".to_owned(),
                            title: s.to_owned(),
                            locator: s.to_owned(),
                            captured_at: String::new(),
                        }
                    } else {
                        WikiSourceRef {
                            id: item
                                .get("ref_id")
                                .or_else(|| item.get("id"))
                                .and_then(Value::as_str)
                                .map(str::to_owned)
                                .unwrap_or_else(|| format!("S{}", i + 1)),
                            kind: item
                                .get("kind")
                                .and_then(Value::as_str)
                                .unwrap_or("source")
                                .to_owned(),
                            title: item
                                .get("title")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_owned(),
                            locator: item
                                .get("locator")
                                .or_else(|| item.get("url"))
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_owned(),
                            captured_at: item
                                .get("captured_at")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_owned(),
                        }
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

fn extract_links(fm: &Value) -> Vec<WikiLinkRef> {
    fm.get("links")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let target = item.get("target").and_then(Value::as_str)?.to_owned();
                    let relation = item
                        .get("relation")
                        .and_then(Value::as_str)
                        .map(parse_wiki_edge_relation)
                        .unwrap_or(WikiEdgeRelation::Related);
                    Some(WikiLinkRef { target, relation })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn extract_methodology_names(md: &str) -> Vec<String> {
    md.lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            let heading = trimmed.strip_prefix("## ")?;
            let clean = heading
                .trim_start_matches(|c: char| c.is_ascii_digit() || c == '.' || c == ' ')
                .trim();
            (!clean.is_empty()).then(|| clean.to_owned())
        })
        .collect()
}

fn format_profile_summary(profile: &ProfileConfig) -> String {
    let mut parts = Vec::new();
    if !profile.worldview.is_empty() {
        let wv: Vec<&str> = profile
            .worldview
            .iter()
            .take(3)
            .map(|w| w.statement.as_str())
            .collect();
        parts.push(format!("世界观：{}", wv.join("；")));
    }
    if !profile.stances.is_empty() {
        let st: Vec<String> = profile
            .stances
            .iter()
            .take(4)
            .map(|s| format!("{}（置信度 {:.2}）", s.position, s.confidence))
            .collect();
        parts.push(format!("核心立场：{}", st.join("；")));
    }
    parts.join("\n")
}

fn extract_inline_citations(text: &str) -> Vec<PiCitationDto> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(open) = rest.find('[') {
        let after_open = &rest[open + 1..];
        let Some(close) = after_open.find(']') else {
            break;
        };
        let inner = &after_open[..close];
        if let Some(slug) = inner.strip_prefix("W:")
            && !slug.is_empty()
            && seen.insert(inner.to_owned())
        {
            out.push(PiCitationDto {
                code: inner.to_owned(),
                title: slug.to_owned(),
                target_id: slug.to_owned(),
                kind: PiCitationKind::Wiki,
            });
        } else if let Some(src) = inner.strip_prefix("S:")
            && !src.is_empty()
            && seen.insert(inner.to_owned())
        {
            let kind = if src.starts_with("http://") || src.starts_with("https://") {
                PiCitationKind::Source
            } else {
                PiCitationKind::Corpus
            };
            out.push(PiCitationDto {
                code: inner.to_owned(),
                title: src.to_owned(),
                target_id: src.to_owned(),
                kind,
            });
        }
        rest = &after_open[close + 1..];
    }
    out
}

fn parse_slide_outline_from_text(text: &str) -> Vec<SlideOutlineItemDto> {
    if let Ok(json_str) = ideadig_core::extract_json_payload(text) {
        if let Ok(list) = serde_json::from_str::<Vec<SlideOutlineItemDto>>(&json_str)
            && !list.is_empty()
        {
            return list;
        }
        if let Ok(val) = serde_json::from_str::<Value>(&json_str)
            && let Some(arr) = val
                .get("slides")
                .or_else(|| val.get("outline"))
                .and_then(Value::as_array)
        {
            let parsed: Vec<SlideOutlineItemDto> = arr
                .iter()
                .enumerate()
                .filter_map(|(i, v)| {
                    let title = v.get("title").and_then(Value::as_str)?.to_owned();
                    Some(SlideOutlineItemDto {
                        index: v
                            .get("index")
                            .and_then(Value::as_u64)
                            .map(|n| n as u32)
                            .unwrap_or((i + 1) as u32),
                        title,
                        core_claim: v
                            .get("core_claim")
                            .or_else(|| v.get("claim"))
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        visual_suggestion: v
                            .get("visual_suggestion")
                            .or_else(|| v.get("visual"))
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        citations: extract_string_list(v, "citations"),
                        speaker_notes: v
                            .get("speaker_notes")
                            .or_else(|| v.get("notes"))
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                    })
                })
                .collect();
            if !parsed.is_empty() {
                return parsed;
            }
        }
    }

    // Fallback: extract Markdown headings as slide items.
    let mut slides = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(title) = trimmed
            .strip_prefix("### ")
            .or_else(|| trimmed.strip_prefix("## "))
        {
            let idx = (slides.len() + 1) as u32;
            slides.push(SlideOutlineItemDto {
                index: idx,
                title: title.trim().to_owned(),
                core_claim: String::new(),
                visual_suggestion: String::new(),
                citations: Vec::new(),
                speaker_notes: String::new(),
            });
        }
    }
    slides
}

fn pptx_artifact_signature(export_dir: &Path) -> Option<(PathBuf, std::time::SystemTime, u64)> {
    let path = find_generated_pptx(export_dir)?;
    let meta = fs::metadata(&path).ok()?;
    let modified = meta.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH);
    Some((path, modified, meta.len()))
}

fn find_generated_pptx(export_dir: &Path) -> Option<PathBuf> {
    let default_deck = export_dir.join("deck.pptx");
    if default_deck.is_file() {
        return Some(default_deck);
    }
    let entries = fs::read_dir(export_dir).ok()?;
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    for entry in entries.flatten() {
        let path = entry.path();
        if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("pptx"))
        {
            let modified = entry
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
            if best.as_ref().is_none_or(|(t, _)| modified >= *t) {
                best = Some((modified, path));
            }
        }
    }
    best.map(|(_, p)| p)
}

fn extract_hhmm(label: &str) -> Option<String> {
    for token in label.split_whitespace() {
        let parts: Vec<&str> = token.split(':').collect();
        if parts.len() == 2
            && parts[0].len() <= 2
            && parts[1].len() == 2
            && parts[0].parse::<u32>().is_ok_and(|h| h <= 23)
            && parts[1].parse::<u32>().is_ok_and(|m| m <= 59)
        {
            return Some(format!("{:02}:{}", parts[0].parse::<u32>().ok()?, parts[1]));
        }
    }
    None
}

fn same_dir_path(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

fn dedup_dir_paths(raw_dirs: &[String]) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for raw in raw_dirs {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let path = PathBuf::from(trimmed);
        if !out.iter().any(|existing| same_dir_path(existing, &path)) {
            out.push(path);
        }
    }
    out
}

fn normalize_extra_skill_dirs(builtin_skills_dir: &Path, raw_dirs: &[String]) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for raw in raw_dirs {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.contains("<data_dir>") {
            continue;
        }
        let path = PathBuf::from(trimmed);
        if same_dir_path(&path, builtin_skills_dir)
            || out.iter().any(|existing| same_dir_path(existing, &path))
        {
            continue;
        }
        out.push(path);
    }
    out
}

fn collect_skill_dirs(builtin_skills_dir: &Path, extra_skill_dirs: &[PathBuf]) -> Vec<String> {
    let mut paths = vec![builtin_skills_dir.to_path_buf()];
    for extra in extra_skill_dirs {
        if !paths.iter().any(|existing| same_dir_path(existing, extra)) {
            paths.push(extra.clone());
        }
    }
    paths
        .into_iter()
        .map(|p| p.display().to_string())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skill_dirs_roundtrip_excludes_builtin_and_deduplicates() {
        let builtin = PathBuf::from("/tmp/ideadig-test/skills");
        let custom = PathBuf::from("/tmp/ideadig-test/custom-skills");

        // Polluted extra_skill_dirs with duplicate built-in entries is deduplicated on read.
        let dto_dirs = collect_skill_dirs(
            &builtin,
            &[
                builtin.clone(),
                PathBuf::from("/tmp/ideadig-test/skills/"),
                custom.clone(),
                custom.clone(),
            ],
        );
        assert_eq!(
            dto_dirs,
            vec![
                "/tmp/ideadig-test/skills".to_owned(),
                "/tmp/ideadig-test/custom-skills".to_owned(),
            ]
        );

        // Saving the DTO list back never persists the built-in skills_dir into extra_skill_dirs.
        let saved_extra = normalize_extra_skill_dirs(&builtin, &dto_dirs);
        assert_eq!(saved_extra, vec![custom.clone()]);

        // Repeated save -> read cycles remain idempotent.
        let round2 = collect_skill_dirs(&builtin, &saved_extra);
        assert_eq!(round2, dto_dirs);
        assert_eq!(normalize_extra_skill_dirs(&builtin, &round2), vec![custom]);
    }
}
