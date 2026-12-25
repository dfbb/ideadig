import { lazy, memo, Suspense, useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { Bookmark } from "lucide-react";
import { formatAge } from "../components/FeedDetailPane";
import { FeedReader } from "../components/FeedReader";
import {
  applyAuthoritativePoolOrder,
  computeAnchorScrollTop,
  ExposureTracker,
  formatFeedbackLabel,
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
import { useListNavigation } from "../lib/useListNavigation";
import { getFeedItemDetail, listFeed, recordFeedExposure } from "../lib/ipc";
import type { FeedFocusRequest, FeedItem, FeedTabFilter, WidgetOpenItemEvent } from "../lib/types";

const BookmarksPanel = lazy(() => import("../components/BookmarksPanel").then((m) => ({ default: m.BookmarksPanel })));
const RssDirectoryPanel = lazy(() => import("../components/RssDirectoryPanel").then((m) => ({ default: m.RssDirectoryPanel })));

interface FeedViewProps {
  feedDate: string;
  focusRequest?: FeedFocusRequest | null;
  onConsumeFocusRequest?: (seq: number) => void;
  onAskPiWithFeed: (item: FeedItem) => void;
  onNotify: (msg: string) => void;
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

function PixelSearchIcon({ label = "主动搜索" }: { label?: string }) {
  return (
    <svg
      viewBox="0 0 10 10"
      fill="currentColor"
      shapeRendering="crispEdges"
      className="inline-block h-[1em] w-[1em] shrink-0"
      role="img"
      aria-label={label}
    >
      <title>{label}</title>
      <rect x="2" y="0" width="3" height="1" />
      <rect x="1" y="1" width="1" height="1" />
      <rect x="5" y="1" width="1" height="1" />
      <rect x="0" y="2" width="1" height="3" />
      <rect x="6" y="2" width="1" height="3" />
      <rect x="1" y="5" width="1" height="1" />
      <rect x="5" y="5" width="1" height="1" />
      <rect x="2" y="6" width="3" height="1" />
      <rect x="6" y="6" width="1" height="2" />
      <rect x="7" y="7" width="1" height="2" />
      <rect x="8" y="8" width="1" height="2" />
      <rect x="9" y="9" width="1" height="1" />
    </svg>
  );
}

function PixelRssIcon({ label = "RSS" }: { label?: string }) {
  return (
    <svg
      viewBox="0 0 10 10"
      fill="currentColor"
      shapeRendering="crispEdges"
      className="inline-block h-[1em] w-[1em] shrink-0"
      role="img"
      aria-label={label}
    >
      <title>{label}</title>
      <rect x="0" y="0" width="4" height="1" />
      <rect x="4" y="1" width="2" height="1" />
      <rect x="6" y="2" width="1" height="1" />
      <rect x="7" y="3" width="1" height="1" />
      <rect x="8" y="4" width="1" height="2" />
      <rect x="9" y="6" width="1" height="4" />
      <rect x="0" y="4" width="3" height="1" />
      <rect x="3" y="5" width="1" height="1" />
      <rect x="4" y="6" width="1" height="1" />
      <rect x="5" y="7" width="1" height="3" />
      <rect x="0" y="8" width="2" height="2" />
    </svg>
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
  feedDate,
  focusRequest = null,
  onConsumeFocusRequest,
  onAskPiWithFeed,
  onNotify,
  onRefreshStatus,
  refreshToken,
}: FeedViewProps) {
  const [tab, setTab] = useState<FeedTabFilter>("recommended");
  const [query, setQuery] = useState("");
  const [searchResetKey, setSearchResetKey] = useState(0);
  const appliedFocusSeqRef = useRef(0);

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

      {/* Main content */}
      <Suspense fallback={<div role="status" className="p-4">正在打开目录…</div>}>
        {tab === "bookmarks" ? (
          <BookmarksPanel
            query={query}
            refreshToken={refreshToken}
            focusRequest={childFocusRequest}
            onConsumeFocusRequest={onConsumeFocusRequest}
            onAskPiWithFeed={onAskPiWithFeed}
            onNotify={onNotify}
          />
        ) : tab === "all" ? (
          <RssDirectoryPanel
            key={feedDate}
            feedDate={feedDate}
            query={query}
            refreshToken={refreshToken}
            focusRequest={childFocusRequest}
            onConsumeFocusRequest={onConsumeFocusRequest}
            onAskPiWithFeed={onAskPiWithFeed}
            onNotify={onNotify}
            onRefreshStatus={onRefreshStatus}
          />
        ) : (
          <DailyList
            key={JSON.stringify([feedDate, tab, query])}
            feedDate={feedDate}
            tab={tab}
            query={query}
            focusRequest={childFocusRequest}
            onConsumeFocusRequest={onConsumeFocusRequest}
            refreshToken={refreshToken}
            onAskPiWithFeed={onAskPiWithFeed}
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
}

function DailyList({
  feedDate,
  tab,
  query,
  focusRequest = null,
  onConsumeFocusRequest,
  refreshToken,
  onAskPiWithFeed,
  onNotify,
  onRefreshStatus,
}: DailyListProps) {
  const profileNames = useContentProfileNames();
  const [limit, setLimit] = useState(FEED_PAGE_SIZE);
  const [items, setItems] = useState<FeedItem[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState("");
  const [retry, setRetry] = useState(0);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [explicitId, setExplicitId] = useState<string | null>(null);
  const [contextMenu, setContextMenu] = useState<ContextMenuState | null>(null);
  const [logTarget, setLogTarget] = useState<FilterLogTarget | null>(null);
  const pendingAnchorRef = useRef<{ itemId: string; prevTop: number } | null>(null);
  const rowRefs = useRef(new Map<string, HTMLButtonElement>());
  const exposureTrackerRef = useRef<ExposureTracker | null>(null);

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

  useEffect(() => {
    let cancelled = false;
    setLoading(true);
    setError("");
    listFeed({
      tab,
      date: feedDate,
      query: query || null,
      limit,
    })
      .then((list) => {
        if (cancelled) return;
        const anchorId = selectedId;
        if (anchorId && listRef.current) {
          const rowEl = rowRefs.current.get(anchorId);
          if (rowEl) {
            pendingAnchorRef.current = {
              itemId: anchorId,
              prevTop: rowEl.getBoundingClientRect().top,
            };
          }
        }
        // Directly adopt the backend authoritative sort order without locking stale prev order.
        setItems(list);
        setSelectedId((prev) =>
          prev && list.some((i) => i.id === prev) ? prev : list[0]?.id ?? null
        );
      })
      .catch((err) => { if (!cancelled) setError(String(err)); })
      .finally(() => { if (!cancelled) setLoading(false); });
    return () => { cancelled = true; };
  }, [feedDate, tab, query, limit, refreshToken, retry]);

  const handlePoolOrder = useCallback(
    (poolOrder: FeedItemDto_Serialize[], anchorItemId: string) => {
      if (tab !== "recommended" || query.trim().length > 0) {
        const byId = new Map(poolOrder.map((row) => [row.id, row as unknown as FeedItem]));
        setItems((prev) => prev.map((item) => byId.get(item.id) ?? item));
        return;
      }
      const rowEl = rowRefs.current.get(anchorItemId);
      if (rowEl) {
        pendingAnchorRef.current = {
          itemId: anchorItemId,
          prevTop: rowEl.getBoundingClientRect().top,
        };
      }
      setItems((prev) =>
        applyAuthoritativePoolOrder(prev, poolOrder as unknown as FeedItem[])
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
      onConsumeFocusRequest?.(reqSeq);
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
        onConsumeFocusRequest?.(reqSeq);
      })
      .catch(() => {
        if (!cancelled) onConsumeFocusRequest?.(reqSeq);
      });
    return () => {
      cancelled = true;
    };
  }, [focusRequest, loading, items, onConsumeFocusRequest]);

  const displayItems = items;
  const select = (id: string) => {
    setExplicitId(id);
    setSelectedId(id);
  };
  const listRef = useListNavigation(displayItems, selectedId, select);

  useLayoutEffect(() => {
    const anchor = pendingAnchorRef.current;
    pendingAnchorRef.current = null;
    if (!anchor || !listRef.current) return;
    const rowEl = rowRefs.current.get(anchor.itemId);
    if (!rowEl) return;
    const nextTop = rowEl.getBoundingClientRect().top;
    listRef.current.scrollTop = computeAnchorScrollTop(
      listRef.current.scrollTop,
      anchor.prevTop,
      nextTop
    );
  }, [items, listRef]);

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
  const empty = query ? "没有匹配的文章，试试更短的关键词。"
    : tab === "active_search" ? "暂无主动搜索结果，可在「设置 → 采集进度」执行 6 平台主动搜索。"
    : tab === "high_gain" ? "当天暂无高增量文章，可切换到推荐或全部 RSS。"
    : "这一天暂无推荐，试试其他日期或查看全部 RSS。";

  return (
    <div className="flex min-h-0 flex-1 overflow-hidden">
      {/* Compact daily feed list */}
      <div
        ref={listRef}
        aria-busy={loading}
        role="listbox"
        aria-label="今日条目列表"
        className="daily-list scroll-region w-[360px] shrink-0 border-r"
        style={{
          borderColor: "var(--border)",
          backgroundColor: "var(--bg-canvas)",
        }}
      >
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
          <div className="p-4 text-[12px] leading-relaxed" style={{ color: "var(--ink-muted)" }}>
            {query ? "未找到匹配项" : feedDate + " · 暂无条目"}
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
            const sourceLabel = formatWidgetItemSourceTitle(
              item.platform,
              item.source_title,
              item.author
            );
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
                          <PixelRssIcon />
                        ) : !item.is_bookmark ? (
                          <PixelSearchIcon />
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
                      <span className="shrink-0" style={{ color: "var(--ink-muted)" }}>
                        综合 {rankScorePct} · 增量 {infoGainPct} · {formatAge(item.published_at)}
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
                      <span style={{ color: "var(--ink-muted)" }}>
                        综合 {rankScorePct} · 增量 {infoGainPct} · {formatAge(item.published_at)}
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

      <FeedReader
        selection={selected}
        setRows={setItems}
        loading={loading}
        refreshToken={refreshToken}
        markRead={explicitId === selectedId}
        onPoolOrder={handlePoolOrder}
        onBlocked={handleBlocked}
        onRefreshStatus={onRefreshStatus}
        onNotify={onNotify}
        onAskPiWithFeed={onAskPiWithFeed}
        emptyText={error ? "阅读流加载失败" : empty}
      />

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
