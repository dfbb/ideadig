import { lazy, memo, Suspense, useEffect, useRef, useState } from "react";
import { Bookmark } from "lucide-react";
import { formatAge } from "../components/FeedDetailPane";
import { FeedReader } from "../components/FeedReader";
import { SearchField } from "../components/SearchField";
import { useListNavigation } from "../lib/useListNavigation";
import { getFeedItemDetail, listFeed } from "../lib/ipc";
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
  id: Exclude<FeedTabFilter, "bookmarks" | "unread" | "direction">;
  label: string;
}> = [
  { id: "recommended", label: "推荐" },
  { id: "all", label: "全部 RSS" },
  { id: "high_gain", label: "高增量" },
  { id: "active_search", label: "主动搜索" },
];

const FEED_PAGE_SIZE = 300;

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
  const [limit, setLimit] = useState(FEED_PAGE_SIZE);
  const [items, setItems] = useState<FeedItem[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState("");
  const [retry, setRetry] = useState(0);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [explicitId, setExplicitId] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    setLoading(true);
    setError("");
    listFeed({
      tab,
      date: feedDate,
      direction_id: null,
      query: query || null,
      preview_only: true,
      limit,
    })
      .then((list) => {
        if (cancelled) return;
        const hitLimit = list.length >= limit;
        setItems((prev) => {
          if (prev.length === 0) return list;
          if (list.length === 0) return [];
          const byId = new Map(list.map((item) => [item.id, item]));
          const merged: FeedItem[] = [];
          const seen = new Set<string>();
          for (const existing of prev) {
            const updated = byId.get(existing.id);
            if (updated) {
              merged.push(updated);
              seen.add(existing.id);
            } else if (hitLimit) {
              merged.push(existing);
              seen.add(existing.id);
            }
          }
          for (const item of list) {
            if (!seen.has(item.id)) {
              merged.push(item);
              seen.add(item.id);
            }
          }
          return merged;
        });
        setSelectedId((prev) =>
          prev && (hitLimit || list.some((i) => i.id === prev)) ? prev : list[0]?.id ?? null
        );
      })
      .catch((err) => { if (!cancelled) setError(String(err)); })
      .finally(() => { if (!cancelled) setLoading(false); });
    return () => { cancelled = true; };
  }, [feedDate, tab, query, limit, refreshToken, retry]);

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
            return (
              <button
                key={item.id}
                type="button"
                role="option"
                aria-selected={selected}
                tabIndex={selected ? 0 : -1}
                onClick={() => select(item.id)}
                className="list-row block w-full border-b px-4 py-3 text-left"
                style={{
                  borderColor: "var(--border)",
                  opacity: item.read_state === "useless" ? 0.56 : 1,
                }}
              >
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
                    {tab === "active_search" ? (
                      item.is_recommended && (
                        <span
                          className="rounded px-1 py-0.5 text-[10px]"
                          style={{
                            backgroundColor: "var(--accent-soft)",
                            color: "var(--accent)",
                          }}
                        >
                          推荐
                        </span>
                      )
                    ) : (
                      item.platform !== "rss" &&
                      !item.is_bookmark && (
                        <span
                          className="rounded px-1 py-0.5 text-[10px]"
                          style={{
                            backgroundColor: "var(--accent-soft)",
                            color: "var(--accent)",
                          }}
                        >
                          主动搜索
                        </span>
                      )
                    )}
                    {item.read_state === "read" && (
                      <span style={{ color: "var(--ink-muted)" }}>已读</span>
                    )}
                    {item.read_state === "agreed" && (
                      <span style={{ color: "var(--success)" }}>已赞同</span>
                    )}
                    {item.read_state === "disagreed" && (
                      <span style={{ color: "var(--warning)" }}>已反对</span>
                    )}
                    {item.read_state === "useless" && (
                      <span style={{ color: "var(--ink-muted)" }}>已没用</span>
                    )}
                  </span>
                  <span style={{ color: "var(--ink-muted)" }}>
                    综合 {Math.round(item.rank_score * 100)} · 增量 {Math.round(item.jev_info_gain * 100)} ·{" "}
                    {formatAge(item.published_at)}
                  </span>
                </div>

                <div
                  className="mb-1 line-clamp-2 text-[14px] leading-snug"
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
                    {item.summary_md.replace(/\*\*|`|^#+\s*/g, "").replace(/\[([^\]]+)\]\([^)]+\)/g, "$1")}
                  </div>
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
        onRefreshStatus={onRefreshStatus}
        onNotify={onNotify}
        onAskPiWithFeed={onAskPiWithFeed}
        emptyText={error ? "阅读流加载失败" : empty}
      />
    </div>
  );
}
