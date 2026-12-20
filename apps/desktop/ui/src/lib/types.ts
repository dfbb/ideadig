// Frozen 41-Command & 6-Event Tauri IPC Contract for IdeaDig.
// Field names follow Rust serde snake_case conventions for 1-to-1 parity with apps/desktop/src-tauri/src/commands.rs.

export type ViewId = "feed" | "wiki" | "chat" | "studio" | "profile" | "settings";

export type ReadState = "unread" | "read" | "agreed" | "disagreed" | "useless";
export type FeedbackAction = "agree" | "disagree" | "useless" | "read" | "external_bookmark";
export type WikiPageType = "direction" | "concept" | "claim" | "digest" | "contradiction" | "opportunity";
export type WikiEdgeRelation = "builds_on" | "supports" | "contradicts" | "inspires";
export type OutputKind = "article" | "report" | "speech" | "ppt";
export type StudioPptxPhase = "outline" | "build" | "revise";
export type AgentModeKind = "wiki_chat" | "studio_pptx";
export type JevProviderMode = "local_cpu" | "openrouter_decisions" | "typesafe_direct";
export type JobKind = "cold_start" | "daily_sync" | "wiki_evolve" | "doc_ingest" | "profile_reconcile";
export type JobStatus = "running" | "succeeded" | "failed" | "cancelled";

// ---------------------------------------------------------------------------
// App Status & Cold Start / Sync
// ---------------------------------------------------------------------------

export interface AppStatus {
  initialized: boolean;
  interests_ready: boolean;
  interest_gen_running: boolean;
  interest_gen_queued: number;
  interest_gen_stage: string | null;
  data_dir: string;
  corpus_count: number;
  wiki_page_count: number;
  unread_feed_count: number;
  syncing: boolean;
  sync_stage: string | null;
  sync_progress_pct: number | null;
  jev_mode: JevProviderMode;
  jev_model: string;
  jev_degraded: boolean;
  next_scheduled_sync: string | null;
  last_sync_at: string | null;
  chrome_bridge_connected: boolean;
}

export interface RunColdStartRequest {
  corpus_dirs: string[];
  include_bookmarks: boolean;
  bookmark_platforms: string[];
  max_bookmarks_per_platform: number;
}

export interface ColdStartResult {
  job_id: string;
  ingested_docs: number;
  bookmark_items: number;
  directions_created: number;
  wiki_pages_created: number;
}

export interface TriggerDailySyncRequest {
  force: boolean;
  platforms?: string[];
}

export interface DailySyncResult {
  job_id: string;
  fetched_total: number;
  clustered_total: number;
  passed_jev: number;
  new_bookmarks: number;
  jev_degraded: boolean;
}

export interface SyncLogEntry {
  id: string;
  timestamp: string;
  job_id: string;
  category?: "daily_sync" | "interest_gen";
  stage: string;
  detail: string;
  completed: number;
  total: number;
  level: "info" | "warn" | "error";
  jev_degraded: boolean;
}

// ---------------------------------------------------------------------------
// Feed & Feedback
// ---------------------------------------------------------------------------

export type FeedTabFilter = "all" | "unread" | "high_gain" | "bookmarks" | "direction";

export interface FeedFilterRequest {
  tab: FeedTabFilter;
  direction_id?: string | null;
  platform?: string | null;
  query?: string | null;
  limit?: number;
  offset?: number;
}

export interface MethodologyNote {
  method: string;
  insight: string;
}

export interface FeedItem {
  id: string;
  source_id: string;
  external_id: string;
  canonical_url: string;
  cluster_id: string | null;
  cluster_sources: string[];
  title: string;
  author: string | null;
  platform: string;
  published_at: string | null;
  fetched_at: string;
  raw_text: string;
  full_text_fetched: boolean;
  summary_md: string;
  recommend_reason: string;
  methodology_notes: MethodologyNote[];
  jev_relevant: number;
  jev_info_gain: number;
  jev_matched_node: string | null;
  jev_matched_direction: string | null;
  jev_novel_signal: number;
  jev_degraded: boolean;
  rank_score: number;
  is_bookmark: boolean;
  read_state: ReadState;
  is_arxiv: boolean;
}

export interface SubmitFeedbackRequest {
  item_id: string;
  action: FeedbackAction;
  dwell_seconds?: number;
}

export interface SubmitFeedbackResult {
  item_id: string;
  read_state: ReadState;
  wiki_enqueued: boolean;
  updated_node_weight: number | null;
}

export interface HydrateItemRequest {
  item_id: string;
  parse_arxiv_pdf?: boolean;
}

export interface HydrateItemResult {
  item_id: string;
  full_text: string;
  full_text_fetched: boolean;
  char_count: number;
}

