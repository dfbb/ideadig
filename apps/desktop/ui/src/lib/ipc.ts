import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { commands } from "./bindings";
import { isTauriRuntime } from "./desktopShell";
import {
  createPreviewAdapter,
  type PreviewEventMap,
  type TransportAdapter,
} from "./previewAdapter";
import type {
  AcceptInterestCandidateRequest,
  AddBlockRuleRequest,
  AnomalyNotificationEvent,
  ApiConnectivityResult,
  AppStatus,
  BackgroundTaskStartResult,
  BlockRuleDto,
  BlockRuleKindDto,
  BookmarkTreeEntry,
  BookmarkTreeRequest,
  CancelCollectionTaskRequest,
  CancelCollectionTaskResult,
  CheckDitingUpdateRequest,
  ChromeBridgeDiagnostics,
  ClearFetchedActiveSearchResult,
  ClearFetchedFeedResult,
  ClearGeneratedProfileResult,
  ColdStartResult,
  ContentProfilesStateDto,
  ContentTranslationActionResult,
  ContentTranslationEvent,
  CorpusHit,
  CorpusSearchRequest,
  CreateDocBlueprintRequest,
  DailySyncResult,
  DiscoverFreeLlmResult,
  DitingUpdateResult,
  ExportDocRequest,
  ExportDocResult,
  FeedComment,
  FeedFilterRequest,
  FeedItem,
  FreeServiceHealthSummary,
  FreeServicesTestResult,
  GenerateDocDraftRequest,
  GetFeedItemDetailRequest,
  GetItemFilterLogRequest,
  GuiFeedReadStateEvent,
  HydrateItemRequest,
  HydrateItemResult,
  ImportOpmlRequest,
  ImportOpmlResult,
  InterestGenerationEvent,
  InterestPersonaVersionDto,
  InterestsConfig,
  ItemFilterLogResponse,
  JobErrorEvent,
  JobRunRecord,
  LoadCommentsRequest,
  MethodologyDoc,
  MoveDesktopWidgetRequest,
  OpenExternalPathRequest,
  PersonaEvolutionResultDto,
  PiAbortSessionRequest,
  PiApprovalRequestEvent,
  PiChatEvent,
  PiConfirmEvolutionRequest,
  PiConfirmEvolutionResult,
  PiRespondApprovalRequest,
  PiSendMessageRequest,
  PiSendMessageResult,
  PiSessionSummary,
  PiSkillSummary,
  PickDirectoryRequest,
  ProfileConfig,
  ProfileScoringRuleVersionDto,
  RecommenderEffectivenessResponse,
  RecordExposureRequest,
  RecordExposureResult,
  RecordReadingProgressRequest,
  ResizeDesktopWidgetRequest,
  ResolveProfileSuggestionRequest,
  RssDirectoryEntry,
  RssDirectoryRequest,
  RunColdStartRequest,
  SaveContentProfileRequest,
  SettingsConfig,
  StartPptxRequest,
  StartPptxResult,
  StorageDirectoriesStatus,
  StudioEvent,
  StudioProject,
  SubmitFeedbackRequest,
  SubmitFeedbackResult,
  SyncBookmarksRequest,
  SyncBookmarksResult,
  SyncProgressEvent,
  TestApiConnectivityRequest,
  TestFreeServicesRequest,
  TranslateItemRequest,
  TranslateItemResult,
  TriggerActiveSearchRequest,
  TriggerDailySyncRequest,
  TriggerPlatformLoginRequest,
  TriggerPlatformLoginResult,
  UiAppearanceUpdateRequest,
  UiPrefsConfig,
  UpdateStorageDirectoryRequest,
  UpdateStorageDirectoryResult,
  UploadPersonalDocRequest,
  UploadPersonalDocResult,
  VersionDiffDto,
  WidgetOpenItemEvent,
  WikiCommitEntry,
  WikiEvolvedEvent,
  WikiGraph,
  WikiGraphRequest,
  WikiHistoryRequest,
  WikiListRequest,
  WikiPageDetail,
  WikiPageSummary,
  WikiSearchHit,
  WikiSearchRequest,
} from "./types";

// ---------------------------------------------------------------------------
// Transport seam: Tauri production bindings vs standalone preview adapter
// ---------------------------------------------------------------------------

type EventName = keyof PreviewEventMap;

const localListeners = new Map<EventName, Set<(payload: unknown) => void>>();

