import { lazy, memo, Suspense, useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  ArrowRight,
  Bookmark,
  CheckCheck,
  CheckCircle2,
  Circle,
  RefreshCw,
  Rss,
  Search,
  Sparkles,
  X,
} from "lucide-react";
import type { NotifyFn } from "../App";
import { FeedReader } from "../components/FeedReader";
import { SplitHandle, useResizableWidth } from "../components/SplitHandle";
import {
  buildDailyListFeedFilter,
  buildDailyListScopeKey,
  isAllUnreadRecommendedScope,
  MARK_ALL_READ_CONCURRENCY,
  mergeFeedListOnRefresh,
  resolveItemFeedDate,
  resolveSelectedIdAfterRefresh,
  runInChunks,
  shouldAppendNewFromPoolOrder,
  shouldProbeFallbackDates,
  type RecommendedScope,
} from "../components/feedListLogic";
import {
  ExposureTracker,
  formatFeedbackLabel,
  mergeFeedListPreservingOrder,
  shouldShowBlockingListLoading,
} from "../components/feedRerankLogic";
import {
  FilterLogModal,
  ItemFilterContextMenu,
  type ContextMenuState,
  type FilterLogTarget,
} from "../components/FilterLogModal";
import { SearchField } from "../components/SearchField";
import { localizeBackendMessage, useI18n, type TranslateFn, type TranslationKey } from "../i18n";
import type { FeedItemDto_Serialize } from "../lib/bindings";
import { useContentProfileNames } from "../lib/contentProfiles";
import { formatWidgetItemSourceTitle } from "../lib/desktopShell";
import { useListNavigation } from "../lib/useListNavigation";
import {
  addBlockRule,
  getFeedItemDetail,
  getTodayLocalDate,
  listFeed,
  recordFeedExposure,
  removeBlockRule,
  shiftLocalDate,
  submitFeedback,
} from "../lib/ipc";
import type {
  AppStatus,
  FeedFocusRequest,
  FeedItem,
  FeedTabFilter,
  WidgetOpenItemEvent,
} from "../lib/types";
import type { SettingsSection } from "./settings/settingsState";

const BookmarksPanel = lazy(() => import("../components/BookmarksPanel").then((m) => ({ default: m.BookmarksPanel })));
const RssDirectoryPanel = lazy(() => import("../components/RssDirectoryPanel").then((m) => ({ default: m.RssDirectoryPanel })));

interface FeedViewProps {
  isActive?: boolean;
  feedDate: string;
  onChangeFeedDate?: (nextDate: string) => void;
  status?: AppStatus | null;
  focusRequest?: FeedFocusRequest | null;
  onConsumeFocusRequest?: (seq: number) => void;
  onAskPiWithFeed: (item: FeedItem) => void;
  onTransferFeedToStudio?: (item: FeedItem) => void;
  onTriggerSync?: () => void;
  onJumpSettings?: (section: SettingsSection) => void;
  onNotify: NotifyFn;
  onRefreshStatus?: () => void;
  refreshToken: number;
}

const DAILY_FEED_TABS: Array<{
  id: Exclude<FeedTabFilter, "unread" | "high_gain">;
  labelKey: TranslationKey;
}> = [
  { id: "recommended", labelKey: "feed.tab.recommended" },
  { id: "all", labelKey: "feed.tab.allRss" },
  { id: "active_search", labelKey: "shell.translationTier.active_search" },
  { id: "bookmarks", labelKey: "feed.toolbar.bookmarks" },
];

const FEEDBACK_LABEL_KEYS: Record<string, TranslationKey> = {
  like: "feed.feedback.like",
  dislike: "feed.feedback.dislike",
  not_interested: "feed.feedback.not_interested",
  disagree: "feed.feedback.disagree",
  read: "feed.feedback.read",
};

const AUTO_FALLBACK_DATE_TOKEN = "__IDEADIG_FALLBACK_DATE__";

function formatFeedAge(iso: string | null, t: TranslateFn): string {
  if (!iso) return t("feed.age.recent");
  const trimmed = iso.trim();
  const ts = /^\d{9,11}(?:\.\d+)?$/.test(trimmed)
    ? Number(trimmed) * 1000
    : /^\d{12,14}$/.test(trimmed)
      ? Number(trimmed)
      : Date.parse(trimmed);
  if (Number.isNaN(ts)) return trimmed;
  const hours = Math.max(0, Math.round((Date.now() - ts) / 3600000));
  if (hours < 1) return t("feed.age.justNow");
  if (hours < 24) return t("feed.age.hoursAgo", { count: hours });
  return t("feed.age.daysAgo", { count: Math.round(hours / 24) });
}

const FEED_PAGE_SIZE = 300;

function feedbackToneColor(tone: "success" | "warning" | "muted" | "danger"): string {
  switch (tone) {
    case "success":
      return "var(--success)";
    case "warning":
      return "var(--warning)";
    case "danger":
      return "var(--danger)";
    default:
      return "var(--ink-muted)";
  }
}

function itemInfoGainPercent(item: FeedItem): number {
  const raw =
    item.score_info_gain ?? (item.info_gain_score_10 !== null ? item.info_gain_score_10 / 10 : 0);
  return Math.round(raw * 100);
}

function SourceKindIcon({ kind }: { kind: "rss" | "search" }) {
  const { t } = useI18n();
  const label = kind === "rss" ? t("feed.sourceKind.rss") : t("shell.translationTier.active_search");
  const Icon = kind === "rss" ? Rss : Search;
  return (
    <span className="inline-flex shrink-0 items-center" title={label}>
      <Icon
        className="inline-block h-[1em] w-[1em] shrink-0"
        strokeWidth={2.2}
        role="img"
        aria-label={label}
      />
    </span>
  );
}

function resolveFocusTab(currentTab: FeedTabFilter, req: WidgetOpenItemEvent): FeedTabFilter {
  if (req.target_tab === "recommended") {
    const isRss = req.platform.toLowerCase() === "rss";
    if (currentTab === "all" && isRss) return "all";
    if (currentTab === "active_search" && !isRss) return "active_search";
    return "recommended";
  }
  return req.target_tab;
}

