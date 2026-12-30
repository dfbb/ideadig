import { useEffect, useMemo, useRef, useState } from "react";
import { ChevronDown, ChevronRight } from "lucide-react";
import type { NotifyFn } from "../App";
import { useI18n, type TranslateFn } from "../i18n";
import { useListNavigation } from "../lib/useListNavigation";
import { FeedReader } from "./FeedReader";
import {
  FilterLogModal,
  ItemFilterContextMenu,
  type ContextMenuState,
  type FilterLogTarget,
} from "./FilterLogModal";
import { listBookmarkTree } from "../lib/ipc";
import type { ReadingFlowSession, ReadingFlowSnapshot } from "../lib/readingFlowSession";
import type { BookmarkTreeEntry, FeedFocusRequest, FeedItem } from "../lib/types";
import { formatAge } from "./FeedDetailPane";
import { feedbackToneColor, formatFeedbackLabel, shouldShowBlockingListLoading } from "./feedRerankLogic";

export interface BookmarksPanelProps {
  session: ReadingFlowSession;
  snapshot: ReadingFlowSnapshot;
  query: string;
  refreshToken: number;
  focusRequest?: FeedFocusRequest | null;
  onConsumeFocusRequest?: (seq: number) => void;
  onAskPiWithFeed: (item: FeedItem) => void;
  onTransferToStudio?: (item: FeedItem) => void;
  onNotify: NotifyFn;
}

const PLATFORM_ORDER = ["twitter", "zhihu", "weibo", "reddit"] as const;

function getPlatformLabel(platformKey: string, rawPlatform: string, t: TranslateFn): string {
  switch (platformKey) {
    case "twitter":
      return "Twitter / X";
    case "zhihu":
      return t("desktop.source.zhihu");
    case "weibo":
      return t("reader.bookmarks.platform.weibo");
    case "reddit":
      return "Reddit";
    default:
      return rawPlatform.trim() || t("reader.bookmarks.platform.other");
  }
}

interface PlatformGroup {
  key: string;
  label: string;
  items: BookmarkTreeEntry[];
}

