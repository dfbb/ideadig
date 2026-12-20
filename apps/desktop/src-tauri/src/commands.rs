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
use ideadig_core::{
    AppPaths, BUNDLED_MODEL_NAME, BlueprintCounterargument, BlueprintReference, BlueprintRequest,
    BlueprintSection, CriterionItem, DEFAULT_LLM_INITIAL_CONCURRENCY, Direction, DocumentBlueprint,
    FeedFilter, FeedbackAction, InterestNode, InterestsConfig, JevInput, JevMode, JevNodeSpec,
    LlmConcurrencyLimiter, LocalEmbedder, MAX_BOOKMARKS_HARD_CAP, ProfileConfig,
    STORAGE_CONFIG_FILENAME, SourceRow,
    StanceItem, StudioExportFormat, StudioProjectRow, SyncTrigger, WikiEvolveJob,
    WikiSourcePayload, WikiTriggerKind, WorldviewItem, WritingSample, WritingStyle,
    default_openrouter_base_url, load_interests, load_methodology, load_profile, load_settings,
    next_run_after, save_interests as core_save_interests,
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
pub enum JevProviderMode {
    LocalCpu,
    OpenrouterDecisions,
    TypesafeDirect,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum JobKind {
    ColdStart,
    DailySync,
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
    All,
    Unread,
    HighGain,
    Bookmarks,
    Direction,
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
    pub jev_mode: JevProviderMode,
    pub jev_model: String,
    pub jev_degraded: bool,
    pub next_scheduled_sync: Option<String>,
    pub last_sync_at: Option<String>,
    pub chrome_bridge_connected: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct RunColdStartRequest {
    pub corpus_dirs: Vec<String>,
    pub include_bookmarks: bool,
    pub bookmark_platforms: Vec<String>,
    pub max_bookmarks_per_platform: u32,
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
    pub direction_id: Option<String>,
    #[serde(default)]
    pub platform: Option<String>,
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
    pub author: Option<String>,
    pub platform: String,
    pub published_at: Option<String>,
    pub fetched_at: String,
    pub raw_text: String,
    pub full_text_fetched: bool,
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
    pub confidence: f64,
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
pub struct SettingsConfig {
    pub rss_feeds: Vec<RssFeedSource>,
    pub active_search_platforms: Vec<PlatformToggleConfig>,
    pub bookmark_platforms: Vec<PlatformToggleConfig>,
    pub max_bookmarks_per_platform: u32,
    pub corpus_dirs: Vec<String>,
    pub skill_dirs: Vec<String>,
    pub llm_base_url: String,
    pub llm_model: String,
    pub llm_api_key_configured: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llm_api_key_input: Option<String>,
    pub jev_mode: JevProviderMode,
    pub jev_base_url: String,
    pub jev_model: String,
    pub jev_api_key_configured: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jev_api_key_input: Option<String>,
    pub schedule_cron: String,
    pub schedule_time_label: String,
    pub tray_enabled: bool,
    pub catch_up_on_start: bool,
    pub theme: ThemeMode,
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
    pub llm_base_url: Option<String>,
    #[serde(default)]
    pub llm_model: Option<String>,
    #[serde(default)]
    pub llm_api_key_input: Option<String>,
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

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct SyncBookmarksResult {
    pub fetched_count: u32,
    pub total_bookmarks: u32,
    pub bridge_connected: bool,
    pub interest_gen_enqueued: bool,
    pub interest_gen_queued_behind_active: bool,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum StorageDirectoryKind {
    DataRoot,
    Db,
    Wiki,
    Cache,
    Media,
    Uploads,
    Exports,
    Sessions,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct StorageDirectoryEntry {
    pub kind: StorageDirectoryKind,
    pub label: String,
    pub description: String,
    pub current_path: String,
    pub default_path: String,
    pub is_custom: bool,
    pub requires_restart: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct StorageDirectoriesStatus {
    pub bootstrap_config_path: String,
    pub entries: Vec<StorageDirectoryEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
pub struct UpdateStorageDirectoryRequest {
    pub kind: StorageDirectoryKind,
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
        interest_runtime,
    ) = tokio::task::spawn_blocking(move || -> Result<_, String> {
        let paths = st.paths();
        let db = st.db();
        let wiki_store = st.wiki_store();
        let settings = load_settings(&paths).map_err(|e| e.to_string())?;
        let interests_ready = st.has_interests_ready();
        let corpus_count = db
            .list_corpus_docs(Some("active"))
            .map(|v| v.len() as u32)
            .unwrap_or(0);
        let wiki_page_count = wiki_store
            .list(None, 1, 1000)
            .map(|v| v.len() as u32)
            .unwrap_or(0);
        let unread_feed_count = db
            .query_feed(&FeedFilter {
                read_state: Some("unread".to_owned()),
                exclude_useless: true,
                limit: Some(5000),
                ..Default::default()
            })
            .map(|v| v.len() as u32)
            .unwrap_or(0);
        let runtime = st
            .sync_status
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

    let next_scheduled_sync =
        next_run_after(&settings.schedule_cron, &settings.daily_time, Utc::now())
            .ok()
            .map(|dt| dt.format("%Y-%m-%d %H:%M UTC").to_string());

    let bridge = state.social().bridge_status().await;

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
        jev_mode,
        jev_model,
        jev_degraded: runtime.jev_degraded,
        next_scheduled_sync,
        last_sync_at: runtime.last_sync_at,
        chrome_bridge_connected: bridge.connected,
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
        reason: "手动执行认知冷启动与关注点生成".to_owned(),
        corpus_dirs: dirs,
        include_bookmarks: req.include_bookmarks,
        bookmark_platforms: req.bookmark_platforms,
        max_bookmarks_per_platform: (req.max_bookmarks_per_platform as usize)
            .clamp(1, MAX_BOOKMARKS_HARD_CAP),
        resume_incomplete: true,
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
    let options = ideadig_core::daily_sync::SyncOptions {
        force: req.force,
        platforms: req.platforms.clone(),
    };
    let stats = state
        .inner()
        .run_daily_sync_with_options_and_events(SyncTrigger::Manual, options)
        .await?;
    Ok(DailySyncResultDto {
        job_id: stats.job_id,
        fetched_total: (stats.rss_fetched + stats.search_fetched + stats.bookmarks_fetched) as u32,
        clustered_total: stats.clusters_total as u32,
        passed_jev: stats.jev_passed as u32,
        new_bookmarks: stats.bookmarks_fetched as u32,
        jev_degraded: stats.jev_degraded,
    })
}

// 4. list_feed
#[tauri::command(rename_all = "snake_case")]
pub async fn list_feed(
    filter: FeedFilterRequest,
    state: State<'_, Arc<AppState>>,
) -> Result<Vec<FeedItemDto>, String> {
    let state = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || {
        let paths = state.paths();
        let db = state.db();
        let interests = load_interests(&paths).unwrap_or_default();
        let mut node_to_dir: HashMap<String, String> = HashMap::new();
        for dir in &interests.directions {
            for node in &dir.nodes {
                node_to_dir.insert(node.id.clone(), dir.id.clone());
            }
        }

        let matched_nodes = if filter.tab == FeedTabFilter::Direction {
            if let Some(ref target_dir) = filter.direction_id {
                let node_ids: Vec<String> = interests
                    .directions
                    .iter()
                    .filter(|d| d.id == *target_dir)
                    .flat_map(|d| d.nodes.iter().map(|n| n.id.clone()))
                    .collect();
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

        let db_filter = FeedFilter {
            read_state: match filter.tab {
                FeedTabFilter::Unread => Some("unread".to_owned()),
                _ => None,
            },
            exclude_useless: true,
            is_bookmark: match filter.tab {
                FeedTabFilter::Bookmarks => Some(true),
                _ => None,
            },
            platform,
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
        let mut out = Vec::with_capacity(rows.len());

        for row in rows {
            let matched_dir = row
                .jev_matched_node
                .as_ref()
                .and_then(|n| node_to_dir.get(n).cloned());

            let methodology_notes = parse_methodology_notes(row.methodology_notes_json.as_deref());
            let is_arxiv = row.platform.eq_ignore_ascii_case("arxiv")
                || row.canonical_url.contains("arxiv.org");

            out.push(FeedItemDto {
                id: row.id,
                source_id: row.source_id.unwrap_or_default(),
                external_id: row.external_id,
                canonical_url: row.canonical_url,
                cluster_id: row.cluster_id,
                cluster_sources: vec![row.platform.clone()],
                title: row.title,
                author: row.author,
                platform: row.platform,
                published_at: row.published_at,
                fetched_at: row.fetched_at,
                raw_text: row.raw_text,
                full_text_fetched: row.full_text_fetched,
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
            });
        }

        Ok(out)
    })
    .await
    .map_err(|e| e.to_string())?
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
    let res = svc
        .apply_feedback(&req.item_id, core_action)
        .await
        .map_err(|e| e.to_string())?;

    let wiki_enqueued = res.wiki_report.is_some();
    if let Some(report) = res.wiki_report {
        let _ = app.emit(
            "wiki_evolved",
            WikiEvolvedEvent {
                commit_oid: report.commit_hash,
                summary: report.commit_summary,
                touched_pages: report.touched_slugs,
                trigger_kind: res.action.clone(),
            },
        );
    }

    let read_state = state
        .db()
        .get_feed_item(&req.item_id)
        .ok()
        .flatten()
        .map(|it| parse_read_state(&it.read_state))
        .unwrap_or(match req.action {
            FeedbackActionDto::Agree => ReadState::Agreed,
            FeedbackActionDto::Disagree => ReadState::Disagreed,
            FeedbackActionDto::Useless => ReadState::Useless,
            FeedbackActionDto::Read | FeedbackActionDto::ExternalBookmark => ReadState::Read,
        });

    Ok(SubmitFeedbackResult {
        item_id: res.item_id,
        read_state,
        wiki_enqueued,
        updated_node_weight: res.updated_node_weight,
    })
}

// 6. hydrate_item
#[tauri::command(rename_all = "snake_case")]
pub async fn hydrate_item(
    req: HydrateItemRequest,
    state: State<'_, Arc<AppState>>,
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

    if !full_text.trim().is_empty() {
        db.update_feed_item_full_text(&item.id, &full_text)
            .map_err(|e| e.to_string())?;
    }

    let final_text = if full_text.trim().is_empty() {
        item.raw_text
    } else {
        full_text
    };
    let char_count = final_text.chars().count() as u32;

    Ok(HydrateItemResult {
        item_id: item.id,
        full_text: final_text,
        full_text_fetched: true,
        char_count,
    })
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
    let state = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || {
        let wiki_store = state.wiki_store();
        let type_str = req.page_type.map(wiki_page_type_str);
        let listed = wiki_store
            .list(type_str, 1, 500)
            .map_err(|e| e.to_string())?;

        let dir_filter = req
            .direction
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let mut out = Vec::with_capacity(listed.len());
        for summary in listed {
            let detail = wiki_store.read(&summary.slug).ok();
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
                let confidence = n.get("confidence").and_then(Value::as_f64).unwrap_or(0.75);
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
                    .unwrap_or(WikiEdgeRelation::Supports);
                edges.push(WikiGraphEdge {
                    source,
                    target,
                    relation,
                });
            }
        }

        // Fallback: if graph JSON used a different schema or was empty, synthesize from wiki pages.
        if nodes.is_empty()
            && let Ok(pages) = wiki_store.list(None, 1, 200)
        {
            for p in pages {
                nodes.push(WikiGraphNode {
                    id: p.slug.clone(),
                    title: p.title,
                    page_type: parse_wiki_page_type(&p.page_type),
                    confidence: f64::from(p.confidence),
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

    state
        .inner()
        .enqueue_interest_generation_background(InterestGenTrigger {
            reason: format!("上传个人文档《{}》", row.title),
            corpus_dirs: Vec::new(),
            include_bookmarks: false,
            bookmark_platforms: Vec::new(),
            max_bookmarks_per_platform: MAX_BOOKMARKS_HARD_CAP,
            resume_incomplete: false,
        });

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
    let provider = state
        .build_pi_provider_config()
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
) -> Result<Vec<PiSessionSummary>, String> {
    let records: Vec<PiSessionRecord> = state
        .pi_sessions
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .values()
        .cloned()
        .collect();

    let mut set = tokio::task::JoinSet::new();
    for r in records {
        let pi_host = Arc::clone(&state.pi_host);
        set.spawn(async move {
            let loaded = pi_host
                .load_session_messages(&r.session_id)
                .await
                .ok()
                .filter(|msgs| !msgs.is_empty())
                .map(|msgs| {
                    msgs.into_iter()
                        .map(|m| PiSessionMessageDto {
                            id: m.id,
                            role: m.role,
                            content: m.content,
                            created_at: m.created_at,
                        })
                        .collect()
                });
            PiSessionSummary {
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
                messages: loaded,
            }
        });
    }

    let mut items = Vec::new();
    while let Some(res) = set.join_next().await {
        if let Ok(item) = res {
            items.push(item);
        }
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
) -> Result<Vec<StudioProject>, String> {
    let state = Arc::clone(state.inner());
    tokio::task::spawn_blocking(move || {
        let rows = state
            .db()
            .list_studio_projects()
            .map_err(|e| e.to_string())?;
        let pptx_meta_map = state
            .studio_pptx_meta
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();

        Ok(rows
            .into_iter()
            .map(|row| map_studio_project_row(row, &pptx_meta_map))
            .collect())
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

    let provider = state
        .build_pi_provider_config()
        .map_err(|e| e.to_string())?;
    let turn_req = ChatTurnRequest {
        session_id: existing_session_id.clone(),
        mode: AgentMode::StudioPptx {
            project_id: project_id.clone(),
            export_dir: export_dir.clone(),
            phase,
        },
        provider,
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
    let existing = load_interests(&paths).unwrap_or_default();
    let core_cfg = dto_to_core_interests(&interests, &existing);
    core_save_interests(&paths, &core_cfg).map_err(|e| e.to_string())?;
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
    let mut cfg = load_interests(&paths).map_err(|e| e.to_string())?;
    if let Some(pos) = cfg
        .pending_candidates
        .iter()
        .position(|c| c.id == req.candidate_id)
    {
        let cand = cfg.pending_candidates.remove(pos);
        if req.accept {
            let target_dir_id = req
                .direction_id
                .or(cand.suggested_direction_id.clone());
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
        core_save_interests(&paths, &cfg).map_err(|e| e.to_string())?;
    }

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
pub async fn save_settings(
    settings: SettingsConfig,
    state: State<'_, Arc<AppState>>,
) -> Result<SettingsConfig, String> {
    let paths = state.paths();
    let secrets = state.secrets();
    let db = state.db();
    let mut core_settings = load_settings(&paths).map_err(|e| e.to_string())?;
    core_settings.schedule_cron = settings.schedule_cron.clone();
    if let Some(hhmm) = extract_hhmm(&settings.schedule_time_label) {
        core_settings.daily_time = hhmm;
    }
    let prev_llm_base_url = core_settings.llm_base_url.clone();
    let prev_llm_model = core_settings.llm_model.clone();
    core_settings.llm_base_url = settings.llm_base_url.clone();
    core_settings.llm_model = settings.llm_model.clone();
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
    core_settings.max_bookmarks_per_platform =
        (settings.max_bookmarks_per_platform as usize).clamp(1, MAX_BOOKMARKS_HARD_CAP);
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

    // Persist RSS feed enabled flags, entries, and deletions into SQLite sources table.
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
            last_sync_at: feed.last_sync_at.clone(),
            last_error: feed.last_error.clone(),
        });
    }
    db.delete_rss_sources_except(&keep_ids)
        .map_err(|e| e.to_string())?;

    let prefs = crate::state::UiPrefs {
        tray_enabled: settings.tray_enabled,
        catch_up_on_start: settings.catch_up_on_start,
        theme: match settings.theme {
            ThemeMode::Light => "light".to_owned(),
            ThemeMode::Dark => "dark".to_owned(),
            ThemeMode::System => "system".to_owned(),
        },
        schedule_time_label: settings.schedule_time_label.clone(),
    };
    state.save_ui_prefs(&prefs).map_err(|e| e.to_string())?;
    if prev_llm_base_url.trim() != core_settings.llm_base_url.trim()
        || prev_llm_model.trim() != core_settings.llm_model.trim()
    {
        LlmConcurrencyLimiter::global().reset(DEFAULT_LLM_INITIAL_CONCURRENCY);
    }
    state.refresh_clients().await.map_err(|e| e.to_string())?;
    state
        .inner()
        .restart_watcher(core_settings.corpus_dirs.clone());
    state.inner().restart_scheduler();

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
    if !added_corpus_dirs.is_empty() {
        state
            .inner()
            .enqueue_interest_generation_background(InterestGenTrigger {
                reason: format!("新增 {} 个本地个人文档目录", added_corpus_dirs.len()),
                corpus_dirs: core_settings.corpus_dirs.clone(),
                include_bookmarks: false,
                bookmark_platforms: Vec::new(),
                max_bookmarks_per_platform: core_settings.max_bookmarks_per_platform,
                resume_incomplete: false,
            });
    }

    build_settings_dto(&state)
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

/// Runs LLM and JEV connectivity probes using optional unsaved draft overrides
/// (falling back to persisted settings and secrets when a field or API key is omitted).
pub async fn run_api_connectivity_test(
    state: &AppState,
    req: Option<TestApiConnectivityRequest>,
) -> Result<ApiConnectivityResult, String> {
    let req_ref = req.as_ref();
    let llm = state
        .build_llm_client_with_overrides(
            req_ref.and_then(|r| r.llm_base_url.as_deref()),
            req_ref.and_then(|r| r.llm_model.as_deref()),
            req_ref.and_then(|r| r.llm_api_key_input.as_deref()),
        )
        .map_err(|e| e.to_string())?;
    let llm_start = Instant::now();
    let (llm_ok, llm_latency_ms, llm_message) = match llm
        .chat_text("Reply with a single word OK.", "Ping")
        .await
    {
        Ok(_) => (
            true,
            Some(llm_start.elapsed().as_millis() as u32),
            format!("{} 响应正常", llm.model()),
        ),
        Err(err) => (false, None, format!("LLM 连接失败：{err}")),
    };

    let paths = state.paths();
    let saved_settings = load_settings(&paths).map_err(|e| e.to_string())?;
    let effective_jev_mode = req_ref.and_then(|r| r.jev_mode).unwrap_or(match saved_settings.jev_mode {
        JevMode::LocalCpu { .. } => JevProviderMode::LocalCpu,
        JevMode::OpenRouterDecisions { .. } => JevProviderMode::OpenrouterDecisions,
        JevMode::TypeSafeDirect { .. } => JevProviderMode::TypesafeDirect,
    });

    let (jev_ok, jev_latency_ms, jev_message, jev_degraded) = if matches!(
        effective_jev_mode,
        JevProviderMode::LocalCpu
    ) {
        let res_dir = state.resource_dir.clone();
        let data_dir = paths.root.clone();
        let start = Instant::now();
        let probe_res = tokio::task::spawn_blocking(move || {
            let embedder = LocalEmbedder::load_bundled(res_dir.as_deref(), Some(data_dir.as_path()))?;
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
    } else {
        let jev = state
            .build_jev_client_with_overrides(
                Some(matches!(effective_jev_mode, JevProviderMode::TypesafeDirect)),
                req_ref.and_then(|r| r.jev_base_url.as_deref()),
                req_ref.and_then(|r| r.jev_model.as_deref()),
                req_ref.and_then(|r| r.jev_api_key_input.as_deref()),
            )
            .map_err(|e| e.to_string())?;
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
    };

    Ok(ApiConnectivityResult {
        llm_ok,
        llm_latency_ms,
        llm_message,
        jev_ok,
        jev_latency_ms,
        jev_message,
        jev_degraded,
    })
}

// 37. test_api_connectivity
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
        match social.auth_status(&targets).await {
            Ok(rows) => rows
                .into_iter()
                .map(|r| PlatformAuthStatus {
                    platform: r.site,
                    logged_in: r.logged_in.unwrap_or(false),
                    account_hint: (!r.identity.trim().is_empty()).then_some(r.identity),
                    message: r.error.unwrap_or(r.status),
                })
                .collect(),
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
        Ok(res) => Ok(TriggerPlatformLoginResult {
            platform: res.site,
            started: true,
            logged_in: res.logged_in,
            message: if res.logged_in {
                format!("{} 已登录 ({})", req.platform, res.identity)
            } else {
                res.status
            },
        }),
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
                .args(["--", safe_url])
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
    for dir in [
        paths.root.clone(),
        paths.db_dir(),
        paths.wiki_dir(),
        paths.cache_dir(),
        paths.media_dir(),
        paths.uploads_dir(),
        paths.exports_dir(),
        paths.sessions_dir(),
    ] {
        if let Ok(canon) = fs::canonicalize(&dir) {
            allowed_roots.push(canon);
        }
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

// 43. sync_social_bookmarks
#[tauri::command(rename_all = "snake_case")]
pub async fn sync_social_bookmarks(
    state: State<'_, Arc<AppState>>,
) -> Result<SyncBookmarksResult, String> {
    let bookmark_guard = state.try_acquire_bookmark_sync()?;
    let settings = load_settings(&state.paths()).map_err(|e| e.to_string())?;
    let platforms = settings.enabled_bookmark_platforms.clone();
    if platforms.is_empty() {
        return Err("未启用任何社媒收藏平台，请先在「4 平台外部收藏同步」勾选平台".to_owned());
    }
    let cap = settings
        .max_bookmarks_per_platform
        .clamp(1, MAX_BOOKMARKS_HARD_CAP);

    let svc = state.cold_start_service();
    let (tx, mut rx) = tokio::sync::mpsc::channel::<ideadig_core::SyncProgress>(64);
    let state_fwd = Arc::clone(state.inner());
    let forwarder = tokio::spawn(async move {
        while let Some(prog) = rx.recv().await {
            let rt = state_fwd.interest_gen_runtime();
            state_fwd.emit_interest_event(InterestGenerationEvent {
                kind: InterestGenerationEventKind::Progress,
                stage: prog.stage,
                detail: prog.message,
                completed: prog.current as u32,
                total: prog.total as u32,
                queued_count: rt.queued_count,
                directions_count: 0,
                nodes_count: 0,
                interests_ready: state_fwd.has_interests_ready(),
                error: None,
            });
        }
    });

    let summary_res = svc
        .sync_bookmarks_for_interests_with_progress(&platforms, cap, Some(tx))
        .await;
    let _ = forwarder.await;
    drop(bookmark_guard);
    let summary = summary_res.map_err(|e| e.to_string())?;

    if !summary.bridge_connected {
        let err = summary
            .errors
            .first()
            .cloned()
            .unwrap_or_else(|| "Chrome OpenCLI 扩展桥未连接，无法抓取社媒收藏".to_owned());
        return Err(err);
    }

    let should_enqueue =
        summary.fetched_count > 0 || (summary.total_bookmarks > 0 && !state.has_interests_ready());
    let (interest_gen_enqueued, queued_behind_active) = if should_enqueue {
        let reason = if summary.fetched_count > 0 {
            format!("抓取 {} 条社媒收藏", summary.fetched_count)
        } else {
            format!("使用已同步的 {} 条社媒收藏生成关注点", summary.total_bookmarks)
        };
        let queued = state
            .inner()
            .enqueue_interest_generation_background(InterestGenTrigger {
                reason,
                corpus_dirs: settings.corpus_dirs,
                include_bookmarks: false,
                bookmark_platforms: Vec::new(),
                max_bookmarks_per_platform: cap,
                resume_incomplete: false,
            });
        (true, queued)
    } else {
        (false, false)
    };

    let platform_breakdown = platforms
        .iter()
        .map(|p| {
            let key = if p.eq_ignore_ascii_case("x") {
                "twitter"
            } else {
                p.as_str()
            };
            let count = summary.per_platform_totals.get(key).copied().unwrap_or(0);
            format!("{key} {count}")
        })
        .collect::<Vec<_>>()
        .join(" / ");

    let message = if interest_gen_enqueued {
        if queued_behind_active {
            format!(
                "已抓取 {} 条新收藏（累计 {} 条：{}），已加入关注点更新队列",
                summary.fetched_count, summary.total_bookmarks, platform_breakdown
            )
        } else {
            format!(
                "已抓取 {} 条新收藏（累计 {} 条：{}），已自动启动关注点生成",
                summary.fetched_count, summary.total_bookmarks, platform_breakdown
            )
        }
    } else {
        format!(
            "社媒收藏无新增（累计 {} 条：{}），关注点已就绪",
            summary.total_bookmarks, platform_breakdown
        )
    };

    Ok(SyncBookmarksResult {
        fetched_count: summary.fetched_count as u32,
        total_bookmarks: summary.total_bookmarks as u32,
        bridge_connected: summary.bridge_connected,
        interest_gen_enqueued,
        interest_gen_queued_behind_active: queued_behind_active,
        message,
    })
}

/// Builds a snapshot of all 8 top-level storage directories and their custom/default status.
pub fn build_storage_directories_status(
    paths: &AppPaths,
    bootstrap_dir: &Path,
) -> StorageDirectoriesStatus {
    let entries = vec![
        StorageDirectoryEntry {
            kind: StorageDirectoryKind::DataRoot,
            label: "数据主目录".to_owned(),
            description: "全局配置（settings / profile / interests / 密钥）、内置 Skills、适配器与未单独覆盖子目录的默认根路径".to_owned(),
            current_path: paths.root.display().to_string(),
            default_path: bootstrap_dir.display().to_string(),
            is_custom: paths.overrides.data_root.is_some(),
            requires_restart: true,
        },
        StorageDirectoryEntry {
            kind: StorageDirectoryKind::Db,
            label: "数据库目录（SQLite）".to_owned(),
            description: "存放 ideadig.db（Feed 信息流、个人语料索引、反馈记录、任务历史与向量缓存）".to_owned(),
            current_path: paths.db_dir().display().to_string(),
            default_path: paths.root.join("db").display().to_string(),
            is_custom: paths.overrides.db_dir.is_some(),
            requires_restart: false,
        },
        StorageDirectoryEntry {
            kind: StorageDirectoryKind::Wiki,
            label: "LLM Wiki 知识库目录".to_owned(),
            description: "存放 Git 管理的 Markdown Wiki 页面与 Schema 定义".to_owned(),
            current_path: paths.wiki_dir().display().to_string(),
            default_path: paths.root.join("wiki").display().to_string(),
            is_custom: paths.overrides.wiki_dir.is_some(),
            requires_restart: false,
        },
        StorageDirectoryEntry {
            kind: StorageDirectoryKind::Cache,
            label: "缓存与索引目录".to_owned(),
            description: "存放 Wiki 全文检索索引、arXiv PDF 缓存与社媒 WebCLI 状态".to_owned(),
            current_path: paths.cache_dir().display().to_string(),
            default_path: paths.root.join("cache").display().to_string(),
            is_custom: paths.overrides.cache_dir.is_some(),
            requires_restart: false,
        },
        StorageDirectoryEntry {
            kind: StorageDirectoryKind::Media,
            label: "社媒图片媒体目录".to_owned(),
            description: "存放微博、知乎、Twitter/X 本地化缓存的 MD5 命名图片资源".to_owned(),
            current_path: paths.media_dir().display().to_string(),
            default_path: paths.root.join("media").display().to_string(),
            is_custom: paths.overrides.media_dir.is_some(),
            requires_restart: false,
        },
        StorageDirectoryEntry {
            kind: StorageDirectoryKind::Uploads,
            label: "个人上传文档目录".to_owned(),
            description: "存放手动上传的 Markdown / PDF / DOCX / TXT 等个人写作文档".to_owned(),
            current_path: paths.uploads_dir().display().to_string(),
            default_path: paths.root.join("uploads").display().to_string(),
            is_custom: paths.overrides.uploads_dir.is_some(),
            requires_restart: false,
        },
        StorageDirectoryEntry {
            kind: StorageDirectoryKind::Exports,
            label: "创作导出目录".to_owned(),
            description: "存放文稿工作室导出的 Markdown / DOCX / PPTX 成果与项目元数据".to_owned(),
            current_path: paths.exports_dir().display().to_string(),
            default_path: paths.root.join("exports").display().to_string(),
            is_custom: paths.overrides.exports_dir.is_some(),
            requires_restart: false,
        },
        StorageDirectoryEntry {
            kind: StorageDirectoryKind::Sessions,
            label: "Pi Agent 会话目录".to_owned(),
            description: "存放对话与文稿工作室的 Pi Agent 会话索引与运行记录".to_owned(),
            current_path: paths.sessions_dir().display().to_string(),
            default_path: paths.root.join("sessions").display().to_string(),
            is_custom: paths.overrides.sessions_dir.is_some(),
            requires_restart: true,
        },
    ];

    StorageDirectoriesStatus {
        bootstrap_config_path: AppPaths::storage_config_path_in(bootstrap_dir)
            .display()
            .to_string(),
        entries,
    }
}

fn storage_dir_label(kind: StorageDirectoryKind) -> &'static str {
    match kind {
        StorageDirectoryKind::DataRoot => "数据主目录",
        StorageDirectoryKind::Db => "数据库目录",
        StorageDirectoryKind::Wiki => "LLM Wiki 知识库目录",
        StorageDirectoryKind::Cache => "缓存与索引目录",
        StorageDirectoryKind::Media => "社媒图片媒体目录",
        StorageDirectoryKind::Uploads => "个人上传文档目录",
        StorageDirectoryKind::Exports => "创作导出目录",
        StorageDirectoryKind::Sessions => "Pi Agent 会话目录",
    }
}

fn resolve_storage_dir_for_kind(paths: &AppPaths, kind: StorageDirectoryKind) -> PathBuf {
    match kind {
        StorageDirectoryKind::DataRoot => paths.root.clone(),
        StorageDirectoryKind::Db => paths.db_dir(),
        StorageDirectoryKind::Wiki => paths.wiki_dir(),
        StorageDirectoryKind::Cache => paths.cache_dir(),
        StorageDirectoryKind::Media => paths.media_dir(),
        StorageDirectoryKind::Uploads => paths.uploads_dir(),
        StorageDirectoryKind::Exports => paths.exports_dir(),
        StorageDirectoryKind::Sessions => paths.sessions_dir(),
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

/// Applies a storage directory override (or reset to default), optionally migrating existing
/// contents via conflict-checked copy-first -> reload -> persist -> cleanup, hot-reloading
/// `AppState`, and persisting `<bootstrap_dir>/storage.json`.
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
    let mut cfg = old_paths.overrides.clone();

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

    let default_target = match req.kind {
        StorageDirectoryKind::DataRoot => bootstrap_dir_buf.clone(),
        StorageDirectoryKind::Db => old_paths.root.join("db"),
        StorageDirectoryKind::Wiki => old_paths.root.join("wiki"),
        StorageDirectoryKind::Cache => old_paths.root.join("cache"),
        StorageDirectoryKind::Media => old_paths.root.join("media"),
        StorageDirectoryKind::Uploads => old_paths.root.join("uploads"),
        StorageDirectoryKind::Exports => old_paths.root.join("exports"),
        StorageDirectoryKind::Sessions => old_paths.root.join("sessions"),
    };

    let effective_override =
        requested_path.filter(|p| !same_dir_path_normalized(p, &default_target));

    match req.kind {
        StorageDirectoryKind::DataRoot => cfg.data_root = effective_override,
        StorageDirectoryKind::Db => cfg.db_dir = effective_override,
        StorageDirectoryKind::Wiki => cfg.wiki_dir = effective_override,
        StorageDirectoryKind::Cache => cfg.cache_dir = effective_override,
        StorageDirectoryKind::Media => cfg.media_dir = effective_override,
        StorageDirectoryKind::Uploads => cfg.uploads_dir = effective_override,
        StorageDirectoryKind::Exports => cfg.exports_dir = effective_override,
        StorageDirectoryKind::Sessions => cfg.sessions_dir = effective_override,
    }
    cfg.normalize();

    let new_paths = AppPaths::from_storage_config(&bootstrap_dir_buf, cfg.clone());
    let old_dir = resolve_storage_dir_for_kind(&old_paths, req.kind);
    let new_dir = resolve_storage_dir_for_kind(&new_paths, req.kind);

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
            message: format!("{}路径未发生变化", storage_dir_label(req.kind)),
        });
    }

    if req.move_existing_contents && is_descendant_path(&new_dir, &old_dir) {
        return Err(format!(
            "不能将{}内容移动到当前目录的子目录中（{} -> {}）",
            storage_dir_label(req.kind),
            old_dir.display(),
            new_dir.display()
        ));
    }

    let old_exports_dir = old_paths.exports_dir();
    let new_exports_dir = new_paths.exports_dir();
    let exports_migrated = req.move_existing_contents
        && matches!(
            req.kind,
            StorageDirectoryKind::Exports | StorageDirectoryKind::DataRoot
        )
        && !same_dir_path_normalized(&old_exports_dir, &new_exports_dir);

    let migration_manifest: Option<MigrationCopyManifest> = if req.move_existing_contents {
        state.shutdown_background_tasks();
        if matches!(
            req.kind,
            StorageDirectoryKind::DataRoot | StorageDirectoryKind::Db
        ) && let Err(err) = state.db().checkpoint_wal()
        {
            restart_background_tasks_for_paths(state, &old_paths);
            return Err(format!("数据库 WAL 刷盘失败：{err}"));
        }

        let old_paths_move = old_paths.clone();
        let new_paths_move = new_paths.clone();
        let old_dir_move = old_dir.clone();
        let new_dir_move = new_dir.clone();
        let old_exports_move = old_exports_dir.clone();
        let new_exports_move = new_exports_dir.clone();
        let kind = req.kind;

        let copy_res = tokio::task::spawn_blocking(move || -> Result<MigrationCopyManifest, String> {
            let mut pairs: Vec<(PathBuf, PathBuf, bool)> = Vec::new();
            match kind {
                StorageDirectoryKind::DataRoot => {
                    let mut managed_subdirs: Vec<(&str, bool)> = vec![("config", false)];
                    if old_paths_move.overrides.db_dir.is_none() {
                        managed_subdirs.push(("db", true));
                    }
                    if old_paths_move.overrides.wiki_dir.is_none() {
                        managed_subdirs.push(("wiki", false));
                    }
                    if old_paths_move.overrides.cache_dir.is_none() {
                        managed_subdirs.push(("cache", false));
                    }
                    if old_paths_move.overrides.media_dir.is_none() {
                        managed_subdirs.push(("media", false));
                    }
                    if old_paths_move.overrides.uploads_dir.is_none() {
                        managed_subdirs.push(("uploads", false));
                    }
                    if old_paths_move.overrides.exports_dir.is_none() {
                        managed_subdirs.push(("exports", false));
                    }
                    if old_paths_move.overrides.sessions_dir.is_none() {
                        managed_subdirs.push(("sessions", false));
                    }
                    managed_subdirs.push(("skills", false));
                    managed_subdirs.push(("pi-agent", false));
                    managed_subdirs.push(("adapters", false));

                    for (subdir, skip_wal) in managed_subdirs {
                        let src_sub = old_paths_move.root.join(subdir);
                        let dst_sub = new_paths_move.root.join(subdir);
                        if src_sub.is_dir() && !same_dir_path_normalized(&src_sub, &dst_sub) {
                            pairs.push((src_sub, dst_sub, skip_wal));
                        }
                    }
                }
                StorageDirectoryKind::Db => {
                    pairs.push((old_dir_move, new_dir_move, true));
                }
                _ => {
                    pairs.push((old_dir_move, new_dir_move, false));
                }
            }

            // 1. Preflight conflict scan BEFORE writing a single byte to target.
            for (src, dst, skip_wal) in &pairs {
                preflight_check_dir_conflicts(src, dst, *skip_wal)?;
            }

            // 2. Copy all items into destination, rolling back newly created targets on any error.
            let mut manifest = MigrationCopyManifest::default();
            if kind == StorageDirectoryKind::DataRoot
                && let Err(err) = ensure_dir_tracked(&new_paths_move.root, &mut manifest)
            {
                manifest.rollback_targets();
                return Err(err);
            }
            for (src, dst, skip_wal) in &pairs {
                if kind == StorageDirectoryKind::DataRoot {
                    manifest.source_dirs.push(src.clone());
                }
                if let Err(err) = copy_directory_tracked(src, dst, *skip_wal, &mut manifest) {
                    manifest.rollback_targets();
                    return Err(err);
                }
            }

            // 3. Remap Studio PPTX `meta.json` paths on copied destination before live reload.
            if exports_migrated
                && let Err(err) =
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

    if exports_migrated
        && let Err(err) = state
            .db()
            .remap_studio_export_paths(&old_exports_dir, &new_exports_dir)
    {
        warn!("failed to remap studio_projects.last_export_path after export dir migration: {err}");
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

    let requires_restart = matches!(
        req.kind,
        StorageDirectoryKind::DataRoot | StorageDirectoryKind::Sessions
    );
    let directories = build_storage_directories_status(&new_paths, &bootstrap_dir_buf);
    let app_status = build_app_status(state).await?;
    let st = Arc::clone(state);
    let settings = tokio::task::spawn_blocking(move || build_settings_dto(&st))
        .await
        .map_err(|e| e.to_string())??;

    let label = storage_dir_label(req.kind);
    let message = if req.move_existing_contents {
        if requires_restart {
            format!(
                "已将{label}切换至 {} 并迁移 {moved_items_count} 项内容（建议重启应用以刷新进程级运行环境）",
                new_dir.display()
            )
        } else {
            format!(
                "已将{label}切换至 {} 并迁移 {moved_items_count} 项内容，已实时生效",
                new_dir.display()
            )
        }
    } else if requires_restart {
        format!(
            "已将{label}切换至 {}（未移动原内容，建议重启应用以刷新进程级运行环境）",
            new_dir.display()
        )
    } else {
        format!(
            "已将{label}切换至 {}（未移动原内容），已实时生效",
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

fn dto_to_core_interests(
    dto: &InterestsConfigDto,
    existing: &InterestsConfig,
) -> InterestsConfig {
    let dir_weights: HashMap<&str, f64> = existing
        .directions
        .iter()
        .map(|d| (d.id.as_str(), d.weight))
        .collect();
    let node_descs: HashMap<&str, &str> = existing
        .directions
        .iter()
        .flat_map(|d| d.nodes.iter())
        .map(|n| (n.id.as_str(), n.description.as_str()))
        .collect();
    let node_weights: HashMap<&str, f64> = existing
        .directions
        .iter()
        .flat_map(|d| d.nodes.iter())
        .map(|n| (n.id.as_str(), n.weight))
        .collect();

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
                    .map(|n| InterestNode {
                        id: n.id.clone(),
                        name: n.name.clone(),
                        description: node_descs
                            .get(n.id.as_str())
                            .copied()
                            .unwrap_or_default()
                            .to_owned(),
                        weight: node_weights
                            .get(n.id.as_str())
                            .copied()
                            .unwrap_or(0.75)
                            .clamp(0.05, 1.0),
                        source: match n.origin {
                            InterestNodeOrigin::Seed => "seed".to_owned(),
                            InterestNodeOrigin::User => "user".to_owned(),
                            InterestNodeOrigin::Discovered => "discovered".to_owned(),
                        },
                    })
                    .collect(),
            })
            .collect(),
        pending_candidates: existing.pending_candidates.clone(),
    }
}

fn build_settings_dto(state: &AppState) -> Result<SettingsConfig, String> {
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

    let llm_api_key_configured = secrets.get_openrouter_token().is_some();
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

    let skill_dirs = collect_skill_dirs(&paths.skills_dir(), &settings.extra_skill_dirs);

    Ok(SettingsConfig {
        rss_feeds,
        active_search_platforms,
        bookmark_platforms,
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
        jev_mode,
        jev_base_url,
        jev_model,
        jev_api_key_configured,
        jev_api_key_input: None,
        schedule_cron: settings.schedule_cron,
        schedule_time_label: prefs.schedule_time_label,
        tray_enabled: prefs.tray_enabled,
        catch_up_on_start: prefs.catch_up_on_start,
        theme: match prefs.theme.as_str() {
            "dark" => ThemeMode::Dark,
            "system" => ThemeMode::System,
            _ => ThemeMode::Light,
        },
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
        _ => WikiEdgeRelation::Supports,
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
                        .unwrap_or(WikiEdgeRelation::Supports);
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
