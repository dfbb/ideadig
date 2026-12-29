import assert from "node:assert/strict";
import { registerHooks } from "node:module";
import path from "node:path";
import { test } from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";
import * as tsJsonHook from "../../lib/__tests__/ts-json-hook.mjs";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const componentsDir = path.resolve(__dirname, "..");

registerHooks(tsJsonHook);

const logic = await import(pathToFileURL(path.join(componentsDir, "feedListLogic.ts")).href);

test("Slice 1: parseRssSortMode defaults to source and toggleRssSortMode flips modes", () => {
  assert.equal(logic.RSS_SORT_MODE_STORAGE_KEY, "ideadig.rssSortMode");
  assert.equal(logic.parseRssSortMode("score"), "score");
  assert.equal(logic.parseRssSortMode("source"), "source");
  assert.equal(logic.parseRssSortMode(null), "source");
  assert.equal(logic.parseRssSortMode(undefined), "source");
  assert.equal(logic.parseRssSortMode("invalid"), "source");
  assert.equal(logic.parseRssSortMode(""), "source");

  assert.equal(logic.toggleRssSortMode("source"), "score");
  assert.equal(logic.toggleRssSortMode("score"), "source");
});

test("Slice 2: sortRssEntriesByScore sorts by score DESC, effective published/fetched DESC, fetched DESC, id ASC without mutation", () => {
  assert.equal(logic.getRssEntryRankScore({ rank_score: 0.87 }), 0.87);
  assert.equal(logic.getRssEntryRankScore({ rank_score: null }), 0);
  assert.equal(logic.getRssEntryRankScore({}), 0);
  assert.equal(logic.getRssEntryRankScore({ rank_score: Number.NaN }), 0);
  assert.equal(logic.getRssEntryRankScore({ rank_score: Number.POSITIVE_INFINITY }), 0);

  const input = [
    { id: "z-zero", rank_score: Number.NaN, published_at: "2026-12-28T08:00:00Z", fetched_at: "2026-12-28T09:00:00Z" },
    { id: "a-null", rank_score: null, published_at: "2026-12-28T08:00:00Z", fetched_at: "2026-12-28T09:00:00Z" },
    { id: "b-undef", published_at: "2026-12-28T08:00:00Z", fetched_at: "2026-12-28T09:00:00Z" },
    { id: "tie-old-fetch", rank_score: 0.5, published_at: null, fetched_at: "2026-12-28T10:00:00Z" },
    { id: "tie-bad-pub", rank_score: 0.5, published_at: "not-a-date", fetched_at: "2026-12-28T12:00:00Z" },
    { id: "tie-same-eff-newer-fetch", rank_score: 0.5, published_at: "2026-12-28T11:00:00Z", fetched_at: "2026-12-28T14:00:00Z" },
    { id: "tie-same-eff-older-fetch", rank_score: 0.5, published_at: "2026-12-28T11:00:00Z", fetched_at: "2026-12-28T13:00:00Z" },
    { id: "top", rank_score: 0.92, published_at: "2026-12-27T00:00:00Z", fetched_at: "2026-12-27T01:00:00Z" },
  ];
  const snapshotIds = input.map((e) => e.id);

  const sorted = logic.sortRssEntriesByScore(input);

  assert.deepEqual(
    sorted.map((e) => e.id),
    [
      "top",
      "tie-bad-pub",
      "tie-same-eff-newer-fetch",
      "tie-same-eff-older-fetch",
      "tie-old-fetch",
      "a-null",
      "b-undef",
      "z-zero",
    ],
  );
  assert.deepEqual(input.map((e) => e.id), snapshotIds);
  assert.notEqual(sorted, input);
});

