import {
  buildDailyListFeedFilter,
  buildDailyListScopeKey,
  MARK_ALL_READ_CONCURRENCY,
  mergeFeedListOnRefresh,
  resolveSelectedIdAfterRefresh,
  runInChunks,
  shouldAppendNewFromPoolOrder,
  shouldProbeFallbackDates,
  type RecommendedScope,
} from "../components/feedListLogic";
import {
  estimateReadingSecs,
  ExposureTracker,
  mergeFeedListPreservingOrder,
  ReadingTracker,
  resolveVoteAction,
  shouldShowBlockingListLoading,
  shouldShowReaderLoading,
} from "../components/feedRerankLogic";
import { shiftLocalDate as defaultShiftLocalDate } from "./desktopShell";
import type {
  AddBlockRuleRequest,
  BlockRuleDto,
  FeedComment,
  FeedFilterRequest,
  FeedFocusRequest,
  FeedItem,
  FeedbackAction,
  FeedTabFilter,
  GetFeedItemDetailRequest,
  HydrateItemRequest,
  HydrateItemResult,
  LoadCommentsRequest,
  ReadState,
  RecordExposureRequest,
  RecordExposureResult,
  RecordReadingProgressRequest,
  SubmitFeedbackRequest,
  SubmitFeedbackResult,
  TranslateItemRequest,
  TranslateItemResult,
  VoteStateDto,
} from "./types";

export const FEED_PAGE_SIZE = 300;
export const DEFAULT_FALLBACK_LOOKBACK_DAYS = 7;

export interface ReadingFlowPorts {
  listFeed: (filter: FeedFilterRequest) => Promise<FeedItem[]>;
  getFeedItemDetail: (req: GetFeedItemDetailRequest) => Promise<FeedItem>;
  submitFeedback: (req: SubmitFeedbackRequest) => Promise<SubmitFeedbackResult>;
  recordReadingProgress: (req: RecordReadingProgressRequest) => Promise<SubmitFeedbackResult>;
  recordFeedExposure: (req: RecordExposureRequest) => Promise<RecordExposureResult>;
  hydrateItem: (req: HydrateItemRequest) => Promise<HydrateItemResult>;
  translateItem: (req: TranslateItemRequest) => Promise<TranslateItemResult>;
  loadComments: (req: LoadCommentsRequest) => Promise<FeedComment[]>;
  addBlockRule: (req: AddBlockRuleRequest) => Promise<BlockRuleDto>;
  removeBlockRule: (id: string) => Promise<boolean>;
  now: () => number;
  getTodayLocalDate: () => string;
  shiftLocalDate: (date: string, deltaDays: number) => string;
  isPageActive: () => boolean;
}

export interface ReadingFlowScope {
  feedDate: string;
  tab: FeedTabFilter;
  recScope: RecommendedScope;
  query: string;
}

export interface ReadingFlowItemPatch {
  read_state?: ReadState;
  translated_title?: string | null;
}

export type ReadingFlowResult<T = void> =
  | { ok: true; value: T }
  | { ok: false; error: string };

export interface VoteActionOutcome {
  action: FeedbackAction;
  response: SubmitFeedbackResult;
}

export interface BlockRuleOutcome {
  rule: BlockRuleDto;
  label: string;
  undo: () => Promise<ReadingFlowResult<void>>;
}

export interface ReadingFlowCallbacks {
  onRefreshStatus?: () => void;
  onAutoFallback?: (fromDate: string, toDate: string) => void;
  onConsumeFocusRequest?: (seq: number) => void;
}

export interface ReadingFlowSnapshot {
  scope: ReadingFlowScope;
  limit: number;
  items: FeedItem[];
  loading: boolean;
  error: string;
  selectedId: string | null;
  explicitSelectedId: string | null;
  detail: FeedItem | null;
  detailError: string;
  detailLoading: boolean;
  latestAvailableDate: string | null;
  hydratingId: string | null;
  translatingId: string | null;
  commentsByItemId: Record<string, FeedComment[]>;
  loadingCommentsId: string | null;
  pendingItemIds: ReadonlySet<string>;
  itemPatches: Record<string, ReadingFlowItemPatch>;
}

