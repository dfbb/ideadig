//! Frozen 41-command & 6-event Tauri IPC layer matching `apps/desktop/ui/src/lib/{types,ipc}.ts` 1-to-1.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::Utc;
use ideadig_agent::{AgentMode, ChatTurnRequest, PiStreamEvent, StudioPptxPhase};
use ideadig_connectors::parse_opml;
use ideadig_core::config::CUSTOM_KEYWORDS_DIRECTION_ID;
use ideadig_core::prompts::{is_dedicated_mt_model, p19_hy_mt_translate_en_zh_user};
use ideadig_core::{
    AppPaths, BUNDLED_MODEL_NAME, BlueprintCounterargument, BlueprintReference, BlueprintRequest,
    BlueprintSection, ChatMessage, ContentTranslator, CriterionItem,
    DEFAULT_ACTIVE_SEARCH_INTERVAL_MINS, DEFAULT_ACTIVE_SEARCH_MAX_PER_HOUR,
    DEFAULT_ACTIVE_SEARCH_SCHEDULE_MINS, DEFAULT_BOOKMARK_INTERVAL_MINS,
    DEFAULT_LLM_INITIAL_CONCURRENCY, DEFAULT_RSS_INTERVAL_MINS, Direction, DocumentBlueprint,
    FeedFilter, FeedItemRow, FeedbackAction, InterestNode, InterestsConfig, JevClient, JevInput,
    JevMode, JevNodeSpec, LlmClient, LlmConcurrencyLimiter, LocalEmbedder,
    LocalGpuPriorityLimiter, MAX_BOOKMARKS_HARD_CAP, ProfileConfig, STORAGE_CONFIG_FILENAME,
    SourceRow, StanceItem, StudioExportFormat, StudioProjectRow, SyncTrigger, TranslatableKind,
    WikiEvolveJob, WikiSourcePayload, WikiTriggerKind, WorldviewItem, WritingSample, WritingStyle,
    can_offer_item_translation, compute_next_scheduled_run, default_openrouter_base_url,
    is_translatable_source, load_interests, load_methodology, load_profile, load_settings,
    needs_zh_translation, same_url_origin,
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

use crate::state::{AppState, InterestGenTrigger, PiSessionRecord, StudioPptxMeta};

// ---------------------------------------------------------------------------
// Enums (snake_case parity with types.ts)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum ReadState {
    Unread,
    Read,
    Agreed,
    Disagreed,
    Useless,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum FeedbackActionDto {
    Agree,
    Disagree,
    Useless,
    Read,
    ExternalBookmark,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type, Default)]
