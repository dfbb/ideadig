import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { ChevronDown, ChevronRight, Rss, Sparkles } from "lucide-react";
import type { NotifyFn } from "../App";
import { useI18n } from "../i18n";
import { useListNavigation } from "../lib/useListNavigation";
import { FeedReader } from "./FeedReader";
import {
  FilterLogModal,
  ItemFilterContextMenu,
  type ContextMenuState,
  type FilterLogTarget,
} from "./FilterLogModal";
import { listRssDirectoryTree } from "../lib/ipc";
import type { ReadingFlowSession, ReadingFlowSnapshot } from "../lib/readingFlowSession";
import type { FeedFocusRequest, RssDirectoryEntry, FeedItem } from "../lib/types";
import { formatAge } from "./FeedDetailPane";
import {
  getRssEntryRankScore,
  parseRssSortMode,
  resolveFirstRssEntryAfterSortSwitch,
  resolveItemFeedDate,
  RSS_SORT_MODE_STORAGE_KEY,
  sortRssEntriesByScore,
  toggleRssSortMode,
  type RssSortMode,
} from "./feedListLogic";
import { feedbackToneColor, formatFeedbackLabel, shouldShowBlockingListLoading } from "./feedRerankLogic";

interface RssDirectoryPanelProps {
  session: ReadingFlowSession;
  snapshot: ReadingFlowSnapshot;
  feedDate: string;
  dataDir?: string;
  query: string;
  refreshToken: number;
  focusRequest?: FeedFocusRequest | null;
  onConsumeFocusRequest?: (seq: number) => void;
  onAskPiWithFeed: (item: FeedItem) => void;
  onTransferToStudio?: (item: FeedItem) => void;
  onNotify: NotifyFn;
}

interface RssSourceGroup {
  key: string;
  label: string;
  unreadCount: number;
  items: RssDirectoryEntry[];
}