export interface FeedComment {
  id: string;
  author: string;
  body: string;
  score: number | null;
  created_at: string | null;
}

export interface LoadCommentsRequest {
  item_id: string;
  limit?: number;
}

// ---------------------------------------------------------------------------
// Wiki & Corpus
// ---------------------------------------------------------------------------

export interface WikiSourceRef {
  id: string; // e.g. S1, S2
  kind: string; // personal_doc | feed_item | bookmark | web
  title: string;
  locator: string;
  captured_at: string;
}

export interface WikiLinkRef {
  target: string;
  relation: WikiEdgeRelation;
}

export interface WikiPageSummary {
  id: string;
  path: string;
  page_type: WikiPageType;
  title: string;
  directions: string[];
  confidence: number;
  updated_at: string;
  source_count: number;
}

export interface WikiPageDetail {
  id: string;
  path: string;
  page_type: WikiPageType;
  title: string;
  directions: string[];
  confidence: number;
  updated_at: string;
  methodologies_applied: string[];
  sources: WikiSourceRef[];
  links: WikiLinkRef[];
  markdown: string;
}

export interface WikiListRequest {
  page_type?: WikiPageType | null;
  direction?: string | null;
}

export interface WikiSearchRequest {
  query: string;
  limit?: number;
}

export interface WikiSearchHit {
  id: string;
  path: string;
  page_type: WikiPageType;
  title: string;
  snippet: string;
  score: number;
}

export interface WikiGraphRequest {
  center_id?: string | null;
  depth?: number;
}

export interface WikiGraphNode {
  id: string;
  title: string;
  page_type: WikiPageType;
  confidence: number;
}

export interface WikiGraphEdge {
  source: string;
  target: string;
  relation: WikiEdgeRelation;
}

export interface WikiGraph {
  nodes: WikiGraphNode[];
  edges: WikiGraphEdge[];
}

export interface WikiHistoryRequest {
  page_id?: string | null;
  limit?: number;
}

export interface WikiCommitEntry {
  oid: string;
  short_oid: string;
  summary: string;
  timestamp: string;
  author: string;
  files_changed: string[];
  diff: string;
}

export interface CorpusSearchRequest {
  query: string;
  limit?: number;
}

export interface CorpusHit {
  id: string;
  path: string;
  title: string;
  format: string;
  origin: "watched_dir" | "uploaded";
  snippet: string;
  word_count: number;
  status: "active" | "source_missing";
}

export interface UploadPersonalDocRequest {
  file_name: string;
  content_text?: string;
  source_path?: string;
}

export interface UploadPersonalDocResult {
  doc_id: string;
  stored_path: string;
  title: string;
  word_count: number;
  wiki_enqueued: boolean;
}

// ---------------------------------------------------------------------------
// Pi Agent Chat & Skills
// ---------------------------------------------------------------------------

export interface PiSkillSummary {
  name: string;
  description: string;
  source_path: string;
  builtin: boolean;
}

export interface PiSessionSummary {
  session_id: string;
  title: string;
  mode: AgentModeKind;
  updated_at: string;
  message_count: number;
  active_skill: string | null;
  messages?: Array<{ id: string; role: string; content: string; created_at: string }>;
}

export interface PiReferenceContext {
  kind: "wiki" | "corpus" | "feed";
  id: string;
  title: string;
}

export interface PiSendMessageRequest {
  session_id: string | null;
  mode: AgentModeKind;
  message: string;
  references: PiReferenceContext[];
  project_id?: string | null;
  pptx_phase?: StudioPptxPhase | null;
}

export interface PiSendMessageResult {
  session_id: string;
  turn_id: string;
}

export interface PiAbortSessionRequest {
  session_id: string;
}

export interface PiConfirmEvolutionRequest {
  session_id: string;
  turn_id?: string | null;
  summary_note: string;
  source_refs: string[];
}

export interface PiConfirmEvolutionResult {
  commit_oid: string;
  touched_pages: string[];
}

export interface PiRespondApprovalRequest {
  request_id: string;
  approved: boolean;
}

// ---------------------------------------------------------------------------
// Studio (Document Mode & PPTX Mode)
// ---------------------------------------------------------------------------

export interface BlueprintSection {
  id: string;
  heading: string;
  key_points: string[];
  citations: string[];
}

export interface DocumentBlueprint {
  thesis: string;
  methodology_lenses: string[];
  sections: BlueprintSection[];
  counter_arguments: string[];
  references: Array<{ id: string; label: string; locator: string }>;
}

export interface SlideOutlineItem {
  index: number;
  title: string;
  core_claim: string;
  visual_suggestion: string;
  citations: string[];
  speaker_notes: string;
}