function emitLocalEvent<K extends EventName>(event: K, payload: PreviewEventMap[K]): void {
  const set = localListeners.get(event);
  if (!set) return;
  for (const handler of set) {
    handler(payload);
  }
}

const tauriTransport: TransportAdapter = commands;
const previewTransport: TransportAdapter = createPreviewAdapter(emitLocalEvent);

function transport(): TransportAdapter {
  return isTauriRuntime() ? tauriTransport : previewTransport;
}

const toVoid = (p: Promise<null>): Promise<void> => p.then(() => undefined);

// ---------------------------------------------------------------------------
// 90 commands aligned 1:1 with tauri-specta generated bindings.ts
// ---------------------------------------------------------------------------

export const getAppStatus = (): Promise<AppStatus> => transport().getAppStatus();
export const runColdStart = (req: RunColdStartRequest): Promise<ColdStartResult> =>
  transport().runColdStart(req);
export const triggerDailySync = (req: TriggerDailySyncRequest): Promise<DailySyncResult> =>
  transport().triggerDailySync(req);
export const listFeed = (filter: FeedFilterRequest): Promise<FeedItem[]> =>
  transport().listFeed(filter);
export const recordFeedExposure = (req: RecordExposureRequest): Promise<RecordExposureResult> =>
  transport().recordFeedExposure(req);
export const recordWidgetClick = (itemId: string): Promise<boolean> =>
  transport().recordWidgetClick(itemId);
export const recordReadingProgress = (
  req: RecordReadingProgressRequest
): Promise<SubmitFeedbackResult> => transport().recordReadingProgress(req);
export const submitFeedback = (req: SubmitFeedbackRequest): Promise<SubmitFeedbackResult> =>
  transport().submitFeedback(req);
export const listBlockRules = (kind?: BlockRuleKindDto | null): Promise<BlockRuleDto[]> =>
  transport().listBlockRules(kind ?? null);
export const addBlockRule = (req: AddBlockRuleRequest): Promise<BlockRuleDto> =>
  transport().addBlockRule(req);
export const removeBlockRule = (id: string): Promise<boolean> => transport().removeBlockRule(id);
export const hydrateItem = (req: HydrateItemRequest): Promise<HydrateItemResult> =>
  transport().hydrateItem(req);
export const loadComments = (req: LoadCommentsRequest): Promise<FeedComment[]> =>
  transport().loadComments(req);
export const wikiList = (req?: WikiListRequest): Promise<WikiPageSummary[]> =>
  transport().wikiList(req ?? {});
export const wikiRead = (pageId: string): Promise<WikiPageDetail> =>
  transport().wikiRead(pageId);
export const wikiSearch = (req: WikiSearchRequest): Promise<WikiSearchHit[]> =>
  transport().wikiSearch(req);
export const wikiGraph = (req?: WikiGraphRequest): Promise<WikiGraph> =>
  transport().wikiGraph(req ?? {});
export const wikiHistory = (req?: WikiHistoryRequest): Promise<WikiCommitEntry[]> =>
  transport().wikiHistory(req ?? {});
export const corpusSearch = (req: CorpusSearchRequest): Promise<CorpusHit[]> =>
  transport().corpusSearch(req);
export const uploadPersonalDoc = (req: UploadPersonalDocRequest): Promise<UploadPersonalDocResult> =>
  transport().uploadPersonalDoc(req);
export const piSendMessage = (req: PiSendMessageRequest): Promise<PiSendMessageResult> =>
  transport().piSendMessage(req);
export const piAbortSession = (req: PiAbortSessionRequest): Promise<void> =>
  toVoid(transport().piAbortSession(req));
export const piListSkills = (): Promise<PiSkillSummary[]> => transport().piListSkills();
export const piListSessions = (
  sessionId?: string,
  previewOnly?: boolean
): Promise<PiSessionSummary[]> => transport().piListSessions(previewOnly ?? !sessionId, sessionId ?? null);
export const piConfirmEvolution = (
  req: PiConfirmEvolutionRequest
): Promise<PiConfirmEvolutionResult> => transport().piConfirmEvolution(req);
export const piRespondApproval = (req: PiRespondApprovalRequest): Promise<void> =>
  toVoid(transport().piRespondApproval(req));
export const studioListProjects = (detailIds: string[] = []): Promise<StudioProject[]> =>
  transport().studioListProjects(detailIds);
export const studioCreateDocBlueprint = (req: CreateDocBlueprintRequest): Promise<StudioProject> =>
  transport().studioCreateDocBlueprint(req);
