import assert from "node:assert/strict";
import { registerHooks } from "node:module";
import path from "node:path";
import { test } from "node:test";
import { fileURLToPath, pathToFileURL } from "node:url";
import * as tsJsonHook from "./ts-json-hook.mjs";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const libDir = path.resolve(__dirname, "..");

registerHooks(tsJsonHook);

const { createHostEventHub } = await import(pathToFileURL(path.join(libDir, "hostEvents.ts")).href);
const {
  BACKEND_SYNC_DONE_STAGE,
  MAX_SYNC_LOGS,
  createInitialRuntimeEventState,
  isTrackRefreshStage,
  isTrackTerminalStage,
  reduceRuntimeEvent,
  selectLatestTranslationStatus,
} = await import(pathToFileURL(path.join(libDir, "runtimeEventStore.ts")).href);

function makeCtx() {
  let seq = 0;
  return {
    timestamp: "12:34:56",
    nextLogId: () => `log-${++seq}`,
  };
}

function makeTranslationStatus(seq, overrides = {}) {
  return {
    seq,
    phase: "running",
    run_id: "tq-1",
    completed: seq,
    total: 10,
    succeeded: seq,
    failed: 0,
    active_tier: "rss_pool",
    current_title: `Item ${seq}`,
    remaining: {
      active_search: 0,
      rss_pool: Math.max(0, 10 - seq),
      bookmarks: 0,
      rss_rest: 0,
    },
    backoff_until: null,
    ...overrides,
  };
}

test("isTrackTerminalStage and all 3 collection tracks terminate identically on all terminal stages", () => {
  const terminals = [BACKEND_SYNC_DONE_STAGE, "done", "completed", "failed", "cancelled"];
  for (const stage of terminals) {
    assert.equal(isTrackTerminalStage(stage), true, `expected terminal: ${stage}`);
    assert.equal(
      isTrackRefreshStage("rss", { job_id: "j", stage, detail: "", completed: 1, total: 1 }),
      true,
      `rss should refresh on terminal ${stage}`
    );
    assert.equal(
      isTrackRefreshStage("active_search", {
        job_id: "j",
        stage,
        detail: "",
        completed: 1,
        total: 1,
      }),
      true,
      `active_search should refresh on terminal ${stage}`
    );
    assert.equal(
      isTrackRefreshStage("bookmarks", {
        job_id: "j",
        stage,
        detail: "",
        completed: 1,
        total: 1,
      }),
      true,
      `bookmarks should refresh on terminal ${stage}`
    );
  }

  for (const nonTerminal of ["rss", "translate", "rerank", "select_pool", "bookmark_ingest"]) {
    assert.equal(isTrackTerminalStage(nonTerminal), false);
  }

  // Explicitly assert bookmark cancellation and active search failure/cancellation clear running flags.
  const ctx = makeCtx();
  let state = createInitialRuntimeEventState();
  state = reduceRuntimeEvent(state, { type: "track_started", track: "bookmarks" }, ctx).next;
  state = reduceRuntimeEvent(state, { type: "track_started", track: "active_search" }, ctx).next;
  assert.equal(state.tracks.bookmarks.running, true);
  assert.equal(state.tracks.active_search.running, true);

  const bmCancelled = reduceRuntimeEvent(
    state,
    {
      type: "bookmark_sync_progress",
      payload: { job_id: "bm-1", stage: "cancelled", detail: "已取消", completed: 1, total: 3 },
    },
    ctx
  );
  assert.equal(bmCancelled.next.tracks.bookmarks.running, false);
  assert.equal(bmCancelled.effects.refreshStatus, true);
  assert.deepEqual(bmCancelled.effects.invalidated, ["feed", "settings"]);

  const asFailed = reduceRuntimeEvent(
    bmCancelled.next,
    {
      type: "active_search_progress",
      payload: { job_id: "as-1", stage: "failed", detail: "抓取失败", completed: 0, total: 1 },
    },
    ctx
  );
  assert.equal(asFailed.next.tracks.active_search.running, false);
  assert.equal(asFailed.next.syncLogs.at(-1)?.level, "error");
  assert.deepEqual(asFailed.effects.invalidated, ["feed"]);
});

test("isTrackRefreshStage preserves incremental widget refresh stages without marking them terminal", () => {
  assert.equal(
    isTrackRefreshStage("rss", { job_id: "j", stage: "rss_fetched", detail: "", completed: 0, total: 0 }),
    true
  );
  assert.equal(
    isTrackRefreshStage("rss", { job_id: "j", stage: "translate", detail: "", completed: 2, total: 2 }),
    true
  );
  assert.equal(
    isTrackRefreshStage("rss", { job_id: "j", stage: "translate", detail: "", completed: 1, total: 2 }),
    false
  );
  assert.equal(
    isTrackRefreshStage("active_search", {
      job_id: "j",
      stage: "rerank",
      detail: "",
      completed: 3,
      total: 3,
    }),
    true
  );
  assert.equal(
    isTrackRefreshStage("bookmarks", {
      job_id: "j",
      stage: "translate",
      detail: "",
      completed: 2,
      total: 2,
    }),
    false
  );
});