export interface StudioProject {
  id: string;
  topic: string;
  output_kind: OutputKind;
  pi_session_id: string | null;
  blueprint: DocumentBlueprint | null;
  draft_md: string;
  pptx_phase: StudioPptxPhase | null;
  pptx_outline: SlideOutlineItem[];
  pptx_path: string | null;
  pptx_slide_summaries: string[];
  last_export_path: string | null;
  updated_at: string;
}

export interface CreateDocBlueprintRequest {
  topic: string;
  output_kind: "article" | "report" | "speech";
  source_wiki_ids: string[];
  extra_notes?: string;
}

export interface GenerateDocDraftRequest {
  project_id: string;
  blueprint: DocumentBlueprint;
}

export interface ExportDocRequest {
  project_id: string;
  format: "md" | "docx";
  draft_md: string;
  output_path?: string | null;
}

export interface ExportDocResult {
  project_id: string;
  format: "md" | "docx";
  output_path: string;
}

export interface StartPptxRequest {
  project_id: string | null;
  topic: string;
  audience: string;
  target_slides: number;
  phase: StudioPptxPhase;
  outline?: SlideOutlineItem[];
  revision_prompt?: string;
  skill_name?: string;
}

export interface StartPptxResult {
  project_id: string;
  session_id: string;
  phase: StudioPptxPhase;
}

// ---------------------------------------------------------------------------
// Profile, Interests & Methodology
// ---------------------------------------------------------------------------

export interface ProfileStance {
  id: string;
  position: string;
  evidence_refs: string[];
}

export interface WritingStyleProfile {
  tone: string;
  structure_preferences: string[];
  ppt_guidelines: string;
  excerpts: string[];
}

export type ProfileSuggestionKind =
  | "stance_add"
  | "stance_update"
  | "criterion_add"
  | "criterion_update"
  | "worldview_hint"
  | "style_update";

export interface ProfileSuggestion {
  id: string;
  kind: ProfileSuggestionKind;
  summary: string;
  reason?: string | null;
  detail_json: string;
  source_ref: string;
  status: "pending" | "accepted" | "dismissed";
  created_at: string;
}

export interface ProfileConfig {
  worldview: string[];
  stances: ProfileStance[];
  criteria: string[];
  writing_style: WritingStyleProfile;
  pending_suggestions: ProfileSuggestion[];
}

export interface ResolveProfileSuggestionRequest {
  suggestion_id: string;
  accept: boolean;
}

export interface InterestNode {
  id: string;
  name: string;
  origin: "seed" | "user" | "discovered";
}

export interface InterestDirection {
  id: string;
  name: string;
  description: string;
  nodes: InterestNode[];
}

export interface PendingInterestCandidate {
  id: string;
  proposed_name: string;
  suggested_direction_id: string;
  rationale: string;
  source_title: string;
  novel_signal: number;
  created_at: string;
}

export interface InterestsConfig {
  directions: InterestDirection[];
  pending_candidates: PendingInterestCandidate[];
}

export interface AcceptInterestCandidateRequest {
  candidate_id: string;
  accept: boolean;
  direction_id?: string | null;
}

export interface MethodologyDoc {
  content_md: string;
  updated_at: string;
}

// ---------------------------------------------------------------------------
// Settings, Sources, Chrome Diagnostics & Job Logs
// ---------------------------------------------------------------------------

export interface RssFeedSource {
  id: string;
  title: string;
  xml_url: string;
  category: string | null;
  enabled: boolean;
  last_sync_at: string | null;
  last_error: string | null;
}

export interface PlatformToggleConfig {
  platform: string;
  enabled: boolean;
}

export interface SettingsConfig {
  rss_feeds: RssFeedSource[];
  active_search_platforms: PlatformToggleConfig[]; // twitter, zhihu, reddit, hn, arxiv, youtube
  bookmark_platforms: PlatformToggleConfig[]; // twitter, zhihu, weibo, reddit
  max_bookmarks_per_platform: number; // hard-clamped <= 500
  corpus_dirs: string[];
  skill_dirs: string[];
  llm_base_url: string;
  llm_model: string;
  llm_api_key_configured: boolean;
  llm_api_key_input?: string; // write-only transient field when updating local encrypted secret store
  jev_mode: JevProviderMode;
  jev_base_url: string;
  jev_model: string;
  jev_api_key_configured: boolean;
  jev_api_key_input?: string; // write-only transient field
  schedule_cron: string;
  schedule_time_label: string;
  tray_enabled: boolean;
  catch_up_on_start: boolean;
  theme: "light" | "dark" | "system";
}