#[serde(rename_all = "snake_case")]
pub enum JevProviderMode {
    LocalCpu,
    #[default]
    OpenrouterDecisions,
    TypesafeDirect,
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
    Direction,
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
    pub jev_mode: JevProviderMode,
    pub jev_model: String,
    pub jev_degraded: bool,
    pub next_scheduled_sync: Option<String>,
    pub last_sync_at: Option<String>,
    pub chrome_bridge_connected: bool,
    #[serde(default)]
    pub chrome_unauthenticated_platforms: Vec<String>,
    #[serde(default)]
    pub pending_chrome_disconnect_dialog: bool,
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
    pub passed_jev: u32,
    pub new_bookmarks: u32,
    pub jev_degraded: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct FeedFilterRequest {
    pub tab: FeedTabFilter,
    #[serde(default)]
    pub preview_only: bool,
    #[serde(default)]
    pub date: Option<String>,
    #[serde(default)]
    pub direction_id: Option<String>,
    #[serde(default)]
    pub platform: Option<String>,
    #[serde(default)]
    pub active_search_only: bool,
    #[serde(default)]
    pub strict_feed_date: bool,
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
pub struct FeedItemDto {
    pub id: String,
    pub source_id: String,
    pub external_id: String,
    pub canonical_url: String,
    pub cluster_id: Option<String>,
    pub cluster_sources: Vec<String>,
    pub title: String,
    pub translated_title: Option<String>,
    pub author: Option<String>,
    pub platform: String,
    pub published_at: Option<String>,
    pub fetched_at: String,
    pub raw_text: String,
    pub translated_text: Option<String>,
    pub full_text_fetched: bool,
    pub can_translate: bool,
    pub summary_md: String,
    pub recommend_reason: String,
    pub methodology_notes: Vec<MethodologyNoteDto>,
    pub jev_relevant: f64,
    pub jev_info_gain: f64,
    pub jev_matched_node: Option<String>,
    pub jev_matched_direction: Option<String>,
    pub jev_novel_signal: f64,
    pub jev_degraded: bool,
    pub rank_score: f64,
    pub is_bookmark: bool,
    pub read_state: ReadState,
    pub is_arxiv: bool,
    pub is_recommended: bool,
    pub feed_date: Option<String>,
    #[serde(default)]
    pub widget_clicked: bool,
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
pub struct ClearFetchedFeedResult {
    pub deleted_items: u32,
    pub reset_rss_sources: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct ClearFetchedActiveSearchResult {
    pub deleted_items: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct SubmitFeedbackRequest {
    pub item_id: String,
    pub action: FeedbackActionDto,
    #[serde(default)]
    pub dwell_seconds: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct SubmitFeedbackResult {
    pub item_id: String,
    pub read_state: ReadState,
    pub wiki_enqueued: bool,
    pub updated_node_weight: Option<f64>,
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

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct RssFeedSource {
    pub id: String,
    pub title: String,
    pub xml_url: String,
    pub category: Option<String>,
    pub enabled: bool,
    pub last_sync_at: Option<String>,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct PlatformToggleConfig {
    pub platform: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct PlatformBookmarkStat {
    pub platform: String,
    pub fetched_count: u32,
    pub remote_total: Option<u32>,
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
    pub translate_base_url: String,
    pub translate_model: String,
    pub translate_api_key_configured: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub translate_api_key_input: Option<String>,
    pub asr_base_url: String,
    pub asr_model: String,
    pub asr_api_key_configured: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asr_api_key_input: Option<String>,
    pub jev_mode: JevProviderMode,
    pub jev_base_url: String,
    pub jev_model: String,
    pub jev_api_key_configured: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jev_api_key_input: Option<String>,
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
    pub local_translate_base_url: String,
    #[serde(default)]
    pub local_translate_model: String,
    #[serde(default)]
    pub local_translate_api_key_configured: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_translate_api_key_input: Option<String>,
    #[serde(default)]
    pub local_translate_available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_translate_last_error: Option<String>,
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
    #[serde(default)]
    pub local_jev_enabled: bool,
    #[serde(default)]
    pub local_jev_mode: JevProviderMode,
    #[serde(default)]
    pub local_jev_base_url: String,
    #[serde(default)]
    pub local_jev_model: String,
    #[serde(default)]
    pub local_jev_api_key_configured: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_jev_api_key_input: Option<String>,
    #[serde(default)]
    pub local_jev_available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_jev_last_error: Option<String>,
    pub schedule_cron: String,
    pub schedule_time_label: String,
    #[serde(default = "default_rss_interval_mins_u32")]
    pub rss_interval_mins: u32,
    #[serde(default = "default_bookmark_interval_mins_u32")]
    pub bookmark_interval_mins: u32,
    #[serde(default = "default_active_search_schedule_mins_u32")]
    pub active_search_schedule_mins: u32,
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
    pub translate_base_url: Option<String>,
    #[serde(default)]
    pub translate_model: Option<String>,
    #[serde(default)]
    pub translate_api_key_input: Option<String>,
    #[serde(default)]
    pub asr_base_url: Option<String>,
    #[serde(default)]
    pub asr_model: Option<String>,
    #[serde(default)]
    pub asr_api_key_input: Option<String>,
    #[serde(default)]
    pub jev_mode: Option<JevProviderMode>,
    #[serde(default)]
    pub jev_base_url: Option<String>,
    #[serde(default)]
    pub jev_model: Option<String>,
    #[serde(default)]
    pub jev_api_key_input: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct ApiConnectivityResult {
    pub llm_ok: bool,
    pub llm_latency_ms: Option<u32>,
    pub llm_message: String,
    pub translate_ok: bool,
    pub translate_latency_ms: Option<u32>,
    pub translate_message: String,
    pub asr_ok: bool,
    pub asr_latency_ms: Option<u32>,
    pub asr_message: String,
    pub jev_ok: bool,
    pub jev_latency_ms: Option<u32>,
    pub jev_message: String,
    pub jev_degraded: bool,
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
    pub platforms: Vec<PlatformAuthStatus>,
    pub checked_at: String,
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
    pub jev_degraded: bool,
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
        settings,
        interests_ready,
        corpus_count,
        wiki_page_count,
        unread_feed_count,
        runtime,
        active_search_runtime,
        bookmark_sync_runtime,
        interest_runtime,
    ) = tokio::task::spawn_blocking(move || -> Result<_, String> {
        let paths = st.paths();
        let db = st.db();
        let wiki_store = st.wiki_store();
        let settings = load_settings(&paths).map_err(|e| e.to_string())?;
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
        Ok((
            paths,
            settings,
            interests_ready,
            corpus_count,
            wiki_page_count,
            unread_feed_count,
            runtime,
            active_search_runtime,
            bookmark_sync_runtime,
            interest_runtime,
        ))
    })
    .await
    .map_err(|e| e.to_string())??;

    let (jev_mode, jev_model) = match &settings.jev_mode {
        JevMode::LocalCpu { model_name } => (JevProviderMode::LocalCpu, model_name.clone()),
        JevMode::OpenRouterDecisions { model, .. } => {
            (JevProviderMode::OpenrouterDecisions, model.clone())
        }
        JevMode::TypeSafeDirect { .. } => {
            (JevProviderMode::TypesafeDirect, "typesafe-systemone".to_owned())
        }
    };

    let bridge = state.social().bridge_status().await;
    if bridge.connected {
        state.mark_chrome_bridge_connected();
    }
    let (snapshot, _snap_settings) = state
        .build_orchestrator_snapshot(Utc::now(), Some(bridge.connected), false)
        .await
        .map_err(|e| e.to_string())?;
    let next_scheduled_sync =
        compute_next_scheduled_run(&snapshot, Some(state.quiet_until_utc()))
            .map(|dt| dt.format("%Y-%m-%d %H:%M UTC").to_string());
    let chrome_alert = state.chrome_alert_snapshot();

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
        jev_mode,
        jev_model,
        jev_degraded: runtime.jev_degraded || active_search_runtime.jev_degraded,
        next_scheduled_sync,
        last_sync_at: runtime.last_sync_at,
        chrome_bridge_connected: bridge.connected,
        chrome_unauthenticated_platforms: chrome_alert.unauthenticated_platforms,
        pending_chrome_disconnect_dialog: chrome_alert.pending_disconnect_dialog,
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
pub fn trigger_daily_sync_for_state(
    state: &Arc<AppState>,
    req: TriggerDailySyncRequest,
) -> Result<DailySyncResultDto, String> {
    let job_id = if req.rss_only {
        state.start_rss_sync_background(SyncTrigger::Manual, req.force)?
    } else {
        let started = state.start_all_collection_tracks_background(
            SyncTrigger::Manual,
            req.force,
            req.platforms,
        )?;
        started
            .into_iter()
            .next()
            .unwrap_or_else(|| format!("sync_{}", Uuid::new_v4().simple()))
    };
    Ok(DailySyncResultDto {
        job_id,
        fetched_total: 0,
        clustered_total: 0,
        passed_jev: 0,
        new_bookmarks: 0,
        jev_degraded: false,
    })
}

#[tauri::command(rename_all = "snake_case")]
pub async fn trigger_daily_sync(
    req: TriggerDailySyncRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<DailySyncResultDto, String> {
    trigger_daily_sync_for_state(state.inner(), req)
}

pub fn trigger_active_search_for_state(
    state: &Arc<AppState>,
    req: Option<TriggerActiveSearchRequest>,
) -> Result<BackgroundTaskStartResult, String> {
    let platforms = req.and_then(|r| r.platforms);
    let job_id = state.start_active_search_background(SyncTrigger::Manual, platforms)?;
    Ok(BackgroundTaskStartResult {
        job_id,
        started: true,
        message: "已启动独立线程执行 6 平台主动搜索，可在「采集进度」查看实时日志".to_owned(),
    })
}

// 50. trigger_active_search
#[tauri::command(rename_all = "snake_case")]
pub async fn trigger_active_search(
    req: Option<TriggerActiveSearchRequest>,
    state: State<'_, Arc<AppState>>,
) -> Result<BackgroundTaskStartResult, String> {
    trigger_active_search_for_state(state.inner(), req)
}

fn build_node_to_dir_map(interests: &InterestsConfig) -> HashMap<String, String> {
    let mut node_to_dir: HashMap<String, String> = HashMap::new();
    for dir in &interests.directions {
        for node in &dir.nodes {
            node_to_dir.insert(node.id.clone(), dir.id.clone());
        }
    }
    for node in &interests.custom_keywords {
        node_to_dir.insert(node.id.clone(), CUSTOM_KEYWORDS_DIRECTION_ID.to_owned());
    }
    node_to_dir
}

fn map_feed_row_to_dto(row: FeedItemRow, node_to_dir: &HashMap<String, String>) -> FeedItemDto {
    let matched_dir = row
        .jev_matched_node
        .as_ref()
        .and_then(|n| node_to_dir.get(n).cloned());

    let methodology_notes = parse_methodology_notes(row.methodology_notes_json.as_deref());
    let is_arxiv =
        row.platform.eq_ignore_ascii_case("arxiv") || row.canonical_url.contains("arxiv.org");
    let can_translate = can_offer_item_translation(
        &row.platform,
        &row.canonical_url,
        &row.title,
        &row.raw_text,
        row.full_text_fetched,
    );

    FeedItemDto {
        id: row.id,
        source_id: row.source_id.unwrap_or_default(),
        external_id: row.external_id,
        canonical_url: row.canonical_url,
        cluster_id: row.cluster_id,
        cluster_sources: vec![row.platform.clone()],
        title: row.title,
        translated_title: row.translated_title,
        author: row.author,
        platform: row.platform,
        published_at: row.published_at,
        fetched_at: row.fetched_at,
        raw_text: row.raw_text,
        translated_text: row.translated_text,
        full_text_fetched: row.full_text_fetched,
        can_translate,
        summary_md: row.summary_md.unwrap_or_default(),
        recommend_reason: row.recommend_reason.unwrap_or_default(),
        methodology_notes,
        jev_relevant: row.jev_relevant.unwrap_or(0.0),
        jev_info_gain: row.jev_info_gain.unwrap_or(0.0),
        jev_matched_node: row.jev_matched_node,
        jev_matched_direction: matched_dir,
        jev_novel_signal: row.jev_novel_signal.unwrap_or(0.0),
        jev_degraded: row.jev_degraded,
        rank_score: row.rank_score,
        is_bookmark: row.is_bookmark,
        read_state: parse_read_state(&row.read_state),
        is_arxiv,
        is_recommended: row.is_recommended,
        feed_date: row.feed_date,
        widget_clicked: row.widget_clicked,
    }
}

pub async fn list_feed_for_state(
    state: &Arc<AppState>,
    filter: FeedFilterRequest,
) -> Result<Vec<FeedItemDto>, String> {
    let state = Arc::clone(state);
    tokio::task::spawn_blocking(move || {
        let paths = state.paths();
        let db = state.db();
        let interests = if filter.preview_only && filter.tab != FeedTabFilter::Direction {
            Default::default()
        } else {
            load_interests(&paths).unwrap_or_default()
        };
        let node_to_dir = build_node_to_dir_map(&interests);

        let matched_nodes = if filter.tab == FeedTabFilter::Direction {
            if let Some(ref target_dir) = filter.direction_id {
                let node_ids: Vec<String> = if target_dir == CUSTOM_KEYWORDS_DIRECTION_ID {
                    interests
                        .custom_keywords
                        .iter()
                        .map(|n| n.id.clone())
                        .collect()
                } else {
                    interests
                        .directions
                        .iter()
                        .filter(|d| d.id == *target_dir)
                        .flat_map(|d| d.nodes.iter().map(|n| n.id.clone()))
                        .collect()
                };
                if node_ids.is_empty() {
                    return Ok(Vec::new());
                }
                Some(node_ids)
            } else {
                None
            }
        } else {
            None
        };

        let platform = filter
            .platform
            .as_deref()
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(|p| p.to_ascii_lowercase());

        let feed_date = filter
            .date
            .as_deref()
            .map(str::trim)
            .filter(|d| !d.is_empty())
            .map(str::to_owned);

        let is_recommended = match filter.tab {
            FeedTabFilter::Recommended
            | FeedTabFilter::Unread
            | FeedTabFilter::HighGain
            | FeedTabFilter::Direction => Some(true),
            FeedTabFilter::All | FeedTabFilter::Bookmarks | FeedTabFilter::ActiveSearch => None,
        };

        let is_active_search_tab =
            filter.active_search_only || filter.tab == FeedTabFilter::ActiveSearch;

        let effective_platform = if is_active_search_tab {
            platform
        } else if filter.tab == FeedTabFilter::All && feed_date.is_some() {
            platform.or_else(|| Some("rss".to_owned()))
        } else {
            platform
        };

        let db_filter = FeedFilter {
            read_state: match filter.tab {
                FeedTabFilter::Unread => Some("unread".to_owned()),
                _ => None,
            },
            exclude_useless: matches!(filter.tab, FeedTabFilter::Unread),
            is_bookmark: match filter.tab {
                FeedTabFilter::Bookmarks => Some(true),
                _ => Some(false),
            },
            is_recommended,
            include_non_recommended_active_search: matches!(filter.tab, FeedTabFilter::Direction),
            merge_retained_active_search: !filter.strict_feed_date
                && !filter.active_search_only
                && matches!(
                    filter.tab,
                    FeedTabFilter::Recommended
                        | FeedTabFilter::Unread
                        | FeedTabFilter::HighGain
                        | FeedTabFilter::Direction
                        | FeedTabFilter::ActiveSearch
                ),
            feed_date,
            unread_first: matches!(filter.tab, FeedTabFilter::Recommended),
            preview_only: filter.preview_only,
            platform: effective_platform,
            exclude_platform: if is_active_search_tab {
                Some("rss".to_owned())
            } else {
                None
            },
            min_info_gain: match filter.tab {
                FeedTabFilter::HighGain => Some(0.75),
                _ => None,
            },
            matched_nodes,
            search_query: filter.query.clone(),
            limit: Some(filter.limit.unwrap_or(100) as usize),
            offset: Some(filter.offset.unwrap_or(0) as usize),
            ..Default::default()
        };

        let rows = db.query_feed(&db_filter).map_err(|e| e.to_string())?;
        Ok(rows
            .into_iter()
            .map(|row| map_feed_row_to_dto(row, &node_to_dir))
            .collect())
    })
    .await
    .map_err(|e| e.to_string())?
}

// 4. list_feed
#[tauri::command(rename_all = "snake_case")]
pub async fn list_feed(
    filter: FeedFilterRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<Vec<FeedItemDto>, String> {
    list_feed_for_state(state.inner(), filter).await
}

// 5. submit_feedback
#[tauri::command(rename_all = "snake_case")]
pub async fn submit_feedback(
    req: SubmitFeedbackRequest,
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<SubmitFeedbackResult, String> {
    let core_action = match req.action {
        FeedbackActionDto::Agree => FeedbackAction::Agree { note: None },
        FeedbackActionDto::Disagree => FeedbackAction::Disagree { note: None },
        FeedbackActionDto::Useless => FeedbackAction::Useless,
        FeedbackActionDto::Read => FeedbackAction::Read {
            dwell_secs: req.dwell_seconds.map(u64::from),
        },
        FeedbackActionDto::ExternalBookmark => FeedbackAction::ExternalBookmark,
    };

    let svc = state.feedback_service();
    let item_id = req.item_id.clone();
    let svc_for_record = svc.clone();
    let prepared = tokio::task::spawn_blocking(move || {
        svc_for_record.record_feedback_immediate(&item_id, core_action)
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())?;

    let wiki_enqueued = prepared.pending_wiki.is_some();
    if let Some(pending) = prepared.pending_wiki {
        let action_label = prepared.action.clone();
        let app_clone = app.clone();
        tokio::spawn(async move {
            match svc.run_pending_wiki(pending).await {
                Ok(report) => {
                    let _ = app_clone.emit(
                        "wiki_evolved",
                        WikiEvolvedEvent {
                            commit_oid: report.commit_hash,
                            summary: report.commit_summary,
                            touched_pages: report.touched_slugs,
                            trigger_kind: action_label,
                        },
                    );
                }
                Err(err) => {
                    warn!("background WikiUpdater evolution after feedback failed: {err}");
                }
            }
        });
    }

    let read_state = parse_read_state(&prepared.read_state);
    let _ = app.emit_to(
        crate::widget::WIDGET_WINDOW_LABEL,
        "gui_feed_read_state",
        GuiFeedReadStateEvent {
            item_id: prepared.item_id.clone(),
            read_state,
        },
    );

    Ok(SubmitFeedbackResult {
        item_id: prepared.item_id,
        read_state,
        wiki_enqueued,
        updated_node_weight: prepared.updated_node_weight,
    })
}

pub async fn hydrate_item_for_state(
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
        if let Some(kind) = is_translatable_source(&item.platform, &item.canonical_url)
            && needs_zh_translation(&item.title, &full_text)
        {
            let translator = ContentTranslator::new(state.translate_llm());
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
    hydrate_item_for_state(state.inner(), req).await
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
    wiki_list_for_state(state.inner(), req).await
}

pub async fn wiki_list_for_state(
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

// 15. pi_send_message
#[tauri::command(rename_all = "snake_case")]
pub async fn pi_send_message(
    req: PiSendMessageRequest,
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<PiSendMessageResult, String> {
    let (provider, fallback_provider) = state
        .build_pi_provider_configs()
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

    let turn_id = format!("turn_{}", Uuid::new_v4().simple());
    let turn_req = ChatTurnRequest {
        session_id: req.session_id.clone(),
        mode,
        provider,
        fallback_provider,
        user_message: req.message.clone(),
        profile_summary: Some(profile_summary),
        methodology_names,
        attached_wiki_slugs,
        attached_feed_item_id,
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

    let prev_count = state
        .pi_sessions
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(&resolved_session_id)
        .map(|r| r.message_count)
        .unwrap_or(0);
    let title: String = req.message.chars().take(36).collect();
    state.record_pi_session(PiSessionRecord {
        session_id: resolved_session_id.clone(),
        title: if title.is_empty() {
            "新对话".to_owned()
        } else {
            title
        },
        mode: match req.mode {
            AgentModeKind::WikiChat => "wiki_chat".to_owned(),
            AgentModeKind::StudioPptx => "studio_pptx".to_owned(),
        },
        updated_at: Utc::now().to_rfc3339(),
        message_count: prev_count + 1,
        active_skill,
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
    pi_list_sessions_for_state(state.inner(), preview_only.unwrap_or(false), session_id.as_deref()).await
}

pub async fn pi_list_sessions_for_state(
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

// 19. pi_confirm_evolution
#[tauri::command(rename_all = "snake_case")]
pub async fn pi_confirm_evolution(
    req: PiConfirmEvolutionRequest,
    app: AppHandle,
    state: State<'_, Arc<AppState>>,
) -> Result<PiConfirmEvolutionResult, String> {
    let proposal = state.tool_backend.take_latest_proposal();
    let (title, content, hint_query) = if let Some(prop) = proposal {
        (
            prop.title.unwrap_or_else(|| prop.target_slug.clone()),
            format!(
                "目标页: {}\n层级: {}\n摘要: {}\n\n{}\n\n用户确认说明: {}",
                prop.target_slug, prop.layer, prop.summary, prop.content_markdown, req.summary_note
            ),
            Some(prop.target_slug),
        )
    } else {
        (
            format!("Pi 对话沉淀 ({})", req.session_id),
            req.summary_note.clone(),
            None,
        )
    };

    let job = WikiEvolveJob {
        trigger_kind: WikiTriggerKind::PiChatConfirmed,
        source: WikiSourcePayload {
            source_id: format!("pi_session_{}", req.session_id),
            kind: "pi_chat".to_owned(),
            title,
            locator: format!("session://{}", req.session_id),
            author: Some("user".to_owned()),
            content,
            user_note: Some(format!(
                "{} (refs: {})",
                req.summary_note,
                req.source_refs.join(", ")
            )),
        },
        hint_query,
    };

    let report = state
        .wiki_updater()
        .enqueue(job)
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
    studio_projects_for_state(state.inner(), detail_ids).await
}

pub async fn studio_projects_for_state(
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
        .map_err(|e| e.to_string())?;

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
        .map_err(|e| e.to_string())?;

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
        .map_err(|e| e.to_string())?;
    let turn_req = ChatTurnRequest {
        session_id: existing_session_id.clone(),
        mode: AgentMode::StudioPptx {
            project_id: project_id.clone(),
            export_dir: export_dir.clone(),
            phase,
        },
        provider,
        fallback_provider,
        user_message: phase_payload.clone(),
        profile_summary: None,
        methodology_names: Vec::new(),
        attached_wiki_slugs: Vec::new(),
        attached_feed_item_id: None,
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
        let paths = state.paths();
        let db = state.db();
        let cfg = load_interests(&paths).map_err(|e| e.to_string())?;
        Ok(core_to_dto_interests(&cfg, &db))
    })
    .await
    .map_err(|e| e.to_string())?
}

// 30. save_interests
#[tauri::command(rename_all = "snake_case")]
pub async fn save_interests(
    interests: InterestsConfigDto,
    state: State<'_, Arc<AppState>>,
) -> Result<InterestsConfigDto, String> {
    let paths = state.paths();
    let db = state.db();
    let core_cfg = ideadig_core::update_interests(&paths, |existing| {
        let next = dto_to_core_interests(&interests, existing);
        *existing = next.clone();
        (true, next)
    })
    .map_err(|e| e.to_string())?;
    Ok(core_to_dto_interests(&core_cfg, &db))
}

// 31. accept_interest_candidate
#[tauri::command(rename_all = "snake_case")]
pub async fn accept_interest_candidate(
    req: AcceptInterestCandidateRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<InterestsConfigDto, String> {
    let paths = state.paths();
    let db = state.db();
    let cfg = ideadig_core::update_interests(&paths, |cfg| {
        let Some(pos) = cfg
            .pending_candidates
            .iter()
            .position(|c| c.id == req.candidate_id)
        else {
            return (false, cfg.clone());
        };
        let cand = cfg.pending_candidates.remove(pos);
        if req.accept {
            let target_dir_id = req.direction_id.or(cand.suggested_direction_id.clone());
            let target_idx = target_dir_id
                .as_deref()
                .and_then(|id| cfg.directions.iter().position(|d| d.id == id))
                .or_else(|| (!cfg.directions.is_empty()).then_some(0));
            let new_node = InterestNode {
                id: format!("node_{}", Uuid::new_v4().simple()),
                name: cand.name,
                description: cand.description,
                weight: 0.72,
                source: "discovered".to_owned(),
            };
            if let Some(idx) = target_idx {
                cfg.directions[idx].nodes.push(new_node);
            } else {
                cfg.directions.push(Direction {
                    id: "dir_general".to_owned(),
                    name: "新发现方向".to_owned(),
                    description: String::new(),
                    weight: 0.75,
                    nodes: vec![new_node],
                });
            }
        }
        (true, cfg.clone())
    })
    .map_err(|e| e.to_string())?;

    Ok(core_to_dto_interests(&cfg, &db))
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
            let latest = get_ui_appearance_for_state(state.inner());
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

pub fn get_ui_appearance_for_state(state: &AppState) -> UiPrefsDto {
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
    Ok(get_ui_appearance_for_state(state.inner()))
}

pub fn update_ui_appearance_for_state(
    state: &AppState,
    req: UiAppearanceUpdateRequest,
) -> Result<UiPrefsDto, String> {
    if req.reset_widget_bounds {
        crate::widget::cancel_pending_move_persist();
    }
    let restore_position = req.reset_widget_bounds;
    let updated = state
        .update_ui_prefs(|prefs| {
            if let Some(theme) = req.theme {
                prefs.theme = theme.preference();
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
    if let Some(app) = state.app_handle() {
        crate::widget::sync_desktop_widget_window_with_opts(&app, restore_position);
        let latest = get_ui_appearance_for_state(state);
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
    update_ui_appearance_for_state(state.inner(), req)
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

pub fn mark_feed_item_read_quiet_for_state(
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

pub fn mark_widget_item_clicked_for_state(
    state: &AppState,
    item_id: String,
) -> Result<bool, String> {
    state
        .db()
        .mark_feed_item_widget_clicked(&item_id)
        .map_err(|e| e.to_string())
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct WidgetOpenItemEvent {
    pub item_id: String,
    pub feed_date: String,
    pub target_tab: FeedTabFilter,
    pub platform: String,
}

pub fn resolve_widget_open_item_for_state(
    state: &AppState,
    item_id: String,
) -> Result<WidgetOpenItemEvent, String> {
    let row = state
        .db()
        .get_feed_item(&item_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "未找到对应条目".to_owned())?;
    let _ = state.db().mark_feed_item_widget_clicked(&item_id);

    let target_tab = if row.is_bookmark {
        FeedTabFilter::Bookmarks
    } else if row.is_recommended {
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
    let ev = tokio::task::spawn_blocking(move || {
        resolve_widget_open_item_for_state(&state, item_id)
    })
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
            mark_widget_item_clicked_for_state(&state, item_id)
        } else {
            mark_feed_item_read_quiet_for_state(&state, item_id)
        }
    })
    .await
    .map_err(|e| e.to_string())?
}

// 34. get_settings
#[tauri::command(rename_all = "snake_case")]
pub async fn get_settings(state: State<'_, Arc<AppState>>) -> Result<SettingsConfig, String> {
    let state = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || build_settings_dto(&state))
        .await
        .map_err(|e| e.to_string())?
}

// 35. save_settings
#[tauri::command(rename_all = "snake_case")]
pub async fn save_settings_for_state(
    state: &Arc<AppState>,
    settings: SettingsConfig,
) -> Result<SettingsConfig, String> {
    let paths = state.paths();
    let secrets = state.secrets();
    let db = state.db();
    let mut core_settings = load_settings(&paths).map_err(|e| e.to_string())?;
    core_settings.schedule_cron = settings.schedule_cron.clone();
    if let Some(hhmm) = extract_hhmm(&settings.schedule_time_label) {
        core_settings.daily_time = hhmm;
    }
    core_settings.rss_interval_mins = settings.rss_interval_mins;
    core_settings.bookmark_interval_mins = settings.bookmark_interval_mins;
    core_settings.active_search_schedule_mins = settings.active_search_schedule_mins;
    let prev_llm_base_url = core_settings.llm_base_url.clone();
    let prev_llm_model = core_settings.llm_model.clone();
    let prev_translate_base_url = core_settings.translate_base_url.clone();
    let prev_translate_model = core_settings.translate_model.clone();
    let prev_asr_base_url = core_settings.asr_base_url.clone();
    let prev_local_llm_base_url = core_settings.local_llm_base_url.clone();
    let prev_local_llm_model = core_settings.local_llm_model.clone();
    let prev_local_translate_base_url = core_settings.local_translate_base_url.clone();
    let prev_local_translate_model = core_settings.local_translate_model.clone();
    let prev_local_asr_base_url = core_settings.local_asr_base_url.clone();
    let prev_local_asr_model = core_settings.local_asr_model.clone();
    let prev_local_jev_mode = core_settings.local_jev_mode.clone();
    let prev_local_jev_base_url = match &prev_local_jev_mode {
        Some(JevMode::OpenRouterDecisions { base_url, .. })
        | Some(JevMode::TypeSafeDirect { base_url }) => base_url.clone(),
        _ => String::new(),
    };
    core_settings.llm_base_url = settings.llm_base_url.clone();
    core_settings.llm_model = settings.llm_model.clone();
    core_settings.translate_base_url = settings.translate_base_url.clone();
    core_settings.translate_model = settings.translate_model.clone();
    core_settings.asr_base_url = settings.asr_base_url.clone();
    core_settings.asr_model = settings.asr_model.clone();
    core_settings.jev_mode = match settings.jev_mode {
        JevProviderMode::LocalCpu => JevMode::LocalCpu {
            model_name: BUNDLED_MODEL_NAME.to_owned(),
        },
        JevProviderMode::OpenrouterDecisions => JevMode::OpenRouterDecisions {
            base_url: settings.jev_base_url.clone(),
            model: settings.jev_model.clone(),
        },
        JevProviderMode::TypesafeDirect => JevMode::TypeSafeDirect {
            base_url: settings.jev_base_url.clone(),
        },
    };
    core_settings.local_llm_base_url = settings.local_llm_base_url.clone();
    core_settings.local_llm_model = settings.local_llm_model.clone();
    core_settings.local_translate_base_url = settings.local_translate_base_url.clone();
    core_settings.local_translate_model = settings.local_translate_model.clone();
    core_settings.local_asr_base_url = settings.local_asr_base_url.clone();
    core_settings.local_asr_model = settings.local_asr_model.clone();
    core_settings.local_jev_mode = match settings.local_jev_mode {
        JevProviderMode::LocalCpu if settings.local_jev_enabled => Some(JevMode::LocalCpu {
            model_name: BUNDLED_MODEL_NAME.to_owned(),
        }),
        JevProviderMode::OpenrouterDecisions
            if !settings.local_jev_base_url.trim().is_empty()
                && !settings.local_jev_model.trim().is_empty() =>
        {
            Some(JevMode::OpenRouterDecisions {
                base_url: settings.local_jev_base_url.clone(),
                model: settings.local_jev_model.clone(),
            })
        }
        JevProviderMode::TypesafeDirect if !settings.local_jev_base_url.trim().is_empty() => {
            Some(JevMode::TypeSafeDirect {
                base_url: settings.local_jev_base_url.clone(),
            })
        }
        _ => None,
    };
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

    // Persist secrets in local AES-256-GCM encrypted file (never in settings.toml or models.json).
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
    if let Some(translate_key) = settings
        .translate_api_key_input
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        secrets
            .set_translate_api_key(translate_key)
            .map_err(|e| e.to_string())?;
    } else if !same_url_origin(&prev_translate_base_url, &core_settings.translate_base_url) {
        secrets
            .delete_translate_api_key()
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
    if let Some(jev_key) = settings
        .jev_api_key_input
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        match settings.jev_mode {
            JevProviderMode::LocalCpu => {}
            JevProviderMode::TypesafeDirect => secrets
                .set_typesafe_api_key(jev_key)
                .map_err(|e| e.to_string())?,
            JevProviderMode::OpenrouterDecisions => secrets
                .set_jev_api_key(jev_key)
                .map_err(|e| e.to_string())?,
        }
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
    let mut local_translate_key_changed = false;
    if let Some(translate_key) = settings
        .local_translate_api_key_input
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        secrets
            .set_local_translate_api_key(translate_key)
            .map_err(|e| e.to_string())?;
        local_translate_key_changed = true;
    } else if core_settings.local_translate_base_url.trim().is_empty()
        || !same_url_origin(
            &prev_local_translate_base_url,
            &core_settings.local_translate_base_url,
        )
    {
        secrets
            .delete_local_translate_api_key()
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
    let next_local_jev_base_url = match &core_settings.local_jev_mode {
        Some(JevMode::OpenRouterDecisions { base_url, .. })
        | Some(JevMode::TypeSafeDirect { base_url }) => base_url.as_str(),
        _ => "",
    };
    let mut local_jev_key_changed = false;
    if let Some(jev_key) = settings
        .local_jev_api_key_input
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if matches!(
            core_settings.local_jev_mode,
            Some(JevMode::OpenRouterDecisions { .. } | JevMode::TypeSafeDirect { .. })
        ) {
            secrets
                .set_local_jev_api_key(jev_key)
                .map_err(|e| e.to_string())?;
            local_jev_key_changed = true;
        }
    } else if next_local_jev_base_url.is_empty()
        || !same_url_origin(&prev_local_jev_base_url, next_local_jev_base_url)
    {
        secrets
            .delete_local_jev_api_key()
            .map_err(|e| e.to_string())?;
    }

    // Reset health state for any local slot whose endpoint, model, or key changed.
    if prev_local_llm_base_url.trim() != core_settings.local_llm_base_url.trim()
        || prev_local_llm_model.trim() != core_settings.local_llm_model.trim()
        || local_llm_key_changed
    {
        state.local_model_health.llm.mark_available();
    }
    if prev_local_translate_base_url.trim() != core_settings.local_translate_base_url.trim()
        || prev_local_translate_model.trim() != core_settings.local_translate_model.trim()
        || local_translate_key_changed
    {
        state.local_model_health.translate.mark_available();
    }
    if prev_local_asr_base_url.trim() != core_settings.local_asr_base_url.trim()
        || prev_local_asr_model.trim() != core_settings.local_asr_model.trim()
        || local_asr_key_changed
    {
        state.local_model_health.asr.mark_available();
    }
    if prev_local_jev_mode != core_settings.local_jev_mode || local_jev_key_changed {
        state.local_model_health.jev.mark_available();
    }

    // Persist RSS feed enabled flags, entries, and deletions into SQLite sources table.
    // Pass None for last_sync_at/last_error so ON CONFLICT atomically preserves DB runtime state.
    let mut keep_ids: HashSet<String> = HashSet::with_capacity(settings.rss_feeds.len());
    for feed in &settings.rss_feeds {
        keep_ids.insert(feed.id.clone());
        let cfg_json = json!({
            "title": feed.title,
            "xml_url": feed.xml_url,
            "category": feed.category,
        })
        .to_string();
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
        || prev_translate_base_url.trim() != core_settings.translate_base_url.trim()
        || prev_translate_model.trim() != core_settings.translate_model.trim()
        || prev_local_llm_base_url.trim() != core_settings.local_llm_base_url.trim()
        || prev_local_llm_model.trim() != core_settings.local_llm_model.trim()
        || prev_local_translate_base_url.trim() != core_settings.local_translate_base_url.trim()
        || prev_local_translate_model.trim() != core_settings.local_translate_model.trim()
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

    build_settings_dto(state)
}

// 35. save_settings
#[tauri::command(rename_all = "snake_case")]
pub async fn save_settings(
    settings: SettingsConfig,
    state: State<'_, Arc<AppState>>,
) -> Result<SettingsConfig, String> {
    save_settings_for_state(state.inner(), settings).await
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

/// Runs primary LLM, translation LLM, OpenRouter ASR (when key is configured), and BM25/JEV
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
        .map_err(|e| e.to_string())?;
    let translate_llm = state
        .build_translate_llm_client_with_overrides(req_ref)
        .map_err(|e| e.to_string())?;
    let asr_cfg = state
        .resolve_asr_config_with_overrides(req_ref)
        .map_err(|e| e.to_string())?;

    let paths = state.paths();
    let saved_settings = load_settings(&paths).map_err(|e| e.to_string())?;
    let effective_jev_mode = req_ref.and_then(|r| r.jev_mode).unwrap_or(match saved_settings.jev_mode {
        JevMode::LocalCpu { .. } => JevProviderMode::LocalCpu,
        JevMode::OpenRouterDecisions { .. } => JevProviderMode::OpenrouterDecisions,
        JevMode::TypeSafeDirect { .. } => JevProviderMode::TypesafeDirect,
    });
    let jev_client = if matches!(effective_jev_mode, JevProviderMode::LocalCpu) {
        None
    } else {
        Some(
            state
                .build_jev_client_with_overrides(
                    Some(matches!(effective_jev_mode, JevProviderMode::TypesafeDirect)),
                    req_ref.and_then(|r| r.jev_base_url.as_deref()),
                    req_ref.and_then(|r| r.jev_model.as_deref()),
                    req_ref.and_then(|r| r.jev_api_key_input.as_deref()),
                )
                .map_err(|e| e.to_string())?,
        )
    };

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

    let translate_fut = async {
        let start = Instant::now();
        let res = if is_dedicated_mt_model(translate_llm.model()) {
            let msgs = [ChatMessage::user(p19_hy_mt_translate_en_zh_user("Hello"))];
            translate_llm.chat_messages(&msgs).await
        } else {
            translate_llm
                .chat_text("Reply with a single word OK.", "Ping")
                .await
        };
        match res {
            Ok(_) => (
                true,
                Some(start.elapsed().as_millis() as u32),
                format!("{} 响应正常", translate_llm.model()),
            ),
            Err(err) => (false, None, format!("翻译模型连接失败：{err}")),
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
    let jev_fut = async move {
        if let Some(jev) = jev_client {
            let jev_start = Instant::now();
            let probe = JevInput {
                item_id: "probe_1".to_owned(),
                platform: "rss".to_owned(),
                author: Some("probe".to_owned()),
                title: "Local-first AI knowledge management systems".to_owned(),
                content:
                    "A concise technical note on local-first SQLite and Markdown knowledge bases."
                        .to_owned(),
                user_criteria: vec!["Prefer concise engineering notes".to_owned()],
                nodes: vec![JevNodeSpec {
                    id: "node_probe".to_owned(),
                    name: "AI Tools".to_owned(),
                    description: "Local AI tools".to_owned(),
                }],
            };
            match jev.evaluate(&probe, None).await {
                Ok(eval) => (
                    true,
                    Some(jev_start.elapsed().as_millis() as u32),
                    format!(
                        "JEV 响应正常 (rel={:.2}, gain={:.2})",
                        eval.is_relevant, eval.info_gain
                    ),
                    eval.degraded,
                ),
                Err(err) => (false, None, format!("JEV 不可用（将自动降级 LLM）：{err}"), true),
            }
        } else {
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
                    format!("本地 CPU 排序引擎就绪：{model_id}（{dim}维，跨语言语义校验 {sim:.2}）"),
                    false,
                ),
                Ok(Err(err)) => (false, None, format!("本地 CPU 模型加载失败：{err}"), true),
                Err(err) => (false, None, format!("本地 CPU 模型检测异常：{err}"), true),
            }
        }
    };

    let (
        (llm_ok, llm_latency_ms, llm_message),
        (translate_ok, translate_latency_ms, translate_message),
        (asr_ok, asr_latency_ms, asr_message),
        (jev_ok, jev_latency_ms, jev_message, jev_degraded),
    ) = tokio::join!(llm_fut, translate_fut, asr_fut, jev_fut);

    Ok(ApiConnectivityResult {
        llm_ok,
        llm_latency_ms,
        llm_message,
        translate_ok,
        translate_latency_ms,
        translate_message,
        asr_ok,
        asr_latency_ms,
        asr_message,
        jev_ok,
        jev_latency_ms,
        jev_message,
        jev_degraded,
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

    let tr_base_override = req_ref
        .and_then(|r| r.translate_base_url.as_deref())
        .map(str::trim);
    let tr_base = tr_base_override
        .unwrap_or(&saved.local_translate_base_url)
        .trim_end_matches('/')
        .to_owned();
    let tr_model = req_ref
        .and_then(|r| r.translate_model.as_deref())
        .map(str::trim)
        .unwrap_or(&saved.local_translate_model)
        .to_owned();
    let allow_saved_tr_key =
        tr_base_override.is_none() || same_url_origin(&tr_base, &saved.local_translate_base_url);
    let tr_key = req_ref
        .and_then(|r| r.translate_api_key_input.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            allow_saved_tr_key
                .then(|| secrets.get_local_translate_api_key())
                .flatten()
        })
        .or_else(|| {
            (!llm_base.is_empty() && same_url_origin(&tr_base, &llm_base) && !llm_key.is_empty())
                .then(|| llm_key.clone())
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
            } else if !tr_base.is_empty()
                && same_url_origin(&asr_base, &tr_base)
                && !tr_key.is_empty()
            {
                Some(tr_key.clone())
            } else {
                None
            }
        });

    let (saved_jev_base, saved_jev_model) = match &saved.local_jev_mode {
        Some(JevMode::OpenRouterDecisions { base_url, model }) => {
            (base_url.as_str(), model.as_str())
        }
        Some(JevMode::TypeSafeDirect { base_url }) => (base_url.as_str(), ""),
        _ => ("", ""),
    };
    let req_jev_mode = req_ref.and_then(|r| r.jev_mode);
    let effective_local_jev: Option<JevMode> = match req_jev_mode {
        Some(JevProviderMode::LocalCpu) => Some(JevMode::LocalCpu {
            model_name: BUNDLED_MODEL_NAME.to_owned(),
        }),
        Some(JevProviderMode::OpenrouterDecisions) => {
            let b = req_ref
                .and_then(|r| r.jev_base_url.as_deref())
                .map(str::trim)
                .unwrap_or(saved_jev_base);
            let m = req_ref
                .and_then(|r| r.jev_model.as_deref())
                .map(str::trim)
                .unwrap_or(saved_jev_model);
            (!b.is_empty() && !m.is_empty()).then(|| JevMode::OpenRouterDecisions {
                base_url: b.trim_end_matches('/').to_owned(),
                model: m.to_owned(),
            })
        }
        Some(JevProviderMode::TypesafeDirect) => {
            let b = req_ref
                .and_then(|r| r.jev_base_url.as_deref())
                .map(str::trim)
                .unwrap_or(saved_jev_base);
            (!b.is_empty()).then(|| JevMode::TypeSafeDirect {
                base_url: b.trim_end_matches('/').to_owned(),
            })
        }
        None => {
            let has_jev_override =
                req_ref.is_some_and(|r| r.jev_base_url.is_some() || r.jev_model.is_some());
            let draft_jev_base = req_ref
                .and_then(|r| r.jev_base_url.as_deref())
                .map(str::trim)
                .unwrap_or("");
            let draft_jev_model = req_ref
                .and_then(|r| r.jev_model.as_deref())
                .map(str::trim)
                .unwrap_or("");
            if !draft_jev_base.is_empty() && !draft_jev_model.is_empty() {
                Some(JevMode::OpenRouterDecisions {
                    base_url: draft_jev_base.trim_end_matches('/').to_owned(),
                    model: draft_jev_model.to_owned(),
                })
            } else if has_jev_override {
                None
            } else {
                saved.local_jev_mode.clone()
            }
        }
    };

    let llm_matches_saved = llm_base == saved.local_llm_base_url.trim_end_matches('/')
        && llm_model == saved.local_llm_model
        && req_ref
            .and_then(|r| r.llm_api_key_input.as_deref())
            .map(str::trim)
            .unwrap_or("")
            .is_empty();
    let tr_matches_saved = tr_base == saved.local_translate_base_url.trim_end_matches('/')
        && tr_model == saved.local_translate_model
        && req_ref
            .and_then(|r| r.translate_api_key_input.as_deref())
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
    let jev_matches_saved = effective_local_jev
        .as_ref()
        .is_some_and(|m| saved.local_jev_mode.as_ref() == Some(m))
        && req_ref
            .and_then(|r| r.jev_api_key_input.as_deref())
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
            Ok(c) => c.without_total_failure_reporting(),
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

    let translate_fut = async {
        if tr_base.is_empty() || tr_model.is_empty() {
            return (
                false,
                None,
                "未配置本地翻译模型（运行时自动使用外部模型）".to_owned(),
            );
        }
        let client = match LlmClient::with_timeout(
            tr_base.clone(),
            tr_key.clone(),
            tr_model.clone(),
            Duration::from_secs(15),
        ) {
            Ok(c) => c.without_total_failure_reporting(),
            Err(err) => return (false, None, format!("本地翻译模型初始化失败：{err}")),
        };
        let start = Instant::now();
        let res = if is_dedicated_mt_model(client.model()) {
            let msgs = [ChatMessage::user(p19_hy_mt_translate_en_zh_user("Hello"))];
            client.chat_messages(&msgs).await
        } else {
            client
                .chat_text("Reply with a single word OK.", "Ping")
                .await
        };
        match res {
            Ok(_) => {
                if tr_matches_saved {
                    state.local_model_health.translate.mark_available();
                }
                (
                    true,
                    Some(start.elapsed().as_millis() as u32),
                    format!("{} 响应正常", client.model()),
                )
            }
            Err(err) => (false, None, format!("本地翻译模型连接失败：{err}")),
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
    let jev_fut = async move {
        let Some(local_mode) = effective_local_jev else {
            return (
                false,
                None,
                "未配置本地 JEV / BM25（运行时自动使用外部模型）".to_owned(),
                false,
            );
        };
        match local_mode {
            JevMode::LocalCpu { .. } => {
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
                    Ok(Ok((model_id, dim, sim))) => {
                        if jev_matches_saved {
                            state.local_model_health.jev.mark_available();
                        }
                        (
                            true,
                            Some(start.elapsed().as_millis() as u32),
                            format!(
                                "本地 CPU 排序引擎就绪：{model_id}（{dim}维，跨语言语义校验 {sim:.2}）"
                            ),
                            false,
                        )
                    }
                    Ok(Err(err)) => (false, None, format!("本地 CPU 模型加载失败：{err}"), true),
                    Err(err) => (false, None, format!("本地 CPU 模型检测异常：{err}"), true),
                }
            }
            JevMode::OpenRouterDecisions { ref base_url, .. }
            | JevMode::TypeSafeDirect { ref base_url } => {
                let jev_base_override = req_ref
                    .and_then(|r| r.jev_base_url.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let allow_saved_jev_key = jev_base_override.is_none()
                    || same_url_origin(base_url, saved_jev_base);
                let jev_key = req_ref
                    .and_then(|r| r.jev_api_key_input.as_deref())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .or_else(|| {
                        allow_saved_jev_key
                            .then(|| secrets.get_local_jev_api_key())
                            .flatten()
                    });
                let jev = match JevClient::new(local_mode, jev_key) {
                    Ok(c) => c,
                    Err(err) => return (false, None, format!("本地 JEV 初始化失败：{err}"), true),
                };
                let jev_start = Instant::now();
                let probe = JevInput {
                    item_id: "probe_1".to_owned(),
                    platform: "rss".to_owned(),
                    author: Some("probe".to_owned()),
                    title: "Local-first AI knowledge management systems".to_owned(),
                    content:
                        "A concise technical note on local-first SQLite and Markdown knowledge bases."
                            .to_owned(),
                    user_criteria: vec!["Prefer concise engineering notes".to_owned()],
                    nodes: vec![JevNodeSpec {
                        id: "node_probe".to_owned(),
                        name: "AI Tools".to_owned(),
                        description: "Local AI tools".to_owned(),
                    }],
                };
                match jev.evaluate(&probe, None).await {
                    Ok(eval) => {
                        if !eval.degraded && jev_matches_saved {
                            state.local_model_health.jev.mark_available();
                        }
                        (
                            !eval.degraded,
                            Some(jev_start.elapsed().as_millis() as u32),
                            format!(
                                "本地 JEV 响应正常 (rel={:.2}, gain={:.2})",
                                eval.is_relevant, eval.info_gain
                            ),
                            eval.degraded,
                        )
                    }
                    Err(err) => (
                        false,
                        None,
                        format!("本地 JEV 不可用（运行时将自动回退外部模型）：{err}"),
                        true,
                    ),
                }
            }
        }
    };

    let (
        (llm_ok, llm_latency_ms, llm_message),
        (translate_ok, translate_latency_ms, translate_message),
        (asr_ok, asr_latency_ms, asr_message),
        (jev_ok, jev_latency_ms, jev_message, jev_degraded),
    ) = tokio::join!(llm_fut, translate_fut, asr_fut, jev_fut);

    Ok(ApiConnectivityResult {
        llm_ok,
        llm_latency_ms,
        llm_message,
        translate_ok,
        translate_latency_ms,
        translate_message,
        asr_ok,
        asr_latency_ms,
        asr_message,
        jev_ok,
        jev_latency_ms,
        jev_message,
        jev_degraded,
    })
}

#[tauri::command(rename_all = "snake_case")]
pub async fn test_api_connectivity(
    req: Option<TestApiConnectivityRequest>,
    state: State<'_, Arc<AppState>>,
) -> Result<ApiConnectivityResult, String> {
    run_api_connectivity_test(state.inner(), req).await
}

// 38. check_chrome_bridge
#[tauri::command(rename_all = "snake_case")]
pub async fn check_chrome_bridge(
    state: State<'_, Arc<AppState>>,
) -> Result<ChromeBridgeDiagnostics, String> {
    let social = state.social();
    let bridge = social.bridge_status().await;
    let endpoint = format!("http://127.0.0.1:{}", bridge.port);
    let targets = ["twitter", "zhihu", "weibo", "reddit"];

    // Fast-fail when the Chrome Extension is not connected instead of blocking on auth_status().
    let platforms = if !bridge.connected {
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
        match social.auth_status(&targets).await {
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
        }
    };

    Ok(ChromeBridgeDiagnostics {
        connected: bridge.connected,
        endpoint,
        extension_version: bridge.daemon_version,
        platforms,
        checked_at: Utc::now().to_rfc3339(),
    })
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
                state.set_chrome_unauthenticated_platforms_for_scope(&[req.platform.clone()], &[], false);
            }
            Ok(TriggerPlatformLoginResult {
                platform: res.site,
                started: true,
                logged_in: res.logged_in,
                message: if res.logged_in {
                    format!("{} 已登录 ({})", req.platform, res.identity)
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

pub fn sync_social_bookmarks_for_state(
    state: &Arc<AppState>,
    req: Option<SyncBookmarksRequest>,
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

// 43. sync_social_bookmarks
#[tauri::command(rename_all = "snake_case")]
pub async fn sync_social_bookmarks(
    req: Option<SyncBookmarksRequest>,
    state: State<'_, Arc<AppState>>,
) -> Result<SyncBookmarksResult, String> {
    sync_social_bookmarks_for_state(state.inner(), req)
}

/// Builds a snapshot of the main data root directory and all read-only subdirectories derived from it.
pub fn build_storage_directories_status(
    paths: &AppPaths,
    bootstrap_dir: &Path,
) -> StorageDirectoriesStatus {
    let subdirectories = vec![
        StorageSubdirectoryEntry {
            name: "config".to_owned(),
            label: "配置与画像".to_owned(),
            description: "settings / profile / interests / methodology / 加密密钥".to_owned(),
            path: paths.config_dir().display().to_string(),
        },
        StorageSubdirectoryEntry {
            name: "db".to_owned(),
            label: "数据库（SQLite）".to_owned(),
            description: "ideadig.db（信息流、个人语料索引、反馈记录、任务历史与向量缓存）"
                .to_owned(),
            path: paths.db_dir().display().to_string(),
        },
        StorageSubdirectoryEntry {
            name: "wiki".to_owned(),
            label: "LLM Wiki 知识库".to_owned(),
            description: "Git 管理的 Markdown Wiki 页面与 Schema 定义".to_owned(),
            path: paths.wiki_dir().display().to_string(),
        },
        StorageSubdirectoryEntry {
            name: "cache".to_owned(),
            label: "缓存与索引".to_owned(),
            description: "Wiki 全文检索索引、arXiv PDF 缓存与社媒 WebCLI 状态".to_owned(),
            path: paths.cache_dir().display().to_string(),
        },
        StorageSubdirectoryEntry {
            name: "media".to_owned(),
            label: "社媒图片媒体".to_owned(),
            description: "微博、知乎、Twitter/X 本地化缓存的 MD5 命名图片资源".to_owned(),
            path: paths.media_dir().display().to_string(),
        },
        StorageSubdirectoryEntry {
            name: "uploads".to_owned(),
            label: "个人上传文档".to_owned(),
            description: "手动上传的 Markdown / PDF / DOCX / TXT 等个人写作文档".to_owned(),
            path: paths.uploads_dir().display().to_string(),
        },
        StorageSubdirectoryEntry {
            name: "exports".to_owned(),
            label: "创作导出".to_owned(),
            description: "文稿工作室导出的 Markdown / DOCX / PPTX 成果与项目元数据".to_owned(),
            path: paths.exports_dir().display().to_string(),
        },
        StorageSubdirectoryEntry {
            name: "sessions".to_owned(),
            label: "Pi Agent 会话".to_owned(),
            description: "对话与文稿工作室的 Pi Agent 会话索引与运行记录".to_owned(),
            path: paths.sessions_dir().display().to_string(),
        },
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
    let _migration_guard = state.try_acquire_storage_migration()?;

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
            const MANAGED_SUBDIRS: [(&str, bool); 11] = [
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

    let requires_restart = true;
    let directories = build_storage_directories_status(&new_paths, &bootstrap_dir_buf);
    let app_status = build_app_status(state).await?;
    let st = Arc::clone(state);
    let settings = tokio::task::spawn_blocking(move || build_settings_dto(&st))
        .await
        .map_err(|e| e.to_string())??;

    if let Some(app) = state.app_handle() {
        crate::widget::sync_desktop_widget_window_with_opts(&app, true);
        let latest = get_ui_appearance_for_state(state);
        let _ = app.emit("ui_prefs_updated", latest);
        let _ = app.emit("rss_feed_cleared", ());
    }

    let message = if req.move_existing_contents {
        format!(
            "已将数据主目录切换至 {} 并迁移 {moved_items_count} 项内容，所有子目录已自动跟随（建议重启应用以刷新进程级运行环境）",
            new_dir.display()
        )
    } else {
        format!(
            "已将数据主目录切换至 {}（未移动原内容），所有子目录已自动跟随（建议重启应用以刷新进程级运行环境）",
            new_dir.display()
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

pub async fn list_bookmark_tree_for_state(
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
    list_bookmark_tree_for_state(state.inner(), req).await
}

pub async fn get_feed_item_detail_for_state(
    state: &Arc<AppState>,
    req: GetFeedItemDetailRequest,
) -> Result<FeedItemDto, String> {
    let state = Arc::clone(state);
    tokio::task::spawn_blocking(move || {
        let row = state
            .db()
            .get_feed_item(&req.item_id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "未找到对应条目".to_owned())?;
        let interests = load_interests(&state.paths()).unwrap_or_default();
        let node_to_dir = build_node_to_dir_map(&interests);
        Ok(map_feed_row_to_dto(row, &node_to_dir))
    })
    .await
    .map_err(|e| e.to_string())?
}

// 48. get_feed_item_detail
#[tauri::command(rename_all = "snake_case")]
pub async fn get_feed_item_detail(
    req: GetFeedItemDetailRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<FeedItemDto, String> {
    get_feed_item_detail_for_state(state.inner(), req).await
}

pub async fn clear_fetched_feed_for_state(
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
        let res = state
            .db()
            .clear_fetched_rss_items()
            .map_err(|e| e.to_string())?;
        let rss_dir = state.paths().rss_dir();
        if rss_dir.exists() {
            let _ = fs::remove_dir_all(&rss_dir);
        }
        let _ = fs::create_dir_all(&rss_dir);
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
    clear_fetched_feed_for_state(state.inner()).await
}

pub async fn clear_fetched_active_search_for_state(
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
        let deleted = state
            .db()
            .clear_fetched_active_search_items()
            .map_err(|e| e.to_string())?;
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
    clear_fetched_active_search_for_state(state.inner()).await
}

pub async fn list_rss_directory_tree_for_state(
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
    list_rss_directory_tree_for_state(state.inner(), req).await
}

pub async fn translate_item_for_state(
    state: &Arc<AppState>,
    req: TranslateItemRequest,
) -> Result<TranslateItemResult, String> {
    let db = state.db();
    let item = db
        .get_feed_item(&req.item_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("Feed item '{}' not found", req.item_id))?;

    let kind = is_translatable_source(&item.platform, &item.canonical_url).ok_or_else(|| {
        "当前条目的来源不支持内置英译中（仅支持 Twitter / YouTube / arXiv）".to_owned()
    })?;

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
            TranslatableKind::Twitter | TranslatableKind::Arxiv => {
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

    let translator = ContentTranslator::new(state.translate_llm());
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
    translate_item_for_state(state.inner(), req).await
}

pub fn cancel_collection_task_for_state(
    state: &AppState,
    req: CancelCollectionTaskRequest,
) -> Result<CancelCollectionTaskResult, String> {
    let (cancelled, message) = state.cancel_collection_task(req.task);
    Ok(CancelCollectionTaskResult {
        task: req.task,
        cancelled,
        message,
    })
}

// 54. cancel_collection_task
#[tauri::command(rename_all = "snake_case")]
pub async fn cancel_collection_task(
    req: CancelCollectionTaskRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<CancelCollectionTaskResult, String> {
    cancel_collection_task_for_state(state.inner(), req)
}

pub async fn clear_generated_profile_and_wiki_for_state(
    state: &Arc<AppState>,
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

// 55. clear_generated_profile_and_wiki
#[tauri::command(rename_all = "snake_case")]
pub async fn clear_generated_profile_and_wiki(
    state: State<'_, Arc<AppState>>,
) -> Result<ClearGeneratedProfileResult, String> {
    clear_generated_profile_and_wiki_for_state(state.inner()).await
}

pub fn dismiss_chrome_disconnect_dialog_for_state(state: &Arc<AppState>) -> Result<(), String> {
    state
        .dismiss_chrome_disconnect_dialog()
        .map_err(|e| e.to_string())
}

// 56. dismiss_chrome_disconnect_dialog
#[tauri::command(rename_all = "snake_case")]
pub async fn dismiss_chrome_disconnect_dialog(
    state: State<'_, Arc<AppState>>,
) -> Result<(), String> {
    dismiss_chrome_disconnect_dialog_for_state(state.inner())
}

// ---------------------------------------------------------------------------
// tauri-specta Builder & TypeScript export
// ---------------------------------------------------------------------------

/// Builds the `tauri-specta` builder with all IdeaDig IPC commands registered.
pub fn build_specta_builder() -> SpectaBuilder<tauri::Wry> {
    SpectaBuilder::<tauri::Wry>::new().commands(collect_commands![
        get_app_status,
        run_cold_start,
        trigger_daily_sync,
        list_feed,
        submit_feedback,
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
        check_chrome_bridge,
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
        clear_fetched_feed,
        clear_fetched_active_search,
        trigger_active_search,
        list_rss_directory_tree,
        translate_item,
        cancel_collection_task,
        clear_generated_profile_and_wiki,
        dismiss_chrome_disconnect_dialog,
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
                && let Some(prop) = state.tool_backend.latest_proposal()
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

fn core_to_dto_interests(cfg: &InterestsConfig, db: &ideadig_core::Database) -> InterestsConfigDto {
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
                    .and_then(|id| db.get_feed_item(id).ok().flatten())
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

pub fn dto_to_core_interests(
    dto: &InterestsConfigDto,
    existing: &InterestsConfig,
) -> InterestsConfig {
    let dir_weights: HashMap<&str, f64> = existing
        .directions
        .iter()
        .map(|d| (d.id.as_str(), d.weight))
        .collect();
    let existing_nodes: HashMap<&str, &InterestNode> = existing
        .all_nodes()
        .into_iter()
        .map(|n| (n.id.as_str(), n))
        .collect();

    let map_node = |n: &InterestNodeDto, default_weight: f64, force_user: bool| -> InterestNode {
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
        InterestNode {
            id: n.id.clone(),
            name: n.name.clone(),
            description: prev
                .map(|old| old.description.clone())
                .unwrap_or_default(),
            weight: prev
                .map(|old| old.weight)
                .unwrap_or(default_weight)
                .clamp(0.05, 1.0),
            source,
        }
    };

    InterestsConfig {
        directions: dto
            .directions
            .iter()
            .map(|d| Direction {
                id: d.id.clone(),
                name: d.name.clone(),
                description: d.description.clone(),
                weight: dir_weights.get(d.id.as_str()).copied().unwrap_or(0.75),
                nodes: d
                    .nodes
                    .iter()
                    .map(|n| map_node(n, 0.75, false))
                    .collect(),
            })
            .collect(),
        custom_keywords: dto
            .custom_keywords
            .iter()
            .map(|n| map_node(n, 0.85, true))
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
            RssFeedSource {
                id: s.id,
                title,
                xml_url,
                category,
                enabled: s.enabled,
                last_sync_at: s.last_sync_at,
                last_error: s.last_error,
            }
        })
        .collect();

    let all_search = ["twitter", "zhihu", "reddit", "hn", "arxiv", "youtube"];
    let active_search_platforms = all_search
        .iter()
        .map(|p| PlatformToggleConfig {
            platform: (*p).to_owned(),
            enabled: settings.enabled_search_platforms.iter().any(|e| e == p),
        })
        .collect();

    let all_bm = ["twitter", "zhihu", "weibo", "reddit"];
    let bookmark_platforms = all_bm
        .iter()
        .map(|p| PlatformToggleConfig {
            platform: (*p).to_owned(),
            enabled: settings.enabled_bookmark_platforms.iter().any(|e| e == p),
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
    let translate_api_key_configured = secrets.get_translate_api_key().is_some();
    let asr_api_key_configured = secrets.get_asr_api_key().is_some();
    let (jev_mode, jev_base_url, jev_model, jev_api_key_configured) = match &settings.jev_mode {
        JevMode::LocalCpu { model_name } => (
            JevProviderMode::LocalCpu,
            default_openrouter_base_url(),
            model_name.clone(),
            secrets.get_jev_api_key().is_some(),
        ),
        JevMode::OpenRouterDecisions { base_url, model } => (
            JevProviderMode::OpenrouterDecisions,
            base_url.clone(),
            model.clone(),
            secrets.get_jev_api_key().is_some(),
        ),
        JevMode::TypeSafeDirect { base_url } => (
            JevProviderMode::TypesafeDirect,
            base_url.clone(),
            "typesafe-systemone".to_owned(),
            secrets.get_typesafe_api_key().is_some(),
        ),
    };

    let local_llm_api_key_configured = secrets.get_local_llm_api_key().is_some();
    let local_translate_api_key_configured = secrets.get_local_translate_api_key().is_some();
    let local_asr_api_key_configured = secrets.get_local_asr_api_key().is_some();
    let local_jev_api_key_configured = secrets.get_local_jev_api_key().is_some();
    let (local_jev_enabled, local_jev_mode, local_jev_base_url, local_jev_model) =
        match &settings.local_jev_mode {
            None => (
                false,
                JevProviderMode::OpenrouterDecisions,
                String::new(),
                String::new(),
            ),
            Some(JevMode::LocalCpu { model_name }) => (
                true,
                JevProviderMode::LocalCpu,
                String::new(),
                model_name.clone(),
            ),
            Some(JevMode::OpenRouterDecisions { base_url, model }) => (
                !base_url.trim().is_empty() && !model.trim().is_empty(),
                JevProviderMode::OpenrouterDecisions,
                base_url.clone(),
                model.clone(),
            ),
            Some(JevMode::TypeSafeDirect { base_url }) => (
                !base_url.trim().is_empty(),
                JevProviderMode::TypesafeDirect,
                base_url.clone(),
                "typesafe-systemone".to_owned(),
            ),
        };
    let local_llm_available = state.local_model_health.llm.is_available();
    let local_llm_last_error = state.local_model_health.llm.last_error();
    let local_translate_available = state.local_model_health.translate.is_available();
    let local_translate_last_error = state.local_model_health.translate.last_error();
    let local_asr_available = state.local_model_health.asr.is_available();
    let local_asr_last_error = state.local_model_health.asr.last_error();
    let local_jev_available = state.local_model_health.jev.is_available();
    let local_jev_last_error = state.local_model_health.jev.last_error();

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
        translate_base_url: settings.translate_base_url,
        translate_model: settings.translate_model,
        translate_api_key_configured,
        translate_api_key_input: None,
        asr_base_url: settings.asr_base_url,
        asr_model: settings.asr_model,
        asr_api_key_configured,
        asr_api_key_input: None,
        jev_mode,
        jev_base_url,
        jev_model,
        jev_api_key_configured,
        jev_api_key_input: None,
        local_llm_base_url: settings.local_llm_base_url,
        local_llm_model: settings.local_llm_model,
        local_llm_api_key_configured,
        local_llm_api_key_input: None,
        local_llm_available,
        local_llm_last_error,
        local_translate_base_url: settings.local_translate_base_url,
        local_translate_model: settings.local_translate_model,
        local_translate_api_key_configured,
        local_translate_api_key_input: None,
        local_translate_available,
        local_translate_last_error,
        local_asr_base_url: settings.local_asr_base_url,
        local_asr_model: settings.local_asr_model,
        local_asr_api_key_configured,
        local_asr_api_key_input: None,
        local_asr_available,
        local_asr_last_error,
        local_jev_enabled,
        local_jev_mode,
        local_jev_base_url,
        local_jev_model,
        local_jev_api_key_configured,
        local_jev_api_key_input: None,
        local_jev_available,
        local_jev_last_error,
        schedule_cron: settings.schedule_cron,
        schedule_time_label: prefs.schedule_time_label,
        rss_interval_mins: settings.rss_interval_mins,
        bookmark_interval_mins: settings.bookmark_interval_mins,
        active_search_schedule_mins: settings.active_search_schedule_mins,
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
        "agreed" => ReadState::Agreed,
        "disagreed" => ReadState::Disagreed,
        "useless" => ReadState::Useless,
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