export const studioGenerateDocDraft = (req: GenerateDocDraftRequest): Promise<void> =>
  toVoid(transport().studioGenerateDocDraft(req));
export const studioExportDoc = (req: ExportDocRequest): Promise<ExportDocResult> =>
  transport().studioExportDoc(req);
export const studioStartPptx = (req: StartPptxRequest): Promise<StartPptxResult> =>
  transport().studioStartPptx(req);
export const getProfile = (): Promise<ProfileConfig> => transport().getProfile();
export const saveProfile = (profile: ProfileConfig): Promise<ProfileConfig> =>
  transport().saveProfile(profile);
export const resolveProfileSuggestion = (
  req: ResolveProfileSuggestionRequest
): Promise<ProfileConfig> => transport().resolveProfileSuggestion(req);
export const getInterests = (): Promise<InterestsConfig> => transport().getInterests();
export const saveInterests = (interests: InterestsConfig): Promise<InterestsConfig> =>
  transport().saveInterests(interests);
export const acceptInterestCandidate = (
  req: AcceptInterestCandidateRequest
): Promise<InterestsConfig> => transport().acceptInterestCandidate(req);
export const listPersonaVersions = (limit?: number | null): Promise<InterestPersonaVersionDto[]> =>
  transport().listPersonaVersions(limit ?? null);
export const diffPersonaVersions = (
  fromVersion: number,
  toVersion: number
): Promise<VersionDiffDto> => transport().diffPersonaVersions(fromVersion, toVersion);
export const rollbackPersonaVersion = (version: number): Promise<InterestPersonaVersionDto> =>
  transport().rollbackPersonaVersion(version);
export const listProfileRuleVersions = (
  profileId: string,
  limit?: number | null
): Promise<ProfileScoringRuleVersionDto[]> =>
  transport().listProfileRuleVersions(profileId, limit ?? null);
export const diffProfileRuleVersions = (
  profileId: string,
  fromVersion: number,
  toVersion: number
): Promise<VersionDiffDto> => transport().diffProfileRuleVersions(profileId, fromVersion, toVersion);
export const rollbackProfileRuleVersion = (
  profileId: string,
  version: number
): Promise<ProfileScoringRuleVersionDto> =>
  transport().rollbackProfileRuleVersion(profileId, version);
export const triggerPersonaEvolution = (): Promise<PersonaEvolutionResultDto> =>
  transport().triggerPersonaEvolution();
export const getRecommenderEffectiveness = (
  endDate?: string | null
): Promise<RecommenderEffectivenessResponse> =>
  transport().getRecommenderEffectiveness(endDate ?? null);
export const getMethodology = (): Promise<MethodologyDoc> => transport().getMethodology();
export const saveMethodology = (contentMd: string): Promise<MethodologyDoc> =>
  transport().saveMethodology(contentMd);
export const getSettings = (): Promise<SettingsConfig> => transport().getSettings();
export const themePreference = (theme?: SettingsConfig["theme"]): Promise<SettingsConfig["theme"]> =>
  transport().themePreference(theme ?? null);
export const getUiAppearance = (): Promise<UiPrefsConfig> => transport().getUiAppearance();
export const updateUiAppearance = (req: UiAppearanceUpdateRequest): Promise<UiPrefsConfig> =>
  transport().updateUiAppearance(req);
export const resizeDesktopWidget = (req: ResizeDesktopWidgetRequest): Promise<UiPrefsConfig> =>
  transport().resizeDesktopWidget(req);
export const moveDesktopWidget = (req: MoveDesktopWidgetRequest): Promise<UiPrefsConfig> =>
  transport().moveDesktopWidget(req);
export const openWidgetItemInMain = (itemId: string): Promise<WidgetOpenItemEvent> =>
  transport().openWidgetItemInMain(itemId);
export const markFeedItemReadQuiet = (
  itemId: string,
  widgetOnly?: boolean | null
): Promise<boolean> => transport().markFeedItemReadQuiet(itemId, widgetOnly ?? null);
export const saveSettings = (settings: SettingsConfig): Promise<SettingsConfig> =>
  transport().saveSettings({
    ...settings,
    max_bookmarks_per_platform: Math.max(1, Math.min(500, settings.max_bookmarks_per_platform)),
  });
export const importOpml = (req: ImportOpmlRequest): Promise<ImportOpmlResult> =>
  transport().importOpml(req);