export interface ReadingFlowSession {
  switchScope: (scope: ReadingFlowScope, options?: { adoptFreshOrder?: boolean }) => Promise<void>;
  refresh: (options?: {
    silent?: boolean;
    adoptFreshOrder?: boolean;
    reloadDetail?: boolean;
  }) => Promise<void>;
  loadMore: () => Promise<void>;
  selectItem: (id: string | null, options?: { markRead?: boolean; forceReload?: boolean }) => Promise<void>;
  reloadDetail: () => Promise<void>;
  markAllRead: (itemIds: readonly string[]) => Promise<void>;
  consumeFocusRequest: (req: FeedFocusRequest) => Promise<void>;
  submitVote: (
    itemId: string,
    vote: VoteStateDto,
    note?: string,
  ) => Promise<ReadingFlowResult<VoteActionOutcome> | null>;
  toggleBookmark: (itemId: string) => Promise<ReadingFlowResult<VoteActionOutcome> | null>;
  blockSource: (itemId: string) => Promise<ReadingFlowResult<BlockRuleOutcome> | null>;
  blockTopic: (itemId: string, topic: string) => Promise<ReadingFlowResult<BlockRuleOutcome> | null>;
  hydrate: (itemId: string, parseArxivPdf: boolean) => Promise<ReadingFlowResult<HydrateItemResult> | null>;
  translate: (itemId: string) => Promise<ReadingFlowResult<TranslateItemResult> | null>;
  loadComments: (itemId: string) => Promise<ReadingFlowResult<FeedComment[]> | null>;
  setRowVisible: (date: string, itemId: string, visible: boolean) => void;
  clearExposure: () => void;
  onVisibilityOrFocusChange: () => void;
  onScroll: (scrollTop: number, clientHeight: number, scrollHeight: number) => void;
  tick: () => void;
  setCallbacks: (callbacks: ReadingFlowCallbacks) => void;
  getSnapshot: () => ReadingFlowSnapshot;
  subscribe: (listener: () => void) => () => void;
  dispose: () => void;
}

/**
 * Shared 7-day empty-day fallback probe used by both ReadingFlowSession and RssWidgetApp.
 * Stops at the most recent non-empty date and ignores transient probe errors.
 */
export async function findLatestAvailableDate(
  startDate: string,
  probe: (date: string) => Promise<boolean>,
  maxLookbackDays = DEFAULT_FALLBACK_LOOKBACK_DAYS,
  shiftDate: (date: string, deltaDays: number) => string = defaultShiftLocalDate,
): Promise<string | null> {
  for (let d = 1; d <= maxLookbackDays; d += 1) {
    const candidate = shiftDate(startDate, -d);
    try {
      if (await probe(candidate)) {
        return candidate;
      }
    } catch {
      // Ignore transient per-day probe failures and keep looking back.
    }
  }
  return null;
}

function isManagedListTab(tab: FeedTabFilter): boolean {
  return tab !== "all" && tab !== "bookmarks";
}

function applyPatchToItem(item: FeedItem, patch: ReadingFlowItemPatch): FeedItem {
  let changed = false;
  let readState = item.read_state;
  let translatedTitle = item.translated_title;
  if (patch.read_state !== undefined && patch.read_state !== item.read_state) {
    readState = patch.read_state;
    changed = true;
  }
  if (patch.translated_title !== undefined && patch.translated_title !== item.translated_title) {
    translatedTitle = patch.translated_title;
    changed = true;
  }
  return changed ? { ...item, read_state: readState, translated_title: translatedTitle } : item;
}