export const FeedView = memo(function FeedView({
  isActive = true,
  feedDate,
  onChangeFeedDate,
  status = null,
  focusRequest = null,
  onConsumeFocusRequest,
  onAskPiWithFeed,
  onTransferFeedToStudio,
  onTriggerSync,
  onJumpSettings,
  onNotify,
  onRefreshStatus,
  refreshToken,
}: FeedViewProps) {
  const { t } = useI18n();
  const [tab, setTab] = useState<FeedTabFilter>("recommended");
  const [recScope, setRecScope] = useState<RecommendedScope>("today");
  const [query, setQuery] = useState("");
  const [searchResetKey, setSearchResetKey] = useState(0);
  const [autoFallbackNotice, setAutoFallbackNotice] = useState<{
    fromDate: string;
    toDate: string;
  } | null>(null);
  const autoFallbackDoneRef = useRef(false);
  const appliedFocusSeqRef = useRef(0);
  const prevFeedDateRef = useRef(feedDate);
  const isAllUnreadScope = isAllUnreadRecommendedScope(tab, recScope);

  useEffect(() => {
    if (prevFeedDateRef.current !== feedDate) {
      prevFeedDateRef.current = feedDate;
      setRecScope("today");
    }
  }, [feedDate]);

  useEffect(() => {
    if (autoFallbackNotice && feedDate !== autoFallbackNotice.toDate) {
      setAutoFallbackNotice(null);
    }
  }, [feedDate, autoFallbackNotice]);

  useEffect(() => {
    if (!focusRequest || appliedFocusSeqRef.current === focusRequest.seq) return;
    appliedFocusSeqRef.current = focusRequest.seq;
    const nextTab = resolveFocusTab(tab, focusRequest);
    if (nextTab !== tab) {
      setTab(nextTab);
    }
    if (focusRequest.feed_date) {
      setRecScope("today");
    }
    if (query) {
      setQuery("");
      setSearchResetKey((n) => n + 1);
    }
  }, [focusRequest, tab, query]);

  const handleAutoFallback = useCallback(
    (fromDate: string, toDate: string) => {
      setAutoFallbackNotice({ fromDate, toDate });
      onChangeFeedDate?.(toDate);
    },
    [onChangeFeedDate]
  );

  const desiredTab = focusRequest ? resolveFocusTab(tab, focusRequest) : tab;
  const childFocusRequest =
    focusRequest &&
    tab === desiredTab &&
    query === "" &&
    (!focusRequest.feed_date || feedDate === focusRequest.feed_date)
      ? focusRequest
      : null;

  return (
    <div className="flex h-full min-h-0 flex-col">
      {/* Filter toolbar */}
      <div
        role="toolbar"
        aria-label={t("feed.toolbar.ariaLabel")}
        className="chrome flex shrink-0 flex-wrap items-center justify-between gap-2 border-b px-4 py-2"
        style={{
          backgroundColor: "var(--bg-surface)",
          borderColor: "var(--border)",
        }}
      >
        <div className="flex items-center gap-2">
          <div className="segmented" role="tablist" aria-label={t("feed.toolbar.tablistAria")}>
            {DAILY_FEED_TABS.map((tabItem) => (
              <button
                key={tabItem.id}
                type="button"
                role="tab"
                aria-selected={tab === tabItem.id}
                onClick={() => setTab(tabItem.id)}
                className="segmented-item"
              >
                {t(tabItem.labelKey)}
              </button>
            ))}
          </div>
        </div>

        <div className="w-[232px]">
          <SearchField
            key={searchResetKey}
            label={
              tab === "bookmarks"
                ? t("feed.search.bookmarks")
                : tab === "all"
                  ? t("feed.search.allRss")
                  : tab === "active_search"
                    ? t("feed.search.activeSearch")
                    : t("feed.search.default")
            }
            onSearch={setQuery}
          />
        </div>
      </div>

      {autoFallbackNotice && tab === "recommended" && !isAllUnreadScope && (() => {
        const parts = t("feed.autoFallback.notice", {
          fromDate: autoFallbackNotice.fromDate,
          toDate: AUTO_FALLBACK_DATE_TOKEN,
        }).split(AUTO_FALLBACK_DATE_TOKEN);
        return (
        <div
          className="chrome flex shrink-0 items-center justify-between gap-2 border-b px-4 py-1 text-[11.5px]"
          style={{
            backgroundColor: "var(--accent-soft)",
            borderColor: "var(--border)",
            color: "var(--ink-secondary)",
          }}
        >
          <span className="truncate">
            {parts[0]}
            <strong className="tabular-nums" style={{ color: "var(--ink)" }}>
              {autoFallbackNotice.toDate}
            </strong>
            {parts.slice(1).join(autoFallbackNotice.toDate)}
          </span>
          <button
            type="button"
            onClick={() => setAutoFallbackNotice(null)}
            className="btn-base btn-ghost btn-sm px-1"
            aria-label={t("common.dismiss")}
          >
            <X size={12} />
          </button>
        </div>
        );
      })()}

      {/* Main content */}
      <Suspense fallback={<div role="status" className="p-4">{t("feed.openingDirectory")}</div>}>
        {tab === "bookmarks" ? (
          <BookmarksPanel
            query={query}
            refreshToken={refreshToken}
            focusRequest={childFocusRequest}
            onConsumeFocusRequest={onConsumeFocusRequest}
            onAskPiWithFeed={onAskPiWithFeed}
            onTransferToStudio={onTransferFeedToStudio}
            onNotify={onNotify}
          />
        ) : tab === "all" ? (
          <RssDirectoryPanel
            key={feedDate}
            feedDate={feedDate}
            dataDir={status?.data_dir}
            query={query}
            refreshToken={refreshToken}
            focusRequest={childFocusRequest}
            onConsumeFocusRequest={onConsumeFocusRequest}
            onAskPiWithFeed={onAskPiWithFeed}
            onTransferToStudio={onTransferFeedToStudio}
            onNotify={onNotify}
            onRefreshStatus={onRefreshStatus}
          />
        ) : (
          <DailyList
            isActive={isActive}
            feedDate={feedDate}
            onChangeFeedDate={onChangeFeedDate}
            status={status}
            tab={tab}
            recScope={recScope}
            onChangeRecScope={setRecScope}
            query={query}
            onSwitchTab={setTab}
            autoFallbackDoneRef={autoFallbackDoneRef}
            onAutoFallback={handleAutoFallback}
            focusRequest={childFocusRequest}
            onConsumeFocusRequest={onConsumeFocusRequest}
            refreshToken={refreshToken}
            onAskPiWithFeed={onAskPiWithFeed}
            onTransferFeedToStudio={onTransferFeedToStudio}
            onTriggerSync={onTriggerSync}
            onJumpSettings={onJumpSettings}
            onNotify={onNotify}
            onRefreshStatus={onRefreshStatus}
          />
        )}
      </Suspense>
    </div>
  );
});