export const testApiConnectivity = (
  req?: TestApiConnectivityRequest
): Promise<ApiConnectivityResult> => transport().testApiConnectivity(req ?? null);
export const testFreeServices = (
  req?: TestFreeServicesRequest | null
): Promise<FreeServicesTestResult> => transport().testFreeServices(req ?? null);
export const discoverFreeLlmEndpoints = (): Promise<DiscoverFreeLlmResult> =>
  transport().discoverFreeLlmEndpoints();
export const resetFreeServiceCooldowns = (): Promise<FreeServiceHealthSummary> =>
  transport().resetFreeServiceCooldowns();
export const checkChromeBridge = (): Promise<ChromeBridgeDiagnostics> =>
  transport().checkChromeBridge();
export const checkDitingUpdate = (req: CheckDitingUpdateRequest): Promise<DitingUpdateResult> =>
  transport().checkDitingUpdate(req);
export const triggerPlatformLogin = (
  req: TriggerPlatformLoginRequest
): Promise<TriggerPlatformLoginResult> => transport().triggerPlatformLogin(req);
export const listJobRuns = (limit = 20): Promise<JobRunRecord[]> => transport().listJobRuns(limit);
export const openExternalPath = (req: OpenExternalPathRequest): Promise<void> =>
  toVoid(transport().openExternalPath(req));
export const pickDirectory = (req?: PickDirectoryRequest): Promise<string | null> =>
  transport().pickDirectory(req ?? null);
export const syncSocialBookmarks = (req?: SyncBookmarksRequest): Promise<SyncBookmarksResult> =>
  transport().syncSocialBookmarks(req ?? null);
export const getStorageDirectories = (): Promise<StorageDirectoriesStatus> =>
  transport().getStorageDirectories();
export const updateStorageDirectory = (
  req: UpdateStorageDirectoryRequest
): Promise<UpdateStorageDirectoryResult> => transport().updateStorageDirectory(req);
export const restartApp = (): Promise<void> => toVoid(transport().restartApp());
export const listBookmarkTree = (req?: BookmarkTreeRequest): Promise<BookmarkTreeEntry[]> =>
  transport().listBookmarkTree(req ?? {});
export const getFeedItemDetail = (req: GetFeedItemDetailRequest): Promise<FeedItem> =>
  transport().getFeedItemDetail(req);
export const getItemFilterLog = (req: GetItemFilterLogRequest): Promise<ItemFilterLogResponse> =>
  transport().getItemFilterLog(req);
export const clearFetchedFeed = (): Promise<ClearFetchedFeedResult> =>
  transport().clearFetchedFeed();
export const clearFetchedActiveSearch = (): Promise<ClearFetchedActiveSearchResult> =>
  transport().clearFetchedActiveSearch();
export const triggerActiveSearch = (
  req?: TriggerActiveSearchRequest
): Promise<BackgroundTaskStartResult> => transport().triggerActiveSearch(req ?? null);
export const listRssDirectoryTree = (req: RssDirectoryRequest): Promise<RssDirectoryEntry[]> =>
  transport().listRssDirectoryTree(req);
export const translateItem = (req: TranslateItemRequest): Promise<TranslateItemResult> =>
  transport().translateItem(req);
export const cancelCollectionTask = (
  req: CancelCollectionTaskRequest
): Promise<CancelCollectionTaskResult> => transport().cancelCollectionTask(req);
export const clearGeneratedProfileAndWiki = (): Promise<ClearGeneratedProfileResult> =>
  transport().clearGeneratedProfileAndWiki();
export const dismissChromeDisconnectDialog = (): Promise<void> =>
  toVoid(transport().dismissChromeDisconnectDialog());
export const listContentProfiles = (): Promise<ContentProfilesStateDto> =>
  transport().listContentProfiles();
export const saveContentProfile = (
  req: SaveContentProfileRequest
): Promise<ContentProfilesStateDto> => transport().saveContentProfile(req);
export const cloneContentProfile = (
  sourceId: string,
  newId: string,
  newName: string
): Promise<ContentProfilesStateDto> =>
  transport().cloneContentProfile(sourceId, newId, newName);
export const deleteContentProfile = (id: string): Promise<ContentProfilesStateDto> =>
  transport().deleteContentProfile(id);
export const importContentProfile = (dir: string): Promise<ContentProfilesStateDto> =>
  transport().importContentProfile(dir);
export const saveContentProfilesConfig = (
  state: ContentProfilesStateDto
): Promise<ContentProfilesStateDto> => transport().saveContentProfilesConfig(state);
export const triggerContentTranslation = (): Promise<ContentTranslationActionResult> =>
  transport().triggerContentTranslation();