test("translation queue merges monotonically by seq and syncLogs cap at 400 entries", () => {
  assert.equal(selectLatestTranslationStatus(null, makeTranslationStatus(3))?.seq, 3);
  assert.equal(
    selectLatestTranslationStatus(makeTranslationStatus(5), makeTranslationStatus(4))?.seq,
    5
  );
  assert.equal(
    selectLatestTranslationStatus(makeTranslationStatus(5), makeTranslationStatus(5))?.seq,
    5
  );

  const ctx = makeCtx();
  let state = createInitialRuntimeEventState();
  for (let i = 1; i <= MAX_SYNC_LOGS + 25; i += 1) {
    state = reduceRuntimeEvent(
      state,
      {
        type: "content_translation_progress",
        payload: {
          stage: "tq_item",
          detail: `entry-${i}`,
          level: "info",
          status: makeTranslationStatus(i <= MAX_SYNC_LOGS + 10 ? i : 1),
        },
      },
      ctx
    ).next;
  }

  assert.equal(state.syncLogs.length, MAX_SYNC_LOGS);
  assert.equal(state.syncLogs[0].detail, "entry-26");
  assert.equal(state.syncLogs.at(-1)?.detail, `entry-${MAX_SYNC_LOGS + 25}`);
  assert.equal(state.translation?.seq, MAX_SYNC_LOGS + 10);
});

test("4-domain invalidation isolates feed, wiki, profile, and settings accurately", () => {
  const ctx = makeCtx();
  let state = createInitialRuntimeEventState();

  // wiki_evolved -> wiki + profile only (never feed or settings)
  state = reduceRuntimeEvent(
    state,
    {
      type: "wiki_evolved",
      payload: { commit_oid: "abc1234", touched_pages: ["p1"], summary: "updated" },
    },
    ctx
  ).next;
  assert.deepEqual(state.versions, { feed: 0, wiki: 1, profile: 1, settings: 0 });

  // feed_titles_translated -> feed only
  state = reduceRuntimeEvent(state, { type: "feed_titles_translated" }, ctx).next;
  assert.deepEqual(state.versions, { feed: 1, wiki: 1, profile: 1, settings: 0 });

  // non-terminal sync_progress translate complete -> feed only
  state = reduceRuntimeEvent(
    state,
    {
      type: "sync_progress",
      payload: { job_id: "r1", stage: "translate", detail: "done", completed: 5, total: 5 },
    },
    ctx
  ).next;
  assert.deepEqual(state.versions, { feed: 2, wiki: 1, profile: 1, settings: 0 });

  // terminal sync_progress -> feed + settings
  state = reduceRuntimeEvent(
    state,
    {
      type: "sync_progress",
      payload: {
        job_id: "r1",
        stage: BACKEND_SYNC_DONE_STAGE,
        detail: "ok",
        completed: 5,
        total: 5,
      },
    },
    ctx
  ).next;
  assert.deepEqual(state.versions, { feed: 3, wiki: 1, profile: 1, settings: 1 });

  // rss_feed_cleared -> feed + settings
  state = reduceRuntimeEvent(state, { type: "rss_feed_cleared" }, ctx).next;
  assert.deepEqual(state.versions, { feed: 4, wiki: 1, profile: 1, settings: 2 });

  // rss_sources_changed -> feed + settings + refreshStatus
  const rssSourcesRes = reduceRuntimeEvent(state, { type: "rss_sources_changed" }, ctx);
  state = rssSourcesRes.next;
  assert.deepEqual(rssSourcesRes.effects, {
    invalidated: ["feed", "settings"],
    refreshStatus: true,
  });
  assert.deepEqual(state.versions, { feed: 5, wiki: 1, profile: 1, settings: 3 });

  // terminal bookmark_sync_progress -> feed + settings
  state = reduceRuntimeEvent(
    state,
    {
      type: "bookmark_sync_progress",
      payload: { job_id: "b1", stage: "done", detail: "ok", completed: 2, total: 2 },
    },
    ctx
  ).next;
  assert.deepEqual(state.versions, { feed: 6, wiki: 1, profile: 1, settings: 4 });

  // local_model_health_changed -> settings only
  state = reduceRuntimeEvent(state, { type: "local_model_health_changed" }, ctx).next;
  assert.deepEqual(state.versions, { feed: 6, wiki: 1, profile: 1, settings: 5 });

  // persona_evolved -> profile only
  state = reduceRuntimeEvent(
    state,
    {
      type: "persona_evolved",
      payload: { version: 3, trigger_reason: "auto", effective_n_baseline: 20 },
    },
    ctx
  ).next;
  assert.deepEqual(state.versions, { feed: 6, wiki: 1, profile: 2, settings: 5 });

  // interest_generation_event completed/cancelled -> profile + feed + wiki (not settings)
  state = reduceRuntimeEvent(
    state,
    {
      type: "interest_generation_event",
      payload: {
        kind: "completed",
        stage: "finalize",
        detail: "done",
        completed: 1,
        total: 1,
        queued_count: 0,
        directions_count: 3,
        nodes_count: 8,
        interests_ready: true,
      },
    },
    ctx
  ).next;
  assert.deepEqual(state.versions, { feed: 7, wiki: 2, profile: 3, settings: 5 });

  // interest_generation_event failed -> no domain bump
  state = reduceRuntimeEvent(
    state,
    {
      type: "interest_generation_event",
      payload: {
        kind: "failed",
        stage: "doc_map",
        detail: "err",
        completed: 0,
        total: 1,
        queued_count: 0,
        directions_count: 0,
        nodes_count: 0,
        interests_ready: false,
        error: "boom",
      },
    },
    ctx
  ).next;
  assert.deepEqual(state.versions, { feed: 7, wiki: 2, profile: 3, settings: 5 });

  // storage_directory_switched -> all 4 domains
  state = reduceRuntimeEvent(state, { type: "storage_directory_switched" }, ctx).next;
  assert.deepEqual(state.versions, { feed: 8, wiki: 3, profile: 4, settings: 6 });
});

