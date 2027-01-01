//! IPC enums, request/response DTOs, and event payloads (strictly u32/i32/f64 for specta-typescript 0.0.16).

use std::collections::BTreeMap;

use ideadig_core::{
    ContentProfilePolicy, DEFAULT_ACTIVE_SEARCH_INTERVAL_MINS, DEFAULT_ACTIVE_SEARCH_MAX_PER_HOUR,
    DEFAULT_ACTIVE_SEARCH_SCHEDULE_MINS, DEFAULT_BOOKMARK_INTERVAL_MINS,
    DEFAULT_RSS_INTERVAL_MINS, FeedbackSignalWeights, GlobalRankWeights, ProfileQuotaRules,
    ProfileToolRules, RecommendationConfig, WikiConsolidationPlan, WikiMergeGroup,
    WikiMergeReason, WikiRepairKind, WikiSemanticStatus, WikiStructuralRepair,
};
use serde::{Deserialize, Serialize};
use specta::Type;

use crate::i18n::LocaleMode;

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
    pub rss_enabled_count: u32,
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum WikiRepairKindDto {
    MoveSlug,
    RelatedBlock,
    DuplicateLocator,
}

impl From<WikiRepairKind> for WikiRepairKindDto {
    fn from(v: WikiRepairKind) -> Self {
        match v {
            WikiRepairKind::MoveSlug => Self::MoveSlug,
            WikiRepairKind::RelatedBlock => Self::RelatedBlock,
            WikiRepairKind::DuplicateLocator => Self::DuplicateLocator,
        }
    }
}