export const pauseContentTranslation = (): Promise<ContentTranslationActionResult> =>
  transport().pauseContentTranslation();

// ---------------------------------------------------------------------------
// Date helpers
// ---------------------------------------------------------------------------

export function formatLocalDate(d: Date): string {
  const yyyy = d.getFullYear();
  const mm = String(d.getMonth() + 1).padStart(2, "0");
  const dd = String(d.getDate()).padStart(2, "0");
  return `${yyyy}-${mm}-${dd}`;
}

export function getTodayLocalDate(): string {
  return formatLocalDate(new Date());
}

export function shiftLocalDate(ymd: string, deltaDays: number): string {
  const parts = ymd.split("-").map(Number);
  if (parts.length !== 3 || parts.some((n) => Number.isNaN(n))) {
    return getTodayLocalDate();
  }
  const dt = new Date(parts[0], parts[1] - 1, parts[2]);
  dt.setDate(dt.getDate() + deltaDays);
  return formatLocalDate(dt);
}

// ---------------------------------------------------------------------------
// Host events (Tauri runtime vs local preview emitter)
// ---------------------------------------------------------------------------

async function subscribeEvent<K extends EventName>(
  event: K,
  handler: (payload: PreviewEventMap[K]) => void
): Promise<UnlistenFn> {
  if (isTauriRuntime()) {
    return listen<PreviewEventMap[K]>(event, (ev) => handler(ev.payload));
  }
  const wrapped = (payload: unknown) => handler(payload as PreviewEventMap[K]);
  let set = localListeners.get(event);
  if (!set) {
    set = new Set();
    localListeners.set(event, set);
  }
  set.add(wrapped);
  return () => {
    set?.delete(wrapped);
  };
}

export const onSyncProgress = (h: (e: SyncProgressEvent) => void) =>
  subscribeEvent("sync_progress", h);
export const onActiveSearchProgress = (h: (e: SyncProgressEvent) => void) =>
  subscribeEvent("active_search_progress", h);
export const onBookmarkSyncProgress = (h: (e: SyncProgressEvent) => void) =>
  subscribeEvent("bookmark_sync_progress", h);
export const onWikiEvolved = (h: (e: WikiEvolvedEvent) => void) =>
  subscribeEvent("wiki_evolved", h);
export const onPiChatEvent = (h: (e: PiChatEvent) => void) => subscribeEvent("pi_chat_event", h);
export const onPiApprovalRequest = (h: (e: PiApprovalRequestEvent) => void) =>
  subscribeEvent("pi_approval_request", h);
export const onStudioEvent = (h: (e: StudioEvent) => void) => subscribeEvent("studio_event", h);
export const onJobError = (h: (e: JobErrorEvent) => void) => subscribeEvent("job_error", h);
export const onInterestGeneration = (h: (e: InterestGenerationEvent) => void) =>
  subscribeEvent("interest_generation_event", h);
export const onUiPrefsUpdated = (h: (e: UiPrefsConfig) => void) =>
  subscribeEvent("ui_prefs_updated", h);
export const onRssFeedCleared = (h: () => void) => subscribeEvent("rss_feed_cleared", () => h());
export const onWidgetItemRead = (h: (itemId: string) => void) =>
  subscribeEvent("widget_item_read", h);
export const onGuiFeedReadState = (h: (ev: GuiFeedReadStateEvent) => void) =>
  subscribeEvent("gui_feed_read_state", h);
export const onWidgetOpenFeedItem = (h: (ev: WidgetOpenItemEvent) => void) =>
  subscribeEvent("widget_open_feed_item", h);
export const onFeedTitlesTranslated = (h: () => void) =>
  subscribeEvent("feed_titles_translated", () => h());
export const onContentTranslationProgress = (h: (ev: ContentTranslationEvent) => void) =>
  subscribeEvent("content_translation_progress", h);
export const onAnomalyNotification = (h: (ev: AnomalyNotificationEvent) => void) =>
  subscribeEvent("anomaly_notification", h);

export function onChromeDisconnectPrompt(handler: () => void): Promise<UnlistenFn> {
  if (isTauriRuntime()) {
    return listen("chrome_disconnect_prompt", () => handler());
  }
  return Promise.resolve(() => {});
}

export async function onLocalModelHealthChanged(cb: () => void): Promise<() => void> {
  if (isTauriRuntime()) {
    return listen("local_model_health_changed", () => cb());
  }
  return () => {};
}
