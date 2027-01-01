// Canonical frontend types re-exported from tauri-specta generated bindings.ts,
// plus pure frontend view and host event types.

export type {
  AcceptInterestCandidateRequest_Deserialize as AcceptInterestCandidateRequest,
  AddBlockRuleRequest_Deserialize as AddBlockRuleRequest,
  AgentModeKind,
  ApiConnectivityResult_Serialize as ApiConnectivityResult,
  AppStatus_Serialize as AppStatus,
  BackgroundTaskStartResult,
  BlockRuleDto_Serialize as BlockRuleDto,
  BlockRuleKindDto,
  BlueprintRefDto,
  BookmarkTreeEntryDto_Serialize as BookmarkTreeEntry,
  BookmarkTreeRequest_Deserialize as BookmarkTreeRequest,
  CancelCollectionTaskRequest,
  CancelCollectionTaskResult,
  CheckDitingUpdateRequest,
  ChromeBridgeDiagnostics_Serialize as ChromeBridgeDiagnostics,
  ClearFetchedActiveSearchResult,
  ClearFetchedFeedResult,
  ClearGeneratedProfileResult,
  ClusterRelatedArticleDto_Serialize as ClusterRelatedArticleDto,
  ColdStartResultDto as ColdStartResult,
  CollectionTaskKind,
  ContentProfileDto_Serialize as ContentProfileDto,
  ContentProfileRulesDto_Serialize as ContentProfileRulesDto,
  ContentProfilesStateDto_Serialize as ContentProfilesStateDto,
  ContentTranslationActionResult,
  ContentTranslationPhase,
  ContentTranslationStatus_Serialize as ContentTranslationStatus,
  CorpusHitDto as CorpusHit,
  CorpusOrigin,
  CorpusSearchRequest_Deserialize as CorpusSearchRequest,
  CreateDocBlueprintRequest_Deserialize as CreateDocBlueprintRequest,
  DailyMetricsDto,
  DailySyncResultDto as DailySyncResult,
  DeleteRssSourceResult,
  DiffLineKindDto,
  DiscoverFreeLlmResult,
  DitingUpdateResult_Serialize as DitingUpdateResult,
  DocOutputKind,
  DocumentBlueprintDto as DocumentBlueprint,
  EffectivenessSummaryDto,
  EnrichmentBlockDto,
  EnrichmentDto,
  EnrichmentSourceDto,
  ExportDocRequest_Deserialize as ExportDocRequest,
  ExportDocResult,
  ExportFormatDto,
  FeedComment_Serialize as FeedComment,
  FeedFilterRequest_Deserialize as FeedFilterRequest,
  FeedItemDto_Serialize as FeedItem,
  FeedTabFilter,
  FeedbackActionDto as FeedbackAction,
  FeedbackSignalWeightsDto,
  FilterScoreEntryDto,
  FreeServiceHealthSummary,
  FreeServicesTestResult_Serialize as FreeServicesTestResult,
  GenerateDocDraftRequest,
  GetFeedItemDetailRequest,
  GetItemFilterLogRequest_Deserialize as GetItemFilterLogRequest,
  GlobalRankWeightsDto,
  HydrateItemRequest_Deserialize as HydrateItemRequest,
  HydrateItemResult_Serialize as HydrateItemResult,
  ImportOpmlRequest_Deserialize as ImportOpmlRequest,
  ImportOpmlResult,
  InterestNodeOrigin,
  InterestPersonaVersionDto_Serialize as InterestPersonaVersionDto,
  InterestsConfigDto_Serialize as InterestsConfig,
  ItemFilterLogResponse_Serialize as ItemFilterLogResponse,
  JobKind,
  JobRunRecord_Serialize as JobRunRecord,
  JobStatus,
  ListRssSourcesRequest_Deserialize as ListRssSourcesRequest,
  LoadCommentsRequest_Deserialize as LoadCommentsRequest,
  MethodologyDoc,
  MoveDesktopWidgetRequest,
  OpenExternalPathRequest_Deserialize as OpenExternalPathRequest,
  OutputKind,
  PersonaEvolutionResultDto_Serialize as PersonaEvolutionResultDto,
  PiAbortSessionRequest,
  PiConfirmEvolutionRequest_Deserialize as PiConfirmEvolutionRequest,
  PiConfirmEvolutionResult,
  PiReferenceContext,
  PiReferenceKind,
  PiRespondApprovalRequest,
  PiSendMessageRequest_Deserialize as PiSendMessageRequest,
  PiSendMessageResult,
  PiSessionMessageDto,
  PiSessionSummary_Serialize as PiSessionSummary,
  PiSkillSummary,
  PickDirectoryRequest_Deserialize as PickDirectoryRequest,
  PlatformAuthStatus_Serialize as PlatformAuthStatus,
  PlatformBookmarkStat_Serialize as PlatformBookmarkStat,
  PlatformToggleConfig_Serialize as PlatformToggleConfig,
  ProfileConfigDto_Serialize as ProfileConfig,
  ProfileScoringRuleVersionDto,
  ProfileStance,
  ProfileSuggestionDto_Serialize as ProfileSuggestion,
  ProfileSuggestionKind,
  ProfileSuggestionStatus,
  ReadState,
  RecommendationConfigDto_Serialize as RecommendationConfigDto,
  RecommenderEffectivenessResponse,
  RecordExposureRequest_Deserialize as RecordExposureRequest,
  RecordExposureResult,
  RecordReadingProgressRequest_Deserialize as RecordReadingProgressRequest,
  ResizeDesktopWidgetRequest,
  ResolveProfileSuggestionRequest,
  ResolvedFilterRunDto_Serialize as ResolvedFilterRunDto,
  ResolvedFilterStepDto_Serialize as ResolvedFilterStepDto,
  RssDeleteOutcomeDto,
  RssDirectoryEntryDto_Serialize as RssDirectoryEntry,
  RssDirectoryRequest_Deserialize as RssDirectoryRequest,
  RssOverrideDto,
  RssOverviewDto,
  RssSourceDto_Serialize as RssSourceDto,
  RssSourceFilterDto_Deserialize as RssSourceFilterDto,
  RssSourcePageDto_Serialize as RssSourcePageDto,
  RssSourceReasonDto,
  RssSourceStatusDto,
  RssSourceTargetDto_Deserialize as RssSourceTargetDto,
  RssTagDto,
  RssTagEffectDto,
  RunColdStartRequest_Deserialize as RunColdStartRequest,
  SaveContentProfileRequest,
  SetRssSourceOverrideRequest_Deserialize as SetRssSourceOverrideRequest,
  SetRssSourceOverrideResult,
  SetRssTagRuleRequest,
  SettingsConfig_Serialize as SettingsConfig,
  SlideOutlineItemDto as SlideOutlineItem,
  StartPptxRequest_Deserialize as StartPptxRequest,
  StartPptxResult,
  StorageDirectoriesStatus,
  StorageSubdirectoryEntry,
  StudioProject_Serialize as StudioProject,
  SubmitFeedbackRequest_Deserialize as SubmitFeedbackRequest,
  SubmitFeedbackResult_Serialize as SubmitFeedbackResult,
  SyncBookmarksRequest_Deserialize as SyncBookmarksRequest,
  SyncBookmarksResult,
  TestApiConnectivityRequest_Deserialize as TestApiConnectivityRequest,
  TestFreeServicesRequest_Deserialize as TestFreeServicesRequest,
  TextDiffLineDto,
  ThemeMode,
  TranslateItemRequest,
  TranslateItemResult_Serialize as TranslateItemResult,
  TranslationTierCounts,
  TranslationTierDto,
  TriggerActiveSearchRequest_Deserialize as TriggerActiveSearchRequest,
  TriggerDailySyncRequest_Deserialize as TriggerDailySyncRequest,
  TriggerPlatformLoginRequest,
  TriggerPlatformLoginResult,
  UiAppearanceUpdateRequest_Deserialize as UiAppearanceUpdateRequest,
  UiPrefsDto_Serialize as UiPrefsConfig,
  UpdateStorageDirectoryRequest_Deserialize as UpdateStorageDirectoryRequest,
  UpdateStorageDirectoryResult_Serialize as UpdateStorageDirectoryResult,
  UploadPersonalDocRequest_Deserialize as UploadPersonalDocRequest,
  UploadPersonalDocResult,
  VersionDiffDto,
  VoteStateDto,
  WidgetFeedMode,
  WidgetOpenItemEvent,
  WikiCommitEntry,
  WikiConsolidationPlanDto_Serialize as WikiConsolidationPlan,
  WikiEdgeRelation,
  WikiGraph_Serialize as WikiGraph,
  WikiGraphEdge,
  WikiGraphNode_Serialize as WikiGraphNode,
  WikiGraphRequest_Deserialize as WikiGraphRequest,
  WikiHistoryRequest_Deserialize as WikiHistoryRequest,
  WikiLinkRef,
  WikiListRequest_Deserialize as WikiListRequest,
  WikiMergeGroupDto as WikiMergeGroup,
  WikiMergeReasonDto as WikiMergeReason,
  WikiPageDetail,
  WikiPageSummaryDto as WikiPageSummary,
  WikiPageType,
  WikiRepairKindDto as WikiRepairKind,
  WikiSearchHitDto as WikiSearchHit,
  WikiSearchRequest_Deserialize as WikiSearchRequest,
  WikiSemanticStatusDto as WikiSemanticStatus,
  WikiSourceRef,
  WikiStructuralRepairDto_Serialize as WikiStructuralRepair,
  WritingStyleProfile,
} from "./bindings";