export function createReadingFlowSession(
  ports: ReadingFlowPorts,
  initialCallbacks: ReadingFlowCallbacks = {},
): ReadingFlowSession {
  let callbacks: ReadingFlowCallbacks = { ...initialCallbacks };
  let disposed = false;
  let scope: ReadingFlowScope = {
    feedDate: ports.getTodayLocalDate(),
    tab: "recommended",
    recScope: "today",
    query: "",
  };
  let limit = FEED_PAGE_SIZE;
  let items: FeedItem[] = [];
  let loading = false;
  let error = "";
  let selectedId: string | null = null;
  let explicitSelectedId: string | null = null;
  let detail: FeedItem | null = null;
  let detailError = "";
  let latestAvailableDate: string | null = null;
  let hydratingId: string | null = null;
  let translatingId: string | null = null;
  let commentsByItemId: Record<string, FeedComment[]> = {};
  let loadingCommentsId: string | null = null;
  let pendingItemIds = new Set<string>();
  let itemPatches: Record<string, ReadingFlowItemPatch> = {};

  let loadedScopeKey: string | null = null;
  let adoptFreshOrderNext = true;
  let autoFallbackDone = false;
  let listReqSeq = 0;
  let detailReqSeq = 0;
  let inFlightDetailId: string | null = null;
  let feedbackSeq = 0;
  const lastItemFeedbackSeq = new Map<string, number>();
  let lastClickedId: string | null = null;
  let tracker: ReadingTracker | null = null;
  let trackerItemId: string | null = null;
  const exposureTracker = new ExposureTracker((itemId, date, visibleSecs) =>
    ports.recordFeedExposure({ item_id: itemId, date, visible_secs: visibleSecs }),
  );
  const listeners = new Set<() => void>();

  const computeDetailLoading = (): boolean =>
    shouldShowReaderLoading({
      listLoading: isManagedListTab(scope.tab) ? loading : false,
      selectedId,
      hasLoadedItem: Boolean(detail && selectedId && detail.id === selectedId),
    });

  let snapshot: ReadingFlowSnapshot = {
    scope,
    limit,
    items,
    loading,
    error,
    selectedId,
    explicitSelectedId,
    detail,
    detailError,
    detailLoading: computeDetailLoading(),
    latestAvailableDate,
    hydratingId,
    translatingId,
    commentsByItemId,
    loadingCommentsId,
    pendingItemIds,
    itemPatches,
  };

  const emit = (): void => {
    if (disposed) return;
    snapshot = {
      scope,
      limit,
      items,
      loading,
      error,
      selectedId,
      explicitSelectedId,
      detail,
      detailError,
      detailLoading: computeDetailLoading(),
      latestAvailableDate,
      hydratingId,
      translatingId,
      commentsByItemId,
      loadingCommentsId,
      pendingItemIds,
      itemPatches,
    };
    for (const listener of listeners) {
      listener();
    }
  };

  const setPending = (itemId: string, busy: boolean): void => {
    const next = new Set(pendingItemIds);
    if (busy) next.add(itemId);
    else next.delete(itemId);
    pendingItemIds = next;
  };

  const recordPatch = (itemId: string, patch: ReadingFlowItemPatch): void => {
    const prev = itemPatches[itemId] ?? {};
    itemPatches = {
      ...itemPatches,
      [itemId]: {
        read_state: patch.read_state !== undefined ? patch.read_state : prev.read_state,
        translated_title:
          patch.translated_title !== undefined ? patch.translated_title : prev.translated_title,
      },
    };
    items = items.map((row) => (row.id === itemId ? applyPatchToItem(row, patch) : row));
    if (detail && detail.id === itemId) {
      detail = applyPatchToItem(detail, patch);
    }
  };

  const sendReadingProgress = (
    targetId: string,
    payload: ReturnType<ReadingTracker["flush"]>,
  ): void => {
    if (!payload) return;
    const reqSeq = ++feedbackSeq;
    void ports
      .recordReadingProgress({ item_id: targetId, ...payload })
      .then((res) => {
        if (disposed) return;
        const prevItemSeq = lastItemFeedbackSeq.get(targetId) ?? 0;
        if (reqSeq >= prevItemSeq) {
          lastItemFeedbackSeq.set(targetId, reqSeq);
          if (detail?.id === targetId) {
            detail = {
              ...detail,
              read_state: res.read_state,
              vote_state: res.vote_state,
              bookmarked_in_app: res.bookmarked_in_app,
              effective_read: res.effective_read,
              dwell_secs: res.dwell_secs,
              scroll_progress: res.scroll_progress,
            };
          }
          if (res.effective_read) {
            recordPatch(targetId, { read_state: res.read_state });
          }
        }
        if (
          isManagedListTab(scope.tab) &&
          reqSeq === feedbackSeq &&
          res.pool_order &&
          res.pool_order.length > 0
        ) {
          items = mergeFeedListPreservingOrder(items, res.pool_order, {
            pruneMissing: false,
            appendNew: shouldAppendNewFromPoolOrder(scope),
          });
        }
        if (res.model_updated) {
          callbacks.onRefreshStatus?.();
        }
        emit();
      })
      .catch(() => {
        // Reading progress telemetry is best-effort.
      });
  };

  const flushTracker = (): void => {
    if (!tracker || !trackerItemId) return;
    const activeItemId = trackerItemId;
    const payload = tracker.flush(ports.now());
    if (payload) {
      sendReadingProgress(activeItemId, payload);
    }
  };

  const stopTracker = (): void => {
    flushTracker();
    tracker = null;
    trackerItemId = null;
  };

  const startTrackerForDetail = (loaded: FeedItem): void => {
    if (tracker && trackerItemId === loaded.id) return;
    stopTracker();
    const rawText = loaded.translated_text || loaded.raw_text || "";
    tracker = new ReadingTracker(estimateReadingSecs(rawText), ports.now(), ports.isPageActive());
    trackerItemId = loaded.id;
  };

  const applyFeedbackResult = (
    targetId: string,
    res: SubmitFeedbackResult,
    reqSeq: number,
  ): void => {
    const prevItemSeq = lastItemFeedbackSeq.get(targetId) ?? 0;
    if (reqSeq >= prevItemSeq) {
      lastItemFeedbackSeq.set(targetId, reqSeq);
      if (detail?.id === targetId) {
        detail = {
          ...detail,
          read_state: res.read_state,
          vote_state: res.vote_state,
          bookmarked_in_app: res.bookmarked_in_app,
          effective_read: res.effective_read,
        };
      }
      recordPatch(targetId, { read_state: res.read_state });
    }
    if (
      isManagedListTab(scope.tab) &&
      reqSeq === feedbackSeq &&
      res.pool_order &&
      res.pool_order.length > 0
    ) {
      items = mergeFeedListPreservingOrder(items, res.pool_order, {
        pruneMissing: false,
        appendNew: shouldAppendNewFromPoolOrder(scope),
      });
    }
    callbacks.onRefreshStatus?.();
  };

  const sendClickTelemetry = (targetId: string): void => {
    if (lastClickedId === targetId) return;
    lastClickedId = targetId;
    const reqSeq = ++feedbackSeq;
    void ports
      .submitFeedback({ item_id: targetId, action: "click" })
      .then((res) => {
        if (disposed) return;
        applyFeedbackResult(targetId, res, reqSeq);
        emit();
      })
      .catch(() => {
        // Click telemetry failures are non-fatal; keep reading uninterrupted.
      });
  };

  const fetchDetail = async (targetId: string): Promise<FeedItem | null> => {
    const seq = ++detailReqSeq;
    inFlightDetailId = targetId;
    detailError = "";
    try {
      const loaded = await ports.getFeedItemDetail({ item_id: targetId });
      if (disposed || seq !== detailReqSeq || selectedId !== targetId) return null;
      const patch = itemPatches[targetId];
      detail = patch ? applyPatchToItem(loaded, patch) : loaded;
      startTrackerForDetail(detail);
      emit();
      return detail;
    } catch (err) {
      if (!disposed && seq === detailReqSeq && selectedId === targetId) {
        detailError = String(err);
        emit();
      }
      return null;
    } finally {
      if (seq === detailReqSeq) {
        inFlightDetailId = null;
      }
    }
  };

  const refresh = async (
    options: { silent?: boolean; adoptFreshOrder?: boolean; reloadDetail?: boolean } = {},
  ): Promise<void> => {
    if (!isManagedListTab(scope.tab)) return;
    const seq = ++listReqSeq;
    const scopeAtStart = scope;
    const scopeKey = buildDailyListScopeKey(scopeAtStart);
    const shouldBlock =
      options.silent === undefined
        ? shouldShowBlockingListLoading(loadedScopeKey, scopeKey)
        : !options.silent;
    if (shouldBlock) {
      loading = true;
    }
    error = "";
    emit();

    try {
      const list = await ports.listFeed(
        buildDailyListFeedFilter({
          feedDate: scopeAtStart.feedDate,
          tab: scopeAtStart.tab,
          recScope: scopeAtStart.recScope,
          query: scopeAtStart.query,
          limit,
        }),
      );
      if (disposed || seq !== listReqSeq) return;
      loadedScopeKey = scopeKey;
      const adoptFreshOrder =
        scopeAtStart.tab !== "recommended" ||
        Boolean(options.adoptFreshOrder) ||
        adoptFreshOrderNext;
      items = mergeFeedListOnRefresh(items, list, {
        adoptFreshOrder,
        tab: scopeAtStart.tab,
        recScope: scopeAtStart.recScope,
      });
      if (adoptFreshOrder) {
        adoptFreshOrderNext = false;
      }

      const prevSelected = selectedId;
      const nextSelected = resolveSelectedIdAfterRefresh(prevSelected, items);
      selectedId = nextSelected;
      if (nextSelected !== prevSelected) {
        explicitSelectedId = null;
        stopTracker();
        detail = null;
        detailError = "";
        lastClickedId = null;
      }
      loading = false;
      emit();

      if (
        nextSelected &&
        (nextSelected !== prevSelected || options.reloadDetail || detail?.id !== nextSelected)
      ) {
        void fetchDetail(nextSelected);
      }

      if (
        shouldProbeFallbackDates({
          listLength: list.length,
          tab: scopeAtStart.tab,
          recScope: scopeAtStart.recScope,
          query: scopeAtStart.query,
        })
      ) {
        const latest = await findLatestAvailableDate(
          scopeAtStart.feedDate,
          async (candidate) => {
            const rows = await ports.listFeed({
              tab: "recommended",
              date: candidate,
              query: null,
              limit: 1,
            });
            return rows.length > 0;
          },
          DEFAULT_FALLBACK_LOOKBACK_DAYS,
          ports.shiftLocalDate,
        );
        if (disposed || seq !== listReqSeq) return;
        latestAvailableDate = latest;
        emit();
        if (latest && !autoFallbackDone && scopeAtStart.feedDate === ports.getTodayLocalDate()) {
          autoFallbackDone = true;
          callbacks.onAutoFallback?.(scopeAtStart.feedDate, latest);
        }
      } else if (latestAvailableDate !== null) {
        latestAvailableDate = null;
        emit();
      }
    } catch (err) {
      if (!disposed && seq === listReqSeq) {
        error = String(err);
        loading = false;
        emit();
      }
    }
  };

  const switchScope = async (
    nextScope: ReadingFlowScope,
    options: { adoptFreshOrder?: boolean } = {},
  ): Promise<void> => {
    const scopeAxisChanged =
      nextScope.feedDate !== scope.feedDate ||
      nextScope.tab !== scope.tab ||
      nextScope.recScope !== scope.recScope;
    scope = nextScope;
    if (scopeAxisChanged) {
      limit = FEED_PAGE_SIZE;
      adoptFreshOrderNext = true;
      exposureTracker.dispose();
    }
    if (!isManagedListTab(nextScope.tab)) {
      loading = false;
      emit();
      return;
    }
    const scopeKey = buildDailyListScopeKey(nextScope);
    const silent = !shouldShowBlockingListLoading(loadedScopeKey, scopeKey);
    await refresh({
      silent,
      adoptFreshOrder: options.adoptFreshOrder ?? scopeAxisChanged,
    });
  };

  const loadMore = async (): Promise<void> => {
    limit += FEED_PAGE_SIZE;
    await refresh({ silent: true, adoptFreshOrder: false });
  };

  const selectItem = async (
    id: string | null,
    options: { markRead?: boolean; forceReload?: boolean } = {},
  ): Promise<void> => {
    const markRead = options.markRead === true;
    const itemChanged = id !== selectedId;
    if (itemChanged) {
      stopTracker();
      detailError = "";
      if (detail?.id !== id) {
        detail = null;
      }
      lastClickedId = null;
    }
    selectedId = id;
    if (markRead && id) {
      explicitSelectedId = id;
    } else if (itemChanged) {
      explicitSelectedId = null;
    }

    if (!id) {
      emit();
      return;
    }

    if (markRead) {
      const existingRow = items.find((row) => row.id === id);
      const currentReadState =
        itemPatches[id]?.read_state ??
        (detail?.id === id ? detail.read_state : existingRow?.read_state);
      if (currentReadState === "unread" || currentReadState === undefined) {
        recordPatch(id, { read_state: "read" });
      }
      sendClickTelemetry(id);
    }

    emit();

    if (
      itemChanged ||
      options.forceReload ||
      (detail?.id !== id && inFlightDetailId !== id)
    ) {
      await fetchDetail(id);
    }
  };

  const reloadDetail = async (): Promise<void> => {
    if (!selectedId) return;
    await fetchDetail(selectedId);
  };

  const markAllRead = async (itemIds: readonly string[]): Promise<void> => {
    const uniqueIds = Array.from(new Set(itemIds.filter((id) => id.trim().length > 0)));
    if (uniqueIds.length === 0) return;
    for (const id of uniqueIds) {
      recordPatch(id, { read_state: "read" });
    }
    emit();
    try {
      await runInChunks(uniqueIds, MARK_ALL_READ_CONCURRENCY, (itemId) =>
        ports.submitFeedback({ item_id: itemId, action: "click" }),
      );
    } finally {
      callbacks.onRefreshStatus?.();
    }
  };

  const consumeFocusRequest = async (req: FeedFocusRequest): Promise<void> => {
    if (items.some((i) => i.id === req.item_id)) {
      await selectItem(req.item_id, { markRead: true });
      callbacks.onConsumeFocusRequest?.(req.seq);
      return;
    }
    try {
      const loaded = await ports.getFeedItemDetail({ item_id: req.item_id });
      if (disposed) return;
      if (!items.some((i) => i.id === loaded.id)) {
        items = [loaded, ...items];
      }
      selectedId = loaded.id;
      explicitSelectedId = loaded.id;
      const patch = itemPatches[loaded.id];
      detail = patch ? applyPatchToItem(loaded, patch) : loaded;
      detailError = "";
      startTrackerForDetail(detail);
      if (detail.read_state === "unread") {
        recordPatch(loaded.id, { read_state: "read" });
      }
      sendClickTelemetry(loaded.id);
      emit();
    } catch {
      // Fall through and still consume request so focus loop terminates.
    } finally {
      if (!disposed) {
        callbacks.onConsumeFocusRequest?.(req.seq);
      }
    }
  };

  const resolveItemForAction = (itemId: string): FeedItem | undefined =>
    detail?.id === itemId ? detail : items.find((row) => row.id === itemId);

  const submitVote = async (
    itemId: string,
    vote: VoteStateDto,
    note?: string,
  ): Promise<ReadingFlowResult<VoteActionOutcome> | null> => {
    if (pendingItemIds.has(itemId)) return null;
    const target = resolveItemForAction(itemId);
    const action = note ? vote : resolveVoteAction(target?.vote_state, vote);
    const reqSeq = ++feedbackSeq;
    setPending(itemId, true);
    emit();
    try {
      const response = await ports.submitFeedback({
        item_id: itemId,
        action,
        note: note ?? null,
      });
      if (disposed) return null;
      applyFeedbackResult(itemId, response, reqSeq);
      return { ok: true, value: { action, response } };
    } catch (err) {
      return { ok: false, error: String(err) };
    } finally {
      if (!disposed) {
        setPending(itemId, false);
        emit();
      }
    }
  };

  const toggleBookmark = async (
    itemId: string,
  ): Promise<ReadingFlowResult<VoteActionOutcome> | null> => {
    if (pendingItemIds.has(itemId)) return null;
    const target = resolveItemForAction(itemId);
    const action: FeedbackAction = target?.bookmarked_in_app ? "unbookmark" : "bookmark";
    const reqSeq = ++feedbackSeq;
    setPending(itemId, true);
    emit();
    try {
      const response = await ports.submitFeedback({ item_id: itemId, action });
      if (disposed) return null;
      applyFeedbackResult(itemId, response, reqSeq);
      return { ok: true, value: { action, response } };
    } catch (err) {
      return { ok: false, error: String(err) };
    } finally {
      if (!disposed) {
        setPending(itemId, false);
        emit();
      }
    }
  };

  const createBlockOutcome = (
    rule: BlockRuleDto,
    label: string,
  ): BlockRuleOutcome => ({
    rule,
    label,
    undo: async () => {
      try {
        await ports.removeBlockRule(rule.id);
        adoptFreshOrderNext = true;
        if (isManagedListTab(scope.tab)) {
          await refresh({ silent: true, adoptFreshOrder: true });
        }
        callbacks.onRefreshStatus?.();
        return { ok: true, value: undefined };
      } catch (err) {
        return { ok: false, error: String(err) };
      }
    },
  });

  const blockSource = async (
    itemId: string,
  ): Promise<ReadingFlowResult<BlockRuleOutcome> | null> => {
    const target = resolveItemForAction(itemId);
    const sourceId = target?.source_id.trim() ?? "";
    if (!sourceId || pendingItemIds.has(itemId)) return null;
    const label = target?.source_title || target?.author || sourceId;
    setPending(itemId, true);
    emit();
    try {
      const rule = await ports.addBlockRule({ kind: "source", value: sourceId, label });
      adoptFreshOrderNext = true;
      if (isManagedListTab(scope.tab)) {
        await refresh({ silent: true, adoptFreshOrder: true });
      }
      callbacks.onRefreshStatus?.();
      return { ok: true, value: createBlockOutcome(rule, label) };
    } catch (err) {
      return { ok: false, error: String(err) };
    } finally {
      if (!disposed) {
        setPending(itemId, false);
        emit();
      }
    }
  };

  const blockTopic = async (
    itemId: string,
    topic: string,
  ): Promise<ReadingFlowResult<BlockRuleOutcome> | null> => {
    const normalized = topic.trim();
    if (!normalized || pendingItemIds.has(itemId)) return null;
    setPending(itemId, true);
    emit();
    try {
      const rule = await ports.addBlockRule({ kind: "topic", value: normalized, label: normalized });
      adoptFreshOrderNext = true;
      if (isManagedListTab(scope.tab)) {
        await refresh({ silent: true, adoptFreshOrder: true });
      }
      callbacks.onRefreshStatus?.();
      return { ok: true, value: createBlockOutcome(rule, normalized) };
    } catch (err) {
      return { ok: false, error: String(err) };
    } finally {
      if (!disposed) {
        setPending(itemId, false);
        emit();
      }
    }
  };

  const hydrate = async (
    itemId: string,
    parseArxivPdf: boolean,
  ): Promise<ReadingFlowResult<HydrateItemResult> | null> => {
    if (hydratingId === itemId || translatingId === itemId) return null;
    hydratingId = itemId;
    emit();
    try {
      const res = await ports.hydrateItem({ item_id: itemId, parse_arxiv_pdf: parseArxivPdf });
      if (disposed) return null;
      if (detail?.id === itemId) {
        detail = {
          ...detail,
          raw_text: res.full_text,
          full_text_fetched: res.full_text_fetched,
          can_translate: res.can_translate,
          translated_title: res.translated_title ?? detail.translated_title,
          translated_text:
            res.translated_text !== null
              ? res.translated_text
              : res.full_text !== detail.raw_text
                ? null
                : detail.translated_text,
        };
      }
      if (res.translated_title) {
        recordPatch(itemId, { translated_title: res.translated_title });
      }
      return { ok: true, value: res };
    } catch (err) {
      return { ok: false, error: String(err) };
    } finally {
      if (!disposed && hydratingId === itemId) {
        hydratingId = null;
        emit();
      }
    }
  };

  const translate = async (
    itemId: string,
  ): Promise<ReadingFlowResult<TranslateItemResult> | null> => {
    if (translatingId === itemId || hydratingId === itemId) return null;
    translatingId = itemId;
    emit();
    try {
      const res = await ports.translateItem({ item_id: itemId });
      if (disposed) return null;
      if (detail?.id === itemId) {
        detail = {
          ...detail,
          raw_text: res.full_text,
          full_text_fetched: res.full_text_fetched,
          translated_title: res.translated_title,
          translated_text: res.translated_text,
        };
      }
      if (res.translated_title) {
        recordPatch(itemId, { translated_title: res.translated_title });
      }
      return { ok: true, value: res };
    } catch (err) {
      return { ok: false, error: String(err) };
    } finally {
      if (!disposed && translatingId === itemId) {
        translatingId = null;
        emit();
      }
    }
  };

  const loadComments = async (
    itemId: string,
  ): Promise<ReadingFlowResult<FeedComment[]> | null> => {
    if (loadingCommentsId === itemId) return null;
    loadingCommentsId = itemId;
    emit();
    try {
      const rows = await ports.loadComments({ item_id: itemId, limit: 20 });
      if (disposed) return null;
      commentsByItemId = { ...commentsByItemId, [itemId]: rows };
      return { ok: true, value: rows };
    } catch (err) {
      return { ok: false, error: String(err) };
    } finally {
      if (!disposed && loadingCommentsId === itemId) {
        loadingCommentsId = null;
        emit();
      }
    }
  };

  return {
    switchScope,
    refresh,
    loadMore,
    selectItem,
    reloadDetail,
    markAllRead,
    consumeFocusRequest,
    submitVote,
    toggleBookmark,
    blockSource,
    blockTopic,
    hydrate,
    translate,
    loadComments,
    setRowVisible: (date, itemId, visible) => exposureTracker.setVisible(date, itemId, visible),
    clearExposure: () => exposureTracker.dispose(),
    onVisibilityOrFocusChange: () => {
      if (!tracker || !trackerItemId) return;
      sendReadingProgress(trackerItemId, tracker.setActive(ports.isPageActive(), ports.now()));
    },
    onScroll: (scrollTop, clientHeight, scrollHeight) => {
      if (!tracker || !trackerItemId || !ports.isPageActive()) return;
      sendReadingProgress(
        trackerItemId,
        tracker.updateScroll(scrollTop, clientHeight, scrollHeight, ports.now()),
      );
    },
    tick: () => {
      if (!tracker || !trackerItemId) return;
      sendReadingProgress(trackerItemId, tracker.tick(ports.now(), ports.isPageActive()));
    },
    setCallbacks: (next) => {
      callbacks = { ...next };
    },
    getSnapshot: () => snapshot,
    subscribe: (listener) => {
      // Allow React StrictMode / Activity hide-show re-entry to re-attach cleanly.
      disposed = false;
      listeners.add(listener);
      if (!tracker && detail && selectedId === detail.id) {
        startTrackerForDetail(detail);
      }
      return () => {
        listeners.delete(listener);
      };
    },
    dispose: () => {
      if (disposed) return;
      stopTracker();
      exposureTracker.dispose();
      disposed = true;
      listeners.clear();
    },
  };
}