export function BookmarksPanel({
  session,
  snapshot,
  query,
  refreshToken,
  focusRequest = null,
  onConsumeFocusRequest,
  onAskPiWithFeed,
  onTransferToStudio,
  onNotify,
}: BookmarksPanelProps) {
  const { t } = useI18n();
  const tRef = useRef(t);
  tRef.current = t;
  const [entries, setEntries] = useState<BookmarkTreeEntry[]>([]);
  const [loadingTree, setLoadingTree] = useState(true);
  const [collapsedPlatforms, setCollapsedPlatforms] = useState<Record<string, boolean>>({});
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [contextMenu, setContextMenu] = useState<ContextMenuState | null>(null);
  const [logTarget, setLogTarget] = useState<FilterLogTarget | null>(null);

  const treeReqSeqRef = useRef(0);
  const loadedScopeKeyRef = useRef<string | null>(null);
  const prevRefreshTokenRef = useRef(refreshToken);

  // Fetch lightweight bookmark directory.
  useEffect(() => {
    const seq = ++treeReqSeqRef.current;
    const scopeKey = query.trim();
    if (shouldShowBlockingListLoading(loadedScopeKeyRef.current, scopeKey)) {
      setLoadingTree(true);
    }
    listBookmarkTree({ query: query || null })
      .then((rows) => {
        if (seq !== treeReqSeqRef.current) return;
        loadedScopeKeyRef.current = scopeKey;
        setEntries(rows);
      })
      .catch((err) => {
        if (seq === treeReqSeqRef.current) {
          setEntries([]);
          onNotify(tRef.current("reader.bookmarks.loadFailed", { error: String(err) }));
        }
      })
      .finally(() => {
        if (seq === treeReqSeqRef.current) {
          setLoadingTree(false);
        }
      });
  }, [query, refreshToken, onNotify]);

  useEffect(() => {
    if (prevRefreshTokenRef.current === refreshToken) return;
    prevRefreshTokenRef.current = refreshToken;
    void session.reloadDetail();
  }, [session, refreshToken]);

  const patchedEntries = useMemo<BookmarkTreeEntry[]>(() => {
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

  // Group entries by normalized platform key in fixed priority order + alphabetical fallback.
  const groups = useMemo<PlatformGroup[]>(() => {
    const map = new Map<string, PlatformGroup>();
    for (const entry of patchedEntries) {
      const key = entry.platform.trim().toLowerCase();
      const existing = map.get(key);
      if (existing) {
        existing.items.push(entry);
      } else {
        map.set(key, {
          key,
          label: getPlatformLabel(key, entry.platform, t),
          items: [entry],
        });
      }
    }

    const ordered: PlatformGroup[] = [];
    for (const key of PLATFORM_ORDER) {
      const group = map.get(key);
      if (group) {
        ordered.push(group);
        map.delete(key);
      }
    }
    const rest = Array.from(map.values()).sort((a, b) => a.key.localeCompare(b.key));
    return [...ordered, ...rest];
  }, [patchedEntries, t]);

  const isSearching = query.trim().length > 0;
  const groupKeysSig = useMemo(() => groups.map((g) => g.key).join("\0"), [groups]);

  // Expand only the first non-empty platform on initial load or when previously expanded group disappears.
  useEffect(() => {
    if (isSearching || !groupKeysSig) return;
    const keys = groupKeysSig.split("\0");
    setCollapsedPlatforms((prev) => {
      const hasAnyExpanded = keys.some((k) => prev[k] === false);
      if (hasAnyExpanded) {
        const next: Record<string, boolean> = {};
        for (const k of keys) {
          next[k] = prev[k] ?? true;
        }
        return next;
      }
      const next: Record<string, boolean> = {};
      keys.forEach((k, idx) => {
        next[k] = idx !== 0;
      });
      return next;
    });
  }, [groupKeysSig, isSearching]);

  // Flattened visible entries across currently expanded platform groups only.
  const visibleEntries = useMemo<BookmarkTreeEntry[]>(() => {
    const flat: BookmarkTreeEntry[] = [];
    for (const group of groups) {
      const collapsed = isSearching ? false : (collapsedPlatforms[group.key] ?? true);
      if (!collapsed) {
        flat.push(...group.items);
      }
    }
    return flat;
  }, [groups, collapsedPlatforms, isSearching]);

  // Ensure selectedId stays within currently expanded visibleEntries (never a collapsed item).
  useEffect(() => {
    setSelectedId((prev) => {
      if (prev && visibleEntries.some((e) => e.id === prev)) return prev;
      return visibleEntries[0]?.id ?? null;
    });
  }, [visibleEntries]);

  const selection = visibleEntries.find((row) => row.id === selectedId);
  const listRef = useListNavigation(visibleEntries, selectedId, setSelectedId);

  useEffect(() => {
    if (!focusRequest || loadingTree) return;
    const targetId = focusRequest.item_id;
    const reqSeq = focusRequest.seq;
    const match = entries.find((e) => e.id === targetId);
    if (!match) {
      onConsumeFocusRequest?.(reqSeq);
      return;
    }
    const groupKey = match.platform.trim().toLowerCase();
    if (!isSearching && (collapsedPlatforms[groupKey] ?? true)) {
      setCollapsedPlatforms((prev) => ({ ...prev, [groupKey]: false }));
      return;
    }
    setSelectedId(targetId);
    onConsumeFocusRequest?.(reqSeq);
  }, [focusRequest, loadingTree, entries, isSearching, collapsedPlatforms, onConsumeFocusRequest]);

  return (
    <div className="flex min-h-0 flex-1 overflow-hidden">
      {/* Left 2-level collapsible platform tree */}
      <div
        ref={listRef}
        role="tree"
        aria-busy={loadingTree}
        aria-label={t("reader.bookmarks.treeAria")}
        className="scroll-region w-[320px] shrink-0 border-r px-2 py-2"
        style={{
          borderColor: "var(--border)",
          backgroundColor: "var(--bg-canvas)",
        }}
      >
        <div
          className="mb-2 flex items-center justify-between gap-2 border-b px-1.5 pb-1.5 text-[11px]"
          style={{ borderColor: "var(--border)", color: "var(--ink-muted)" }}
        >
          <span className="truncate" title={t("reader.bookmarks.headerTitle")}>
            {t("reader.bookmarks.headerCount", { count: entries.length })}
          </span>
          {groups.length > 1 && !isSearching && (
            <button
              type="button"
              onClick={() => {
                const allClosed = groups.every((g) => collapsedPlatforms[g.key] ?? true);
                const map: Record<string, boolean> = {};
                for (const g of groups) map[g.key] = !allClosed;
                setCollapsedPlatforms(map);
              }}
              className="shrink-0 underline-offset-2 hover:underline"
              style={{ color: "var(--accent)" }}
            >
              {groups.every((g) => collapsedPlatforms[g.key] ?? true)
                ? t("reader.tree.expandAll")
                : t("reader.tree.collapseAll")}
            </button>
          )}
        </div>
        {loadingTree && entries.length === 0 ? (
          <div className="p-3 text-[12px]" style={{ color: "var(--ink-muted)" }}>
            {t("reader.bookmarks.loading")}
          </div>
        ) : groups.length === 0 ? (
          <div className="p-3 text-[12px]" style={{ color: "var(--ink-muted)" }}>
            {isSearching
              ? t("reader.bookmarks.emptySearch")
              : t("reader.bookmarks.empty")}
          </div>
        ) : (
          groups.map((group) => {
            const collapsed = isSearching ? false : (collapsedPlatforms[group.key] ?? true);
            const unreadCount = group.items.filter((i) => i.read_state === "unread").length;
            return (
              <div key={group.key} className="mb-2">
                <button
                  type="button"
                  role="treeitem"
                  aria-expanded={!collapsed}
                  onClick={() => {
                    if (isSearching) return;
                    setCollapsedPlatforms((prev) => ({
                      ...prev,
                      [group.key]: !(prev[group.key] ?? true),
                    }));
                  }}
                  className="flex w-full items-center justify-between rounded-[4px] px-1.5 py-1 text-[11.5px] font-semibold"
                  style={{ color: "var(--ink-muted)" }}
                >
                  <span className="flex items-center gap-1">
                    {collapsed ? <ChevronRight size={12} /> : <ChevronDown size={12} />}
                    <span>{group.label}</span>
                  </span>
                  <span className="flex items-center gap-1.5 tabular-nums">
                    {unreadCount > 0 && (
                      <span style={{ color: "var(--accent)" }}>
                        {t("reader.tree.unreadCount", { count: unreadCount })}
                      </span>
                    )}
                    <span>{group.items.length}</span>
                  </span>
                </button>

                {!collapsed && (
                  <div className="mt-0.5 space-y-0.5 pl-3" role="group">
                    {group.items.map((entry) => {
                      const selected = entry.id === selectedId;
                      const feedbackMeta = formatFeedbackLabel(entry.read_state, t);
                      const ageLabel = formatAge(entry.published_at ?? entry.fetched_at, t);
                      const metaPrimary = entry.author ? entry.author : ageLabel;
                      return (
                        <button
                          key={entry.id}
                          type="button"
                          role="treeitem"
                          tabIndex={selected ? 0 : -1}
                          aria-selected={selected}
                          onClick={() => setSelectedId(entry.id)}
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
                                  platform: entry.platform,
                                  is_bookmark: true,
                                },
                              },
                            });
                          }}
                          className="list-row block w-full rounded-[4px] px-2 py-1.5 text-left"
                        >
                          <div
                            className="line-clamp-2 text-[12.5px] leading-snug"
                            style={{
                              fontWeight: entry.read_state === "unread" ? 600 : 500,
                              color: "var(--ink)",
                            }}
                          >
                            {entry.translated_title || entry.title}
                          </div>
                          <div
                            className="mt-0.5 flex items-center justify-between gap-2 text-[11px] tabular-nums"
                            style={{ color: "var(--ink-muted)" }}
                          >
                            <span className="truncate" title={metaPrimary}>
                              {metaPrimary}
                            </span>
                            <span className="flex shrink-0 items-center gap-1.5">
                              {feedbackMeta && (
                                <span style={{ color: feedbackToneColor(feedbackMeta.tone) }}>
                                  {feedbackMeta.text}
                                </span>
                              )}
                              {entry.author && <span>{ageLabel}</span>}
                            </span>
                          </div>
                        </button>
                      );
                    })}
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
        loading={loadingTree}
        onNotify={onNotify}
        bookmarkPlatform={selection?.platform}
        emptyText={t("reader.bookmarks.readerEmpty")}
        onAskPiWithFeed={onAskPiWithFeed}
        onTransferToStudio={onTransferToStudio}
        onOpenFilterLog={(targetItem) =>
          setLogTarget({
            title: targetItem.translated_title || targetItem.title,
            request: {
              item_id: targetItem.id,
              canonical_url: targetItem.canonical_url,
              platform: targetItem.platform,
              is_bookmark: true,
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