import type {
  ContentTranslationStatus_Serialize as ContentTranslationStatus,
  JobKind,
  ReadState,
  SlideOutlineItemDto,
  WidgetOpenItemEvent,
} from "./bindings";

// ---------------------------------------------------------------------------
// Pure frontend view & host event types (not exported as specta command DTOs)
// ---------------------------------------------------------------------------

export type ViewId = "feed" | "wiki" | "chat" | "studio" | "profile" | "settings";

export interface FeedFocusRequest extends WidgetOpenItemEvent {
  seq: number;
}

export interface SyncProgressEvent {
  job_id: string;
  stage: string;
  detail: string;
  completed: number;
  total: number;
}

export interface SyncLogEntry {
  id: string;
  timestamp: string;
  job_id: string;
  category:
    | "daily_sync"
    | "active_search"
    | "bookmark_sync"
    | "interest_gen"
    | "content_translation";
  stage: string;
  detail: string;
  completed: number;
  total: number;
  level: "info" | "warn" | "error";
}

export interface WikiEvolvedEvent {
  commit_oid: string;
  touched_pages: string[];
  summary: string;
  trigger_kind?: string;
}

export interface PersonaEvolvedEvent {
  version: number;
  trigger_reason: string;
  effective_n_baseline: number;
}

export interface PiChatEvent {
  session_id: string;
  turn_id: string;
  kind:
    | "delta"
    | "thinking"
    | "tool_start"
    | "tool_end"
    | "citation"
    | "evolution_proposal"
    | "done"
    | "error";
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
  outline?: SlideOutlineItemDto[];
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

export interface InterestGenerationEvent {
  kind: "started" | "progress" | "queued" | "completed" | "failed" | "cancelled";
  stage: string;
  detail: string;
  completed: number;
  total: number;
  queued_count: number;
  directions_count: number;
  nodes_count: number;
  interests_ready: boolean;
  error?: string | null;
}

export interface GuiFeedReadStateEvent {
  item_id: string;
  read_state: ReadState;
}

export interface AnomalyNotificationEvent {
  dedup_key: string;
  title: string;
  body: string;
}

export interface ContentTranslationEvent {
  stage: string;
  detail: string;
  level: "info" | "warn" | "error";
  status: ContentTranslationStatus;
}
