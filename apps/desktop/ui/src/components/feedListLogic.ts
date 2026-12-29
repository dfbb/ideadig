import type { FeedFilterRequest_Deserialize, FeedTabFilter } from "../lib/bindings";
import { mergeFeedListPreservingOrder } from "./feedRerankLogic";

export type RssSortMode = "source" | "score";
export const RSS_SORT_MODE_STORAGE_KEY = "ideadig.rssSortMode";

export interface SortableRssEntry {
  id: string;
  rank_score?: number | null;
  published_at: string | null;
  fetched_at: string;
}

export function parseRssSortMode(raw: string | null | undefined): RssSortMode {
  return raw === "score" ? "score" : "source";
}

export function toggleRssSortMode(current: RssSortMode): RssSortMode {
  return current === "score" ? "source" : "score";
}

export interface RssEntryGroupRef<T extends { id: string } = { id: string }> {
  key: string;
  items: readonly T[];
}

export function resolveFirstRssEntryAfterSortSwitch<T extends { id: string }>(params: {
  nextMode: RssSortMode;
  scoreSortedEntries: readonly T[];
  groups: readonly RssEntryGroupRef<T>[];
}): { firstId: string | null; expandGroupKey: string | null } {
  if (params.nextMode === "score") {
    return {
      firstId: params.scoreSortedEntries[0]?.id ?? null,
      expandGroupKey: null,
    };
  }
  const firstNonEmptyGroup = params.groups.find((group) => group.items.length > 0);
  if (!firstNonEmptyGroup) {
    return { firstId: null, expandGroupKey: null };
  }
  return {
    firstId: firstNonEmptyGroup.items[0].id,
    expandGroupKey: firstNonEmptyGroup.key,
  };
}

export function getRssEntryRankScore(entry: { rank_score?: number | null }): number {
  const value = entry.rank_score;
  return typeof value === "number" && Number.isFinite(value) ? value : 0;
}

function parseTimestamp(raw: string | null | undefined): number {
  if (!raw) return Number.NaN;
  const trimmed = raw.trim();
  if (!trimmed) return Number.NaN;
  if (/^\d{9,11}(?:\.\d+)?$/.test(trimmed)) return Number(trimmed) * 1000;
  if (/^\d{12,14}$/.test(trimmed)) return Number(trimmed);
  return Date.parse(trimmed);
}

/**
 * Returns a new array sorted by:
 * 1. `getRssEntryRankScore(b) - getRssEntryRankScore(a)` DESC (null/undefined/NaN treated as 0)
 * 2. Effective timestamp DESC: parse `published_at` (when non-empty & valid `Date.parse`, or ISO `/^\d{4}-/`)
 *    falling back to `fetched_at`; tie-break by `fetched_at` DESC, then `id` ASC.
 * Never mutates `entries`.
 */
export function sortRssEntriesByScore<T extends SortableRssEntry>(entries: readonly T[]): T[] {
  return entries.slice().sort((a, b) => {
    const scoreDiff = getRssEntryRankScore(b) - getRssEntryRankScore(a);
    if (scoreDiff !== 0) return scoreDiff;

    const pubA = parseTimestamp(a.published_at);
    const fetchA = parseTimestamp(a.fetched_at);
    const effA = Number.isFinite(pubA) ? pubA : Number.isFinite(fetchA) ? fetchA : 0;

    const pubB = parseTimestamp(b.published_at);
    const fetchB = parseTimestamp(b.fetched_at);
    const effB = Number.isFinite(pubB) ? pubB : Number.isFinite(fetchB) ? fetchB : 0;

    if (effB !== effA) return effB - effA;

    const safeFetchA = Number.isFinite(fetchA) ? fetchA : 0;
    const safeFetchB = Number.isFinite(fetchB) ? fetchB : 0;
    if (safeFetchB !== safeFetchA) return safeFetchB - safeFetchA;

    if (a.id < b.id) return -1;
    if (a.id > b.id) return 1;
    return 0;
  });
}

export type RecommendedScope = "today" | "all_unread";

export function isAllUnreadRecommendedScope(
  tab: FeedTabFilter,
  recScope: RecommendedScope,
): boolean {
  return tab === "recommended" && recScope === "all_unread";
}

export function buildDailyListScopeKey(params: {
  feedDate: string;
  tab: FeedTabFilter;
  recScope: RecommendedScope;
  query: string;
}): string {
  const datePart = isAllUnreadRecommendedScope(params.tab, params.recScope)
    ? "__ALL_UNREAD__"
    : params.feedDate;
  return `${datePart}\0${params.tab}\0${params.query}`;
}

export function buildDailyListFeedFilter(params: {
  feedDate: string;
  tab: FeedTabFilter;
  recScope: RecommendedScope;
  query: string;
  limit: number;
}): FeedFilterRequest_Deserialize {
  if (isAllUnreadRecommendedScope(params.tab, params.recScope)) {
    return {
      tab: "unread",
      date: null,
      query: params.query || null,
      limit: params.limit,
    };
  }
  return {
    tab: params.tab,
    date: params.feedDate,
    query: params.query || null,
    limit: params.limit,
  };
}

export function shouldAppendNewFromPoolOrder(params: {
  tab: FeedTabFilter;
  recScope: RecommendedScope;
  query: string;
}): boolean {
  return (
    params.tab === "recommended" &&
    params.recScope === "today" &&
    params.query.trim().length === 0
  );
}

export function shouldProbeFallbackDates(params: {
  listLength: number;
  tab: FeedTabFilter;
  recScope: RecommendedScope;
  query: string;
}): boolean {
  return (
    params.listLength === 0 &&
    params.tab === "recommended" &&
    params.recScope === "today" &&
    params.query.trim().length === 0
  );
}

export function resolveItemFeedDate(
  itemFeedDate: string | null | undefined,
  fallbackFeedDate: string,
): string {
  const trimmed = itemFeedDate?.trim();
  return trimmed ? trimmed : fallbackFeedDate;
}

export function mergeFeedListOnRefresh<T extends { id: string }>(
  current: readonly T[],
  incoming: readonly T[],
  options: {
    adoptFreshOrder: boolean;
    tab: FeedTabFilter;
    recScope: RecommendedScope;
  },
): T[] {
  if (options.adoptFreshOrder) {
    return incoming.slice();
  }
  const pruneMissing = !isAllUnreadRecommendedScope(options.tab, options.recScope);
  return mergeFeedListPreservingOrder(current, incoming, {
    pruneMissing,
    appendNew: true,
  });
}

export function resolveSelectedIdAfterRefresh<T extends { id: string }>(
  prevSelectedId: string | null,
  nextItems: readonly T[],
): string | null {
  if (prevSelectedId && nextItems.some((item) => item.id === prevSelectedId)) {
    return prevSelectedId;
  }
  return nextItems[0]?.id ?? null;
}

export const MARK_ALL_READ_CONCURRENCY = 8;

export async function runInChunks<T>(
  items: readonly T[],
  concurrency: number,
  worker: (item: T) => Promise<unknown>,
): Promise<void> {
  const chunkSize = Math.max(1, Math.floor(concurrency));
  for (let i = 0; i < items.length; i += chunkSize) {
    const slice = items.slice(i, i + chunkSize);
    await Promise.all(
      slice.map(async (item) => {
        try {
          await worker(item);
        } catch {
          // Isolate individual failures so remaining chunks continue.
        }
      }),
    );
  }
}