test("Slice 3: buildDailyListFeedFilter and buildDailyListScopeKey isolate all_unread scope to recommended tab", () => {
  assert.equal(logic.isAllUnreadRecommendedScope("recommended", "today"), false);
  assert.equal(logic.isAllUnreadRecommendedScope("recommended", "all_unread"), true);
  assert.equal(logic.isAllUnreadRecommendedScope("high_gain", "all_unread"), false);
  assert.equal(logic.isAllUnreadRecommendedScope("active_search", "all_unread"), false);

  assert.deepEqual(
    logic.buildDailyListFeedFilter({
      feedDate: "2026-12-28",
      tab: "recommended",
      recScope: "today",
      query: "",
      limit: 300,
    }),
    { tab: "recommended", date: "2026-12-28", query: null, limit: 300 },
  );
  assert.deepEqual(
    logic.buildDailyListFeedFilter({
      feedDate: "2026-12-28",
      tab: "recommended",
      recScope: "all_unread",
      query: "llm",
      limit: 300,
    }),
    { tab: "unread", date: null, query: "llm", limit: 300 },
  );
  assert.deepEqual(
    logic.buildDailyListFeedFilter({
      feedDate: "2026-12-28",
      tab: "high_gain",
      recScope: "all_unread",
      query: "",
      limit: 300,
    }),
    { tab: "high_gain", date: "2026-12-28", query: null, limit: 300 },
  );

  assert.equal(
    logic.buildDailyListScopeKey({
      feedDate: "2026-12-28",
      tab: "recommended",
      recScope: "all_unread",
      query: "llm",
    }),
    logic.buildDailyListScopeKey({
      feedDate: "2026-12-20",
      tab: "recommended",
      recScope: "all_unread",
      query: "llm",
    }),
  );
  assert.equal(
    logic.buildDailyListScopeKey({
      feedDate: "2026-12-28",
      tab: "recommended",
      recScope: "all_unread",
      query: "",
    }),
    "__ALL_UNREAD__\0recommended\0",
  );
  assert.equal(
    logic.buildDailyListScopeKey({
      feedDate: "2026-12-28",
      tab: "recommended",
      recScope: "today",
      query: "",
    }),
    "2026-12-28\0recommended\0",
  );
});

test("Slice 4: edge-case guards restrict pool appends, fallback probing, and per-item feed_date resolution", () => {
  assert.equal(
    logic.shouldAppendNewFromPoolOrder({ tab: "recommended", recScope: "today", query: "" }),
    true,
  );
  assert.equal(
    logic.shouldAppendNewFromPoolOrder({ tab: "recommended", recScope: "all_unread", query: "" }),
    false,
  );
  assert.equal(
    logic.shouldAppendNewFromPoolOrder({ tab: "recommended", recScope: "today", query: "ai" }),
    false,
  );
  assert.equal(
    logic.shouldAppendNewFromPoolOrder({ tab: "high_gain", recScope: "today", query: "" }),
    false,
  );

  assert.equal(
    logic.shouldProbeFallbackDates({ listLength: 0, tab: "recommended", recScope: "today", query: "" }),
    true,
  );
  assert.equal(
    logic.shouldProbeFallbackDates({ listLength: 1, tab: "recommended", recScope: "today", query: "" }),
    false,
  );
  assert.equal(
    logic.shouldProbeFallbackDates({ listLength: 0, tab: "recommended", recScope: "all_unread", query: "" }),
    false,
  );
  assert.equal(
    logic.shouldProbeFallbackDates({ listLength: 0, tab: "recommended", recScope: "today", query: "rag" }),
    false,
  );
  assert.equal(
    logic.shouldProbeFallbackDates({ listLength: 0, tab: "active_search", recScope: "today", query: "" }),
    false,
  );

  assert.equal(logic.resolveItemFeedDate("2026-12-20", "2026-12-28"), "2026-12-20");
  assert.equal(logic.resolveItemFeedDate("  2026-12-20  ", "2026-12-28"), "2026-12-20");
  assert.equal(logic.resolveItemFeedDate(null, "2026-12-28"), "2026-12-28");
  assert.equal(logic.resolveItemFeedDate("", "2026-12-28"), "2026-12-28");
  assert.equal(logic.resolveItemFeedDate("   ", "2026-12-28"), "2026-12-28");
  assert.equal(logic.resolveItemFeedDate(undefined, "2026-12-28"), "2026-12-28");
});

test("Slice 5: runInChunks bounds concurrency and isolates individual failures", async () => {
  assert.equal(logic.MARK_ALL_READ_CONCURRENCY, 8);

  const items = Array.from({ length: 25 }, (_, i) => i);
  const visited = [];
  let inFlight = 0;
  let maxInFlight = 0;

  await logic.runInChunks(items, 8, async (item) => {
    inFlight += 1;
    if (inFlight > maxInFlight) maxInFlight = inFlight;
    visited.push(item);
    await new Promise((resolve) => setTimeout(resolve, 2));
    inFlight -= 1;
    if (item === 10) {
      throw new Error("boom");
    }
  });

  assert.equal(maxInFlight <= 8, true);
  assert.equal(maxInFlight, 8);
  assert.equal(visited.length, 25);
  assert.deepEqual(visited, items);
});