export function RssDirectoryPanel({
  session,
  snapshot,
  feedDate,
  query,
  refreshToken,
  focusRequest = null,
  onConsumeFocusRequest,
  onAskPiWithFeed,
  onTransferToStudio,
  onNotify,
}: RssDirectoryPanelProps) {
  const { t, locale, formatNumber } = useI18n();
  const tRef = useRef(t);
  tRef.current = t;
  const fallbackSourceTitle = t("desktop.source.rss");
  const [sortMode, setSortMode] = useState<RssSortMode>(() => {
    try {
      return parseRssSortMode(localStorage.getItem(RSS_SORT_MODE_STORAGE_KEY));
    } catch {
      return "source";
    }
  });
  const [entries, setEntries] = useState<RssDirectoryEntry[]>([]);
  const [loadingTree, setLoadingTree] = useState(true);
  const [collapsedSources, setCollapsedSources] = useState<Record<string, boolean>>({});
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [contextMenu, setContextMenu] = useState<ContextMenuState | null>(null);
  const [logTarget, setLogTarget] = useState<FilterLogTarget | null>(null);
  const treeReqSeqRef = useRef(0);
  const retriedFocusSeqRef = useRef(0);
  const loadedScopeKeyRef = useRef<string | null>(null);
  const prevRefreshTokenRef = useRef(refreshToken);

  const loadTree = useCallback(async () => {
    const seq = ++treeReqSeqRef.current;
    const scopeKey = `${feedDate}\0${query.trim()}`;
    if (shouldShowBlockingListLoading(loadedScopeKeyRef.current, scopeKey)) {
      setLoadingTree(true);
    }
    try {
      const list = await listRssDirectoryTree({
        date: feedDate,
        query: query.trim() || null,
      });
      if (seq !== treeReqSeqRef.current) return;
      loadedScopeKeyRef.current = scopeKey;
      setEntries(list);
    } catch (err) {
      if (seq === treeReqSeqRef.current) {
        setEntries([]);
        onNotify(tRef.current("reader.rss.loadFailed", { error: String(err) }));
      }
    } finally {
      if (seq === treeReqSeqRef.current) {
        setLoadingTree(false);
      }
    }
  }, [feedDate, query, onNotify]);

  useEffect(() => {
    void loadTree();
  }, [loadTree, refreshToken]);

  useEffect(() => {
    if (prevRefreshTokenRef.current === refreshToken) return;
    prevRefreshTokenRef.current = refreshToken;
    void session.reloadDetail();
  }, [session, refreshToken]);

  const patchedEntries = useMemo<RssDirectoryEntry[]>(() => {
    if (Object.keys(snapshot.itemPatches).length === 0) return entries;
    return entries.map((entry) => {
      const patch = snapshot.itemPatches[entry.id];
      if (!patch) return entry;
      const readState = patch.read_state ?? entry.read_state;
      const translatedTitle =
        patch.translated_title !== undefined ? patch.translated_title : entry.translated_title;
      if (readState === entry.read_state && translatedTitle === entry.translated_title) {
        return entry;
      }
      return { ...entry, read_state: readState, translated_title: translatedTitle };
    });
  }, [entries, snapshot.itemPatches]);

  const groups = useMemo<RssSourceGroup[]>(() => {
    const bySource = new Map<string, RssDirectoryEntry[]>();
    for (const entry of patchedEntries) {
      const key = entry.source_title || "";
      const bucket = bySource.get(key);
      if (bucket) {
        bucket.push(entry);
      } else {
        bySource.set(key, [entry]);
      }
    }
    return Array.from(bySource.entries())
      .map(([key, items]) => ({
        key,
        label: key || fallbackSourceTitle,
        unreadCount: items.filter((i) => i.read_state === "unread").length,
        items,
      }))
      .sort((a, b) => a.label.localeCompare(b.label, locale));
  }, [patchedEntries, fallbackSourceTitle, locale]);

  const scoreSortedEntries = useMemo(
    () => sortRssEntriesByScore(patchedEntries),
    [patchedEntries]
  );

  const isSearching = query.trim().length > 0;

  const visibleEntries = useMemo<RssDirectoryEntry[]>(() => {
    if (sortMode === "score") return scoreSortedEntries;
    const flat: RssDirectoryEntry[] = [];
    for (const g of groups) {
      const collapsed = isSearching ? false : (collapsedSources[g.key] ?? false);
      if (!collapsed) {
        flat.push(...g.items);
      }
    }
    return flat;
  }, [sortMode, scoreSortedEntries, groups, collapsedSources, isSearching]);

  useEffect(() => {
    setSelectedId((prev) => {
      if (prev && visibleEntries.some((e) => e.id === prev)) return prev;
      return visibleEntries[0]?.id ?? null;
    });
  }, [visibleEntries]);

  const allCollapsed = groups.length > 0 && groups.every((g) => collapsedSources[g.key] ?? false);
  const selection = visibleEntries.find((row) => row.id === selectedId);
  const [explicitId, setExplicitId] = useState<string | null>(null);
  const [sortSwitchSeq, setSortSwitchSeq] = useState(0);
  const select = (id: string) => {
    setExplicitId(id);
    setSelectedId(id);
  };
  const listRef = useListNavigation(visibleEntries, selectedId, select);

  useLayoutEffect(() => {
    if (sortSwitchSeq === 0) return;
    if (listRef.current) {
      listRef.current.scrollTop = 0;
    }
  }, [sortSwitchSeq, listRef]);

  useEffect(() => {
    if (!focusRequest || loadingTree) return;
    const targetId = focusRequest.item_id;
    const reqSeq = focusRequest.seq;
    const match = entries.find((e) => e.id === targetId);
    if (!match) {
      if (retriedFocusSeqRef.current !== reqSeq) {
        retriedFocusSeqRef.current = reqSeq;
        void loadTree();
      } else {
        onConsumeFocusRequest?.(reqSeq);
      }
      return;
    }
    if (sortMode === "source") {
      const groupKey = match.source_title || "";
      if (!isSearching && (collapsedSources[groupKey] ?? false)) {
        setCollapsedSources((prev) => ({ ...prev, [groupKey]: false }));
        return;
      }
    }
    setExplicitId(targetId);
    setSelectedId(targetId);
    onConsumeFocusRequest?.(reqSeq);
  }, [
    focusRequest,
    loadingTree,
    entries,
    sortMode,
    isSearching,
    collapsedSources,
    loadTree,
    onConsumeFocusRequest,
  ]);

  const handleToggleSortMode = () => {
    const nextMode = toggleRssSortMode(sortMode);
    try {
      localStorage.setItem(RSS_SORT_MODE_STORAGE_KEY, nextMode);
    } catch {
      // Ignore storage write errors.
    }
    const { firstId, expandGroupKey } = resolveFirstRssEntryAfterSortSwitch({
      nextMode,
      scoreSortedEntries,
      groups,
    });
    if (expandGroupKey !== null && !isSearching && (collapsedSources[expandGroupKey] ?? false)) {
      setCollapsedSources((prev) => ({ ...prev, [expandGroupKey]: false }));
    }
    setSortMode(nextMode);
    setExplicitId(null);
    setSelectedId(firstId);
    setSortSwitchSeq((prev) => prev + 1);
  };

  const renderEntryRow = (entry: RssDirectoryEntry, flat: boolean) => {
    const selected = entry.id === selectedId;
    const isUnread = entry.read_state === "unread";
    const isDimmed =
      entry.read_state === "dislike" || entry.read_state === "not_interested";
    const feedbackMeta = formatFeedbackLabel(entry.read_state, t);
    const scorePct = flat ? Math.round(getRssEntryRankScore(entry) * 100) : 0;
    return (
      <button
        key={entry.id}
        type="button"
        role={flat ? "option" : "treeitem"}
        tabIndex={selected ? 0 : -1}
        aria-selected={selected}
        onClick={() => select(entry.id)}
        onContextMenu={(e) => {
          e.preventDefault();
          e.stopPropagation();
          setContextMenu({
            x: e.clientX,
            y: e.clientY,
            target: {
              title: entry.translated_title || entry.title,
              request: {
                item_id: entry.id,
                canonical_url: entry.url,
                platform: "rss",
                is_bookmark: false,
                feed_date: entry.feed_date,
              },
            },
          });
        }}
        className="list-row block w-full rounded-[4px] px-2 py-1.5 text-left"
        style={{
          opacity: isDimmed ? 0.56 : 1,
        }}
      >
        <div className="flex items-start gap-1.5">
          {isUnread && (
            <span
              className="mt-1.5 h-1.5 w-1.5 shrink-0 rounded-full"
              style={{ backgroundColor: "var(--accent)" }}
              aria-label={t("reader.rss.unreadAria")}
            />
          )}
          <div
            className="line-clamp-2 text-[12.5px] leading-snug"
            style={{
              fontWeight: isUnread ? 600 : 400,
              color: isUnread ? "var(--ink)" : "var(--ink-secondary)",
            }}
          >
            {entry.translated_title || entry.title}
          </div>
        </div>

        <div
          className="mt-0.5 flex items-center justify-between gap-2 text-[11px] tabular-nums"
          style={{ color: "var(--ink-muted)" }}
        >
          <span className="flex min-w-0 items-center gap-1.5 truncate">
            {flat && (
              <span className="truncate">{entry.source_title || fallbackSourceTitle}</span>
            )}
            {entry.is_recommended && (
              <span className={flat ? "shrink-0" : undefined} style={{ color: "var(--accent)" }}>
                {t("reader.rss.recommendedBadge")}
              </span>
            )}
            {flat && scorePct > 0 && (
              <span
                className="shrink-0 rounded px-1 py-0.5 text-[10px]"
                style={{
                  backgroundColor: "var(--accent-soft)",
                  color: "var(--accent)",
                }}
              >
                {t("reader.rss.rankScoreBadge", { score: formatNumber(scorePct) })}
              </span>
            )}
            <span className={flat ? "shrink-0" : undefined}>
              {formatAge(entry.published_at ?? entry.fetched_at, t)}
            </span>
          </span>
          <span className="flex shrink-0 items-center gap-1.5">
            {feedbackMeta && (
              <span style={{ color: feedbackToneColor(feedbackMeta.tone) }}>
                {feedbackMeta.text}
              </span>
            )}
          </span>
        </div>
      </button>
    );
  };

  return (
    <div className="flex min-h-0 flex-1 overflow-hidden">
      {/* Left 2-level RSS directory tree or flat score-sorted list */}
      <div
        ref={listRef}
        role={sortMode === "score" ? "listbox" : "tree"}
        aria-busy={loadingTree}
        aria-label={t("reader.rss.treeAria", { date: feedDate })}
        className="scroll-region w-[340px] shrink-0 border-r p-2"
        style={{
          borderColor: "var(--border)",
          backgroundColor: "var(--bg-canvas)",
        }}
      >
        <div
          className="mb-1.5 flex items-center justify-between border-b px-2 pb-1.5 text-[11.5px]"
          style={{ borderColor: "var(--border)", color: "var(--ink-muted)" }}
        >
          <button
            type="button"
            onClick={handleToggleSortMode}
            title={
              sortMode === "source"
                ? t("reader.rss.switchToSortByScore")
                : t("reader.rss.switchToSortBySource")
            }
            aria-pressed={sortMode === "score"}
            className="flex min-w-0 items-center gap-1.5 rounded-[4px] px-1.5 py-0.5 font-medium underline-offset-2 transition-colors hover:underline"
            style={{
              color: sortMode === "score" ? "var(--accent)" : "var(--ink-secondary)",
              backgroundColor: sortMode === "score" ? "var(--accent-soft)" : "transparent",
            }}
          >
            {sortMode === "source" ? (
              <Rss size={12} style={{ color: "var(--accent)", flexShrink: 0 }} />
            ) : (
              <Sparkles size={12} style={{ color: "var(--accent)", flexShrink: 0 }} />
            )}
            <span className="truncate">
              {sortMode === "source"
                ? t("reader.rss.sortBySource")
                : t("reader.rss.sortByScore")}
            </span>
          </button>
          <span className="flex shrink-0 items-center gap-2 tabular-nums">
            <span>{t("reader.rss.articleCount", { count: entries.length })}</span>
            {sortMode === "source" && groups.length > 1 && !isSearching && (
              <button
                type="button"
                onClick={() => {
                  const nextState = !allCollapsed;
                  const map: Record<string, boolean> = {};
                  for (const g of groups) map[g.key] = nextState;
                  setCollapsedSources(map);
                }}
                className="underline-offset-2 hover:underline"
                style={{ color: "var(--accent)" }}
              >
                {allCollapsed ? t("reader.tree.expandAll") : t("reader.tree.collapseAll")}
              </button>
            )}
          </span>
        </div>

        {loadingTree && entries.length === 0 ? (
          <div className="p-3 text-[12px]" style={{ color: "var(--ink-muted)" }}>
            {t("reader.rss.loading", { date: feedDate })}
          </div>
        ) : groups.length === 0 ? (
          <div className="p-3 text-[12px] leading-relaxed" style={{ color: "var(--ink-muted)" }}>
            {isSearching
              ? t("reader.rss.emptySearch", { date: feedDate })
              : t("reader.rss.emptyDate", { date: feedDate })}
          </div>
        ) : sortMode === "score" ? (
          <div className="space-y-0.5">
            {scoreSortedEntries.map((entry) => renderEntryRow(entry, true))}
          </div>
        ) : (
          groups.map((group) => {
            const collapsed = isSearching ? false : (collapsedSources[group.key] ?? false);
            return (
              <div key={group.key} className="mb-1">
                <button
                  type="button"
                  role="treeitem"
                  aria-expanded={!collapsed}
                  onClick={() => {
                    if (isSearching) return;
                    setCollapsedSources((prev) => ({
                      ...prev,
                      [group.key]: !(prev[group.key] ?? false),
                    }));
                  }}
                  className="flex w-full items-center justify-between gap-2 rounded-[4px] px-1.5 py-1 text-[12px] font-semibold"
                  style={{ color: "var(--ink-secondary)" }}
                >
                  <span className="flex min-w-0 items-center gap-1">
                    {collapsed ? <ChevronRight size={12} /> : <ChevronDown size={12} />}
                    <span className="truncate" title={group.label}>{group.label}</span>
                  </span>
                  <span className="flex shrink-0 items-center gap-1.5 text-[11px] tabular-nums" style={{ color: "var(--ink-muted)" }}>
                    {group.unreadCount > 0 && (
                      <span style={{ color: "var(--accent)" }}>
                        {t("reader.tree.unreadCount", { count: group.unreadCount })}
                      </span>
                    )}
                    <span>{group.items.length}</span>
                  </span>
                </button>

                {!collapsed && (
                  <div className="mt-0.5 space-y-0.5 pl-3" role="group">
                    {group.items.map((entry) => renderEntryRow(entry, false))}
                  </div>
                )}
              </div>
            );
          })
        )}
      </div>

      {/* Shared right detail reader */}
      <FeedReader
        selection={selection}
        session={session}
        snapshot={snapshot}
        markRead={explicitId === selectedId}
        loading={loadingTree}
        onNotify={onNotify}
        emptyText={t("reader.rss.readerEmpty")}
        onAskPiWithFeed={onAskPiWithFeed}
        onTransferToStudio={onTransferToStudio}
        onOpenFilterLog={(targetItem) =>
          setLogTarget({
            title: targetItem.translated_title || targetItem.title,
            request: {
              item_id: targetItem.id,
              canonical_url: targetItem.canonical_url,
              platform: "rss",
              is_bookmark: false,
              feed_date: resolveItemFeedDate(targetItem.feed_date, feedDate),
            },
          })
        }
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