impl From<WikiRepairKindDto> for WikiRepairKind {
    fn from(v: WikiRepairKindDto) -> Self {
        match v {
            WikiRepairKindDto::MoveSlug => Self::MoveSlug,
            WikiRepairKindDto::RelatedBlock => Self::RelatedBlock,
            WikiRepairKindDto::DuplicateLocator => Self::DuplicateLocator,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum WikiMergeReasonDto {
    SlugCollision,
    Semantic,
}

impl From<WikiMergeReason> for WikiMergeReasonDto {
    fn from(v: WikiMergeReason) -> Self {
        match v {
            WikiMergeReason::SlugCollision => Self::SlugCollision,
            WikiMergeReason::Semantic => Self::Semantic,
        }
    }
}

impl From<WikiMergeReasonDto> for WikiMergeReason {
    fn from(v: WikiMergeReasonDto) -> Self {
        match v {
            WikiMergeReasonDto::SlugCollision => Self::SlugCollision,
            WikiMergeReasonDto::Semantic => Self::Semantic,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum WikiSemanticStatusDto {
    Complete,
    EmbedderUnavailable,
    LlmFailed,
}

impl From<WikiSemanticStatus> for WikiSemanticStatusDto {
    fn from(v: WikiSemanticStatus) -> Self {
        match v {
            WikiSemanticStatus::Complete => Self::Complete,
            WikiSemanticStatus::EmbedderUnavailable => Self::EmbedderUnavailable,
            WikiSemanticStatus::LlmFailed => Self::LlmFailed,
        }
    }
}

impl From<WikiSemanticStatusDto> for WikiSemanticStatus {
    fn from(v: WikiSemanticStatusDto) -> Self {
        match v {
            WikiSemanticStatusDto::Complete => Self::Complete,
            WikiSemanticStatusDto::EmbedderUnavailable => Self::EmbedderUnavailable,
            WikiSemanticStatusDto::LlmFailed => Self::LlmFailed,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct WikiStructuralRepairDto {
    pub repair_id: String,
    pub kind: WikiRepairKindDto,
    pub slug: String,
    pub target_slug: Option<String>,
}

impl From<WikiStructuralRepair> for WikiStructuralRepairDto {
    fn from(v: WikiStructuralRepair) -> Self {
        Self {
            repair_id: v.repair_id,
            kind: v.kind.into(),
            slug: v.slug,
            target_slug: v.target_slug,
        }
    }
}

impl From<WikiStructuralRepairDto> for WikiStructuralRepair {
    fn from(v: WikiStructuralRepairDto) -> Self {
        Self {
            repair_id: v.repair_id,
            kind: v.kind.into(),
            slug: v.slug,
            target_slug: v.target_slug,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct WikiMergeGroupDto {
    pub group_id: String,
    pub reason: WikiMergeReasonDto,
    pub canonical_slug: String,
    pub merge_slugs: Vec<String>,
    pub rationale: String,
    pub preview_summary: String,
}

impl From<WikiMergeGroup> for WikiMergeGroupDto {
    fn from(v: WikiMergeGroup) -> Self {
        Self {
            group_id: v.group_id,
            reason: v.reason.into(),
            canonical_slug: v.canonical_slug,
            merge_slugs: v.merge_slugs,
            rationale: v.rationale,
            preview_summary: v.preview_summary,
        }
    }
}

impl From<WikiMergeGroupDto> for WikiMergeGroup {
    fn from(v: WikiMergeGroupDto) -> Self {
        Self {
            group_id: v.group_id,
            reason: v.reason.into(),
            canonical_slug: v.canonical_slug,
            merge_slugs: v.merge_slugs,
            rationale: v.rationale,
            preview_summary: v.preview_summary,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct WikiConsolidationPlanDto {
    pub page_hashes: BTreeMap<String, String>,
    pub structural_repairs: Vec<WikiStructuralRepairDto>,
    pub merge_groups: Vec<WikiMergeGroupDto>,
    pub semantic_status: WikiSemanticStatusDto,
}

impl From<WikiConsolidationPlan> for WikiConsolidationPlanDto {
    fn from(v: WikiConsolidationPlan) -> Self {
        Self {
            page_hashes: v.page_hashes,
            structural_repairs: v.structural_repairs.into_iter().map(Into::into).collect(),
            merge_groups: v.merge_groups.into_iter().map(Into::into).collect(),
            semantic_status: v.semantic_status.into(),
        }
    }
}

impl From<WikiConsolidationPlanDto> for WikiConsolidationPlan {
    fn from(v: WikiConsolidationPlanDto) -> Self {
        Self {
            page_hashes: v.page_hashes,
            structural_repairs: v.structural_repairs.into_iter().map(Into::into).collect(),
            merge_groups: v.merge_groups.into_iter().map(Into::into).collect(),
            semantic_status: v.semantic_status.into(),
        }
    }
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
    pub skipped: bool,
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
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
    pub added: u32,
    pub merged: u32,
    pub already_uploaded: u32,
    pub invalid: u32,
    pub auto_allowed: u32,
    pub still_blocked: u32,
    pub silent: u32,
    pub total_sources: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum RssSourceStatusDto {
    Enabled,
    Blocked,
    Silent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum RssSourceReasonDto {
    SingleBlock,
    SingleAllow,
    UploadAllow,
    BlockedTag,
    EnabledTag,
    DefaultSilent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum RssTagEffectDto {
    Neutral,
    Enabled,
    Blocked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum RssOverrideDto {
    Follow,
    Allow,
    Block,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum RssDeleteOutcomeDto {
    Deleted,
    Reverted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct RssTagDto {
    pub tag: String,
    pub total: u32,
    pub effect: RssTagEffectDto,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct RssOverviewDto {
    pub total: u32,
    pub enabled: u32,
    pub blocked: u32,
    pub silent: u32,
    pub user_uploaded: u32,
    pub tags: Vec<RssTagDto>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct RssSourceFilterDto {
    pub query: Option<String>,
    pub tags: Vec<String>,
    pub status: Option<RssSourceStatusDto>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct ListRssSourcesRequest {
    pub filter: RssSourceFilterDto,
    pub offset: u32,
    pub limit: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct RssSourceDto {
    pub id: String,
    pub title: String,
    pub xml_url: String,
    pub tags: Vec<String>,
    pub status: RssSourceStatusDto,
    pub reason: RssSourceReasonDto,
    pub matched_tags: Vec<String>,
    pub is_builtin: bool,
    pub is_user_uploaded: bool,
    pub profile_route: Option<String>,
    pub last_sync_at: Option<String>,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct RssSourcePageDto {
    pub total: u32,
    pub items: Vec<RssSourceDto>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct SetRssTagRuleRequest {
    pub tag: String,
    pub effect: RssTagEffectDto,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum RssSourceTargetDto {
    Ids(Vec<String>),
    Filter {
        filter: RssSourceFilterDto,
        expected_count: u32,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct SetRssSourceOverrideRequest {
    pub target: RssSourceTargetDto,
    pub action: RssOverrideDto,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct SetRssSourceOverrideResult {
    pub affected: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct DeleteRssSourceResult {
    pub outcome: RssDeleteOutcomeDto,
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct PiCitationDto {
    pub code: String,
    pub title: String,
    pub target_id: String,
    pub kind: PiCitationKind,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct PiApprovalRequestEvent {
    pub request_id: String,
    pub session_id: String,
    pub tool_name: String,
    pub args_preview: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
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