test("hostEvents hub deduplicates native listen per event per window and cleans up on last unsubscribe", async () => {
  const nativeHandlers = new Map();
  let listenCalls = 0;
  let unlistenCalls = 0;
  const emits = [];

  const hub = createHostEventHub({
    isTauri: () => true,
    listen: async (event, handler) => {
      listenCalls += 1;
      nativeHandlers.set(event, handler);
      return () => {
        unlistenCalls += 1;
        nativeHandlers.delete(event);
      };
    },
    emit: async (event, payload) => {
      emits.push({ event, payload });
    },
  });

  const gotA = [];
  const gotB = [];
  const [unA, unB] = await Promise.all([
    hub.subscribe("ui_prefs_updated", (p) => gotA.push(p)),
    hub.subscribe("ui_prefs_updated", (p) => gotB.push(p)),
  ]);
  assert.equal(listenCalls, 1);

  nativeHandlers.get("ui_prefs_updated")({ locale: "en" });
  assert.deepEqual(gotA, [{ locale: "en" }]);
  assert.deepEqual(gotB, [{ locale: "en" }]);

  unA();
  assert.equal(unlistenCalls, 0);
  nativeHandlers.get("ui_prefs_updated")({ locale: "ja" });
  assert.deepEqual(gotA, [{ locale: "en" }]);
  assert.deepEqual(gotB, [{ locale: "en" }, { locale: "ja" }]);

  unB();
  assert.equal(unlistenCalls, 1);

  // Re-subscribing after last unsubscribe attaches a fresh native listener.
  const unC = await hub.subscribe("ui_prefs_updated", () => {});
  assert.equal(listenCalls, 2);
  unC();
  assert.equal(unlistenCalls, 2);

  await hub.emitDraftState(true);
  await hub.emitWidgetShowMain();
  assert.deepEqual(emits, [
    { event: "draft-state", payload: true },
    { event: "widget-show-main", payload: undefined },
  ]);
});

test("hostEvents hub handles unsubscribe before async native listen resolves and preview registry fan-out", async () => {
  let resolveListen;
  let unlistenCalls = 0;
  const hub = createHostEventHub({
    isTauri: () => true,
    listen: () =>
      new Promise((resolve) => {
        resolveListen = () =>
          resolve(() => {
            unlistenCalls += 1;
          });
      }),
    emit: async () => {},
  });

  const pUn = hub.subscribe("rss_feed_cleared", () => {});
  const un = await Promise.race([
    pUn,
    new Promise((resolve) => setImmediate(() => resolve("pending"))),
  ]);
  assert.equal(un, "pending");
  resolveListen();
  const stop = await pUn;
  stop();
  assert.equal(unlistenCalls, 1);

  // Preview hub
  const previewHub = createHostEventHub({
    isTauri: () => false,
    listen: async () => {
      throw new Error("should not call native listen in preview mode");
    },
    emit: async () => {
      throw new Error("should not call native emit in preview mode");
    },
  });
  const received = [];
  const stopPreview = await previewHub.subscribe("persona_evolved", (p) => received.push(p));
  previewHub.emitPreview("persona_evolved", {
    version: 2,
    trigger_reason: "manual",
    effective_n_baseline: 12,
  });
  assert.equal(received.length, 1);
  assert.equal(received[0].version, 2);
  stopPreview();
  previewHub.emitPreview("persona_evolved", {
    version: 3,
    trigger_reason: "manual",
    effective_n_baseline: 15,
  });
  assert.equal(received.length, 1);
  await previewHub.emitDraftState(true);
  await previewHub.emitWidgetShowMain();
});