test("Slice 6: all_unread refresh/pagination keeps in-session read rows and active selection while explicit refresh prunes", () => {
  const prev = [
    { id: "a", read_state: "read" },
    { id: "b", read_state: "unread" },
  ];
  const incomingAfterRefreshOrLoadMore = [
    { id: "b", read_state: "unread" },
    { id: "c", read_state: "unread" },
  ];

  // Background refresh / Load more in all_unread keeps in-session read row "a" and keeps it selected.
  const allUnreadMerged = logic.mergeFeedListOnRefresh(prev, incomingAfterRefreshOrLoadMore, {
    adoptFreshOrder: false,
    tab: "recommended",
    recScope: "all_unread",
  });
  assert.deepEqual(
    allUnreadMerged.map((item) => item.id),
    ["a", "b", "c"],
  );
  assert.equal(allUnreadMerged[0].read_state, "read");
  assert.equal(logic.resolveSelectedIdAfterRefresh("a", allUnreadMerged), "a");

  // Even when "a" was the last unread item and backend now returns [], keep "a" visible mid-read.
  const lastUnreadMerged = logic.mergeFeedListOnRefresh([{ id: "a", read_state: "read" }], [], {
    adoptFreshOrder: false,
    tab: "recommended",
    recScope: "all_unread",
  });
  assert.deepEqual(
    lastUnreadMerged.map((item) => item.id),
    ["a"],
  );
  assert.equal(logic.resolveSelectedIdAfterRefresh("a", lastUnreadMerged), "a");

  // Explicit block/unblock (adoptFreshOrder: true) replaces list and moves selection cleanly.
  const afterBlock = logic.mergeFeedListOnRefresh(prev, incomingAfterRefreshOrLoadMore, {
    adoptFreshOrder: true,
    tab: "recommended",
    recScope: "all_unread",
  });
  assert.deepEqual(
    afterBlock.map((item) => item.id),
    ["b", "c"],
  );
  assert.equal(logic.resolveSelectedIdAfterRefresh("a", afterBlock), "b");
  assert.equal(logic.resolveSelectedIdAfterRefresh("a", []), null);

  // In "today" scope, background refresh still prunes removed/blocked items.
  const todayMerged = logic.mergeFeedListOnRefresh(prev, incomingAfterRefreshOrLoadMore, {
    adoptFreshOrder: false,
    tab: "recommended",
    recScope: "today",
  });
  assert.deepEqual(
    todayMerged.map((item) => item.id),
    ["b", "c"],
  );
  assert.equal(logic.resolveSelectedIdAfterRefresh("a", todayMerged), "b");
});

test("Slice 7: resolveFirstRssEntryAfterSortSwitch picks first entry and expands first group on source switch", () => {
  const scoreSorted = [{ id: "score-1" }, { id: "score-2" }];
  const groups = [
    { key: "Alpha", items: [{ id: "src-a1" }, { id: "src-a2" }] },
    { key: "Beta", items: [{ id: "src-b1" }] },
  ];

  assert.deepEqual(
    logic.resolveFirstRssEntryAfterSortSwitch({
      nextMode: "score",
      scoreSortedEntries: scoreSorted,
      groups,
    }),
    { firstId: "score-1", expandGroupKey: null },
  );

  assert.deepEqual(
    logic.resolveFirstRssEntryAfterSortSwitch({
      nextMode: "source",
      scoreSortedEntries: scoreSorted,
      groups,
    }),
    { firstId: "src-a1", expandGroupKey: "Alpha" },
  );

  // Supports empty-string fallback source key and skips any empty leading group.
  assert.deepEqual(
    logic.resolveFirstRssEntryAfterSortSwitch({
      nextMode: "source",
      scoreSortedEntries: scoreSorted,
      groups: [
        { key: "Empty", items: [] },
        { key: "", items: [{ id: "fallback-1" }] },
      ],
    }),
    { firstId: "fallback-1", expandGroupKey: "" },
  );

  assert.deepEqual(
    logic.resolveFirstRssEntryAfterSortSwitch({
      nextMode: "score",
      scoreSortedEntries: [],
      groups: [],
    }),
    { firstId: null, expandGroupKey: null },
  );
  assert.deepEqual(
    logic.resolveFirstRssEntryAfterSortSwitch({
      nextMode: "source",
      scoreSortedEntries: [],
      groups: [],
    }),
    { firstId: null, expandGroupKey: null },
  );
});