export type StorageDirectoryKind =
  | "data_root"
  | "db"
  | "wiki"
  | "cache"
  | "media"
  | "uploads"
  | "exports"
  | "sessions";

export interface StorageDirectoryEntry {
  kind: StorageDirectoryKind;
  label: string;
  description: string;
  current_path: string;
  default_path: string;
  is_custom: boolean;
  requires_restart: boolean;
}

export interface StorageDirectoriesStatus {
  bootstrap_config_path: string;
  entries: StorageDirectoryEntry[];
}

export interface UpdateStorageDirectoryRequest {
  kind: StorageDirectoryKind;
  new_path?: string | null;
  move_existing_contents: boolean;
  restart_if_needed?: boolean;
}

export interface UpdateStorageDirectoryResult {
  directories: StorageDirectoriesStatus;
  app_status: AppStatus;
  settings: SettingsConfig;
  moved_items_count: number;
  requires_restart: boolean;
  restarting: boolean;
  message: string;
}

export interface ImportOpmlRequest {
  opml_xml?: string;
  file_path?: string;
}

export interface ImportOpmlResult {
  imported_count: number;
  total_feeds: number;
}

export interface TestApiConnectivityRequest {
  llm_base_url?: string;
  llm_model?: string;
  llm_api_key_input?: string;
  jev_mode?: JevProviderMode;
  jev_base_url?: string;
  jev_model?: string;
  jev_api_key_input?: string;
}

export interface ApiConnectivityResult {
  llm_ok: boolean;
  llm_latency_ms: number | null;
  llm_message: string;
  jev_ok: boolean;
  jev_latency_ms: number | null;
  jev_message: string;
  jev_degraded: boolean;
}

export interface PlatformAuthStatus {
  platform: string;
  logged_in: boolean;
  account_hint: string | null;
  message: string;
}

export interface ChromeBridgeDiagnostics {
  connected: boolean;
  endpoint: string;
  extension_version: string | null;
  platforms: PlatformAuthStatus[];
  checked_at: string;
}

export interface TriggerPlatformLoginRequest {
  platform: string;
}

export interface TriggerPlatformLoginResult {
  platform: string;
  started: boolean;
  logged_in: boolean;
  message: string;
}

export interface JobRunRecord {
  id: string;
  job_kind: JobKind;
  started_at: string;
  finished_at: string | null;
  status: JobStatus;
  stats_summary: string;
  error_summary: string | null;
}

export interface OpenExternalPathRequest {
  target: string; // URL (https://...) or local path
  reveal_in_folder?: boolean;
}

export interface PickDirectoryRequest {
  title?: string;
  default_path?: string;
}

export interface SyncBookmarksResult {
  fetched_count: number;
  total_bookmarks: number;
  bridge_connected: boolean;
  interest_gen_enqueued: boolean;
  interest_gen_queued_behind_active: boolean;
  message: string;
}

export interface InterestGenerationEvent {
  kind: "started" | "progress" | "queued" | "completed" | "failed";
  stage: string;
  detail: string;
  completed: number;
  total: number;
  queued_count: number;
  directions_count: number;
  nodes_count: number;
  interests_ready: boolean;
  error?: string;
}

// ---------------------------------------------------------------------------
// 6 Tauri Event Payloads
// ---------------------------------------------------------------------------

export interface SyncProgressEvent {
  job_id: string;
  stage: string;
  detail: string;
  completed: number;
  total: number;
  jev_degraded: boolean;
}

export interface WikiEvolvedEvent {
  commit_oid: string;
  summary: string;
  touched_pages: string[];
  trigger_kind: string;
}

export interface PiChatEvent {
  session_id: string;
  turn_id: string;
  kind: "delta" | "thinking" | "tool_start" | "tool_end" | "citation" | "evolution_proposal" | "done" | "error";
  text?: string;
  tool_name?: string;
  tool_args?: string;
  tool_output?: string;
  citation?: { code: string; title: string; target_id: string; kind: "wiki" | "corpus" | "source" };
  proposal_summary?: string;
  error?: string;
}

export interface PiApprovalRequestEvent {
  request_id: string;
  session_id: string;
  tool_name: string;
  args_preview: string;
  reason: string;
}

export interface StudioEvent {
  project_id: string;
  kind: "doc_delta" | "doc_done" | "pptx_outline" | "pptx_log" | "pptx_done" | "error";
  text?: string;
  outline?: SlideOutlineItem[];
  pptx_path?: string;
  slide_summaries?: string[];
  error?: string;
}

export interface JobErrorEvent {
  job_id: string;
  job_kind: JobKind;
  message: string;
  recoverable: boolean;
}
