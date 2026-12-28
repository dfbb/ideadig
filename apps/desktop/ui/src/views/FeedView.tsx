import { lazy, memo, Suspense, useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  ArrowRight,
  Bookmark,
  CheckCheck,
  CheckCircle2,
  Circle,
  Filter,
  RefreshCw,
  Rss,
  Search,
  Sparkles,
  X,
} from "lucide-react";
import type { NotifyFn } from "../App";
import { formatAge } from "../components/FeedDetailPane";
import { FeedReader } from "../components/FeedReader";
import { SplitHandle, useResizableWidth } from "../components/SplitHandle";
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
import type { FeedItemDto_Serialize } from "../lib/bindings";
import { useContentProfileNames } from "../lib/contentProfiles";
import { formatWidgetItemSourceTitle } from "../lib/desktopShell";
import { ignoreReaderKey, useListNavigation } from "../lib/useListNavigation";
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
  id: Exclude<FeedTabFilter, "bookmarks" | "unread">;
  label: string;
}> = [
  { id: "recommended", label: "推荐" },
  { id: "all", label: "全部 RSS" },
  { id: "high_gain", label: "高增量" },
  { id: "active_search", label: "主动搜索" },
];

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
  const label = kind === "rss" ? "RSS" : "主动搜索";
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
  const [tab, setTab] = useState<FeedTabFilter>("recommended");
  const [query, setQuery] = useState("");
  const [unreadOnly, setUnreadOnly] = useState(false);
  const [searchResetKey, setSearchResetKey] = useState(0);
  const [autoFallbackNotice, setAutoFallbackNotice] = useState<{
    fromDate: string;
    toDate: string;
  } | null>(null);
  const autoFallbackDoneRef = useRef(false);
  const appliedFocusSeqRef = useRef(0);

  // 'u' shortcut toggles unread-only filter on daily tabs
  useEffect(() => {
    if (!isActive || tab === "bookmarks" || tab === "all") return;
    const onKey = (e: KeyboardEvent) => {
      if (ignoreReaderKey(e) || e.repeat) return;
      if (e.key.toLowerCase() === "u") {
        e.preventDefault();
        setUnreadOnly((prev) => !prev);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [isActive, tab]);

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
        aria-label="阅读流筛选"
        className="chrome flex shrink-0 flex-wrap items-center justify-between gap-2 border-b px-4 py-2"
        style={{
          backgroundColor: "var(--bg-surface)",
          borderColor: "var(--border)",
        }}
      >
        <div className="flex items-center gap-2">
          <div className="segmented" role="tablist" aria-label="每日信息流视图切换">
            {DAILY_FEED_TABS.map((t) => (
              <button
                key={t.id}
                type="button"
                role="tab"
                aria-selected={tab === t.id}
                onClick={() => setTab(t.id)}
                className="segmented-item"
              >
                {t.label}
              </button>
            ))}
          </div>

          <span
            className="h-4 w-px"
            style={{ backgroundColor: "var(--border-strong)" }}
            aria-hidden="true"
          />

          <button
            type="button"
            aria-pressed={tab === "bookmarks"}
            onClick={() => setTab("bookmarks")}
            className={`btn-base text-[12px] ${tab === "bookmarks" ? "btn-primary" : "btn-secondary"}`}
          >
            <Bookmark size={12} />
            <span>外部收藏</span>
          </button>

          {tab !== "bookmarks" && tab !== "all" && (
            <button
              type="button"
              aria-pressed={unreadOnly}
              onClick={() => setUnreadOnly((prev) => !prev)}
              title="只显示尚未阅读的文章 (快捷键 U)"
              className={`btn-base btn-sm text-[12px] ${unreadOnly ? "btn-primary" : "btn-secondary"}`}
            >
              <Filter size={11} />
              <span>仅未读</span>
              <kbd
                className="kbd-hint"
                style={
                  unreadOnly
                    ? {
                        backgroundColor: "rgba(255,255,255,0.2)",
                        borderColor: "transparent",
                        color: "inherit",
                      }
                    : undefined
                }
              >
                U
              </kbd>
            </button>
          )}
        </div>

        <div className="w-[232px]">
          <SearchField
            key={searchResetKey}
            label={
              tab === "bookmarks"
                ? "搜索收藏"
                : tab === "all"
                  ? "搜索当日 RSS"
                  : tab === "active_search"
                    ? "搜索主动搜索结果"
                    : "搜索标题、摘要或正文"
            }
            onSearch={setQuery}
          />
        </div>
      </div>

      {autoFallbackNotice && tab === "recommended" && (
        <div
          className="chrome flex shrink-0 items-center justify-between gap-2 border-b px-4 py-1 text-[11.5px]"
          style={{
            backgroundColor: "var(--accent-soft)",
            borderColor: "var(--border)",
            color: "var(--ink-secondary)",
          }}
        >
          <span className="truncate">
            今日（{autoFallbackNotice.fromDate}）暂未产生推荐，已自动展示最近更新的{" "}
            <strong className="tabular-nums" style={{ color: "var(--ink)" }}>
              {autoFallbackNotice.toDate}
            </strong>
          </span>
          <button
            type="button"
            onClick={() => setAutoFallbackNotice(null)}
            className="btn-base btn-ghost btn-sm px-1"
            aria-label="关闭提示"
          >
            <X size={12} />
          </button>
        </div>
      )}

      {/* Main content */}
      <Suspense fallback={<div role="status" className="p-4">正在打开目录…</div>}>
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
            query={query}
            unreadOnly={unreadOnly}
            onClearUnreadOnly={() => setUnreadOnly(false)}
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
  query: string;
  unreadOnly: boolean;
  onClearUnreadOnly: () => void;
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
  query,
  unreadOnly,
  onClearUnreadOnly,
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
  const profileNames = useContentProfileNames();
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

  useEffect(() => {
    setLimit(FEED_PAGE_SIZE);
    setProfileFilter("all");
    adoptFreshOrderRef.current = true;
  }, [feedDate, tab]);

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
  }, [feedDate, tab]);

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
    const scopeKey = `${feedDate}\0${tab}\0${query}`;
    const blockingLoad = shouldShowBlockingListLoading(loadedScopeKeyRef.current, scopeKey);
    if (blockingLoad) {
      setLoading(true);
    }
    setError("");
    listFeed({
      tab,
      date: feedDate,
      query: query || null,
      limit,
    })
      .then((list) => {
        if (cancelled) return;
        loadedScopeKeyRef.current = scopeKey;
        const adoptFreshOrder = tab !== "recommended" || adoptFreshOrderRef.current;
        if (adoptFreshOrder) {
          adoptFreshOrderRef.current = false;
          setItems(list);
        } else {
          setItems((prev) =>
            mergeFeedListPreservingOrder(prev, list, { pruneMissing: true, appendNew: true })
          );
        }
        setSelectedId((prev) =>
          prev && list.some((i) => i.id === prev) ? prev : list[0]?.id ?? null
        );
        // When today's recommended feed is empty (e.g. before scheduled sync), probe the last 7 days
        // so the user never hits a dead-end blank screen while unread articles exist.
        if (list.length === 0 && tab === "recommended" && !query.trim()) {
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
  }, [feedDate, tab, query, limit, refreshToken, retry, reopenSeq]);

  // Keep existing items in their current reading order; update states in place and append any new items.
  const handlePoolOrder = useCallback(
    (poolOrder: FeedItemDto_Serialize[], _anchorItemId: string) => {
      const appendNew = tab === "recommended" && query.trim().length === 0;
      setItems((prev) =>
        mergeFeedListPreservingOrder(prev, poolOrder as unknown as FeedItem[], {
          pruneMissing: false,
          appendNew,
        })
      );
    },
    [tab, query]
  );

  const handleBlocked = useCallback(() => {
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

  const unreadBaseItems = useMemo(() => {
    if (!unreadOnly) return items;
    return items.filter((item) => item.read_state === "unread" || item.id === selectedId);
  }, [items, unreadOnly, selectedId]);

  const profileCounts = useMemo(() => {
    const counts = new Map<string, number>();
    for (const item of unreadBaseItems) {
      const key = item.profile_id || "__uncategorized__";
      counts.set(key, (counts.get(key) ?? 0) + 1);
    }
    return Array.from(counts.entries()).sort((a, b) => {
      if (a[0] === "__uncategorized__") return 1;
      if (b[0] === "__uncategorized__") return -1;
      return b[1] - a[1];
    });
  }, [unreadBaseItems]);

  useEffect(() => {
    if (profileFilter !== "all" && !profileCounts.some(([id]) => id === profileFilter)) {
      setProfileFilter("all");
    }
  }, [profileFilter, profileCounts]);

  const displayItems = useMemo(() => {
    if (profileFilter === "all") return unreadBaseItems;
    if (profileFilter === "__uncategorized__") {
      return unreadBaseItems.filter((item) => !item.profile_id);
    }
    return unreadBaseItems.filter((item) => item.profile_id === profileFilter);
  }, [unreadBaseItems, profileFilter]);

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
    void Promise.all(
      unreadIds.map((itemId) => submitFeedback({ item_id: itemId, action: "click" }).catch(() => null))
    ).finally(() => {
      onRefreshStatus?.();
    });
    onNotify(`已将当前列表 ${unreadIds.length} 篇文章标为已读`);
  }, [displayItems, onNotify, onRefreshStatus]);

  const handleNextUnread = useCallback(() => {
    if (displayItems.length === 0) return;
    const currentIdx = displayItems.findIndex((i) => i.id === selectedId);
    for (let offset = 1; offset <= displayItems.length; offset += 1) {
      const candidate = displayItems[(Math.max(0, currentIdx) + offset) % displayItems.length];
      if (candidate && candidate.read_state === "unread") {
        setExplicitId(candidate.id);
        setSelectedId(candidate.id);
        return;
      }
    }
    onNotify("当前列表已全部读完");
  }, [displayItems, selectedId, onNotify]);

  const handleQuickBlockSource = useCallback(
    (item: FeedItem) => {
      const sourceId = item.source_id.trim();
      if (!sourceId) return;
      const label = item.source_title || item.author || sourceId;
      void addBlockRule({ kind: "source", value: sourceId, label })
        .then((rule) => {
          onNotify(`已屏蔽来源：${label}`, {
            actionLabel: "撤销",
            onAction: () => {
              void removeBlockRule(rule.id)
                .then(() => {
                  setRetry((n) => n + 1);
                  onRefreshStatus?.();
                  onNotify(`已恢复来源：${label}`);
                })
                .catch((e) => onNotify(`撤销屏蔽失败：${String(e)}`, true));
            },
          });
          setRetry((n) => n + 1);
          onRefreshStatus?.();
        })
        .catch((err) => onNotify(`屏蔽来源失败：${String(err)}`, true));
    },
    [onNotify, onRefreshStatus]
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
          const itemId = (entry.target as HTMLElement).dataset.itemId;
          if (!itemId) continue;
          tracker.setVisible(feedDate, itemId, entry.isIntersecting && entry.intersectionRatio >= 0.5);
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
  const isFirstRunEmpty = Boolean(status && !status.interests_ready && items.length === 0);
  const empty = query ? "没有匹配的文章，试试更短的关键词。"
    : unreadOnly && items.length > 0 ? "当前日期的推荐已全部阅读完毕！"
    : tab === "active_search" ? "暂无主动搜索结果，可在「设置 → 采集进度」执行 6 平台主动搜索。"
    : tab === "high_gain" ? "当天暂无高增量文章，可切换到推荐或全部 RSS。"
    : "这一天暂无推荐，试试其他日期或立即同步。";

  return (
    <div className="flex min-h-0 flex-1 overflow-hidden">
      {/* Compact daily feed list (hidden in Zen Focus Mode, resizable via SplitHandle) */}
      {!zenMode && (
      <>
      <div
        ref={listRef}
        aria-busy={loading}
        role="listbox"
        aria-label="今日条目列表"
        className="daily-list scroll-region shrink-0"
        style={{
          width: `${listWidth}px`,
          backgroundColor: "var(--bg-canvas)",
        }}
      >
        {(profileCounts.length >= 2 || unreadInList > 0) && (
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
                    全部 ({unreadBaseItems.length})
                  </button>
                  {profileCounts.map(([pid, count]) => {
                    const active = profileFilter === pid;
                    const label =
                      pid === "__uncategorized__" ? "其他" : (profileNames[pid] ?? pid);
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
                        {label} ({count})
                      </button>
                    );
                  })}
                </>
              ) : (
                <span className="px-1 tabular-nums" style={{ color: "var(--ink-muted)" }}>
                  当日 {displayItems.length} 篇 · 未读 {unreadInList}
                </span>
              )}
            </div>
            {unreadInList > 0 && (
              <button
                type="button"
                onClick={handleMarkAllVisibleRead}
                title={`将当前筛选列表中的未读文章全部标为已读`}
                className="btn-base btn-ghost btn-sm shrink-0 px-1.5 text-[11px]"
              >
                <CheckCheck size={12} />
                <span>全读</span>
              </button>
            )}
          </div>
        )}
        {error && (
          <div role="alert" className="break-all p-3">
            {error}
            <button className="btn-base btn-secondary" onClick={() => setRetry((n) => n + 1)}>重试</button>
          </div>
        )}
        {loading && displayItems.length === 0 ? (
          <div className="p-4 text-[12px]" style={{ color: "var(--ink-muted)" }}>
            正在加载 {feedDate} 阅读流…
          </div>
        ) : displayItems.length === 0 ? (
          <div className="space-y-2.5 p-4 text-[12px] leading-relaxed" style={{ color: "var(--ink-muted)" }}>
            <div>
              {query
                ? "未找到匹配项"
                : unreadOnly && items.length > 0
                  ? `${feedDate} · 全部 ${items.length} 篇已读完`
                  : `${feedDate} · 暂无条目`}
            </div>
            <div className="flex flex-wrap gap-1.5">
              {unreadOnly && items.length > 0 && (
                <button
                  type="button"
                  onClick={onClearUnreadOnly}
                  className="btn-base btn-secondary btn-sm"
                >
                  显示全部已读 ({items.length})
                </button>
              )}
              {latestAvailableDate && onChangeFeedDate && (
                <button
                  type="button"
                  onClick={() => onChangeFeedDate(latestAvailableDate)}
                  className="btn-base btn-primary btn-sm"
                >
                  <span>查看 {latestAvailableDate}</span>
                  <ArrowRight size={11} />
                </button>
              )}
              {!unreadOnly && tab !== "all" && (
                <button
                  type="button"
                  onClick={() => onSwitchTab("all")}
                  className="btn-base btn-secondary btn-sm"
                >
                  查看全部 RSS
                </button>
              )}
              {!unreadOnly && onTriggerSync && status?.interests_ready && (
                <button
                  type="button"
                  onClick={onTriggerSync}
                  className="btn-base btn-secondary btn-sm"
                >
                  <RefreshCw size={11} />
                  <span>立即同步</span>
                </button>
              )}
            </div>
            {unreadInList === 0 && !unreadOnly && !query && status && status.unread_feed_count > 0 && !latestAvailableDate && (
              <div className="text-[11px]" style={{ color: "var(--ink-muted)" }}>
                提示：你还有 {status.unread_feed_count} 篇未读内容分布在更早日期，可点击左上角「‹」翻阅。
              </div>
            )}
          </div>
        ) : (
          displayItems.map((item) => {
            const selected = item.id === selectedId;
            const isUnread = item.read_state === "unread";
            const isDimmed =
              item.read_state === "dislike" || item.read_state === "not_interested";
            const feedbackMeta = formatFeedbackLabel(item.read_state);
            const isCompactTab = tab === "recommended" || tab === "active_search";
            const isRss = item.platform.toLowerCase() === "rss";
            const rawSourceLabel = formatWidgetItemSourceTitle(
              item.platform,
              item.source_title,
              item.author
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
                        feed_date: feedDate,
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
                          aria-label="未读"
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
                            推荐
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
                            其他报道 {relatedCount}
                          </span>
                        )}
                        {item.bookmarked_in_app && (
                          <Bookmark
                            size={10}
                            className="ml-0.5 shrink-0"
                            style={{ color: "var(--accent)" }}
                            aria-label="已收藏"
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
                        title="推荐分（0–100 综合分） · 信息增量（0–100 相对知识库的新增价值）"
                      >
                        推荐 {rankScorePct} · 增量 {infoGainPct} · {formatAge(item.published_at)}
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
                            aria-label="未读"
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
                            主动搜索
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
                            其他报道 {relatedCount}
                          </span>
                        )}
                        {item.bookmarked_in_app && (
                          <Bookmark
                            size={10}
                            style={{ color: "var(--accent)" }}
                            aria-label="已收藏"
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
                        title="推荐分（0–100 综合分） · 信息增量（0–100 相对知识库的新增价值）"
                      >
                        推荐 {rankScorePct} · 增量 {infoGainPct} · {formatAge(item.published_at)}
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
              加载更多（当前已展示 {displayItems.length} 条）
            </button>
          </div>
        )}
      </div>
      <SplitHandle
        onDragDelta={adjustListWidth}
        onReset={resetListWidth}
        ariaLabel="拖动调整文章列表宽度，双击恢复默认"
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
                  3 步开启你的个人认知信息流
                </h2>
              </div>
              <p className="text-[13px] leading-relaxed" style={{ color: "var(--ink-secondary)" }}>
                IdeaDig 会从你的历史写作与收藏中提炼兴趣和立场，每天自动过滤噪声、提炼结构化洞察，并沉淀进你的个人知识库。
              </p>
            </div>

            <div className="space-y-2.5">
              {[
                {
                  done: Boolean((status?.corpus_count ?? 0) > 0 || status?.interests_ready),
                  step: "1. 建立个人兴趣基线",
                  desc: "添加一个本地写作/笔记文件夹，或同步外部平台收藏，让 AI 了解你的关注领域。",
                  cta: "配置文档目录",
                  section: "corpus" as SettingsSection,
                },
                {
                  done: Boolean(status?.diting_running || status?.chrome_bridge_connected),
                  step: "2. 导入 RSS 订阅并确认采集引擎",
                  desc: "导入 OPML 订阅源或开启 6 平台主动搜索，支持免费大模型与翻译自动兜底。",
                  cta: "前往采集配置",
                  section: "sources" as SettingsSection,
                },
                {
                  done: Boolean(status?.interests_ready),
                  step: "3. 配置 AI 模型并启动首次采集",
                  desc: "配置任意外部或本地模型（不配置也可使用内置免费兜底），一键启动采集与推荐。",
                  cta: "配置模型与连接",
                  section: "models" as SettingsSection,
                },
              ].map((row) => (
                <div
                  key={row.step}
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
                feed_date: feedDate,
              },
            })
          }
          emptyText={error ? "阅读流加载失败" : empty}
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