interface DailyListProps extends FeedViewProps {
  tab: FeedTabFilter;
  recScope: RecommendedScope;
  onChangeRecScope: (next: RecommendedScope) => void;
  query: string;
  onSwitchTab: (next: FeedTabFilter) => void;
  autoFallbackDoneRef: React.MutableRefObject<boolean>;
  onAutoFallback: (fromDate: string, toDate: string) => void;
}

function DailyList({
  isActive = true,
  feedDate,
  onChangeFeedDate,
  status = null,
  tab,
  recScope,
  onChangeRecScope,
  query,
  onSwitchTab,
  autoFallbackDoneRef,
  onAutoFallback,
  focusRequest = null,
  onConsumeFocusRequest,
  refreshToken,
  onAskPiWithFeed,
  onTransferFeedToStudio,
  onTriggerSync,
  onJumpSettings,
  onNotify,
  onRefreshStatus,
}: DailyListProps) {
  const { locale, t, formatNumber } = useI18n();
  const profileNames = useContentProfileNames(locale);
  const [listWidth, adjustListWidth, resetListWidth] = useResizableWidth(
    "ideadig.feedListWidth",
    360,
    260,
    540
  );
  const [zenMode, setZenMode] = useState(false);
  const [limit, setLimit] = useState(FEED_PAGE_SIZE);
  const [items, setItems] = useState<FeedItem[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState("");
  const [retry, setRetry] = useState(0);
  const [reopenSeq, setReopenSeq] = useState(0);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [explicitId, setExplicitId] = useState<string | null>(null);
  const [profileFilter, setProfileFilter] = useState<string>("all");
  const [latestAvailableDate, setLatestAvailableDate] = useState<string | null>(null);
  const [contextMenu, setContextMenu] = useState<ContextMenuState | null>(null);
  const [logTarget, setLogTarget] = useState<FilterLogTarget | null>(null);
  const adoptFreshOrderRef = useRef(true);
  const wasActiveRef = useRef(isActive);
  const loadedScopeKeyRef = useRef<string | null>(null);
  const onAutoFallbackRef = useRef(onAutoFallback);
  const onChangeFeedDateRef = useRef(onChangeFeedDate);
  const onConsumeFocusRequestRef = useRef(onConsumeFocusRequest);
  onAutoFallbackRef.current = onAutoFallback;
  onChangeFeedDateRef.current = onChangeFeedDate;
  onConsumeFocusRequestRef.current = onConsumeFocusRequest;
  const rowRefs = useRef(new Map<string, HTMLButtonElement>());
  const exposureTrackerRef = useRef<ExposureTracker | null>(null);
  const itemsRef = useRef<FeedItem[]>(items);
  itemsRef.current = items;
  const isAllUnreadScope = isAllUnreadRecommendedScope(tab, recScope);

  useEffect(() => {
    setLimit(FEED_PAGE_SIZE);
    setProfileFilter("all");
    adoptFreshOrderRef.current = true;
  }, [feedDate, tab, recScope]);

  if (!exposureTrackerRef.current) {
    exposureTrackerRef.current = new ExposureTracker((itemId, date, visibleSecs) =>
      recordFeedExposure({ item_id: itemId, date, visible_secs: visibleSecs })
    );
  }

  useEffect(() => {
    const tracker = exposureTrackerRef.current;
    return () => {
      tracker?.dispose();
    };
  }, [feedDate, tab, recScope]);

  // Re-opening 推荐 (after leaving 今日阅读流 to another sidebar view) adopts the latest backend order.
  useEffect(() => {
    if (tab !== "recommended" || !isActive) {
      wasActiveRef.current = false;
      return;
    }
    if (!wasActiveRef.current) {
      wasActiveRef.current = true;
      adoptFreshOrderRef.current = true;
      setReopenSeq((n) => n + 1);
    }
    return () => {
      wasActiveRef.current = false;
      adoptFreshOrderRef.current = true;
    };
  }, [isActive, tab]);

  useEffect(() => {
    let cancelled = false;
    const scopeKey = buildDailyListScopeKey({ feedDate, tab, recScope, query });
    const blockingLoad = shouldShowBlockingListLoading(loadedScopeKeyRef.current, scopeKey);
    if (blockingLoad) {
      setLoading(true);
    }
    setError("");
    listFeed(
      buildDailyListFeedFilter({
        feedDate,
        tab,
        recScope,
        query,
        limit,
      })
    )
      .then((list) => {
        if (cancelled) return;
        loadedScopeKeyRef.current = scopeKey;
        const adoptFreshOrder = tab !== "recommended" || adoptFreshOrderRef.current;
        const nextItems = mergeFeedListOnRefresh(itemsRef.current, list, {
          adoptFreshOrder,
          tab,
          recScope,
        });
        if (adoptFreshOrder) {
          adoptFreshOrderRef.current = false;
        }
        itemsRef.current = nextItems;
        setItems(nextItems);
        setSelectedId((prev) => resolveSelectedIdAfterRefresh(prev, nextItems));
        // When today's recommended feed is empty (e.g. before scheduled sync), probe the last 7 days
        // so the user never hits a dead-end blank screen while unread articles exist.
        if (shouldProbeFallbackDates({ listLength: list.length, tab, recScope, query })) {
          const candidates = [1, 2, 3, 4, 5, 6, 7].map((d) => shiftLocalDate(feedDate, -d));
          void Promise.all(
            candidates.map((d) =>
              listFeed({ tab: "recommended", date: d, query: null, limit: 1 })
                .then((rows) => (rows.length > 0 ? d : null))
                .catch(() => null)
            )
          ).then((found) => {
            if (cancelled) return;
            const latest = found.find((d): d is string => d !== null) ?? null;
            setLatestAvailableDate(latest);
            if (
              latest &&
              !autoFallbackDoneRef.current &&
              feedDate === getTodayLocalDate() &&
              onChangeFeedDateRef.current
            ) {
              autoFallbackDoneRef.current = true;
              onAutoFallbackRef.current(feedDate, latest);
            }
          });
        } else {
          setLatestAvailableDate(null);
        }
      })
      .catch((err) => { if (!cancelled) setError(String(err)); })
      .finally(() => { if (!cancelled) setLoading(false); });
    return () => { cancelled = true; };
  }, [feedDate, tab, recScope, query, limit, refreshToken, retry, reopenSeq]);

  // Keep existing items in their current reading order; update states in place and append any new items.
  const handlePoolOrder = useCallback(
    (poolOrder: FeedItemDto_Serialize[], _anchorItemId: string) => {
      const appendNew = shouldAppendNewFromPoolOrder({ tab, recScope, query });
      setItems((prev) =>
        mergeFeedListPreservingOrder(prev, poolOrder as unknown as FeedItem[], {
          pruneMissing: false,
          appendNew,
        })
      );
    },
    [tab, recScope, query]
  );

  const handleBlocked = useCallback(() => {
    adoptFreshOrderRef.current = true;
    setRetry((n) => n + 1);
  }, []);

  useEffect(() => {
    if (!focusRequest || loading) return;
    const targetId = focusRequest.item_id;
    const reqSeq = focusRequest.seq;
    if (items.some((i) => i.id === targetId)) {
      setExplicitId(targetId);
      setSelectedId(targetId);
      onConsumeFocusRequestRef.current?.(reqSeq);
      return;
    }
    let cancelled = false;
    getFeedItemDetail({ item_id: targetId })
      .then((detail) => {
        if (cancelled) return;
        setItems((prev) =>
          prev.some((i) => i.id === detail.id) ? prev : [detail, ...prev]
        );
        setExplicitId(detail.id);
        setSelectedId(detail.id);
        onConsumeFocusRequestRef.current?.(reqSeq);
      })
      .catch(() => {
        if (!cancelled) onConsumeFocusRequestRef.current?.(reqSeq);
      });
    return () => {
      cancelled = true;
    };
  }, [focusRequest, loading, items]);

  const profileCounts = useMemo(() => {
    const counts = new Map<string, number>();
    for (const item of items) {
      const key = item.profile_id || "__uncategorized__";
      counts.set(key, (counts.get(key) ?? 0) + 1);
    }
    return Array.from(counts.entries()).sort((a, b) => {
      if (a[0] === "__uncategorized__") return 1;
      if (b[0] === "__uncategorized__") return -1;
      return b[1] - a[1];
    });
  }, [items]);

  useEffect(() => {
    if (profileFilter !== "all" && !profileCounts.some(([id]) => id === profileFilter)) {
      setProfileFilter("all");
    }
  }, [profileFilter, profileCounts]);

  const displayItems = useMemo(() => {
    if (tab === "recommended" || profileFilter === "all") return items;
    if (profileFilter === "__uncategorized__") {
      return items.filter((item) => !item.profile_id);
    }
    return items.filter((item) => item.profile_id === profileFilter);
  }, [tab, items, profileFilter]);

  const select = (id: string) => {
    setExplicitId(id);
    setSelectedId(id);
    setItems((prev) =>
      prev.map((row) =>
        row.id === id && row.read_state === "unread" ? { ...row, read_state: "read" } : row
      )
    );
  };
  const listRef = useListNavigation(displayItems, selectedId, select);

  const handleMarkAllVisibleRead = useCallback(() => {
    const unreadIds = displayItems.filter((i) => i.read_state === "unread").map((i) => i.id);
    if (unreadIds.length === 0) return;
    setItems((prev) =>
      prev.map((row) =>
        unreadIds.includes(row.id) ? { ...row, read_state: "read" } : row
      )
    );
    void runInChunks(unreadIds, MARK_ALL_READ_CONCURRENCY, (itemId) =>
      submitFeedback({ item_id: itemId, action: "click" })
    ).finally(() => {
      onRefreshStatus?.();
    });
    onNotify(t("feed.notify.markedRead", { count: unreadIds.length }));
  }, [displayItems, onNotify, onRefreshStatus, t]);

  const handleNextUnread = useCallback(() => {
    if (displayItems.length === 0) return;
    const currentIdx = displayItems.findIndex((i) => i.id === selectedId);
    for (let offset = 1; offset <= displayItems.length; offset += 1) {
      const candidate = displayItems[(Math.max(0, currentIdx) + offset) % displayItems.length];
      if (candidate && candidate.read_state === "unread") {
        setExplicitId(candidate.id);
        setSelectedId(candidate.id);
        setItems((prev) =>
          prev.map((row) =>
            row.id === candidate.id && row.read_state === "unread"
              ? { ...row, read_state: "read" }
              : row
          )
        );
        return;
      }
    }
    onNotify(t("feed.notify.allRead"));
  }, [displayItems, selectedId, onNotify, t]);

  const handleQuickBlockSource = useCallback(
    (item: FeedItem) => {
      const sourceId = item.source_id.trim();
      if (!sourceId) return;
      const label = item.source_title || item.author || sourceId;
      void addBlockRule({ kind: "source", value: sourceId, label })
        .then((rule) => {
          onNotify(t("feed.notify.sourceBlocked", { label }), {
            actionLabel: t("feed.notify.undo"),
            onAction: () => {
              void removeBlockRule(rule.id)
                .then(() => {
                  adoptFreshOrderRef.current = true;
                  setRetry((n) => n + 1);
                  onRefreshStatus?.();
                  onNotify(t("feed.notify.sourceRestored", { label }));
                })
                .catch((e) =>
                  onNotify(
                    t("feed.notify.unblockFailed", {
                      error: localizeBackendMessage(e instanceof Error ? e.message : String(e), t),
                    }),
                    true
                  )
                );
            },
          });
          adoptFreshOrderRef.current = true;
          setRetry((n) => n + 1);
          onRefreshStatus?.();
        })
        .catch((err) =>
          onNotify(
            t("feed.notify.blockFailed", {
              error: localizeBackendMessage(err instanceof Error ? err.message : String(err), t),
            }),
            true
          )
        );
    },
    [onNotify, onRefreshStatus, t]
  );

  // Monitor recommended list rows for continuous >=1s viewport exposure (deduped daily per item).
  useEffect(() => {
    if (tab !== "recommended" || !listRef.current || typeof IntersectionObserver === "undefined") {
      return;
    }
    const tracker = exposureTrackerRef.current;
    if (!tracker) return;
    const observer = new IntersectionObserver(
      (entries) => {
        for (const entry of entries) {
          const itemEl = entry.target as HTMLElement;
          const itemId = itemEl.dataset.itemId;
          if (!itemId) continue;
          const itemDate = resolveItemFeedDate(itemEl.dataset.feedDate, feedDate);
          tracker.setVisible(itemDate, itemId, entry.isIntersecting && entry.intersectionRatio >= 0.5);
        }
      },
      { root: listRef.current, threshold: [0.5] }
    );
    for (const item of displayItems) {
      const el = rowRefs.current.get(item.id);
      if (el) observer.observe(el);
    }
    return () => {
      observer.disconnect();
      tracker.dispose();
    };
  }, [tab, feedDate, displayItems, listRef]);

  const selected = displayItems.find((item) => item.id === selectedId);
  const unreadInList = items.filter((i) => i.read_state === "unread").length;
  const allUnreadCount = isAllUnreadScope
    ? unreadInList
    : (status?.unread_feed_count ?? 0);
  const isFirstRunEmpty = Boolean(status && !status.interests_ready && items.length === 0);
  const empty = query ? t("feed.empty.query")
    : isAllUnreadScope ? t("feed.empty.allUnreadDone")
    : tab === "active_search" ? t("feed.empty.activeSearch")
    : t("feed.empty.default");

  return (
    <div className="flex min-h-0 flex-1 overflow-hidden">
      {/* Compact daily feed list (hidden in Zen Focus Mode, resizable via SplitHandle) */}
      {!zenMode && (
      <>
      <div
        ref={listRef}
        aria-busy={loading}
        role="listbox"
        aria-label={t("feed.list.ariaLabel")}
        className="daily-list scroll-region shrink-0"
        style={{
          width: `${listWidth}px`,
          backgroundColor: "var(--bg-canvas)",
        }}
      >
        {tab === "recommended" ? (
          <div
            className="sticky top-0 z-10 flex items-center justify-between gap-1 border-b px-2.5 py-1.5 text-[11px]"
            style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-surface)" }}
          >
            <div className="flex min-w-0 flex-1 items-center gap-1">
              <button
                type="button"
                aria-pressed={recScope === "today"}
                onClick={() => onChangeRecScope("today")}
                className="shrink-0 whitespace-nowrap rounded-[4px] px-2 py-0.5 font-medium transition-colors"
                style={{
                  backgroundColor:
                    recScope === "today" ? "var(--accent-soft)" : "transparent",
                  color: recScope === "today" ? "var(--accent)" : "var(--ink-muted)",
                }}
              >
                {t("feed.recScope.today")}
              </button>
              <button
                type="button"
                aria-pressed={recScope === "all_unread"}
                onClick={() => onChangeRecScope("all_unread")}
                className="shrink-0 whitespace-nowrap rounded-[4px] px-2 py-0.5 font-medium tabular-nums transition-colors"
                style={{
                  backgroundColor:
                    recScope === "all_unread" ? "var(--accent-soft)" : "transparent",
                  color: recScope === "all_unread" ? "var(--accent)" : "var(--ink-muted)",
                }}
              >
                {t("feed.recScope.allUnread")}
                {allUnreadCount > 0 ? ` (${formatNumber(allUnreadCount)})` : ""}
              </button>
            </div>
            {unreadInList > 0 && (
              <button
                type="button"
                onClick={handleMarkAllVisibleRead}
                title={t("feed.list.markAllReadTitle")}
                className="btn-base btn-ghost btn-sm shrink-0 px-1.5 text-[11px]"
              >
                <CheckCheck size={12} />
                <span>{t("feed.list.markAllRead")}</span>
              </button>
            )}
          </div>
        ) : (
          (profileCounts.length >= 2 || unreadInList > 0) && (
            <div
              className="sticky top-0 z-10 flex items-center justify-between gap-1 border-b px-2.5 py-1.5 text-[11px]"
              style={{ borderColor: "var(--border)", backgroundColor: "var(--bg-surface)" }}
            >
              <div
                className="scroll-region-x no-scrollbar flex min-w-0 flex-1 flex-nowrap items-center gap-1 pr-3"
                style={{
                  maskImage: "linear-gradient(to right, black 88%, transparent 100%)",
                  WebkitMaskImage: "linear-gradient(to right, black 88%, transparent 100%)",
                }}
              >
                {profileCounts.length >= 2 ? (
                  <>
                    <button
                      type="button"
                      onClick={() => setProfileFilter("all")}
                      className="shrink-0 whitespace-nowrap rounded-[4px] px-2 py-0.5 font-medium transition-colors"
                      style={{
                        backgroundColor:
                          profileFilter === "all" ? "var(--accent-soft)" : "transparent",
                        color: profileFilter === "all" ? "var(--accent)" : "var(--ink-muted)",
                      }}
                    >
                      {t("feed.profileFilter.all", { count: formatNumber(items.length) })}
                    </button>
                    {profileCounts.map(([pid, count]) => {
                      const active = profileFilter === pid;
                      const label =
                        pid === "__uncategorized__" ? t("feed.profileFilter.other") : (profileNames[pid] ?? pid);
                      return (
                        <button
                          key={pid}
                          type="button"
                          onClick={() => setProfileFilter(active ? "all" : pid)}
                          className="shrink-0 whitespace-nowrap rounded-[4px] px-2 py-0.5 font-medium transition-colors"
                          style={{
                            backgroundColor: active ? "var(--accent-soft)" : "transparent",
                            color: active ? "var(--accent)" : "var(--ink-muted)",
                          }}
                        >
                          {label} ({formatNumber(count)})
                        </button>
                      );
                    })}
                  </>
                ) : (
                  <span className="px-1 tabular-nums" style={{ color: "var(--ink-muted)" }}>
                    {t("feed.list.stats", {
                      total: formatNumber(displayItems.length),
                      unread: formatNumber(unreadInList),
                    })}
                  </span>
                )}
              </div>
              {unreadInList > 0 && (
                <button
                  type="button"
                  onClick={handleMarkAllVisibleRead}
                  title={t("feed.list.markAllReadTitle")}
                  className="btn-base btn-ghost btn-sm shrink-0 px-1.5 text-[11px]"
                >
                  <CheckCheck size={12} />
                  <span>{t("feed.list.markAllRead")}</span>
                </button>
              )}
            </div>
          )
        )}
        {error && (
          <div role="alert" className="break-all p-3">
            {localizeBackendMessage(error, t)}
            <button className="btn-base btn-secondary" onClick={() => setRetry((n) => n + 1)}>{t("common.retry")}</button>
          </div>
        )}
        {loading && displayItems.length === 0 ? (
          <div className="p-4 text-[12px]" style={{ color: "var(--ink-muted)" }}>
            {isAllUnreadScope
              ? t("feed.list.loadingAllUnread")
              : t("feed.list.loadingDate", { date: feedDate })}
          </div>
        ) : displayItems.length === 0 ? (
          isAllUnreadScope ? (
            <div className="space-y-2.5 p-4 text-[12px] leading-relaxed" style={{ color: "var(--ink-muted)" }}>
              <div>
                {query ? t("feed.empty.noMatch") : t("feed.empty.allUnreadDone")}
              </div>
              <div className="flex flex-wrap gap-1.5">
                <button
                  type="button"
                  onClick={() => onChangeRecScope("today")}
                  className="btn-base btn-secondary btn-sm"
                >
                  {t("feed.recScope.today")}
                </button>
                {onTriggerSync && status?.interests_ready && (
                  <button
                    type="button"
                    onClick={onTriggerSync}
                    className="btn-base btn-secondary btn-sm"
                  >
                    <RefreshCw size={11} />
                    <span>{t("feed.empty.syncNow")}</span>
                  </button>
                )}
              </div>
            </div>
          ) : (
            <div className="space-y-2.5 p-4 text-[12px] leading-relaxed" style={{ color: "var(--ink-muted)" }}>
              <div>
                {query
                  ? t("feed.empty.noMatch")
                  : t("feed.empty.dateNoItems", { date: feedDate })}
              </div>
              <div className="flex flex-wrap gap-1.5">
                {latestAvailableDate && onChangeFeedDate && (
                  <button
                    type="button"
                    onClick={() => onChangeFeedDate(latestAvailableDate)}
                    className="btn-base btn-primary btn-sm"
                  >
                    <span>{t("feed.empty.viewDate", { date: latestAvailableDate })}</span>
                    <ArrowRight size={11} />
                  </button>
                )}
                {tab !== "all" && (
                  <button
                    type="button"
                    onClick={() => onSwitchTab("all")}
                    className="btn-base btn-secondary btn-sm"
                  >
                    {t("feed.empty.viewAllRss")}
                  </button>
                )}
                {onTriggerSync && status?.interests_ready && (
                  <button
                    type="button"
                    onClick={onTriggerSync}
                    className="btn-base btn-secondary btn-sm"
                  >
                    <RefreshCw size={11} />
                    <span>{t("feed.empty.syncNow")}</span>
                  </button>
                )}
              </div>
              {unreadInList === 0 && !query && status && status.unread_feed_count > 0 && !latestAvailableDate && (
                <div className="text-[11px]" style={{ color: "var(--ink-muted)" }}>
                  {t("feed.empty.olderUnreadHint", { count: status.unread_feed_count })}
                </div>
              )}
            </div>
          )
        ) : (
          displayItems.map((item) => {
            const selected = item.id === selectedId;
            const isUnread = item.read_state === "unread";
            const isDimmed =
              item.read_state === "dislike" || item.read_state === "not_interested";
            const rawFeedbackMeta = formatFeedbackLabel(item.read_state);
            const feedbackLabelKey = FEEDBACK_LABEL_KEYS[item.read_state];
            const feedbackMeta =
              rawFeedbackMeta && feedbackLabelKey
                ? { tone: rawFeedbackMeta.tone, text: t(feedbackLabelKey) }
                : rawFeedbackMeta;
            const isCompactTab = tab === "recommended" || tab === "active_search";
            const isRss = item.platform.toLowerCase() === "rss";
            const rawSourceLabel = formatWidgetItemSourceTitle(
              item.platform,
              item.source_title,
              item.author,
              t
            );
            const sourceLabel = rawSourceLabel.replace(/^Twitter \/ X\s*·\s*/, "X · ");
            const profileName = item.profile_id
              ? (profileNames[item.profile_id] ?? item.profile_id)
              : null;
            const relatedCount = item.cluster_related?.length ?? 0;
            const rankScorePct = Math.round((item.rank_score ?? 0) * 100);
            const infoGainPct = itemInfoGainPercent(item);
            return (
              <button
                key={item.id}
                ref={(el) => {
                  if (el) rowRefs.current.set(item.id, el);
                  else rowRefs.current.delete(item.id);
                }}
                data-item-id={item.id}
                data-feed-date={resolveItemFeedDate(item.feed_date, feedDate)}
                type="button"
                role="option"
                aria-selected={selected}
                tabIndex={selected ? 0 : -1}
                onClick={() => select(item.id)}
                onContextMenu={(e) => {
                  e.preventDefault();
                  e.stopPropagation();
                  setContextMenu({
                    x: e.clientX,
                    y: e.clientY,
                    canonicalUrl: item.canonical_url,
                    onAskAi: () => onAskPiWithFeed(item),
                    onSendToStudio: onTransferFeedToStudio
                      ? () => onTransferFeedToStudio(item)
                      : undefined,
                    onBlockSource: item.source_id.trim()
                      ? () => handleQuickBlockSource(item)
                      : undefined,
                    blockSourceLabel: sourceLabel,
                    target: {
                      title: item.translated_title || item.title,
                      request: {
                        item_id: item.id,
                        canonical_url: item.canonical_url,
                        platform: item.platform,
                        is_bookmark: item.is_bookmark,
                        feed_date: resolveItemFeedDate(item.feed_date, feedDate),
                      },
                    },
                  });
                }}
                className="list-row block w-full border-b px-4 py-3 text-left"
                style={{
                  borderColor: "var(--border)",
                  opacity: isDimmed ? 0.56 : 1,
                }}
              >
                {isCompactTab ? (
                  <>
                    <div className="flex items-start gap-1.5">
                      {isUnread && (
                        <span
                          className="mt-[6.5px] h-1.5 w-1.5 shrink-0 rounded-full"
                          style={{ backgroundColor: "var(--accent)" }}
                          aria-label={t("feed.item.unread")}
                        />
                      )}
                      <div
                        className="line-clamp-2 text-[14px] leading-snug"
                        style={{
                          fontWeight: isUnread ? 600 : 400,
                          color: isUnread ? "var(--ink)" : "var(--ink-secondary)",
                        }}
                      >
                        {item.translated_title || item.title}
                      </div>
                    </div>

                    <div className="mt-1 flex items-center justify-between gap-2 text-[11px] tabular-nums">
                      <span
                        className="flex min-w-0 items-center gap-1 font-medium"
                        style={{ color: "var(--ink-secondary)" }}
                        title={rawSourceLabel}
                      >
                        <span className="truncate">{sourceLabel}</span>
                        {profileName && (
                          <span
                            className="shrink-0 font-normal"
                            style={{ color: "var(--ink-muted)" }}
                          >
                            · {profileName}
                          </span>
                        )}
                        {isRss ? (
                          <SourceKindIcon kind="rss" />
                        ) : !item.is_bookmark ? (
                          <SourceKindIcon kind="search" />
                        ) : null}
                        {tab === "active_search" && item.in_pool && (
                          <span
                            className="ml-0.5 shrink-0 rounded px-1 py-0.5 text-[10px]"
                            style={{
                              backgroundColor: "var(--accent-soft)",
                              color: "var(--accent)",
                            }}
                          >
                            {t("feed.item.recommendedBadge")}
                          </span>
                        )}
                        {relatedCount > 0 && (
                          <span
                            className="ml-0.5 shrink-0 rounded px-1 py-0.5 text-[10px]"
                            style={{
                              backgroundColor: "var(--bg-subtle)",
                              color: "var(--ink-secondary)",
                            }}
                          >
                            {t("feed.item.relatedCount", { count: relatedCount })}
                          </span>
                        )}
                        {item.bookmarked_in_app && (
                          <Bookmark
                            size={10}
                            className="ml-0.5 shrink-0"
                            style={{ color: "var(--accent)" }}
                            aria-label={t("feed.item.bookmarked")}
                          />
                        )}
                        {feedbackMeta && (
                          <span
                            className="ml-0.5 shrink-0"
                            style={{ color: feedbackToneColor(feedbackMeta.tone) }}
                          >
                            {feedbackMeta.text}
                          </span>
                        )}
                      </span>
                      <span
                        className="shrink-0"
                        style={{ color: "var(--ink-muted)" }}
                        title={t("feed.item.scoreTooltip")}
                      >
                        {t("feed.item.scoreSummary", {
                          rank: formatNumber(rankScorePct),
                          gain: formatNumber(infoGainPct),
                          age: formatFeedAge(item.published_at, t),
                        })}
                      </span>
                    </div>
                  </>
                ) : (
                  <>
                    <div className="mb-1 flex items-center justify-between gap-2 text-[11px] tabular-nums">
                      <span
                        className="flex items-center gap-1.5 font-medium"
                        style={{ color: "var(--ink-secondary)" }}
                      >
                        {isUnread && (
                          <span
                            className="h-1.5 w-1.5 shrink-0 rounded-full"
                            style={{ backgroundColor: "var(--accent)" }}
                            aria-label={t("feed.item.unread")}
                          />
                        )}
                        <span className="uppercase">{item.platform}</span>
                        {item.platform !== "rss" && !item.is_bookmark && (
                          <span
                            className="rounded px-1 py-0.5 text-[10px]"
                            style={{
                              backgroundColor: "var(--accent-soft)",
                              color: "var(--accent)",
                            }}
                          >
                            {t("shell.translationTier.active_search")}
                          </span>
                        )}
                        {relatedCount > 0 && (
                          <span
                            className="rounded px-1 py-0.5 text-[10px]"
                            style={{
                              backgroundColor: "var(--bg-subtle)",
                              color: "var(--ink-secondary)",
                            }}
                          >
                            {t("feed.item.relatedCount", { count: relatedCount })}
                          </span>
                        )}
                        {item.bookmarked_in_app && (
                          <Bookmark
                            size={10}
                            style={{ color: "var(--accent)" }}
                            aria-label={t("feed.item.bookmarked")}
                          />
                        )}
                        {feedbackMeta && (
                          <span style={{ color: feedbackToneColor(feedbackMeta.tone) }}>
                            {feedbackMeta.text}
                          </span>
                        )}
                      </span>
                      <span
                        style={{ color: "var(--ink-muted)" }}
                        title={t("feed.item.scoreTooltip")}
                      >
                        {t("feed.item.scoreSummary", {
                          rank: formatNumber(rankScorePct),
                          gain: formatNumber(infoGainPct),
                          age: formatFeedAge(item.published_at, t),
                        })}
                      </span>
                    </div>

                    <div
                      className={`${
                        item.recommend_reason || item.summary_md ? "mb-1 " : ""
                      }line-clamp-2 text-[14px] leading-snug`}
                      style={{
                        fontWeight: isUnread ? 600 : 400,
                        color: isUnread ? "var(--ink)" : "var(--ink-secondary)",
                      }}
                    >
                      {item.translated_title || item.title}
                    </div>

                    {item.recommend_reason && (
                      <div
                        className="mb-1 line-clamp-1 text-[12px]"
                        style={{ color: "var(--accent)" }}
                      >
                        {item.recommend_reason}
                      </div>
                    )}

                    {item.summary_md && (
                      <div
                        className="line-clamp-1 text-[12px] leading-relaxed"
                        style={{ color: "var(--ink-secondary)" }}
                      >
                        {item.summary_md
                          .replace(/\*\*|`|^#+\s*/g, "")
                          .replace(/\[([^\]]+)\]\([^)]+\)/g, "$1")}
                      </div>
                    )}
                  </>
                )}
              </button>
            );
          })
        )}
        {!loading && displayItems.length >= limit && (
          <div className="p-3 text-center">
            <button
              type="button"
              onClick={() => setLimit((prev) => prev + FEED_PAGE_SIZE)}
              className="btn-base btn-secondary btn-sm"
            >
              {t("feed.list.loadMore", { count: displayItems.length })}
            </button>
          </div>
        )}
      </div>
      <SplitHandle
        onDragDelta={adjustListWidth}
        onReset={resetListWidth}
        ariaLabel={t("feed.splitHandleAria")}
      />
      </>
      )}

      {isFirstRunEmpty && !selected ? (
        <div
          className="scroll-region flex min-w-0 flex-1 items-center justify-center p-8"
          style={{ backgroundColor: "var(--bg-surface)" }}
        >
          <div className="w-full max-w-[540px] space-y-5">
            <div className="space-y-1.5">
              <div className="flex items-center gap-2">
                <Sparkles size={18} style={{ color: "var(--accent)" }} />
                <h2 className="text-[17px] font-semibold tracking-tight">
                  {t("feed.onboarding.title")}
                </h2>
              </div>
              <p className="text-[13px] leading-relaxed" style={{ color: "var(--ink-secondary)" }}>
                {t("feed.onboarding.subtitle")}
              </p>
            </div>

            <div className="space-y-2.5">
              {[
                {
                  done: Boolean((status?.corpus_count ?? 0) > 0 || status?.interests_ready),
                  step: t("feed.onboarding.step1.title"),
                  desc: t("feed.onboarding.step1.desc"),
                  cta: t("feed.onboarding.step1.cta"),
                  section: "corpus" as SettingsSection,
                },
                {
                  done: Boolean(status?.diting_running || status?.chrome_bridge_connected),
                  step: t("feed.onboarding.step2.title"),
                  desc: t("feed.onboarding.step2.desc"),
                  cta: t("feed.onboarding.step2.cta"),
                  section: "sources" as SettingsSection,
                },
                {
                  done: Boolean(status?.interests_ready),
                  step: t("feed.onboarding.step3.title"),
                  desc: t("feed.onboarding.step3.desc"),
                  cta: t("feed.onboarding.step3.cta"),
                  section: "models" as SettingsSection,
                },
              ].map((row) => (
                <div
                  key={row.section}
                  className="flex items-center justify-between gap-3 rounded-[6px] border px-3.5 py-3"
                  style={{
                    borderColor: "var(--border)",
                    backgroundColor: "var(--bg-canvas)",
                  }}
                >
                  <div className="flex min-w-0 items-start gap-2.5">
                    {row.done ? (
                      <CheckCircle2
                        size={16}
                        className="mt-0.5 shrink-0"
                        style={{ color: "var(--success)" }}
                      />
                    ) : (
                      <Circle
                        size={16}
                        className="mt-0.5 shrink-0"
                        style={{ color: "var(--ink-muted)" }}
                      />
                    )}
                    <div className="min-w-0">
                      <div className="text-[13px] font-semibold" style={{ color: "var(--ink)" }}>
                        {row.step}
                      </div>
                      <div
                        className="mt-0.5 text-[12px] leading-snug"
                        style={{ color: "var(--ink-secondary)" }}
                      >
                        {row.desc}
                      </div>
                    </div>
                  </div>
                  {onJumpSettings && (
                    <button
                      type="button"
                      onClick={() => onJumpSettings(row.section)}
                      className="btn-base btn-secondary btn-sm shrink-0"
                    >
                      <span>{row.cta}</span>
                      <ArrowRight size={11} />
                    </button>
                  )}
                </div>
              ))}
            </div>
          </div>
        </div>
      ) : (
        <FeedReader
          selection={selected}
          setRows={setItems}
          loading={loading}
          refreshToken={refreshToken}
          markRead={explicitId === selectedId}
          zenMode={zenMode}
          onToggleZenMode={() => setZenMode((prev) => !prev)}
          onPoolOrder={handlePoolOrder}
          onBlocked={handleBlocked}
          onRefreshStatus={onRefreshStatus}
          onNotify={onNotify}
          onAskPiWithFeed={onAskPiWithFeed}
          onTransferToStudio={onTransferFeedToStudio}
          onNextUnread={handleNextUnread}
          onOpenFilterLog={(targetItem) =>
            setLogTarget({
              title: targetItem.translated_title || targetItem.title,
              request: {
                item_id: targetItem.id,
                canonical_url: targetItem.canonical_url,
                platform: targetItem.platform,
                is_bookmark: targetItem.is_bookmark,
                feed_date: resolveItemFeedDate(targetItem.feed_date, feedDate),
              },
            })
          }
          emptyText={error ? t("feed.loadFailed") : empty}
        />
      )}

      <ItemFilterContextMenu
        menu={contextMenu}
        onClose={() => setContextMenu(null)}
        onViewLog={(t) => {
          setContextMenu(null);
          setLogTarget(t);
        }}
      />

      {logTarget && (
        <FilterLogModal
          target={logTarget}
          onClose={() => setLogTarget(null)}
          onNotify={onNotify}
        />
      )}
    </div>
  );
}
